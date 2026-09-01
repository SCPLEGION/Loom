use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

// Pure data/background-work layer, no GTK/glib imports: same layering
// discipline as fs_model.rs / indexer.rs. The UI half lives in
// `ui::disk_usage_dialog`.

/// Directories deeper than this aren't given their own nodes; their contents
/// are folded into the deepest ancestor that has one. A sunburst can't render
/// more than a handful of rings legibly anyway, and this bounds the tree for
/// pathological structures (deeply nested build outputs, `.git` object dirs).
const MAX_DEPTH: usize = 24;

/// Per directory, only the largest few files become their own nodes; the rest
/// are summed into the directory's `own_size`. Without this a 1.7M-file home
/// directory would allocate 1.7M nodes to draw maybe two thousand visible
/// segments - the same "keep the whole filesystem in RAM" mistake the quick
/// open index used to make.
const TOP_FILES_PER_DIR: usize = 6;

/// A node in the usage tree: either a directory or one of the larger files
/// inside one.
#[derive(Debug, Clone)]
pub struct UsageNode {
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub is_dir: bool,
    /// Total bytes: this node plus everything under it, after aggregation.
    pub size: u64,
    /// For a directory: bytes of files directly inside it that were too small
    /// to get their own node. Rendered as one "(files)" slice so a directory
    /// full of small files still shows its true weight.
    pub own_size: u64,
    pub file_count: u64,
}

/// The result of a scan: a flat arena of nodes plus the root's index.
///
/// An arena of indices rather than `Rc`/`Box` children: it keeps the whole
/// tree in two contiguous allocations, makes aggregation a single reverse
/// pass (see `aggregate`), and lets the UI hold plain `usize` handles without
/// lifetime or refcount concerns.
#[derive(Debug, Clone)]
pub struct UsageTree {
    pub nodes: Vec<UsageNode>,
    pub root: usize,
    pub root_path: PathBuf,
    /// True if the scan stopped early because it was cancelled - the numbers
    /// are then a lower bound, not a total, and the UI must say so.
    pub cancelled: bool,
}

impl UsageTree {
    /// Rebuilds a node's absolute path by walking up to the root. Paths are
    /// deliberately not stored per node (that would be a second copy of every
    /// path in the tree); they're only needed when the user actually acts on
    /// one segment.
    pub fn path_of(&self, index: usize) -> PathBuf {
        let mut parts = Vec::new();
        let mut current = Some(index);
        while let Some(i) = current {
            if i == self.root {
                break;
            }
            parts.push(self.nodes[i].name.as_str());
            current = self.nodes[i].parent;
        }
        let mut path = self.root_path.clone();
        for part in parts.iter().rev() {
            path.push(part);
        }
        path
    }

    /// A node's children, largest first - the order the sunburst and the
    /// "biggest items" list both want.
    pub fn children_by_size(&self, index: usize) -> Vec<usize> {
        let mut children = self.nodes[index].children.clone();
        children.sort_by(|a, b| self.nodes[*b].size.cmp(&self.nodes[*a].size));
        children
    }
}

/// Live counters for the progress readout. Shared with the UI, which polls
/// them on a timer rather than being pushed to on every directory - a scan
/// visits tens of thousands of directories and one channel message each would
/// cost more than the scan.
#[derive(Debug, Default)]
pub struct ScanProgress {
    pub dirs: AtomicU64,
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    cancelled: AtomicBool,
}

impl ScanProgress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// What "size" means. Allocated is what actually costs you disk (and what
/// `du` reports); apparent is the logical length (what `ls` reports). They
/// differ sharply for sparse files and for many tiny files, which is exactly
/// when the question "what's eating my disk" gets asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeMode {
    Allocated,
    Apparent,
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub size_mode: SizeMode,
    /// Follow into directories on a different filesystem. Off by default,
    /// matching `du -x`: with it on, scanning `/` wanders into `/proc`,
    /// `/sys`, and every network mount, which is both slow and meaningless.
    pub cross_filesystems: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            size_mode: SizeMode::Allocated,
            cross_filesystems: false,
        }
    }
}

/// Scans `root` and returns the usage tree. Blocking and CPU/IO-bound - call
/// it from `tokio::task::spawn_blocking` (see `ui::disk_usage_dialog`), never
/// on the GTK main thread.
///
/// The walk is parallel: `readdir` + `lstat` is latency-bound, so one thread
/// leaves most of the disk queue idle. Workers share a LIFO work stack, which
/// keeps them near each other in the tree and therefore warm in the dentry
/// cache; a FIFO queue would spread them across unrelated subtrees.
pub fn scan(root: &Path, options: &ScanOptions, progress: &Arc<ScanProgress>) -> UsageTree {
    let root_path = root.to_path_buf();
    let root_device = std::fs::symlink_metadata(&root_path)
        .ok()
        .map(|m| {
            use std::os::unix::fs::MetadataExt;
            m.dev()
        })
        .unwrap_or(0);

    let nodes = vec![UsageNode {
        name: root_path.to_string_lossy().into_owned(),
        parent: None,
        children: Vec::new(),
        is_dir: true,
        size: 0,
        own_size: 0,
        file_count: 0,
    }];

    let shared = Arc::new(Shared {
        nodes: Mutex::new(nodes),
        queue: Mutex::new(vec![WorkItem {
            path: root_path.clone(),
            node: 0,
            depth: 0,
        }]),
        idle: Condvar::new(),
        state: Mutex::new(QueueState {
            busy: 0,
            done: false,
        }),
        seen_hardlinks: Mutex::new(HashSet::new()),
        progress: progress.clone(),
        options: options.clone(),
        root_device,
    });

    let worker_count = worker_count();
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let shared = shared.clone();
            scope.spawn(move || worker(&shared));
        }
    });

    let mut nodes = std::mem::take(&mut *shared.nodes.lock().unwrap_or_else(|e| e.into_inner()));
    aggregate(&mut nodes);

    UsageTree {
        nodes,
        root: 0,
        root_path,
        cancelled: progress.is_cancelled(),
    }
}

fn worker_count() -> usize {
    // Capped: past a handful of concurrent readdir streams the queue depth
    // stops helping and, on a spinning disk, actively hurts by turning
    // sequential reads into seeks.
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4)
}

struct WorkItem {
    path: PathBuf,
    node: usize,
    depth: usize,
}

struct QueueState {
    busy: usize,
    done: bool,
}

struct Shared {
    nodes: Mutex<Vec<UsageNode>>,
    queue: Mutex<Vec<WorkItem>>,
    idle: Condvar,
    state: Mutex<QueueState>,
    seen_hardlinks: Mutex<HashSet<(u64, u64)>>,
    progress: Arc<ScanProgress>,
    options: ScanOptions,
    root_device: u64,
}

/// A file large enough (so far) to be worth its own node. Only
/// `TOP_FILES_PER_DIR` of these are ever alive per directory - see
/// `TopFiles`.
struct TopFile {
    name: std::ffi::OsString,
    size: u64,
}

/// Keeps the largest `TOP_FILES_PER_DIR` files seen in one directory.
///
/// The point is to allocate a name only for files that are actually
/// candidates. A naive "collect everything, sort, truncate" costs one
/// `String` per file - 1.5M allocations on a real home directory, ~99.6% of
/// them immediately discarded. Here a file that can't beat the current
/// smallest kept entry costs nothing but a comparison.
#[derive(Default)]
struct TopFiles {
    kept: Vec<TopFile>,
}

impl TopFiles {
    fn offer(&mut self, entry: &std::fs::DirEntry, size: u64) {
        if self.kept.len() == TOP_FILES_PER_DIR {
            // `kept` is kept sorted descending, so the last element is the
            // bar to clear.
            if size <= self.kept[TOP_FILES_PER_DIR - 1].size {
                return;
            }
            self.kept.pop();
        }
        let position = self
            .kept
            .iter()
            .position(|existing| existing.size < size)
            .unwrap_or(self.kept.len());
        self.kept.insert(
            position,
            TopFile {
                name: entry.file_name(),
                size,
            },
        );
    }

    fn total(&self) -> u64 {
        self.kept.iter().map(|f| f.size).sum()
    }
}

fn worker(shared: &Shared) {
    loop {
        let Some(item) = next_item(shared) else {
            return;
        };
        if !shared.progress.is_cancelled() {
            scan_one_directory(shared, item);
        }
        finish_item(shared);
    }
}

/// Pops the next directory to scan, blocking while other workers are still
/// busy (they may yet push more work) and returning `None` once the queue is
/// empty *and* nobody is working - the standard termination condition for a
/// work-stealing walk.
fn next_item(shared: &Shared) -> Option<WorkItem> {
    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if state.done {
            return None;
        }
        if let Some(item) = shared.queue.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            state.busy += 1;
            return Some(item);
        }
        if state.busy == 0 {
            // Queue empty and no worker can produce more: everyone stops.
            state.done = true;
            shared.idle.notify_all();
            return None;
        }
        state = shared.idle.wait(state).unwrap_or_else(|e| e.into_inner());
    }
}

fn finish_item(shared: &Shared) {
    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    state.busy -= 1;
    if state.busy == 0
        && shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    {
        state.done = true;
    }
    shared.idle.notify_all();
}

fn scan_one_directory(shared: &Shared, item: WorkItem) {
    use std::os::unix::fs::MetadataExt;

    let read_dir = match std::fs::read_dir(&item.path) {
        Ok(read_dir) => read_dir,
        Err(e) => {
            // Permission denied is entirely normal when scanning `/` or
            // another user's tree - skip and keep going rather than failing
            // the whole scan.
            tracing::debug!("disk usage: cannot read {:?}: {}", item.path, e);
            return;
        }
    };

    let mut subdirs: Vec<std::ffi::OsString> = Vec::new();
    let mut top_files = TopFiles::default();
    let mut own_size = 0u64;
    let mut file_count = 0u64;

    for entry in read_dir.flatten() {
        // `DirEntry::metadata` is an `lstat` on Unix - it describes the link
        // itself, not its target. That's exactly what a usage scan wants:
        // following links would count their targets a second time and could
        // loop forever on a cycle.
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            continue;
        }

        if file_type.is_dir() {
            if !shared.options.cross_filesystems && metadata.dev() != shared.root_device {
                continue;
            }
            subdirs.push(entry.file_name());
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        // A hardlinked file occupies its blocks once, no matter how many
        // names point at it. Counting it per name inflates exactly the
        // directories a user is trying to diagnose. Only files that actually
        // have multiple links pay for the bookkeeping.
        if metadata.nlink() > 1 {
            let key = (metadata.dev(), metadata.ino());
            let mut seen = shared
                .seen_hardlinks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !seen.insert(key) {
                continue;
            }
        }

        let size = match shared.options.size_mode {
            SizeMode::Allocated => metadata.blocks() * 512,
            SizeMode::Apparent => metadata.len(),
        };
        own_size += size;
        file_count += 1;
        top_files.offer(&entry, size);
    }

    shared.progress.dirs.fetch_add(1, Ordering::Relaxed);
    shared
        .progress
        .files
        .fetch_add(file_count, Ordering::Relaxed);
    shared.progress.bytes.fetch_add(own_size, Ordering::Relaxed);

    // Only the largest few files earn their own node; the rest stay summed
    // in `own_size`. Directories always get one, since they're what the user
    // navigates.
    let promoted = top_files.total();
    let descend = item.depth < MAX_DEPTH;

    let mut new_work = Vec::new();
    {
        let mut nodes = shared.nodes.lock().unwrap_or_else(|e| e.into_inner());
        nodes[item.node].own_size = own_size.saturating_sub(promoted);
        nodes[item.node].file_count = file_count;

        for file in top_files.kept {
            let index = nodes.len();
            nodes.push(UsageNode {
                name: file.name.to_string_lossy().into_owned(),
                parent: Some(item.node),
                children: Vec::new(),
                is_dir: false,
                size: file.size,
                own_size: 0,
                file_count: 0,
            });
            nodes[item.node].children.push(index);
        }

        if descend {
            for name in subdirs {
                let index = nodes.len();
                nodes.push(UsageNode {
                    name: name.to_string_lossy().into_owned(),
                    parent: Some(item.node),
                    children: Vec::new(),
                    is_dir: true,
                    size: 0,
                    own_size: 0,
                    file_count: 0,
                });
                nodes[item.node].children.push(index);
                new_work.push(WorkItem {
                    path: item.path.join(&name),
                    node: index,
                    depth: item.depth + 1,
                });
            }
        }
    }

    if !new_work.is_empty() {
        shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(new_work);
        shared.idle.notify_all();
    }
}

/// Rolls every node's size up into its parent, in one reverse pass.
///
/// This works without recursion or a topological sort because of how the
/// arena is built: a child node is always pushed *after* its parent, so
/// descending index order is already a valid bottom-up order. Recursing
/// instead would risk a stack overflow on a deep tree, which is precisely the
/// shape a disk-usage scan runs into.
fn aggregate(nodes: &mut [UsageNode]) {
    for node in nodes.iter_mut() {
        node.size += node.own_size;
    }
    for i in (1..nodes.len()).rev() {
        let size = nodes[i].size;
        if let Some(parent) = nodes[i].parent {
            nodes[parent].size += size;
        }
    }
}

/// Formats a byte count the way a disk-usage tool should: three significant
/// digits, binary units. Deliberately *not* `fs_model::format_size`, which
/// always shows one decimal ("1024.0 KB" style precision on a 900 GB figure
/// is noise).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("loom_disk_usage_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn scan_apparent(root: &Path) -> UsageTree {
        let options = ScanOptions {
            size_mode: SizeMode::Apparent,
            cross_filesystems: true,
        };
        scan(root, &options, &Arc::new(ScanProgress::default()))
    }

    #[test]
    fn sizes_roll_all_the_way_up_to_the_root() {
        let dir = scratch("rollup");
        std::fs::create_dir_all(dir.join("a/b/c")).unwrap();
        std::fs::write(dir.join("top.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(dir.join("a/mid.bin"), vec![0u8; 2000]).unwrap();
        std::fs::write(dir.join("a/b/c/deep.bin"), vec![0u8; 4000]).unwrap();

        let tree = scan_apparent(&dir);

        assert_eq!(
            tree.nodes[tree.root].size, 7000,
            "the root total must include every descendant, at every depth"
        );
        let a = tree
            .children_by_size(tree.root)
            .into_iter()
            .find(|i| tree.nodes[*i].name == "a")
            .expect("subdirectory a must be a node");
        assert_eq!(tree.nodes[a].size, 6000);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn small_files_beyond_the_top_n_still_count_via_own_size() {
        let dir = scratch("ownsize");
        std::fs::create_dir_all(&dir).unwrap();
        // Far more files than TOP_FILES_PER_DIR, so most get no node at all.
        for i in 0..50 {
            std::fs::write(dir.join(format!("f{i}.bin")), vec![0u8; 100]).unwrap();
        }

        let tree = scan_apparent(&dir);

        assert_eq!(
            tree.nodes[tree.root].size, 5000,
            "files folded into own_size must not be lost from the total"
        );
        assert_eq!(
            tree.nodes[tree.root].children.len(),
            TOP_FILES_PER_DIR,
            "only the largest few files get their own node"
        );
        assert_eq!(tree.nodes[tree.root].file_count, 50);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn symlinks_are_never_followed_so_a_cycle_terminates() {
        let dir = scratch("cycle");
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::fs::write(dir.join("real/file.bin"), vec![0u8; 500]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir, dir.join("real/loop")).unwrap();

        // Must terminate at all, and must not count the target twice.
        let tree = scan_apparent(&dir);
        assert_eq!(tree.nodes[tree.root].size, 500);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_hardlinked_file_is_counted_once() {
        let dir = scratch("hardlink");
        std::fs::create_dir_all(dir.join("one")).unwrap();
        std::fs::create_dir_all(dir.join("two")).unwrap();
        std::fs::write(dir.join("one/data.bin"), vec![0u8; 3000]).unwrap();
        std::fs::hard_link(dir.join("one/data.bin"), dir.join("two/data.bin")).unwrap();

        let tree = scan_apparent(&dir);
        assert_eq!(
            tree.nodes[tree.root].size, 3000,
            "two names for one inode occupy the disk once, so counting both \
             would inflate exactly the directories being diagnosed"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn path_of_reconstructs_absolute_paths_without_storing_them() {
        let dir = scratch("pathof");
        std::fs::create_dir_all(dir.join("x/y")).unwrap();
        std::fs::write(dir.join("x/y/z.bin"), vec![0u8; 10]).unwrap();

        let tree = scan_apparent(&dir);
        let leaf = tree
            .nodes
            .iter()
            .position(|n| n.name == "z.bin")
            .expect("the file must be a node");
        assert_eq!(tree.path_of(leaf), dir.join("x/y/z.bin"));
        assert_eq!(tree.path_of(tree.root), dir);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unreadable_subdirectory_does_not_abort_the_scan() {
        let dir = scratch("perm");
        std::fs::create_dir_all(dir.join("locked")).unwrap();
        std::fs::write(dir.join("visible.bin"), vec![0u8; 700]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("locked"), std::fs::Permissions::from_mode(0o000))
                .unwrap();
        }

        let tree = scan_apparent(&dir);
        assert!(tree.nodes[tree.root].size >= 700);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                dir.join("locked"),
                std::fs::Permissions::from_mode(0o755),
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelling_stops_the_scan_and_is_reported() {
        let dir = scratch("cancel");
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("a/f.bin"), vec![0u8; 100]).unwrap();

        let progress = Arc::new(ScanProgress::default());
        progress.cancel();
        let tree = scan(&dir, &ScanOptions::default(), &progress);

        assert!(
            tree.cancelled,
            "a cancelled scan must say its totals are partial"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    // `#[ignore]`d deliberately: walks a REAL home directory on whatever
    // machine runs it, so its numbers are honest rather than a claim about a
    // synthetic fixture. Compare its total against `du -sx --block-size=1 ~`.
    //   cargo test --bin loom -- --ignored --nocapture bench_scan_against_home
    #[test]
    #[ignore]
    fn bench_scan_against_home() {
        let Some(base_dirs) = directories::BaseDirs::new() else {
            eprintln!("no home directory resolvable - skipping");
            return;
        };
        let home = base_dirs.home_dir().to_path_buf();
        let progress = Arc::new(ScanProgress::default());
        let start = std::time::Instant::now();
        let tree = scan(&home, &ScanOptions::default(), &progress);
        let elapsed = start.elapsed();
        eprintln!(
            "scanned {:?}: {} in {:.2}s ({} dirs, {} files, {} nodes, {:.0} files/sec)",
            home,
            format_bytes(tree.nodes[tree.root].size),
            elapsed.as_secs_f64(),
            progress.dirs.load(Ordering::Relaxed),
            progress.files.load(Ordering::Relaxed),
            tree.nodes.len(),
            progress.files.load(Ordering::Relaxed) as f64 / elapsed.as_secs_f64(),
        );
    }

    #[test]
    fn format_bytes_keeps_three_significant_digits() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.00 KiB");
        assert_eq!(format_bytes(1536), "1.50 KiB");
        assert_eq!(format_bytes(15 * 1024), "15.0 KiB");
        assert_eq!(format_bytes(150 * 1024), "150 KiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");
    }
}
