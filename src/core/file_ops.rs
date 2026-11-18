use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// Pure async file operations, no GTK/glib imports: same layering discipline
// as fs_model.rs so this module is reusable from any future view.

pub async fn create_unique_folder(parent: PathBuf) -> std::io::Result<PathBuf> {
    tokio::task::spawn_blocking(move || {
        let mut name = "New Folder".to_string();
        let mut n = 1u32;
        loop {
            let candidate = parent.join(&name);
            if !candidate.exists() {
                std::fs::create_dir(&candidate)?;
                return Ok(candidate);
            }
            name = format!("New Folder ({})", n);
            n += 1;
        }
    })
    .await
    .expect("create_unique_folder task panicked")
}

/// Creates an empty "New File" (then "New File (1)", ...) in `parent`.
/// Uses `create_new` (O_EXCL) so a file that appears between the probe and
/// the create is never clobbered - the loop just moves on to the next name.
pub async fn create_unique_file(parent: PathBuf) -> std::io::Result<PathBuf> {
    tokio::task::spawn_blocking(move || {
        let mut name = "New File".to_string();
        let mut n = 1u32;
        loop {
            let candidate = parent.join(&name);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(_) => return Ok(candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    name = format!("New File ({})", n);
                    n += 1;
                }
                Err(e) => return Err(e),
            }
        }
    })
    .await
    .expect("create_unique_file task panicked")
}

/// Creates an empty file at the exact path, failing if it exists - used to
/// redo a file creation.
pub async fn create_file_exact(path: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map(|_| ())
    })
    .await
    .expect("create_file_exact task panicked")
}

/// Splits a file name into `(stem, extension-with-dot)` for the "(copy)"
/// suffix: only the last extension counts (`archive.tar.gz` ->
/// `archive.tar` + `.gz`), directories never have one, and a leading dot
/// alone (`.bashrc`) is part of the stem.
fn split_copy_name(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name.split_at(i),
        _ => (name, ""),
    }
}

/// `name (suffix).ext` for attempt `n` (1 -> `name (copy).ext`, 2 ->
/// `name (copy 2).ext`). `suffix` is the label, e.g. `"copy"` or `"link"`.
pub fn suffixed_name(name: &str, is_dir: bool, suffix: &str, n: u32) -> String {
    let (stem, ext) = split_copy_name(name, is_dir);
    if n <= 1 {
        format!("{stem} ({suffix}){ext}")
    } else {
        format!("{stem} ({suffix} {n}){ext}")
    }
}

/// First `suffixed_name` in `dir` that doesn't exist yet (dangling symlinks
/// count as existing).
fn unique_suffixed_path(dir: &Path, name: &str, is_dir: bool, suffix: &str) -> PathBuf {
    (1u32..)
        .map(|n| dir.join(suffixed_name(name, is_dir, suffix, n)))
        .find(|p| p.symlink_metadata().is_err())
        .expect("unbounded range")
}

/// `path` itself if nothing exists there, otherwise the first free
/// `name (copy).ext` / `name (copy 2)` sibling (the KeepBoth scheme). Used so
/// extraction never merges into an existing folder.
pub fn unique_sibling(path: &Path, is_dir: bool) -> PathBuf {
    if path.symlink_metadata().is_err() {
        return path.to_path_buf();
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    unique_suffixed_path(dir, &name, is_dir, "copy")
}

/// Duplicates each path next to itself as `name (copy).ext` (recursively
/// for folders). Returns the `(source, copy)` pairs created so the caller
/// can build an undo entry; on error the copies made so far are kept.
pub async fn duplicate_paths(
    sources: Vec<PathBuf>,
) -> (Vec<(PathBuf, PathBuf)>, Option<std::io::Error>) {
    tokio::task::spawn_blocking(move || {
        let mut done = Vec::new();
        for src in sources {
            let (Some(parent), Some(name)) = (src.parent(), src.file_name()) else {
                continue;
            };
            let dst = unique_suffixed_path(
                parent,
                &name.to_string_lossy(),
                src.symlink_metadata().is_ok_and(|m| m.is_dir()),
                "copy",
            );
            if let Err(e) = copy_recursive(&src, &dst, None) {
                return (done, Some(e));
            }
            done.push((src, dst));
        }
        (done, None)
    })
    .await
    .expect("duplicate_paths task panicked")
}

/// Copies `src` to the exact path `dst` - used to redo a duplicate.
pub async fn copy_exact(src: PathBuf, dst: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || copy_recursive(&src, &dst, None))
        .await
        .expect("copy_exact task panicked")
}

/// Creates a symlink `link` -> `target` - used to redo a link creation.
pub async fn symlink_exact(target: PathBuf, link: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || std::os::unix::fs::symlink(&target, &link))
        .await
        .expect("symlink_exact task panicked")
}

/// Creates `name (link)` symlinks in `dir`, one per source, each pointing
/// at the source's absolute path. Returns the `(target, link)` pairs
/// created; on error the links made so far are kept.
pub async fn create_links(
    sources: Vec<PathBuf>,
    dir: PathBuf,
) -> (Vec<(PathBuf, PathBuf)>, Option<std::io::Error>) {
    tokio::task::spawn_blocking(move || {
        let mut done = Vec::new();
        for src in sources {
            let Some(name) = src.file_name() else {
                continue;
            };
            let target = if src.is_absolute() {
                src.clone()
            } else {
                match std::fs::canonicalize(&src) {
                    Ok(p) => p,
                    Err(e) => return (done, Some(e)),
                }
            };
            let link = unique_suffixed_path(
                &dir,
                &name.to_string_lossy(),
                src.symlink_metadata().is_ok_and(|m| m.is_dir()),
                "link",
            );
            if let Err(e) = std::os::unix::fs::symlink(&target, &link) {
                return (done, Some(e));
            }
            done.push((target, link));
        }
        (done, None)
    })
    .await
    .expect("create_links task panicked")
}

/// Opens `path` (following symlinks) for reading only if it is a regular
/// file. A plain `File::open` on a FIFO blocks until some writer shows up -
/// possibly forever, wedging whatever thread asked - and a device or socket
/// is never something to read as file content. `O_NONBLOCK` makes the open
/// itself return immediately; the type check then runs on the opened fd, so
/// there is no window to swap the file between check and open. (Reads on a
/// regular file ignore `O_NONBLOCK`.)
pub fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(file)
}

/// Rejects names that can't be a single path component: empty, `.`, `..`,
/// or containing `/` or NUL.
pub fn validate_file_name(name: &str) -> std::io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid file name: \"{name}\""),
        ));
    }
    Ok(())
}

/// Renames `src` to `dst` without ever replacing an existing `dst`
/// (`renameat2(RENAME_NOREPLACE)`); falls back to an exists-check plus
/// `fs::rename` on filesystems that don't support the flag.
pub fn rename_noreplace(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let to_c = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))
    };
    let (c_src, c_dst) = (to_c(src)?, to_c(dst)?);
    // SAFETY: both pointers come from live, NUL-terminated CStrings.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            c_src.as_ptr(),
            libc::AT_FDCWD,
            c_dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EINVAL) | Some(libc::ENOSYS) => {
            if dst.symlink_metadata().is_ok() {
                return Err(already_exists(dst));
            }
            std::fs::rename(src, dst)
        }
        _ => Err(err),
    }
}

pub async fn rename(path: PathBuf, new_name: String) -> std::io::Result<PathBuf> {
    tokio::task::spawn_blocking(move || {
        validate_file_name(&new_name)?;
        let parent = path.parent().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent directory")
        })?;
        let new_path = parent.join(&new_name);
        rename_noreplace(&path, &new_path)?;
        Ok(new_path)
    })
    .await
    .expect("rename task panicked")
}

/// Renames many `(from, to)` pairs (same directory each) safely even when
/// names overlap (swaps, shifts): phase 1 moves every changed item to a
/// unique temp name, phase 2 moves temp -> final. Returns the pairs that
/// ended up renamed plus the first error, if any. On a phase-2 failure the
/// remaining temp files are put back to their original names.
pub async fn rename_batch(
    pairs: Vec<(PathBuf, PathBuf)>,
) -> (Vec<(PathBuf, PathBuf)>, Option<std::io::Error>) {
    tokio::task::spawn_blocking(move || rename_batch_sync(pairs))
        .await
        .expect("rename_batch task panicked")
}

type BatchOutcome = (Vec<(PathBuf, PathBuf)>, Option<std::io::Error>);

fn rename_batch_sync(pairs: Vec<(PathBuf, PathBuf)>) -> BatchOutcome {
    use std::collections::HashSet;
    use std::io::{Error, ErrorKind};
    use std::sync::atomic::{AtomicU64, Ordering};

    let pairs: Vec<_> = pairs.into_iter().filter(|(f, t)| f != t).collect();
    let sources: HashSet<&Path> = pairs.iter().map(|(f, _)| f.as_path()).collect();
    for (_, to) in &pairs {
        let bad = to
            .file_name()
            .map(|n| validate_file_name(&n.to_string_lossy()))
            .unwrap_or_else(|| Err(Error::new(ErrorKind::InvalidInput, "no file name")));
        if let Err(e) = bad {
            return (Vec::new(), Some(e));
        }
        if to.symlink_metadata().is_ok() && !sources.contains(to.as_path()) {
            return (Vec::new(), Some(already_exists(to)));
        }
    }

    // Phase 1: originals -> unique temp names. The counter + nanos make the
    // names unique across concurrent batches in this process.
    static BATCH_COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let batch = BATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new(); // (from, temp, to)
    for (n, (from, to)) in pairs.iter().enumerate() {
        let temp = from
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!(".loom-rename-{pid}-{nanos}-{batch}-{n}"));
        match rename_noreplace(from, &temp) {
            Ok(()) => staged.push((from.clone(), temp, to.clone())),
            Err(e) => {
                for (f, t, _) in staged.iter().rev() {
                    let _ = rename_noreplace(t, f);
                }
                return (Vec::new(), Some(e));
            }
        }
    }

    commit_staged(&staged, rename_noreplace)
}

/// Phase 2 of `rename_batch_sync`: temp -> final, with `rename` injectable
/// so tests can simulate a failure. On failure the completed renames are
/// undone in reverse order (final -> temp) and then every temp is restored
/// to its original name; anything that still cannot be restored is listed
/// in the returned error so the user can find it.
fn commit_staged(
    staged: &[(PathBuf, PathBuf, PathBuf)],
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> BatchOutcome {
    let mut completed: Vec<usize> = Vec::new();
    let mut failure = None;
    for (i, (_, temp, to)) in staged.iter().enumerate() {
        match rename(temp, to) {
            Ok(()) => completed.push(i),
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    let Some(err) = failure else {
        let done = staged
            .iter()
            .map(|(f, _, t)| (f.clone(), t.clone()))
            .collect();
        return (done, None);
    };

    // Undo finished phase-2 renames, newest first.
    let mut still_final: Vec<usize> = Vec::new();
    for &i in completed.iter().rev() {
        let (_, temp, to) = &staged[i];
        if rename(to, temp).is_err() {
            still_final.push(i);
        }
    }
    // Put every temp that is still a temp back to its original name.
    let mut stranded: Vec<String> = Vec::new();
    for (i, (from, temp, _)) in staged.iter().enumerate() {
        if still_final.contains(&i) {
            continue;
        }
        if rename(temp, from).is_err() {
            stranded.push(temp.display().to_string());
        }
    }
    still_final.sort_unstable();
    let done = still_final
        .iter()
        .map(|&i| (staged[i].0.clone(), staged[i].2.clone()))
        .collect();
    let err = if stranded.is_empty() {
        err
    } else {
        tracing::error!("rename batch could not restore: {}", stranded.join(", "));
        std::io::Error::other(format!(
            "{err}; could not restore {} file(s), left under temporary names: {}",
            stranded.len(),
            stranded.join(", ")
        ))
    };
    (done, Some(err))
}

/// Sets `path`'s Unix permission bits to exactly `mode` (e.g. `0o644`) -
/// backs the Properties dialog's permissions editor.
pub async fn set_permissions(path: PathBuf, mode: u32) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
    })
    .await
    .expect("set_permissions task panicked")
}

/// Recursively applies `mode` to `root` and everything under it - backs the
/// Properties dialog's "Apply to enclosed files" option (Thunar/Nautilus
/// both offer this; the plain `set_permissions` above only ever touches the
/// one selected path).
///
/// Directories always get `mode` with the owner/group/other execute bits
/// forced on (`mode | 0o111`), regardless of what the caller requested:
/// applying a no-execute `mode` (e.g. `0o644`, a common "read/write, no
/// execute" choice for files) straight to every directory in the tree would
/// strip the traversal bit a directory needs to remain enterable at all,
/// silently locking the user out of their own subfolders. Files get exactly
/// `mode`, unmodified - the caller's choice, including "no execute", is
/// respected there since it's not self-defeating for a file the way it is
/// for a directory.
pub async fn set_permissions_recursive(root: PathBuf, mode: u32) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        use std::os::unix::fs::PermissionsExt;
        // Iterative work-stack walk (not recursion) so a deep tree can't
        // blow the stack - same discipline as indexer.rs's background walk.
        let mut work_stack: Vec<PathBuf> = vec![root];
        while let Some(path) = work_stack.pop() {
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.is_symlink() {
                // Never follow symlinks into a chmod walk - both to avoid
                // cyclic-symlink loops and because chmod-ing whatever a
                // symlink happens to point at (possibly outside the tree
                // the user selected) would be surprising and unwanted.
                continue;
            }
            let is_dir = metadata.is_dir();
            // Only the rwx bits are propagated; each entry keeps its own
            // setuid/setgid/sticky bits, so a setgid folder doesn't turn
            // every file under it setuid/setgid.
            let rwx = (mode & 0o777) | (metadata.permissions().mode() & 0o7000);
            let entry_mode = if is_dir { rwx | 0o111 } else { rwx };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(entry_mode))?;
            if is_dir {
                for entry in std::fs::read_dir(&path)? {
                    work_stack.push(entry?.path());
                }
            }
        }
        Ok(())
    })
    .await
    .expect("set_permissions_recursive task panicked")
}

/// Returns the `TrashItem`s that were just created, so the caller can build
/// an undo entry (`trash::os_limited::restore_all` needs them to reverse
/// this exact deletion). Diffs the trash listing before/after rather than
/// trusting ordering, since `os_limited::list()` has no guaranteed order.
pub async fn delete_to_trash(paths: Vec<PathBuf>) -> Result<Vec<trash::TrashItem>, trash::Error> {
    tokio::task::spawn_blocking(move || {
        let before: std::collections::HashSet<std::ffi::OsString> = trash::os_limited::list()
            .map(|items| items.into_iter().map(|i| i.id).collect())
            .unwrap_or_default();
        trash::delete_all(&paths)?;
        let target_paths: std::collections::HashSet<PathBuf> = paths.into_iter().collect();
        let after = trash::os_limited::list().unwrap_or_default();
        Ok(after
            .into_iter()
            .filter(|item| {
                !before.contains(&item.id) && target_paths.contains(&item.original_path())
            })
            .collect())
    })
    .await
    .expect("delete_to_trash task panicked")
}

/// Like [`delete_to_trash`] but trashes one path at a time and returns an
/// explicit `(path, trash item)` mapping, so callers never have to match a
/// trash item's `original_path()` against their own path (fragile when the
/// parent is a symlink or was canonicalized). On failure, items already
/// trashed by this call are put back (best effort).
pub async fn delete_to_trash_mapped(
    paths: Vec<PathBuf>,
) -> Result<Vec<(PathBuf, trash::TrashItem)>, trash::Error> {
    tokio::task::spawn_blocking(move || {
        let mut out: Vec<(PathBuf, trash::TrashItem)> = Vec::new();
        for path in paths {
            let before: std::collections::HashSet<std::ffi::OsString> = trash::os_limited::list()
                .map(|items| items.into_iter().map(|i| i.id).collect())
                .unwrap_or_default();
            if let Err(e) = trash::delete(&path) {
                let done: Vec<trash::TrashItem> = out.drain(..).map(|(_, t)| t).collect();
                let _ = trash::os_limited::restore_all(done);
                return Err(e);
            }
            let mut fresh: Vec<trash::TrashItem> = trash::os_limited::list()
                .unwrap_or_default()
                .into_iter()
                .filter(|item| !before.contains(&item.id))
                .collect();
            let idx = fresh
                .iter()
                .position(|i| i.original_path() == path)
                .or(if fresh.is_empty() { None } else { Some(0) });
            if let Some(idx) = idx {
                out.push((path, fresh.swap_remove(idx)));
            }
        }
        Ok(out)
    })
    .await
    .expect("delete_to_trash_mapped task panicked")
}

/// Splits `trashed` (destination path -> the old file trashed to make room
/// for it) into `(kept, to_restore)`: an old file is kept in the trash only
/// if a completed transfer actually wrote its destination.
pub fn partition_replaced<T>(
    trashed: Vec<(PathBuf, T)>,
    completed: &[(PathBuf, PathBuf)],
) -> (Vec<T>, Vec<T>) {
    let done: std::collections::HashSet<&PathBuf> = completed.iter().map(|(_, d)| d).collect();
    let mut kept = Vec::new();
    let mut restore = Vec::new();
    for (dst, item) in trashed {
        if done.contains(&dst) {
            kept.push(item);
        } else {
            restore.push(item);
        }
    }
    (kept, restore)
}

/// Undoes a `delete_to_trash` - moves the given trash items back to their
/// original locations.
pub async fn restore_from_trash(items: Vec<trash::TrashItem>) -> Result<(), trash::Error> {
    tokio::task::spawn_blocking(move || trash::os_limited::restore_all(items))
        .await
        .expect("restore_from_trash task panicked")
}

/// Lists everything currently in the trash - backs the Trash dialog.
pub async fn list_trash() -> Result<Vec<trash::TrashItem>, trash::Error> {
    tokio::task::spawn_blocking(trash::os_limited::list)
        .await
        .expect("list_trash task panicked")
}

/// Permanently deletes the given trash items (not a restore - this is
/// irreversible, same as "Delete Permanently" elsewhere in this app).
pub async fn purge_trash_items(items: Vec<trash::TrashItem>) -> Result<(), trash::Error> {
    tokio::task::spawn_blocking(move || trash::os_limited::purge_all(items))
        .await
        .expect("purge_trash_items task panicked")
}

/// Empties the trash entirely - lists then purges, so the caller gets an
/// accurate count of what was removed without needing a separate list call
/// first.
pub async fn empty_trash() -> Result<usize, trash::Error> {
    tokio::task::spawn_blocking(|| {
        let items = trash::os_limited::list()?;
        let count = items.len();
        trash::os_limited::purge_all(items)?;
        Ok(count)
    })
    .await
    .expect("empty_trash task panicked")
}

/// Like `rename`, but takes the exact destination path instead of computing
/// `parent.join(new_name)` - used by undo/redo, which already knows both
/// exact endpoints of a rename.
pub async fn rename_exact(from: PathBuf, to: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || rename_noreplace(&from, &to))
        .await
        .expect("rename_exact task panicked")
}

/// Creates a directory at the exact given path (no uniqueness probing,
/// unlike `create_unique_folder`) - used to redo a folder creation whose
/// exact path is already known from the original undo entry.
pub async fn create_dir_exact(path: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || std::fs::create_dir(&path))
        .await
        .expect("create_dir_exact task panicked")
}

pub async fn delete_permanently(paths: Vec<PathBuf>) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        for path in &paths {
            // symlink_metadata: a symlink to a directory must be unlinked,
            // never descended into (undo of "Create Link" relies on this).
            if path.symlink_metadata()?.is_dir() {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    })
    .await
    .expect("delete_permanently task panicked")
}

fn already_exists(dst: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("\"{}\" already exists", dst.display()),
    )
}

/// Live counters for a running copy/move, shared between the worker thread
/// and whoever displays them (the UI polls it; nothing here is GTK).
#[derive(Debug, Default)]
pub struct TransferProgress {
    pub bytes_done: AtomicU64,
    pub bytes_total: AtomicU64,
    pub files_done: AtomicU64,
    pub files_total: AtomicU64,
    /// Set by the UI; the worker stops at the next chunk/entry boundary.
    pub cancel: AtomicBool,
}

impl TransferProgress {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Completed fraction in `0.0..=1.0`, by bytes (or by file count when
    /// the transfer is made of empty files / links only).
    pub fn fraction(&self) -> f64 {
        let (done, total) = (
            self.bytes_done.load(Ordering::Relaxed),
            self.bytes_total.load(Ordering::Relaxed),
        );
        if total > 0 {
            return (done as f64 / total as f64).min(1.0);
        }
        let (fd, ft) = (
            self.files_done.load(Ordering::Relaxed),
            self.files_total.load(Ordering::Relaxed),
        );
        if ft > 0 {
            (fd as f64 / ft as f64).min(1.0)
        } else {
            0.0
        }
    }
}

fn interrupted() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled")
}

fn is_cancelled(progress: Option<&TransferProgress>) -> bool {
    progress.is_some_and(TransferProgress::is_cancelled)
}

/// Counts `(entries, bytes)` under the sources of `pairs`. Files and
/// symlinks each count as one entry (a symlink contributes 0 bytes and is
/// never followed); directories only contribute their contents.
pub fn measure(pairs: &[(PathBuf, PathBuf)]) -> (u64, u64) {
    fn walk(path: &Path, files: &mut u64, bytes: &mut u64) {
        let Ok(meta) = path.symlink_metadata() else {
            return;
        };
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(path) {
                for entry in rd.flatten() {
                    walk(&entry.path(), files, bytes);
                }
            }
        } else {
            *files += 1;
            if meta.is_file() {
                *bytes += meta.len();
            }
        }
    }
    let (mut files, mut bytes) = (0, 0);
    for (src, _) in pairs {
        walk(src, &mut files, &mut bytes);
    }
    (files, bytes)
}

/// Copies `src` to `dst`, never overwriting and never following symlinks.
/// Refuses to copy a folder into itself.
fn copy_recursive(
    src: &Path,
    dst: &Path,
    progress: Option<&TransferProgress>,
) -> std::io::Result<()> {
    if src.symlink_metadata()?.is_dir() {
        let real_src = src.canonicalize()?;
        let parent = dst.parent().unwrap_or_else(|| Path::new("."));
        let real_parent = parent.canonicalize()?;
        if real_parent.starts_with(&real_src) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "cannot copy a folder into itself",
            ));
        }
    }
    copy_tree(src, dst, progress)
}

fn copy_tree(src: &Path, dst: &Path, progress: Option<&TransferProgress>) -> std::io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if is_cancelled(progress) {
        return Err(interrupted());
    }
    let meta = src.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        if dst.symlink_metadata().is_ok() {
            return Err(already_exists(dst));
        }
        std::os::unix::fs::symlink(std::fs::read_link(src)?, dst)?;
        if let Some(p) = progress {
            p.files_done.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    } else if meta.is_dir() {
        std::fs::create_dir(dst)?; // AlreadyExists if present
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()), progress)?;
        }
        // After the children, whose creation bumps it. Best effort: a
        // folder's mtime is cosmetic, unlike a file's.
        if let Ok(modified) = meta.modified() {
            let _ = std::fs::File::open(dst)
                .and_then(|d| d.set_times(std::fs::FileTimes::new().set_modified(modified)));
        }
        Ok(())
    } else if meta.file_type().is_fifo() {
        // Reading a FIFO would block on its writer; copy the node instead,
        // like `cp -R` does.
        use std::os::unix::ffi::OsStrExt;
        if dst.symlink_metadata().is_ok() {
            return Err(already_exists(dst));
        }
        let c_dst = std::ffi::CString::new(dst.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL")
        })?;
        // SAFETY: `c_dst` is a live, NUL-terminated CString.
        if unsafe { libc::mkfifo(c_dst.as_ptr(), meta.permissions().mode() & 0o7777) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if let Some(p) = progress {
            p.files_done.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    } else if meta.is_file() {
        if dst.symlink_metadata().is_ok() {
            return Err(already_exists(dst));
        }
        copy_file(src, dst, &meta, progress)
    } else {
        // Socket or device node: no content to copy, and recreating a
        // device needs root. Fail the item rather than hang or fake it, so a
        // cross-device move never deletes a source it didn't reproduce.
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!("cannot copy special file {}", src.display()),
        ))
    }
}

const COPY_CHUNK: usize = 1024 * 1024;

/// Chunked file copy so progress and cancellation work inside big files.
/// `dst` is created exclusively, so on any failure (including cancel) the
/// partial file is ours to remove.
fn copy_file(
    src: &Path,
    dst: &Path,
    meta: &std::fs::Metadata,
    progress: Option<&TransferProgress>,
) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut input = open_regular(src)?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    let result = (|| {
        let mut buf = vec![0u8; COPY_CHUNK];
        loop {
            if is_cancelled(progress) {
                return Err(interrupted());
            }
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n])?;
            if let Some(p) = progress {
                p.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
        output.set_permissions(meta.permissions())?;
        // Keep the source's modification time, like `cp -p`/Nautilus; a
        // copy stamped "now" breaks sort-by-date and backup tools.
        if let Ok(modified) = meta.modified() {
            output.set_times(std::fs::FileTimes::new().set_modified(modified))?;
        }
        Ok(())
    })();
    drop(output);
    match result {
        Ok(()) => {
            if let Some(p) = progress {
                p.files_done.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(dst);
            Err(e)
        }
    }
}

/// One planned source -> destination transfer.
#[derive(Debug, Clone)]
pub struct TransferItem {
    pub src: PathBuf,
    pub dst: PathBuf,
    /// `dst` already exists (dangling symlinks count).
    pub conflict: bool,
}

/// What to do with items whose destination already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    KeepBoth,
    Skip,
    Replace,
}

/// Pairs each source with `dest_dir/<name>` and flags existing targets.
pub fn plan_transfer(sources: &[PathBuf], dest_dir: &Path) -> Vec<TransferItem> {
    sources
        .iter()
        .filter_map(|src| {
            let dst = dest_dir.join(src.file_name()?);
            let conflict = dst.symlink_metadata().is_ok();
            Some(TransferItem {
                src: src.clone(),
                dst,
                conflict,
            })
        })
        .collect()
}

/// Applies `policy` to a plan, yielding the `(src, dst)` pairs to run.
/// `KeepBoth` renames conflicting targets to `name (copy).ext` (numbered
/// when needed, same scheme as Duplicate); `Replace` keeps `dst` as-is (the
/// caller must trash the old one first).
pub fn resolve_transfer(
    items: Vec<TransferItem>,
    policy: ConflictPolicy,
) -> Vec<(PathBuf, PathBuf)> {
    let mut taken: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let dst = if !item.conflict && !taken.contains(&item.dst) {
            item.dst
        } else {
            match policy {
                ConflictPolicy::Skip => continue,
                ConflictPolicy::Replace if item.conflict => item.dst,
                _ => {
                    let dir = item.dst.parent().unwrap_or_else(|| Path::new("."));
                    let name = item
                        .dst
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let is_dir = item.src.symlink_metadata().is_ok_and(|m| m.is_dir());
                    (1u32..)
                        .map(|n| dir.join(suffixed_name(&name, is_dir, "copy", n)))
                        .find(|p| p.symlink_metadata().is_err() && !taken.contains(p))
                        .expect("unbounded range")
                }
            }
        };
        taken.insert(dst.clone());
        out.push((item.src, dst));
    }
    out
}

/// Completed `(src, dst)` pairs plus the error that stopped the batch, if
/// any - so a caller always knows what really happened.
pub type TransferOutcome = (Vec<(PathBuf, PathBuf)>, Option<std::io::Error>);

/// Copies each `(src, dst)` pair; never overwrites. Returns the pairs
/// completed and the first error (the batch stops there).
pub async fn copy_paths(pairs: Vec<(PathBuf, PathBuf)>) -> TransferOutcome {
    copy_paths_with_progress(pairs, None).await
}

/// `copy_paths` that reports into `progress` and honours its cancel flag
/// (a cancelled batch ends with `ErrorKind::Interrupted`; the half-copied
/// item is removed).
pub async fn copy_paths_with_progress(
    pairs: Vec<(PathBuf, PathBuf)>,
    progress: Option<Arc<TransferProgress>>,
) -> TransferOutcome {
    tokio::task::spawn_blocking(move || {
        let mut done = Vec::new();
        for (src, dst) in pairs {
            if is_cancelled(progress.as_deref()) {
                return (done, Some(interrupted()));
            }
            let existed = dst.symlink_metadata().is_ok();
            if let Err(e) = copy_recursive(&src, &dst, progress.as_deref()) {
                // Any failure (cancel, unreadable nested file, ...) leaves a
                // half-built tree that we created when the destination did
                // not exist beforehand: remove it.
                if !existed {
                    remove_any(&dst);
                }
                return (done, Some(e));
            }
            done.push((src, dst));
        }
        (done, None)
    })
    .await
    .unwrap_or_else(task_panicked)
}

/// A panicking transfer must still report back: the caller restores the
/// trashed originals of a Replace and clears the progress strip only when
/// it gets an outcome. What completed before the panic is unknown, so the
/// whole batch reports as not done.
fn task_panicked(e: tokio::task::JoinError) -> TransferOutcome {
    (
        Vec::new(),
        Some(std::io::Error::other(format!("transfer task failed: {e}"))),
    )
}

fn remove_any(path: &Path) {
    match path.symlink_metadata() {
        Ok(m) if m.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// Moves each `(src, dst)` pair; never overwrites. Falls back to
/// copy + delete only for cross-device (`EXDEV`) renames. Returns the pairs
/// completed and the first error (the batch stops there).
pub async fn move_paths(pairs: Vec<(PathBuf, PathBuf)>) -> TransferOutcome {
    move_paths_with_progress(pairs, None).await
}

/// `move_paths` that reports into `progress` and honours its cancel flag.
/// Same-filesystem renames are instant and count as fully done.
pub async fn move_paths_with_progress(
    pairs: Vec<(PathBuf, PathBuf)>,
    progress: Option<Arc<TransferProgress>>,
) -> TransferOutcome {
    tokio::task::spawn_blocking(move || {
        let mut done = Vec::new();
        for (src, dst) in pairs {
            if is_cancelled(progress.as_deref()) {
                return (done, Some(interrupted()));
            }
            if let Err(e) = move_one(&src, &dst, progress.as_deref()) {
                return (done, Some(e));
            }
            done.push((src, dst));
        }
        // Renames credit only a file count while running (no size walk);
        // the whole batch finished, so settle the counters on the totals.
        if let Some(p) = progress.as_deref() {
            p.bytes_done
                .store(p.bytes_total.load(Ordering::Relaxed), Ordering::Relaxed);
            p.files_done
                .store(p.files_total.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        (done, None)
    })
    .await
    .unwrap_or_else(task_panicked)
}

fn move_one(src: &Path, dst: &Path, progress: Option<&TransferProgress>) -> std::io::Result<()> {
    match rename_noreplace(src, dst) {
        Ok(()) => {
            // A rename is instant and must not pay for a size walk: count
            // the item; the caller settles bytes/files on the pre-measured
            // totals once the whole batch ends.
            if let Some(p) = progress {
                p.files_done.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            // The EXDEV error may have won over the no-replace check, so
            // make sure `dst` is ours before copying: only then is it safe
            // to delete a partial copy afterwards.
            if dst.symlink_metadata().is_ok() {
                return Err(already_exists(dst));
            }
            if let Err(e) = copy_recursive(src, dst, progress) {
                remove_any(dst);
                return Err(e);
            }
            // The copy must be on disk before the only other copy goes: a
            // crash between the delete and writeback would lose the data.
            // The parent, not `dst`: a copied symlink may dangle.
            let parent = dst.parent().unwrap_or_else(|| Path::new("."));
            if let Err(e) = sync_filesystem_of(parent) {
                remove_any(dst);
                return Err(e);
            }
            let removed = if src.symlink_metadata()?.is_dir() {
                std::fs::remove_dir_all(src)
            } else {
                std::fs::remove_file(src)
            };
            if let Err(e) = removed {
                // Data is safe in both places; the move counts as done.
                tracing::warn!(
                    "copied {:?} to {:?} across devices but could not remove the source: {e}",
                    src,
                    dst
                );
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// `syncfs(2)` on the filesystem holding `path`: one call flushes a whole
/// copied tree, instead of an fsync per file.
fn sync_filesystem_of(path: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open(path)?;
    // SAFETY: `file` keeps the fd open for the duration of the call.
    if unsafe { libc::syncfs(file.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Same as `move_paths` but used by undo/redo with exact endpoints.
pub async fn move_pairs(pairs: Vec<(PathBuf, PathBuf)>) -> std::io::Result<()> {
    match move_paths(pairs).await {
        (_, Some(e)) => Err(e),
        (_, None) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("loom_file_ops_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn copy_names_follow_the_documented_shapes() {
        assert_eq!(suffixed_name("a.txt", false, "copy", 1), "a (copy).txt");
        assert_eq!(suffixed_name("a.txt", false, "copy", 2), "a (copy 2).txt");
        assert_eq!(suffixed_name("a.txt", false, "copy", 3), "a (copy 3).txt");
        assert_eq!(suffixed_name("dir.d", true, "copy", 1), "dir.d (copy)");
        assert_eq!(suffixed_name(".bashrc", false, "copy", 1), ".bashrc (copy)");
        assert_eq!(
            suffixed_name("archive.tar.gz", false, "copy", 1),
            "archive.tar (copy).gz"
        );
        assert_eq!(suffixed_name("noext", false, "copy", 2), "noext (copy 2)");
        assert_eq!(
            suffixed_name("trailing.", false, "copy", 1),
            "trailing. (copy)"
        );
        assert_eq!(suffixed_name("a.txt", false, "link", 1), "a (link).txt");
    }

    #[tokio::test]
    async fn create_unique_file_never_clobbers() {
        let dir = scratch_dir("new_file");
        std::fs::write(dir.join("New File"), b"keep").unwrap();
        let made = create_unique_file(dir.clone()).await.unwrap();
        assert_eq!(made, dir.join("New File (1)"));
        assert_eq!(std::fs::read(dir.join("New File")).unwrap(), b"keep");
        assert!(create_file_exact(made).await.is_err());
    }

    #[tokio::test]
    async fn duplicate_copies_files_and_folders_with_unique_names() {
        let dir = scratch_dir("duplicate");
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("d/sub")).unwrap();
        std::fs::write(dir.join("d/sub/f"), b"y").unwrap();

        let (done, err) = duplicate_paths(vec![dir.join("a.txt"), dir.join("d")]).await;
        assert!(err.is_none());
        assert_eq!(done[0].1, dir.join("a (copy).txt"));
        assert_eq!(done[1].1, dir.join("d (copy)"));
        assert_eq!(std::fs::read(dir.join("d (copy)/sub/f")).unwrap(), b"y");

        let (again, _) = duplicate_paths(vec![dir.join("a.txt")]).await;
        assert_eq!(again[0].1, dir.join("a (copy 2).txt"));
    }

    #[tokio::test]
    async fn links_point_at_absolute_targets_and_undo_removes_only_the_link() {
        let dir = scratch_dir("links");
        std::fs::create_dir_all(dir.join("target_dir")).unwrap();
        std::fs::write(dir.join("target_dir/keep"), b"k").unwrap();
        let (done, err) = create_links(vec![dir.join("target_dir")], dir.clone()).await;
        assert!(err.is_none());
        let link = &done[0].1;
        assert_eq!(link, &dir.join("target_dir (link)"));
        assert_eq!(std::fs::read_link(link).unwrap(), dir.join("target_dir"));

        delete_permanently(vec![link.clone()]).await.unwrap();
        assert!(link.symlink_metadata().is_err());
        assert!(dir.join("target_dir/keep").exists());
    }

    #[tokio::test]
    async fn set_permissions_applies_exact_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_dir("set_permissions");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"content").unwrap();
        // Starting mode is irrelevant to the assertion below - set_permissions
        // must always land on exactly the requested bits regardless of the
        // starting umask/mode, so pick something that differs from both
        // targets tested below to make sure this isn't accidentally a no-op.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o777)).unwrap();

        set_permissions(file.clone(), 0o644).await.unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);

        set_permissions(file.clone(), 0o600).await.unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[tokio::test]
    async fn set_permissions_recursive_applies_to_every_descendant() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_dir("set_permissions_recursive");
        let root = dir.join("root");
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("top.txt"), b"a").unwrap();
        std::fs::write(root.join("nested/inner.txt"), b"b").unwrap();

        set_permissions_recursive(root.clone(), 0o600)
            .await
            .unwrap();

        let file_mode =
            |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            file_mode(&root.join("top.txt")),
            0o600,
            "files get exactly the requested mode"
        );
        assert_eq!(file_mode(&root.join("nested/inner.txt")), 0o600);
        assert_eq!(
            file_mode(&root),
            0o711,
            "directories always keep execute (0o600 | 0o111) so the tree stays traversable"
        );
        assert_eq!(file_mode(&root.join("nested")), 0o711);
    }

    #[tokio::test]
    async fn set_permissions_recursive_does_not_follow_symlinks() {
        let dir = scratch_dir("set_permissions_recursive_symlink");
        let root = dir.join("root");
        let outside = dir.join("outside.txt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&outside, b"should be untouched").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("link_to_outside")).unwrap();

        set_permissions_recursive(root, 0o600).await.unwrap();

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o644,
            "a symlinked-to file outside the selected tree must never be chmod-ed"
        );
    }

    // `#[ignore]`d deliberately: this is the only test in the suite that
    // touches the REAL system trash (~/.local/share/Trash on Linux), not a
    // throwaway temp dir. Never run by default `cargo test` / CI, where a
    // sandboxed or trash-less environment could make it flaky or where it
    // has no business modifying the runner's real trash can. Run it
    // explicitly and deliberately with:
    //   cargo test --bin loom -- --ignored trash_round_trip
    #[tokio::test]
    #[ignore]
    async fn trash_round_trip_list_restore_and_purge() {
        let dir = scratch_dir("trash_round_trip");
        let file = dir.join("trash_me.txt");
        std::fs::write(&file, b"content").unwrap();

        let trashed = delete_to_trash(vec![file.clone()]).await.unwrap();
        assert_eq!(
            trashed.len(),
            1,
            "delete_to_trash should report exactly the one item it just trashed"
        );
        assert!(
            !file.exists(),
            "file must be gone from its original location after trashing"
        );

        let listed = list_trash().await.unwrap();
        assert!(
            listed.iter().any(|i| i.id == trashed[0].id),
            "list_trash must include the item we just trashed"
        );

        restore_from_trash(trashed.clone()).await.unwrap();
        assert!(file.exists(), "file must be back after restore_from_trash");
        assert_eq!(std::fs::read(&file).unwrap(), b"content");

        // Re-trash to test purge (permanent deletion) - restore invalidated
        // the original TrashItem ids, so this must be a fresh delete.
        let trashed_again = delete_to_trash(vec![file.clone()]).await.unwrap();
        purge_trash_items(trashed_again.clone()).await.unwrap();
        let listed_after_purge = list_trash().await.unwrap();
        assert!(
            !listed_after_purge
                .iter()
                .any(|i| i.id == trashed_again[0].id),
            "purge_trash_items must actually remove the item from the trash, not just restore-then-reappear"
        );
        assert!(!file.exists(), "purged file must not exist anywhere");
    }

    fn w(p: &Path, c: &str) {
        std::fs::write(p, c).unwrap();
    }
    fn r(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    #[tokio::test]
    async fn copy_onto_existing_does_not_overwrite() {
        let d = scratch_dir("copy_noover");
        std::fs::create_dir_all(d.join("dest")).unwrap();
        w(&d.join("a.txt"), "new");
        w(&d.join("dest/a.txt"), "old");
        let (done, err) = copy_paths(vec![(d.join("a.txt"), d.join("dest/a.txt"))]).await;
        assert!(done.is_empty());
        let err = err.unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(r(&d.join("dest/a.txt")), "old");
    }

    #[tokio::test]
    async fn keep_both_and_skip_policies() {
        let d = scratch_dir("policies");
        std::fs::create_dir_all(d.join("dest")).unwrap();
        w(&d.join("a.txt"), "new");
        w(&d.join("dest/a.txt"), "old");
        let plan = plan_transfer(&[d.join("a.txt")], &d.join("dest"));
        assert!(plan[0].conflict);
        let skipped = resolve_transfer(plan.clone(), ConflictPolicy::Skip);
        assert!(skipped.is_empty());
        let both = resolve_transfer(plan, ConflictPolicy::KeepBoth);
        assert_eq!(both[0].1, d.join("dest/a (copy).txt"));
        let (done, err) = copy_paths(both).await;
        assert!(err.is_none());
        assert_eq!(done.len(), 1);
        assert_eq!(r(&d.join("dest/a.txt")), "old");
        assert_eq!(r(&d.join("dest/a (copy).txt")), "new");
    }

    #[tokio::test]
    async fn move_onto_existing_does_not_overwrite() {
        let d = scratch_dir("move_noover");
        w(&d.join("a.txt"), "new");
        w(&d.join("b.txt"), "old");
        let err = move_paths(vec![(d.join("a.txt"), d.join("b.txt"))])
            .await
            .1
            .unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(r(&d.join("a.txt")), "new");
        assert_eq!(r(&d.join("b.txt")), "old");
    }

    #[tokio::test]
    async fn copy_folder_into_itself_rejected() {
        let d = scratch_dir("copy_self");
        std::fs::create_dir_all(d.join("A/sub")).unwrap();
        let err = copy_paths(vec![(d.join("A"), d.join("A/sub/A"))])
            .await
            .1
            .unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!d.join("A/sub/A").exists());
    }

    #[tokio::test]
    async fn symlink_loop_copied_as_symlink() {
        let d = scratch_dir("symloop");
        std::fs::create_dir_all(d.join("A")).unwrap();
        std::os::unix::fs::symlink("..", d.join("A/loop")).unwrap();
        assert!(
            copy_paths(vec![(d.join("A"), d.join("B"))])
                .await
                .1
                .is_none()
        );
        let meta = d.join("B/loop").symlink_metadata().unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(d.join("B/loop")).unwrap(),
            PathBuf::from("..")
        );
    }

    #[tokio::test]
    async fn partial_failure_returns_done_pairs() {
        let d = scratch_dir("partial");
        w(&d.join("a.txt"), "a");
        w(&d.join("b.txt"), "b");
        w(&d.join("c.txt"), "c");
        w(&d.join("out_b.txt"), "occupied");
        let pairs = vec![
            (d.join("a.txt"), d.join("out_a.txt")),
            (d.join("b.txt"), d.join("out_b.txt")),
            (d.join("c.txt"), d.join("out_c.txt")),
        ];
        let (done, err) = copy_paths(pairs.clone()).await;
        assert_eq!(done, vec![pairs[0].clone()]);
        assert_eq!(err.unwrap().kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!d.join("out_c.txt").exists());
        let moves = vec![
            (d.join("a.txt"), d.join("mv_a.txt")),
            (d.join("b.txt"), d.join("out_b.txt")),
            (d.join("c.txt"), d.join("mv_c.txt")),
        ];
        let (done, err) = move_paths(moves).await;
        assert_eq!(done.len(), 1);
        assert!(err.is_some());
        assert!(!d.join("a.txt").exists());
        assert!(d.join("b.txt").exists());
    }

    #[tokio::test]
    async fn cancel_mid_copy_removes_partial_file() {
        let d = scratch_dir("cancel");
        w(&d.join("small.txt"), "tiny");
        // Larger than one chunk, so the cancel check between chunks fires.
        std::fs::write(d.join("big.bin"), vec![7u8; COPY_CHUNK * 3]).unwrap();
        let progress = TransferProgress::new();
        let pairs = vec![
            (d.join("small.txt"), d.join("small_out.txt")),
            (d.join("big.bin"), d.join("big_out.bin")),
        ];
        // Cancel as soon as the first chunk of the big file has landed.
        let p2 = progress.clone();
        let watcher = std::thread::spawn(move || {
            while p2.bytes_done.load(Ordering::Relaxed) < 4 + COPY_CHUNK as u64 {
                std::thread::yield_now();
            }
            p2.cancel.store(true, Ordering::Relaxed);
        });
        let (done, err) = copy_paths_with_progress(pairs.clone(), Some(progress)).await;
        watcher.join().unwrap();
        assert_eq!(err.unwrap().kind(), std::io::ErrorKind::Interrupted);
        assert_eq!(done, vec![pairs[0].clone()]);
        assert_eq!(r(&d.join("small_out.txt")), "tiny");
        assert!(!d.join("big_out.bin").exists());
    }

    #[tokio::test]
    async fn cancel_before_start_leaves_existing_destination_alone() {
        let d = scratch_dir("cancel_pre");
        std::fs::create_dir_all(d.join("A")).unwrap();
        std::fs::create_dir_all(d.join("B")).unwrap();
        w(&d.join("B/keep.txt"), "keep");
        let progress = TransferProgress::new();
        progress.cancel.store(true, Ordering::Relaxed);
        let (done, err) =
            copy_paths_with_progress(vec![(d.join("A"), d.join("B"))], Some(progress)).await;
        assert!(done.is_empty());
        assert_eq!(err.unwrap().kind(), std::io::ErrorKind::Interrupted);
        assert_eq!(r(&d.join("B/keep.txt")), "keep");
    }

    #[test]
    fn measure_counts_symlinks_without_following() {
        let d = scratch_dir("measure");
        std::fs::create_dir_all(d.join("A/sub")).unwrap();
        w(&d.join("A/f1.txt"), "12345");
        w(&d.join("A/sub/f2.txt"), "123");
        std::os::unix::fs::symlink("..", d.join("A/loop")).unwrap();
        std::os::unix::fs::symlink("/nonexistent-target", d.join("A/dangling")).unwrap();
        let (files, bytes) = measure(&[(d.join("A"), d.join("X"))]);
        assert_eq!(files, 4);
        assert_eq!(bytes, 8);
    }

    #[tokio::test]
    async fn progress_matches_total_after_full_copy_and_move() {
        let d = scratch_dir("progress");
        std::fs::create_dir_all(d.join("A/sub")).unwrap();
        w(&d.join("A/f1.txt"), "12345");
        std::fs::write(d.join("A/sub/big.bin"), vec![1u8; COPY_CHUNK + 10]).unwrap();
        std::os::unix::fs::symlink("f1.txt", d.join("A/link")).unwrap();
        let pairs = vec![(d.join("A"), d.join("B"))];
        let (files, bytes) = measure(&pairs);
        let progress = TransferProgress::new();
        progress.files_total.store(files, Ordering::Relaxed);
        progress.bytes_total.store(bytes, Ordering::Relaxed);
        let (_, err) = copy_paths_with_progress(pairs, Some(progress.clone())).await;
        assert!(err.is_none());
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), bytes);
        assert_eq!(progress.files_done.load(Ordering::Relaxed), files);
        assert_eq!(progress.fraction(), 1.0);

        // Same-filesystem move: instant rename, still fully accounted once
        // the batch ends (settled on the pre-measured totals).
        let progress = TransferProgress::new();
        progress.files_total.store(files, Ordering::Relaxed);
        progress.bytes_total.store(bytes, Ordering::Relaxed);
        let pairs = vec![(d.join("B"), d.join("C"))];
        let (_, err) = move_paths_with_progress(pairs, Some(progress.clone())).await;
        assert!(err.is_none());
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), bytes);
        assert_eq!(progress.files_done.load(Ordering::Relaxed), files);
    }

    #[test]
    fn unique_sibling_avoids_existing_folder() {
        let d = scratch_dir("unique_sib");
        std::fs::create_dir_all(d.join("photos")).unwrap();
        assert_eq!(unique_sibling(&d.join("new"), true), d.join("new"));
        assert_eq!(
            unique_sibling(&d.join("photos"), true),
            d.join("photos (copy)")
        );
    }

    #[tokio::test]
    async fn rename_validation_and_no_replace() {
        let d = scratch_dir("rename_val");
        w(&d.join("a.txt"), "a");
        w(&d.join("b.txt"), "b");
        for bad in ["a/b", "..", ".", "", "x\0y"] {
            let e = rename(d.join("a.txt"), bad.to_string()).await.unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}");
        }
        let e = rename(d.join("a.txt"), "b.txt".into()).await.unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(r(&d.join("b.txt")), "b");
        assert_eq!(r(&d.join("a.txt")), "a");
    }

    #[tokio::test]
    async fn rename_batch_swap_and_shift() {
        let d = scratch_dir("batch");
        w(&d.join("a"), "A");
        w(&d.join("b"), "B");
        let (done, err) =
            rename_batch(vec![(d.join("a"), d.join("b")), (d.join("b"), d.join("a"))]).await;
        assert!(err.is_none());
        assert_eq!(done.len(), 2);
        assert_eq!(r(&d.join("a")), "B");
        assert_eq!(r(&d.join("b")), "A");

        let s = scratch_dir("batch_shift");
        for n in 1..=3 {
            w(&s.join(format!("0{n}")), &n.to_string());
        }
        let (done, err) = rename_batch(vec![
            (s.join("01"), s.join("02")),
            (s.join("02"), s.join("03")),
            (s.join("03"), s.join("04")),
        ])
        .await;
        assert!(err.is_none());
        assert_eq!(done.len(), 3);
        assert!(!s.join("01").exists());
        assert_eq!(r(&s.join("02")), "1");
        assert_eq!(r(&s.join("03")), "2");
        assert_eq!(r(&s.join("04")), "3");
    }

    #[tokio::test]
    async fn rename_batch_conflict_changes_nothing() {
        let d = scratch_dir("batch_conflict");
        w(&d.join("a"), "A");
        w(&d.join("x"), "X");
        let (done, err) = rename_batch(vec![(d.join("a"), d.join("x"))]).await;
        assert!(done.is_empty());
        assert!(err.is_some());
        assert_eq!(r(&d.join("a")), "A");
        assert_eq!(r(&d.join("x")), "X");
    }

    #[test]
    fn commit_staged_failure_restores_every_original() {
        let d = scratch_dir("commit_fail");
        // Originals a,b,c staged under temps; plan a->b, b->c, c->a (rotation).
        let names = ["a", "b", "c"];
        let mut staged = Vec::new();
        for (n, name) in names.iter().enumerate() {
            w(&d.join(name), name);
            let temp = d.join(format!(".t{n}"));
            std::fs::rename(d.join(name), &temp).unwrap();
            staged.push((d.join(name), temp, d.join(names[(n + 1) % 3])));
        }
        let mut calls = 0;
        let (done, err) = commit_staged(&staged, |from, to| {
            calls += 1;
            if calls == 3 {
                return Err(std::io::Error::other("injected"));
            }
            std::fs::rename(from, to)
        });
        assert!(err.unwrap().to_string().contains("injected"));
        assert!(done.is_empty());
        for name in names {
            assert_eq!(r(&d.join(name)), name);
        }
    }

    #[test]
    fn commit_staged_reports_stranded_files() {
        let d = scratch_dir("commit_stranded");
        w(&d.join("a"), "A");
        let temp = d.join(".t0");
        std::fs::rename(d.join("a"), &temp).unwrap();
        let staged = vec![(d.join("a"), temp.clone(), d.join("b"))];
        // Every rename fails, including the restore.
        let (_, err) = commit_staged(&staged, |_, _| Err(std::io::Error::other("nope")));
        let msg = err.unwrap().to_string();
        assert!(msg.contains(&temp.display().to_string()), "{msg}");
    }

    #[test]
    fn move_one_rename_does_not_measure() {
        let d = scratch_dir("move_nomeasure");
        std::fs::create_dir_all(d.join("A")).unwrap();
        std::fs::write(d.join("A/big.bin"), vec![1u8; 4096]).unwrap();
        let progress = TransferProgress::default();
        move_one(&d.join("A"), &d.join("B"), Some(&progress)).unwrap();
        assert!(d.join("B/big.bin").exists());
        // No size walk: bytes untouched, one item counted.
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), 0);
        assert_eq!(progress.files_done.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn failed_copy_removes_partial_destination_tree() {
        use std::os::unix::fs::PermissionsExt;
        let d = scratch_dir("copy_partial_cleanup");
        std::fs::create_dir_all(d.join("A/sub")).unwrap();
        w(&d.join("A/sub/ok.txt"), "fine");
        w(&d.join("A/sub/zz_locked.txt"), "secret");
        std::fs::set_permissions(
            d.join("A/sub/zz_locked.txt"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
        // Root can read anything; the scenario can't be forced then.
        if std::fs::read(d.join("A/sub/zz_locked.txt")).is_ok() {
            eprintln!("skipping: permissions are not enforced for this user");
            return;
        }
        let (done, err) = copy_paths_with_progress(vec![(d.join("A"), d.join("B"))], None).await;
        assert!(done.is_empty());
        assert!(err.is_some());
        assert!(d.join("B").symlink_metadata().is_err(), "partial tree left");
        // A pre-existing destination is never removed.
        std::fs::set_permissions(
            d.join("A/sub/zz_locked.txt"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }

    #[test]
    fn partition_replaced_keeps_only_completed_destinations() {
        let completed = vec![(PathBuf::from("/s/a"), PathBuf::from("/d/a"))];
        let trashed = vec![
            (PathBuf::from("/d/a"), "old-a"),
            (PathBuf::from("/d/b"), "old-b"),
        ];
        let (kept, restore) = partition_replaced(trashed, &completed);
        assert_eq!(kept, vec!["old-a"]);
        assert_eq!(restore, vec!["old-b"]);
    }

    fn mkfifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
    }

    #[tokio::test]
    async fn copy_keeps_the_source_modification_time() {
        let dir = scratch_dir("copy_mtime");
        let src = dir.join("old.txt");
        std::fs::write(&src, b"x").unwrap();
        let then =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::File::options()
            .write(true)
            .open(&src)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(then))
            .unwrap();
        let dst = dir.join("copy.txt");
        let (_, err) = copy_paths(vec![(src, dst.clone())]).await;
        assert!(err.is_none(), "{err:?}");
        assert_eq!(std::fs::metadata(&dst).unwrap().modified().unwrap(), then);
    }

    #[test]
    fn open_regular_rejects_a_fifo_without_blocking() {
        let dir = scratch_dir("open_regular_fifo");
        let fifo = dir.join("pipe.txt");
        mkfifo(&fifo);
        let err = open_regular(&fifo).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        std::fs::write(dir.join("plain.txt"), b"x").unwrap();
        assert!(open_regular(&dir.join("plain.txt")).is_ok());
    }

    #[tokio::test]
    async fn copying_a_folder_with_a_fifo_recreates_the_fifo_instead_of_hanging() {
        use std::os::unix::fs::FileTypeExt;
        let dir = scratch_dir("copy_fifo");
        let src = dir.join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"hello").unwrap();
        mkfifo(&src.join("pipe"));

        let dst = dir.join("dst");
        let copy = copy_paths(vec![(src.clone(), dst.clone())]);
        let (done, err) = tokio::time::timeout(std::time::Duration::from_secs(5), copy)
            .await
            .expect("copying a FIFO must not block");
        assert!(err.is_none(), "{err:?}");
        assert_eq!(done.len(), 1);
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"hello");
        assert!(
            std::fs::symlink_metadata(dst.join("pipe"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
    }
}
