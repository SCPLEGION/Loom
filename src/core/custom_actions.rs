//! Custom Actions: user-defined context-menu entries that run a shell
//! command, the same capability as Thunar's own Custom Actions (see
//! `docs/comparison.md`) - configured from Settings, no Lua required.
//! Pure logic here (substitution/quoting/spawn), no GTK/glib imports, same
//! layering discipline as `file_ops.rs`/`archive.rs`.

use std::path::{Path, PathBuf};

/// Single-quotes `s` for safe interpolation into a `sh -c` string, escaping
/// any embedded single quotes (`'` -> `'\''`, the standard POSIX-shell
/// escape - close the quote, emit an escaped literal quote, reopen it).
/// This is the one thing standing between "a filename picked from the
/// user's own filesystem" and a shell-injection bug: without it, a file
/// named e.g. `` `; rm -rf ~ #`.txt `` substituted raw into the command
/// string would execute as separate shell commands instead of naming a
/// file.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Substitutes `%f` (every selected path, space-separated) and `%d` (the
/// current directory) into `command`, each individually shell-quoted via
/// `shell_quote`. Placeholders not present in `command` are simply never
/// substituted - a command with no `%f`/`%d` at all (e.g. "open a terminal
/// here") is valid and runs as-is.
///
/// Single pass over `command`, never chained `str::replace` calls: with
/// `.replace("%f", ..).replace("%d", ..)` a filename containing `%d` gets
/// the quoted directory spliced *inside* its own quotes, which closes them
/// and leaves the directory path unquoted in the shell string.
pub fn substitute(command: &str, selected: &[PathBuf], current_dir: &Path) -> String {
    let quoted_files = selected
        .iter()
        .map(|p| shell_quote(&p.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ");
    let quoted_dir = shell_quote(&current_dir.to_string_lossy());
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    while let Some(pos) = rest.find('%') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(tail) = after.strip_prefix('f') {
            out.push_str(&quoted_files);
            rest = tail;
        } else if let Some(tail) = after.strip_prefix('d') {
            out.push_str(&quoted_dir);
            rest = tail;
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Runs `command` (already-substituted, see `substitute`) via `sh -c` -
/// deliberately a shell string, not a program+args list, so actions can use
/// pipes/`&&`/multiple commands the same way Thunar's Custom Actions do.
/// Fire-and-forget: this app has no UI surface for a running action's
/// output today (unlike the plugin API's `spawn`, which hands stdout/
/// stderr to a Lua callback) - failures are logged, not surfaced, matching
/// how a real file manager's custom actions behave (the action's own
/// program is responsible for any user-facing feedback, e.g. its own
/// notification or dialog).
pub async fn run(command: String) -> std::io::Result<std::process::ExitStatus> {
    tokio::process::Command::new("sh")
        .arg("-c")
        .arg(&command)
        .status()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_and_quotes_current_dir_and_selection() {
        let selected = vec![
            PathBuf::from("/home/user/a.txt"),
            PathBuf::from("/home/user/b.txt"),
        ];
        let dir = PathBuf::from("/home/user");
        let result = substitute("echo %f in %d", &selected, &dir);
        assert_eq!(
            result,
            "echo '/home/user/a.txt' '/home/user/b.txt' in '/home/user'"
        );
    }

    #[test]
    fn command_without_placeholders_is_unchanged() {
        let result = substitute("xterm", &[], &PathBuf::from("/tmp"));
        assert_eq!(result, "xterm");
    }

    #[test]
    fn shell_metacharacters_in_a_filename_cannot_break_out_of_the_quoting() {
        // The classic shell-injection shape: a filename that looks like it
        // could terminate the quoted string and run a second command. Must
        // land as one single-quoted, harmless argument to `echo`, never as
        // two separate shell commands.
        let evil = PathBuf::from("/tmp/'; rm -rf ~ #.txt");
        let result = substitute("echo %f", std::slice::from_ref(&evil), Path::new("/tmp"));
        assert_eq!(result, r"echo '/tmp/'\''; rm -rf ~ #.txt'");
        assert!(
            !result.contains("rm -rf ~ #';"),
            "the injection must not appear as a bare, executable command"
        );
    }

    #[test]
    fn placeholders_inside_a_substituted_filename_are_not_expanded_again() {
        // A filename containing `%d` must stay literal: expanding it would
        // splice the quoted directory into the filename's quotes and leave
        // the directory path unquoted (and command substitution live).
        let file = PathBuf::from("/tmp/a%db.txt");
        let dir = PathBuf::from("/tmp/$(touch pwned)");
        let result = substitute("echo %f %d", &[file], &dir);
        assert_eq!(result, "echo '/tmp/a%db.txt' '/tmp/$(touch pwned)'");

        let file = PathBuf::from("/tmp/%f.txt");
        let result = substitute("echo %f", &[file], Path::new("/tmp"));
        assert_eq!(result, "echo '/tmp/%f.txt'");
    }

    #[test]
    fn unknown_percent_sequences_are_left_alone() {
        let result = substitute("printf '%s 100%' %d", &[], Path::new("/tmp"));
        assert_eq!(result, "printf '%s 100%' '/tmp'");
    }

    #[test]
    fn single_quote_alone_in_a_filename_is_escaped_correctly() {
        let path = PathBuf::from("/tmp/it's a file.txt");
        let result = substitute("cat %f", &[path], Path::new("/tmp"));
        assert_eq!(result, r"cat '/tmp/it'\''s a file.txt'");
    }

    #[tokio::test]
    async fn run_executes_the_substituted_shell_command() {
        let dir =
            std::env::temp_dir().join(format!("loom_custom_action_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("ran.txt");

        let command = substitute("touch %f", std::slice::from_ref(&marker), &dir);
        let status = run(command).await.unwrap();

        assert!(status.success());
        assert!(
            marker.exists(),
            "the substituted command must actually have run"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
