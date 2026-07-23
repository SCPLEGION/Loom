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
            .filter(|item| !before.contains(&item.id) && target_paths.contains(&item.original_path()))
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
            if path.is_dir() {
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
        let dir = std::env::temp_dir().join(format!("filemanager_file_ops_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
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

    // `#[ignore]`d deliberately: this is the only test in the suite that
    // touches the REAL system trash (~/.local/share/Trash on Linux), not a
    // throwaway temp dir. Never run by default `cargo test` / CI, where a
    // sandboxed or trash-less environment could make it flaky or where it
    // has no business modifying the runner's real trash can. Run it
    // explicitly and deliberately with:
    //   cargo test --bin filemanager -- --ignored trash_round_trip
    #[tokio::test]
    #[ignore]
    async fn trash_round_trip_list_restore_and_purge() {
        let dir = scratch_dir("trash_round_trip");
        let file = dir.join("trash_me.txt");
        std::fs::write(&file, b"content").unwrap();

        let trashed = delete_to_trash(vec![file.clone()]).await.unwrap();
        assert_eq!(trashed.len(), 1, "delete_to_trash should report exactly the one item it just trashed");
        assert!(!file.exists(), "file must be gone from its original location after trashing");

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
            !listed_after_purge.iter().any(|i| i.id == trashed_again[0].id),
            "purge_trash_items must actually remove the item from the trash, not just restore-then-reappear"
        );
        assert!(!file.exists(), "purged file must not exist anywhere");
    }
}
