//! "Open Terminal Here": picks a terminal emulator and builds the argv to
//! launch it. GTK-free; the PATH lookup is a pure function over an explicit
//! PATH string so tests can point it at a fake directory.

use std::path::{Path, PathBuf};

/// Auto-detection order when neither the `terminal_command` setting nor
/// `$TERMINAL` names one.
pub const CANDIDATES: &[&str] = &[
    "xdg-terminal-exec",
    "kgx",
    "gnome-terminal",
    "ptyxis",
    "foot",
    "alacritty",
    "kitty",
    "wezterm",
    "konsole",
    "xfce4-terminal",
    "xterm",
];

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Resolves `program` to an executable: a name containing `/` is checked
/// as-is, anything else is searched for in the `:`-separated `path_var`.
pub fn find_in_path(program: &str, path_var: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let p = PathBuf::from(program);
        return is_executable_file(&p).then_some(p);
    }
    path_var
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(program))
        .find(|p| is_executable_file(p))
}

/// Picks the terminal command line (program + any fixed args) to run.
///
/// Order: the `configured` setting, then `$TERMINAL` (`env_terminal`), then
/// `CANDIDATES` - first one found on `path_var`. A configured/`$TERMINAL`
/// value is split on whitespace into argv (no shell, no quoting support) and
/// is used even if its program can't be resolved here, so the spawn error
/// names what the user typed instead of silently picking something else.
pub fn resolve_command(
    configured: Option<&str>,
    env_terminal: Option<&str>,
    path_var: &str,
) -> Option<Vec<String>> {
    for explicit in [configured, env_terminal] {
        let Some(text) = explicit.map(str::trim).filter(|t| !t.is_empty()) else {
            continue;
        };
        return Some(text.split_whitespace().map(str::to_string).collect());
    }
    CANDIDATES.iter().find_map(|name| {
        find_in_path(name, path_var).map(|p| vec![p.to_string_lossy().into_owned()])
    })
}

/// Spawns the terminal detached with `dir` as working directory. Must be
/// called from within the tokio runtime (tokio reaps the dropped child).
pub fn spawn(command: &[String], dir: &Path) -> std::io::Result<()> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no terminal found"))?;
    tokio::process::Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_bin_dir(name: &str, programs: &[(&str, u32)]) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("loom_terminal_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (prog, mode) in programs {
            let p = dir.join(prog);
            std::fs::write(&p, b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(*mode)).unwrap();
        }
        dir
    }

    #[test]
    fn first_candidate_in_priority_order_wins() {
        let dir = fake_bin_dir(
            "order",
            &[("xterm", 0o755), ("foot", 0o755), ("kitty", 0o755)],
        );
        let cmd = resolve_command(None, None, dir.to_str().unwrap()).unwrap();
        assert_eq!(cmd, vec![dir.join("foot").to_string_lossy().into_owned()]);
    }

    #[test]
    fn non_executable_files_are_skipped() {
        let dir = fake_bin_dir("noexec", &[("foot", 0o644), ("xterm", 0o755)]);
        let cmd = resolve_command(None, None, dir.to_str().unwrap()).unwrap();
        assert_eq!(cmd, vec![dir.join("xterm").to_string_lossy().into_owned()]);
    }

    #[test]
    fn nothing_found_is_none() {
        let dir = fake_bin_dir("empty", &[]);
        assert_eq!(resolve_command(None, None, dir.to_str().unwrap()), None);
    }

    #[test]
    fn setting_beats_env_beats_detection_and_splits_on_whitespace() {
        let dir = fake_bin_dir("explicit", &[("foot", 0o755)]);
        let path = dir.to_str().unwrap();
        assert_eq!(
            resolve_command(Some("  wezterm start  "), Some("st"), path),
            Some(vec!["wezterm".to_string(), "start".to_string()])
        );
        assert_eq!(
            resolve_command(Some("  "), Some("st"), path),
            Some(vec!["st".to_string()])
        );
    }
}
