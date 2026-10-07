//! Recursive size/item totals for the Properties dialog (one folder or a
//! whole multi-selection). A thin layer over `disk_usage::scan`, which
//! already never follows symlinks, stays on one device and polls cheap
//! atomic counters - exactly the shape a live "calculating..." readout wants.
//! GTK-free and blocking: run `measure` inside `spawn_blocking`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::core::disk_usage::{ScanOptions, ScanProgress, SizeMode};

/// Shared between the walker thread (writes) and the UI timer (reads).
#[derive(Debug, Default)]
pub struct Tally {
    scan: Arc<ScanProgress>,
    /// Directory roots handed to the scanner. `ScanProgress::dirs` counts
    /// each root too, but a root is the thing being measured, not an item
    /// inside it, so it is subtracted back out in `items()`.
    dir_roots: AtomicU64,
}

impl Tally {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Everything found inside the measured paths (files and subfolders),
    /// plus any directly-selected non-directories.
    pub fn items(&self) -> u64 {
        let dirs = self.scan.dirs.load(Ordering::Relaxed);
        let files = self.scan.files.load(Ordering::Relaxed);
        (dirs + files).saturating_sub(self.dir_roots.load(Ordering::Relaxed))
    }

    pub fn bytes(&self) -> u64 {
        self.scan.bytes.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.scan.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.scan.is_cancelled()
    }
}

/// Measures `paths`, adding into `tally` as it goes. Sizes are apparent
/// (logical) lengths, matching the "Size" a file shows in Properties.
/// Returns early when `tally` is cancelled.
pub fn measure(paths: &[PathBuf], tally: &Tally) {
    let options = ScanOptions {
        size_mode: SizeMode::Apparent,
        cross_filesystems: false,
    };
    for path in paths {
        if tally.is_cancelled() {
            return;
        }
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if meta.is_dir() {
            tally.dir_roots.fetch_add(1, Ordering::Relaxed);
            crate::core::disk_usage::scan(path, &options, &tally.scan);
        } else {
            tally.scan.files.fetch_add(1, Ordering::Relaxed);
            tally.scan.bytes.fetch_add(meta.len(), Ordering::Relaxed);
        }
    }
}

/// Deepest directory containing every path (`None` for an empty slice).
pub fn common_parent(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut parents = paths.iter().map(|p| p.parent().unwrap_or(Path::new("/")));
    let mut common: PathBuf = parents.next()?.to_path_buf();
    for parent in parents {
        while !parent.starts_with(&common) {
            if !common.pop() {
                return Some(PathBuf::from("/"));
            }
        }
    }
    Some(common)
}

/// `1234567` -> `"1,234,567"`.
pub fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_counts_nested_items_and_apparent_bytes() {
        let root = std::env::temp_dir().join(format!("loom_foldersize_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a"), b"abc").unwrap();
        std::fs::write(root.join("sub/b"), b"12345").unwrap();
        let loose = std::env::temp_dir().join(format!("loom_foldersize_f_{}", std::process::id()));
        std::fs::write(&loose, b"xy").unwrap();

        let tally = Tally::new();
        measure(&[root.clone(), loose.clone()], &tally);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&loose);

        // a, sub, sub/b, plus the directly-selected file.
        assert_eq!(tally.items(), 4);
        assert_eq!(tally.bytes(), 10);
    }

    #[test]
    fn measure_stops_when_cancelled() {
        let tally = Tally::new();
        tally.cancel();
        measure(&[std::env::temp_dir()], &tally);
        assert_eq!(tally.items(), 0);
    }

    #[test]
    fn common_parent_finds_shared_ancestor() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(common_parent(&[p("/a/b/x"), p("/a/b/y")]), Some(p("/a/b")));
        assert_eq!(common_parent(&[p("/a/b/x"), p("/a/c/y")]), Some(p("/a")));
        assert_eq!(common_parent(&[p("/a/x"), p("/b/y")]), Some(p("/")));
        assert_eq!(common_parent(&[]), None);
    }

    #[test]
    fn format_count_groups_thousands() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(1234567), "1,234,567");
    }
}
