use std::path::{Path, PathBuf};
use std::time::SystemTime;

// No GTK/glib imports here: this module is the pure data layer, reused by
// any future view (list, grid, ...) without pulling in UI dependencies.
#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    // Unix permission bits (mode & 0o7777) and owner/group ids - all three
    // come from the exact same `std::fs::Metadata` already fetched for
    // `size`/`modified`/`is_dir`, so the optional Permissions/Owner/Group
    // list-view columns (`ui::file_view`) cost zero extra syscalls beyond
    // what every row already pays for its Size/Modified columns. 0 for a
    // synthetic group-header row (see `is_group_header` below) - never
    // displayed there, same as `size`/`modified` already being
    // meaningless-but-present placeholders on header rows.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

pub async fn scan_directory(dir: PathBuf) -> std::io::Result<Vec<FileEntry>> {
    match tokio::task::spawn_blocking(move || scan_directory_blocking(&dir)).await {
        Ok(result) => result,
        // A panic in the blocking closure must surface as a failed scan the
        // caller can report, not abort the whole GTK app - same reasoning as
        // `indexer::build_index`'s JoinError handling.
        Err(e) => Err(std::io::Error::other(format!(
            "scan_directory background task failed: {e}"
        ))),
    }
}

fn scan_directory_blocking(dir: &Path) -> std::io::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                // A single unreadable entry (removed mid-scan, EACCES on an
                // individual name) must not cost the user the whole
                // directory listing - skip it and keep going.
                tracing::debug!("Failed to read a directory entry in {:?}: {}", dir, e);
                continue;
            }
        };
        if let Some(file_entry) = file_entry_for(&entry) {
            entries.push(file_entry);
        }
    }
    Ok(entries)
}

/// Builds a `FileEntry` from one `DirEntry`, or `None` if its metadata can't
/// be read at all.
///
/// On Unix `DirEntry::metadata()` is an `lstat`, so it does *not* follow
/// symlinks and a dangling link is reported successfully (as the link's own
/// small "file"). The `symlink_metadata` fallback below therefore isn't
/// about broken links - it's a second chance for the genuinely unlucky cases
/// where the first call fails: an entry deleted between `readdir` and
/// `stat`, an I/O error, a permission change mid-scan.
///
/// What matters here is the **`Option` rather than `?`**: this used to be
/// `let metadata = entry.metadata()?;` inside `scan_directory_blocking`, so
/// any single failing entry aborted the entire directory listing - and
/// `app_state::reload` then silently dropped the failed scan, leaving the
/// previous folder on screen with no error. One bad entry cost the user the
/// whole folder; now it costs them that one row.
fn file_entry_for(entry: &std::fs::DirEntry) -> Option<FileEntry> {
    use std::os::unix::fs::MetadataExt;

    let path = entry.path();
    let metadata = match entry.metadata() {
        Ok(metadata) => metadata,
        Err(first_err) => match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) => {
                tracing::debug!(
                    "Skipping {:?}: metadata failed ({}) and symlink_metadata failed ({})",
                    path,
                    first_err,
                    e
                );
                return None;
            }
        },
    };

    // `metadata` is an lstat, so a symlink to a directory reports
    // `is_dir == false`. Follow the link for the directory flag only (a
    // dangling link keeps the lstat answer).
    let is_dir = if metadata.file_type().is_symlink() {
        std::fs::metadata(&path)
            .map(|m| m.is_dir())
            .unwrap_or(false)
    } else {
        metadata.is_dir()
    };

    Some(FileEntry {
        name: entry.file_name().to_string_lossy().into_owned(),
        path,
        is_dir,
        size: metadata.len(),
        modified: metadata.modified().ok(),
        mode: metadata.mode() & 0o7777,
        uid: metadata.uid(),
        gid: metadata.gid(),
    })
}

/// Buckets a file's modification time into a coarse, calendar-day-aware
/// label for the "group by date" view, mirroring the exact
/// `SystemTime` -> `chrono::DateTime<Local>` conversion already used by
/// `modified_factory` (ui/file_view.rs) for display formatting, so the
/// bucket a file lands in always matches what its own "Modified" column
/// text implies.
///
/// This is a coarse UI grouping, not a precise calendar feature - day
/// counts, not month/leap-year-aware boundaries, decide "This Month" vs
/// "Older". Negative day differences (clock skew / future timestamps) fall
/// back to "Unknown Date" defensively rather than producing a nonsensical
/// label.
pub fn date_bucket_label(modified: Option<SystemTime>, now: SystemTime) -> &'static str {
    let Some(modified) = modified else {
        return "Unknown Date";
    };

    let modified_date = chrono::DateTime::<chrono::Utc>::from(modified)
        .with_timezone(&chrono::Local)
        .date_naive();
    let now_date = chrono::DateTime::<chrono::Utc>::from(now)
        .with_timezone(&chrono::Local)
        .date_naive();

    let diff_days = now_date.signed_duration_since(modified_date).num_days();
    match diff_days {
        d if d < 0 => "Unknown Date",
        0 => "Today",
        1 => "Yesterday",
        2..=6 => "This Week",
        7..=30 => "This Month",
        _ => "Older",
    }
}

/// Renders a Unix permission `mode` as the familiar `rwxrwxrwx`-style
/// 9-character string (owner/group/other x read/write/execute). Shared by
/// the Properties dialog and the optional "Permissions" list-view column
/// (`ui::file_view`) so both always agree on the exact same formatting.
pub fn permissions_string(mode: u32) -> String {
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    bits.iter()
        .map(|(mask, ch)| if mode & mask != 0 { *ch } else { '-' })
        .collect()
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes == 0 {
        return "0 B".to_string();
    }
    let mut size = bytes as f64;
    let mut unit_idx = 0;
    while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
        size /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{:.1} {}", size, UNITS[unit_idx])
    }
}
/// Name order used by the Name column: natural, case-insensitive, optionally
/// with directories grouped before files (`folders_first`).
pub fn compare_by_name(a: &FileEntry, b: &FileEntry, folders_first: bool) -> std::cmp::Ordering {
    let folders = if folders_first {
        b.is_dir.cmp(&a.is_dir)
    } else {
        std::cmp::Ordering::Equal
    };
    folders.then_with(|| natord::compare_ignore_case(&a.name, &b.name))
}

/// Lowercase extension used as the Type sort key ("" for folders and for
/// names without one, including dotfiles like `.bashrc`).
pub fn type_sort_key(entry: &FileEntry) -> String {
    if entry.is_dir {
        return String::new();
    }
    Path::new(&entry.name)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Type column order: lowercase extension, then natural name order.
/// Folders keep their usual placement (first when `folders_first`).
pub fn compare_by_type(a: &FileEntry, b: &FileEntry, folders_first: bool) -> std::cmp::Ordering {
    let folders = if folders_first {
        b.is_dir.cmp(&a.is_dir)
    } else {
        std::cmp::Ordering::Equal
    };
    folders
        .then_with(|| type_sort_key(a).cmp(&type_sort_key(b)))
        .then_with(|| natord::compare_ignore_case(&a.name, &b.name))
}

/// Free bytes on the filesystem holding `dir`, or `None` if it can't be
/// determined (some virtual/network filesystems don't report it). Blocking:
/// call from `spawn_blocking`, never the GTK main thread. `gio` is used as a
/// plain utility here (no widgets), which the layering rule allows.
pub fn free_space_blocking(dir: &Path) -> Option<u64> {
    use gio::prelude::*;
    let info = gio::File::for_path(dir)
        .query_filesystem_info("filesystem::free", gio::Cancellable::NONE)
        .ok()?;
    info.has_attribute("filesystem::free")
        .then(|| info.attribute_uint64("filesystem::free"))
}

/// Status bar text. With nothing selected: "N items". With a selection:
/// "S of N selected (...)", where the parenthesis lists a folder/file
/// breakdown only when folders are involved, then the combined size of the
/// selected files. `free` appends the current filesystem's free space.
pub fn status_text(
    total: u32,
    selected_dirs: u32,
    selected_files: u32,
    selected_bytes: u64,
    free: Option<u64>,
) -> String {
    let selected = selected_dirs + selected_files;
    let mut text = if selected == 0 {
        format!("{total} items")
    } else if selected_dirs == 0 {
        format!(
            "{selected} of {total} selected ({})",
            format_size(selected_bytes)
        )
    } else {
        let plural =
            |n: u32, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut parts = vec![plural(selected_dirs, "folder", "folders")];
        if selected_files > 0 {
            parts.push(plural(selected_files, "file", "files"));
            parts.push(format_size(selected_bytes));
        }
        format!("{selected} of {total} selected ({})", parts.join(", "))
    };
    if let Some(free) = free {
        text.push_str(&format!(" \u{2014} {} free", format_size(free)));
    }
    text
}

/// Status bar text while the *current folder* itself is the selection (an
/// empty-space click): names the folder and reports its item count.
pub fn dir_selected_status(dir: &Path, total: u32, free: Option<u64>) -> String {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.display().to_string());
    let mut text = format!(
        "\u{201c}{name}\u{201d} selected (current folder) \u{2014} {total} item{}",
        if total == 1 { "" } else { "s" }
    );
    if let Some(free) = free {
        text.push_str(&format!(" \u{2014} {} free", format_size(free)));
    }
    text
}

/// The selection actions should act on: the raw selection, or - when nothing
/// is selected but the current folder was "selected" by clicking empty
/// space - that folder.
pub fn effective_selection(raw: Vec<PathBuf>, dir_selected: bool, current: &Path) -> Vec<PathBuf> {
    if raw.is_empty() && dir_selected {
        vec![current.to_path_buf()]
    } else {
        raw
    }
}

/// Nearest strict ancestor of `path` that still exists as a directory.
pub fn nearest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .skip(1)
        .find(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dangling symlink must be listed like any other entry, as the link
    /// itself. (`DirEntry::metadata` is an `lstat` on Unix, so this already
    /// held before `file_entry_for` existed - it's pinned down here so a
    /// future switch to `fs::metadata`, which *does* follow links and would
    /// return `ENOENT`, can't silently start dropping broken links.)
    #[test]
    fn a_dangling_symlink_does_not_abort_the_whole_directory_scan() {
        let dir = std::env::temp_dir().join(format!(
            "loom_fs_model_dangling_symlink_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("real.txt"), b"content").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("does-not-exist"), dir.join("broken")).unwrap();

        let entries = scan_directory_blocking(&dir).expect("scan must not fail");

        assert!(
            entries.iter().any(|e| e.name == "real.txt"),
            "the real file must still be listed alongside the broken link"
        );
        assert!(
            entries.iter().any(|e| e.name == "broken"),
            "the broken symlink itself is listed too, from its symlink_metadata"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scanning_a_missing_directory_is_still_an_error() {
        let missing = std::env::temp_dir().join(format!(
            "loom_fs_model_missing_dir_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&missing);
        assert!(scan_directory_blocking(&missing).is_err());
    }

    fn entry(name: &str, is_dir: bool) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(name),
            is_dir,
            size: 0,
            modified: None,
            mode: 0,
            uid: 0,
            gid: 0,
        }
    }

    #[test]
    fn type_sort_orders_by_extension_then_name() {
        let mut v = [
            entry("b.TXT", false),
            entry("a.txt", false),
            entry("z.md", false),
            entry("dir", true),
            entry("noext", false),
        ];
        v.sort_by(|a, b| compare_by_type(a, b, true));
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["dir", "noext", "z.md", "a.txt", "b.TXT"]);
    }

    #[test]
    fn folders_first_can_be_turned_off() {
        let mut v = [entry("b", false), entry("a", true), entry("c", true)];
        v.sort_by(|a, b| compare_by_name(a, b, false));
        assert_eq!(v[0].name, "a");
        assert_eq!(v[1].name, "b");
        v.sort_by(|a, b| compare_by_name(a, b, true));
        assert_eq!(v[2].name, "b");
    }

    #[test]
    fn status_text_breaks_down_selected_folders() {
        assert_eq!(status_text(40, 0, 0, 0, None), "40 items");
        assert_eq!(
            status_text(40, 0, 3, 1024, None),
            "3 of 40 selected (1.0 KB)"
        );
        assert_eq!(
            status_text(40, 2, 1, 1024, None),
            "3 of 40 selected (2 folders, 1 file, 1.0 KB)"
        );
        assert_eq!(
            status_text(5, 1, 0, 0, Some(2048)),
            "1 of 5 selected (1 folder) \u{2014} 2.0 KB free"
        );
    }

    #[test]
    fn free_space_of_the_temp_dir_is_reported() {
        assert!(free_space_blocking(&std::env::temp_dir()).is_some());
    }

    #[test]
    fn a_symlink_to_a_directory_is_reported_as_a_directory() {
        let dir = std::env::temp_dir().join(format!(
            "loom_fs_model_dir_symlink_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::os::unix::fs::symlink(dir.join("target"), dir.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.join("nope"), dir.join("dangling")).unwrap();

        let entries = scan_directory_blocking(&dir).unwrap();
        let find = |n: &str| entries.iter().find(|e| e.name == n).unwrap();
        assert!(find("link").is_dir);
        assert!(!find("dangling").is_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn effective_selection_falls_back_to_current_dir_only_when_empty() {
        let cur = Path::new("/a/b");
        assert_eq!(
            effective_selection(vec![], true, cur),
            vec![PathBuf::from("/a/b")]
        );
        assert!(effective_selection(vec![], false, cur).is_empty());
        let raw = vec![PathBuf::from("/a/b/x")];
        assert_eq!(effective_selection(raw.clone(), true, cur), raw);
    }

    #[test]
    fn nearest_existing_ancestor_skips_missing_levels() {
        let base = std::env::temp_dir().join(format!("loom_ancestor_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a")).unwrap();
        assert_eq!(
            nearest_existing_ancestor(&base.join("a/b/c")),
            Some(base.join("a"))
        );
        // An existing path itself is not its own ancestor.
        assert_eq!(
            nearest_existing_ancestor(&base.join("a")),
            Some(base.clone())
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dir_selected_status_names_folder_and_count() {
        let text = dir_selected_status(Path::new("/x/Docs"), 1, None);
        assert!(text.contains("Docs") && text.contains("current folder"));
        assert!(text.ends_with("1 item"));
        assert!(dir_selected_status(Path::new("/"), 3, None).contains("3 items"));
    }
}
