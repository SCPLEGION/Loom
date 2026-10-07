//! Address-bar helpers: Tab-completion of directory names and normalization
//! of whatever the user typed/pasted (`~`, `file://` URIs, relative paths).
//! Kept GTK-free so the matching rules are unit-testable; the only I/O is
//! `list_subdir_names`, a single bounded `read_dir`.

use std::path::{Path, PathBuf};

/// Upper bound on directory entries inspected for one completion, so Tab in
/// a pathological directory can't stall the main thread.
pub const MAX_LISTED_ENTRIES: usize = 5000;

/// Splits a typed path into the directory prefix (everything up to and
/// including the last `/`) and the trailing fragment still being typed.
pub fn split_fragment(typed: &str) -> (&str, &str) {
    match typed.rfind('/') {
        Some(i) => typed.split_at(i + 1),
        None => ("", typed),
    }
}

/// Resolves the directory whose children a completion of `typed` should be
/// drawn from: the typed directory prefix, with `~`/`file://` handled and
/// relative prefixes anchored at `base`.
pub fn completion_dir(typed: &str, base: &Path) -> PathBuf {
    let (dir_prefix, _) = split_fragment(typed);
    parse_address_input(dir_prefix, base)
}

/// Lists the names of immediate subdirectories of `dir` (symlinks to
/// directories included), inspecting at most `MAX_LISTED_ENTRIES` entries.
pub fn list_subdir_names(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    read.take(MAX_LISTED_ENTRIES)
        .filter_map(Result::ok)
        .filter(|e| match e.file_type() {
            Ok(t) if t.is_dir() => true,
            Ok(t) if t.is_symlink() => e.path().is_dir(),
            _ => false,
        })
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

/// Completes `typed` against `subdirs` (the child directory names of the
/// directory `typed` points into). Case-sensitive; hidden names are only
/// candidates when the fragment itself starts with '.'. One match completes
/// fully with a trailing '/'; several complete to their longest common
/// prefix. `None` means there's nothing to add.
pub fn complete(typed: &str, subdirs: &[String]) -> Option<String> {
    if typed == "~" {
        return Some("~/".to_string());
    }
    let (dir_prefix, fragment) = split_fragment(typed);
    let show_hidden = fragment.starts_with('.');
    let matches: Vec<&str> = subdirs
        .iter()
        .map(String::as_str)
        .filter(|n| n.starts_with(fragment) && (show_hidden || !n.starts_with('.')))
        .collect();
    let first = *matches.first()?;
    if matches.len() == 1 {
        return Some(format!("{dir_prefix}{first}/"));
    }
    let mut common_len = first.len();
    for name in &matches[1..] {
        let shared: usize = first
            .chars()
            .zip(name.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        common_len = common_len.min(shared);
    }
    let common = &first[..common_len];
    (common.len() > fragment.len()).then(|| format!("{dir_prefix}{common}"))
}

/// Normalizes address-bar input into a path: trims whitespace, decodes
/// `file://` URIs (percent-encoding, optional `localhost` authority),
/// expands a leading `~`, and anchors relative paths at `base`.
pub fn parse_address_input(raw: &str, base: &Path) -> PathBuf {
    let trimmed = raw.trim();
    let decoded;
    let text = if let Some(rest) = trimmed.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        decoded = percent_encoding::percent_decode_str(rest)
            .decode_utf8_lossy()
            .into_owned();
        decoded.as_str()
    } else {
        trimmed
    };
    if text.is_empty() {
        return base.to_path_buf();
    }
    let expanded = crate::core::paths::expand_tilde(text);
    if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn single_match_completes_with_slash() {
        let n = names(&["Documents", "Downloads", "Music"]);
        assert_eq!(complete("/home/u/Mu", &n), Some("/home/u/Music/".into()));
    }

    #[test]
    fn multiple_matches_complete_to_common_prefix() {
        let n = names(&["Documents", "Downloads", "Music"]);
        assert_eq!(complete("/h/Do", &n), None);
        let n = names(&["project-a", "project-b", "other"]);
        assert_eq!(complete("/h/p", &n), Some("/h/project-".into()));
    }

    #[test]
    fn nothing_to_add_returns_none() {
        let n = names(&["alpha", "also"]);
        assert_eq!(complete("/x/al", &n), None);
        assert_eq!(complete("/x/zzz", &n), None);
    }

    #[test]
    fn matching_is_case_sensitive() {
        let n = names(&["Music"]);
        assert_eq!(complete("/x/mu", &n), None);
    }

    #[test]
    fn hidden_dirs_need_a_dot_fragment() {
        let n = names(&[".config", ".cache", "code"]);
        assert_eq!(complete("/h/", &n), Some("/h/code/".into()));
        assert_eq!(complete("/h/.c", &n), None);
        assert_eq!(complete("/h/.co", &n), Some("/h/.config/".into()));
    }

    #[test]
    fn common_prefix_respects_multibyte_chars() {
        let n = names(&["zażółć1", "zażółć2"]);
        assert_eq!(complete("z", &n), Some("zażółć".into()));
    }

    #[test]
    fn bare_tilde_completes_to_home_dir() {
        assert_eq!(complete("~", &[]), Some("~/".into()));
    }

    #[test]
    fn parse_trims_and_expands() {
        let base = Path::new("/base");
        let home = directories::BaseDirs::new()
            .unwrap()
            .home_dir()
            .to_path_buf();
        assert_eq!(parse_address_input("  /etc  ", base), PathBuf::from("/etc"));
        assert_eq!(parse_address_input("~/x", base), home.join("x"));
        assert_eq!(parse_address_input("sub", base), PathBuf::from("/base/sub"));
        assert_eq!(parse_address_input("   ", base), PathBuf::from("/base"));
    }

    #[test]
    fn parse_decodes_file_uris() {
        let base = Path::new("/base");
        assert_eq!(
            parse_address_input("file:///home/u/My%20Docs", base),
            PathBuf::from("/home/u/My Docs")
        );
        assert_eq!(
            parse_address_input("file://localhost/tmp/a%23b", base),
            PathBuf::from("/tmp/a#b")
        );
    }

    #[test]
    fn split_fragment_splits_at_last_slash() {
        assert_eq!(split_fragment("/a/b/c"), ("/a/b/", "c"));
        assert_eq!(split_fragment("abc"), ("", "abc"));
        assert_eq!(split_fragment("/a/"), ("/a/", ""));
    }
}
