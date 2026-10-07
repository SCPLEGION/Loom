//! Pure display filtering for the file view: the "show hidden files" toggle
//! and the Ctrl+F in-folder name filter, plus the choice of empty-state
//! message. No GTK here - `AppState` applies these to the scan result.

use crate::core::fs_model::FileEntry;

pub fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// Case-insensitive substring match; an empty filter matches everything.
pub fn name_matches_filter(name: &str, filter: &str) -> bool {
    filter.is_empty() || name.to_lowercase().contains(&filter.to_lowercase())
}

/// The entries that should actually be shown, in the input's order.
pub fn visible_entries(entries: &[FileEntry], show_hidden: bool, filter: &str) -> Vec<FileEntry> {
    entries
        .iter()
        .filter(|e| show_hidden || !is_hidden(&e.name))
        .filter(|e| name_matches_filter(&e.name, filter))
        .cloned()
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyKind {
    /// Something is visible; no placeholder.
    NotEmpty,
    /// The folder genuinely has no entries.
    Empty,
    /// Entries exist but all are dotfiles that are currently hidden.
    OnlyHidden,
    /// The Ctrl+F filter hides everything.
    NoMatches,
}

/// Which placeholder (if any) to show, given the full scan, how many entries
/// survived filtering, and the active toggles.
pub fn empty_kind(
    all: &[FileEntry],
    visible_count: usize,
    show_hidden: bool,
    filter: &str,
) -> EmptyKind {
    if visible_count > 0 {
        EmptyKind::NotEmpty
    } else if !filter.is_empty() {
        EmptyKind::NoMatches
    } else if all.is_empty() {
        EmptyKind::Empty
    } else if !show_hidden && all.iter().all(|e| is_hidden(&e.name)) {
        EmptyKind::OnlyHidden
    } else {
        EmptyKind::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(name),
            is_dir: false,
            size: 0,
            modified: None,
            mode: 0,
            uid: 0,
            gid: 0,
        }
    }

    #[test]
    fn filter_is_case_insensitive_substring() {
        assert!(name_matches_filter("Report.PDF", "port"));
        assert!(name_matches_filter("Report.PDF", "pdf"));
        assert!(name_matches_filter("anything", ""));
        assert!(!name_matches_filter("Report.PDF", "docx"));
    }

    #[test]
    fn hidden_entries_are_dropped_unless_requested() {
        let all = [entry(".git"), entry("a.txt")];
        assert_eq!(visible_entries(&all, false, "").len(), 1);
        assert_eq!(visible_entries(&all, true, "").len(), 2);
        assert_eq!(visible_entries(&all, true, "git").len(), 1);
    }

    #[test]
    fn empty_kind_picks_the_right_placeholder() {
        let hidden = [entry(".a"), entry(".b")];
        assert_eq!(empty_kind(&[], 0, false, ""), EmptyKind::Empty);
        assert_eq!(empty_kind(&hidden, 0, false, ""), EmptyKind::OnlyHidden);
        assert_eq!(empty_kind(&hidden, 0, true, ""), EmptyKind::Empty);
        assert_eq!(empty_kind(&hidden, 0, false, "x"), EmptyKind::NoMatches);
        assert_eq!(empty_kind(&hidden, 2, true, ""), EmptyKind::NotEmpty);
    }
}
