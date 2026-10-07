use std::path::{Path, PathBuf};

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
            if let Err(e) = copy_recursive(&src, &dst) {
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
    tokio::task::spawn_blocking(move || copy_recursive(&src, &dst))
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

pub async fn rename(path: PathBuf, new_name: String) -> std::io::Result<PathBuf> {
    tokio::task::spawn_blocking(move || {
        let parent = path.parent().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent directory")
        })?;
        let new_path = parent.join(&new_name);
        std::fs::rename(&path, &new_path)?;
        Ok(new_path)
    })
    .await
    .expect("rename task panicked")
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
            let entry_mode = if is_dir { mode | 0o111 } else { mode };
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
    tokio::task::spawn_blocking(move || std::fs::rename(&from, &to))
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

fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dst).map(|_| ())
    }
}

pub async fn copy_paths(sources: Vec<PathBuf>, dest_dir: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        for src in &sources {
            if let Some(file_name) = src.file_name() {
                copy_recursive(src, &dest_dir.join(file_name))?;
            }
        }
        Ok(())
    })
    .await
    .expect("copy_paths task panicked")
}

pub async fn move_paths(sources: Vec<PathBuf>, dest_dir: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        for src in &sources {
            if let Some(file_name) = src.file_name() {
                let dst = dest_dir.join(file_name);
                if std::fs::rename(src, &dst).is_err() {
                    copy_recursive(src, &dst)?;
                    if src.is_dir() {
                        std::fs::remove_dir_all(src)?;
                    } else {
                        std::fs::remove_file(src)?;
                    }
                }
            }
        }
        Ok(())
    })
    .await
    .expect("move_paths task panicked")
}

/// Like `move_paths`, but takes explicit (source, destination) pairs
/// instead of a shared destination directory - used by undo/redo, which
/// already knows both exact endpoints of every move.
pub async fn move_pairs(pairs: Vec<(PathBuf, PathBuf)>) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        for (src, dst) in &pairs {
            if std::fs::rename(src, dst).is_err() {
                copy_recursive(src, dst)?;
                if src.is_dir() {
                    std::fs::remove_dir_all(src)?;
                } else {
                    std::fs::remove_file(src)?;
                }
            }
        }
        Ok(())
    })
    .await
    .expect("move_pairs task panicked")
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
}
