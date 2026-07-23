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
    // Synthetic rows inserted at display time (see core::folder_db::GroupBy /
    // the "group by date" feature) to mark a date-bucket header ("Today",
    // "This Week", ...) within the GTK store. Always `false` for every real,
    // scanned entry - `scan_directory`/`scan_directory_blocking` never
    // produce header rows, and `last_entries`/`patch_index_for_dir` must only
    // ever see `false` here too. Header synthesis happens purely at the
    // display layer, on top of these real scanned entries.
    pub is_group_header: bool,
}

pub async fn scan_directory(dir: PathBuf) -> std::io::Result<Vec<FileEntry>> {
    tokio::task::spawn_blocking(move || scan_directory_blocking(&dir))
        .await
        .expect("scan_directory task panicked")
}

fn scan_directory_blocking(dir: &Path) -> std::io::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        entries.push(FileEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry.path(),
            is_dir: metadata.is_dir(),
            size: metadata.len(),
            modified: metadata.modified().ok(),
            is_group_header: false,
        });
    }
    Ok(entries)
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
