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

/// Builds a `FileEntry` from one `DirEntry`, or `None` if even the link's
/// own metadata is unreadable.
///
/// `DirEntry::metadata()` **follows** symlinks, so it returns `ENOENT` for a
/// dangling one. Falling back to `symlink_metadata` (which describes the
/// link itself) is what keeps a broken symlink from being fatal: it renders
/// as an ordinary small file, the way Thunar/Nautilus show one. Before this
/// fallback existed the error propagated out of `scan_directory_blocking`
/// and `app_state::reload` silently dropped the whole scan, so a single
/// broken link anywhere in a folder made that folder look like it simply
/// refused to open.
fn file_entry_for(entry: &std::fs::DirEntry) -> Option<FileEntry> {
    use std::os::unix::fs::MetadataExt;

    let path = entry.path();
    let metadata = match entry.metadata() {
        Ok(metadata) => metadata,
        Err(follow_err) => match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) => {
                tracing::debug!(
                    "Skipping {:?}: metadata failed ({}) and symlink_metadata failed ({})",
                    path,
                    follow_err,
                    e
                );
                return None;
            }
        },
    };

    Some(FileEntry {
        name: entry.file_name().to_string_lossy().into_owned(),
        path,
        is_dir: metadata.is_dir(),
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
#[cfg(test)]
mod tests {
    use super::*;

    /// A dangling symlink used to abort the entire scan: `DirEntry::metadata`
    /// follows the link, returns `ENOENT`, and the old `?` propagated it out
    /// of `scan_directory_blocking`. `app_state::reload` then swallowed the
    /// error, so the folder simply never appeared to open.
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
}
