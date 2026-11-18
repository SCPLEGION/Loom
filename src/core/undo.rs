//! Undo/redo stack for file operations (move, copy, rename, create folder,
//! trash-delete). Pure data + async execution helpers - no GTK/glib, mirrors
//! the layering discipline of `file_ops.rs`. `AppState` owns one `UndoStack`
//! and drives `perform_undo`/`perform_redo` through the same
//! `RUNTIME.spawn` + `async_channel` + `spawn_local` bridge every other
//! async operation in this codebase uses.

use std::cell::RefCell;
use std::path::PathBuf;

use crate::core::file_ops;

const MAX_STACK: usize = 50;

/// One path made by a "create" style action (New File, Duplicate, Create
/// Link), carrying what redo needs to recreate it.
#[derive(Debug, Clone)]
pub enum CreatedItem {
    EmptyFile(PathBuf),
    Copy { src: PathBuf, dst: PathBuf },
    Symlink { target: PathBuf, link: PathBuf },
}

impl CreatedItem {
    pub fn path(&self) -> &PathBuf {
        match self {
            CreatedItem::EmptyFile(p) => p,
            CreatedItem::Copy { dst, .. } => dst,
            CreatedItem::Symlink { link, .. } => link,
        }
    }
}

#[derive(Debug, Clone)]
pub enum UndoOp {
    // Paths created from scratch: undo deletes them, redo recreates them.
    Created(Vec<CreatedItem>),
    CreateFolder(PathBuf),
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    Move {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    Copy {
        sources: Vec<PathBuf>,
        dest: PathBuf,
        created: Vec<PathBuf>,
    },
    Trash {
        items: Vec<trash::TrashItem>,
    },
    // A compound action (e.g. bulk rename) that must undo/redo as a single
    // step rather than N separate Ctrl+Z presses. `perform_undo`/`perform_redo`
    // walk the inner ops in reverse/forward order respectively - see their
    // doc comments for the partial-failure behavior.
    Batch(Vec<UndoOp>),
}

impl UndoOp {
    /// Human-readable fragment for toast messages, e.g. "Undid {description}".
    pub fn description(&self) -> String {
        match self {
            UndoOp::CreateFolder(_) => "folder creation".to_string(),
            UndoOp::Created(items) => format!(
                "creation of {} item{}",
                items.len(),
                if items.len() == 1 { "" } else { "s" }
            ),
            UndoOp::Rename { to, .. } => {
                let name = to
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("rename to \"{name}\"")
            }
            UndoOp::Move { pairs } => format!(
                "move of {} item{}",
                pairs.len(),
                if pairs.len() == 1 { "" } else { "s" }
            ),
            UndoOp::Copy { created, .. } => format!(
                "copy of {} item{}",
                created.len(),
                if created.len() == 1 { "" } else { "s" }
            ),
            UndoOp::Trash { items } => format!(
                "deletion of {} item{}",
                items.len(),
                if items.len() == 1 { "" } else { "s" }
            ),
            UndoOp::Batch(ops) => format!(
                "batch of {} operation{}",
                ops.len(),
                if ops.len() == 1 { "" } else { "s" }
            ),
        }
    }
}

#[derive(Default)]
pub struct UndoStack {
    undo: RefCell<Vec<UndoOp>>,
    redo: RefCell<Vec<UndoOp>>,
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a freshly-completed user action. Clears the redo stack, per
    /// standard undo/redo semantics: a new action invalidates any redo
    /// history that branched from a state this action just overwrote.
    pub fn push(&self, op: UndoOp) {
        let mut undo = self.undo.borrow_mut();
        undo.push(op);
        if undo.len() > MAX_STACK {
            undo.remove(0);
        }
        drop(undo);
        self.redo.borrow_mut().clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.borrow().is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.borrow().is_empty()
    }

    /// Pops the top undo entry. Returns an owned value - no borrow survives
    /// this call, so it is safe to call right before an `.await`.
    pub fn pop_undo(&self) -> Option<UndoOp> {
        self.undo.borrow_mut().pop()
    }

    /// Pops the top redo entry. Same borrow-safety note as `pop_undo`.
    pub fn pop_redo(&self) -> Option<UndoOp> {
        self.redo.borrow_mut().pop()
    }

    pub fn push_redo(&self, op: UndoOp) {
        self.redo.borrow_mut().push(op);
    }

    /// Pushes back onto the undo stack WITHOUT clearing redo - used when a
    /// redo just completed and needs to become undoable again, as opposed
    /// to `push`, which is for brand-new user actions.
    pub fn push_undo_silent(&self, op: UndoOp) {
        self.undo.borrow_mut().push(op);
    }
}

/// Executes the inverse of `op`. On success, returns the `UndoOp` to push
/// onto the redo stack - usually `op` itself unchanged, EXCEPT `Trash`:
/// restoring invalidates the old `TrashItem`s (their ids no longer exist in
/// the trash), so a subsequent redo must re-delete and capture a fresh set.
pub async fn perform_undo(op: UndoOp) -> Result<UndoOp, Box<UndoError>> {
    match op {
        UndoOp::Batch(mut ops) => {
            let mut done_rev = Vec::with_capacity(ops.len());
            // Reverse order: the last sub-op applied is the first one undone.
            while let Some(sub) = ops.pop() {
                match Box::pin(perform_undo(sub)).await {
                    Ok(redo) => done_rev.push(redo),
                    Err(e) => {
                        ops.extend(e.remaining);
                        done_rev.extend(e.completed);
                        done_rev.reverse();
                        return Err(Box::new(UndoError {
                            message: e.message,
                            remaining: batch_of(ops),
                            completed: batch_of(done_rev),
                        }));
                    }
                }
            }
            done_rev.reverse();
            Ok(UndoOp::Batch(done_rev))
        }
        other => {
            let keep = other.clone();
            undo_single(other).await.map_err(|message| {
                Box::new(UndoError {
                    message,
                    remaining: Some(keep),
                    completed: None,
                })
            })
        }
    }
}

/// Failure of `perform_undo`/`perform_redo`. Nothing is lost: `remaining`
/// is what is still to do (push it back onto the stack it came from) and
/// `completed` is the already-processed part of a batch (push it onto the
/// opposite stack so it stays reversible).
#[derive(Debug)]
pub struct UndoError {
    pub message: String,
    pub remaining: Option<UndoOp>,
    pub completed: Option<UndoOp>,
}

fn batch_of(ops: Vec<UndoOp>) -> Option<UndoOp> {
    if ops.is_empty() {
        None
    } else {
        Some(UndoOp::Batch(ops))
    }
}

async fn undo_single(op: UndoOp) -> Result<UndoOp, String> {
    match op {
        UndoOp::CreateFolder(path) => {
            file_ops::delete_permanently(vec![path.clone()])
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::CreateFolder(path))
        }
        UndoOp::Created(items) => {
            // Already-missing paths are fine (the user may have removed
            // them); keep deleting the rest.
            for item in &items {
                match file_ops::delete_permanently(vec![item.path().clone()]).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
            Ok(UndoOp::Created(items))
        }
        UndoOp::Rename { from, to } => {
            file_ops::rename_exact(to.clone(), from.clone())
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::Rename { from, to })
        }
        UndoOp::Move { pairs } => {
            let reversed = pairs
                .iter()
                .map(|(src, dst)| (dst.clone(), src.clone()))
                .collect();
            file_ops::move_pairs(reversed)
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::Move { pairs })
        }
        UndoOp::Copy {
            sources,
            dest,
            created,
        } => {
            file_ops::delete_permanently(created.clone())
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::Copy {
                sources,
                dest,
                created,
            })
        }
        UndoOp::Trash { items } => {
            file_ops::restore_from_trash(items.clone())
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::Trash { items })
        }
        UndoOp::Batch(_) => unreachable!("handled by perform_undo"),
    }
}

/// Executes `op` forward again (a redo). Mirror of `perform_undo` - see its
/// doc comment for the `Trash` round-trip rationale.
pub async fn perform_redo(op: UndoOp) -> Result<UndoOp, Box<UndoError>> {
    match op {
        UndoOp::Batch(mut ops) => {
            ops.reverse(); // pop from the front of the original order
            let mut done = Vec::with_capacity(ops.len());
            while let Some(sub) = ops.pop() {
                match Box::pin(perform_redo(sub)).await {
                    Ok(undo) => done.push(undo),
                    Err(e) => {
                        let mut remaining: Vec<UndoOp> = e.remaining.into_iter().collect();
                        remaining.extend(ops.into_iter().rev());
                        done.extend(e.completed);
                        return Err(Box::new(UndoError {
                            message: e.message,
                            remaining: batch_of(remaining),
                            completed: batch_of(done),
                        }));
                    }
                }
            }
            Ok(UndoOp::Batch(done))
        }
        other => {
            let keep = other.clone();
            redo_single(other).await.map_err(|message| {
                Box::new(UndoError {
                    message,
                    remaining: Some(keep),
                    completed: None,
                })
            })
        }
    }
}

async fn redo_single(op: UndoOp) -> Result<UndoOp, String> {
    match op {
        UndoOp::CreateFolder(path) => {
            file_ops::create_dir_exact(path.clone())
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::CreateFolder(path))
        }
        UndoOp::Created(items) => {
            for item in &items {
                match item {
                    CreatedItem::EmptyFile(path) => file_ops::create_file_exact(path.clone()).await,
                    CreatedItem::Copy { src, dst } => {
                        file_ops::copy_exact(src.clone(), dst.clone()).await
                    }
                    CreatedItem::Symlink { target, link } => {
                        file_ops::symlink_exact(target.clone(), link.clone()).await
                    }
                }
                .map_err(|e| e.to_string())?;
            }
            Ok(UndoOp::Created(items))
        }
        UndoOp::Rename { from, to } => {
            file_ops::rename_exact(from.clone(), to.clone())
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::Rename { from, to })
        }
        UndoOp::Move { pairs } => {
            file_ops::move_pairs(pairs.clone())
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::Move { pairs })
        }
        UndoOp::Copy {
            sources,
            dest,
            created,
        } => {
            let pairs = sources.iter().cloned().zip(created.iter().cloned());
            if let (_, Some(e)) = file_ops::copy_paths(pairs.collect()).await {
                return Err(e.to_string());
            }
            Ok(UndoOp::Copy {
                sources,
                dest,
                created,
            })
        }
        UndoOp::Trash { items } => {
            let original_paths: Vec<PathBuf> = items.iter().map(|i| i.original_path()).collect();
            let new_items = file_ops::delete_to_trash(original_paths)
                .await
                .map_err(|e| e.to_string())?;
            Ok(UndoOp::Trash { items: new_items })
        }
        UndoOp::Batch(_) => unreachable!("handled by perform_redo"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each test gets its own throwaway subdir under the system temp dir so
    // concurrent test runs (and reruns) never collide or need real cleanup
    // guarantees. Deliberately does not touch the real trash - Trash-variant
    // round trips aren't covered here for that reason.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("loom_undo_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn create_folder_round_trip() {
        let dir = scratch_dir("create_folder");
        let target = dir.join("New Folder");
        std::fs::create_dir(&target).unwrap();
        assert!(target.is_dir());

        let redo_op = perform_undo(UndoOp::CreateFolder(target.clone()))
            .await
            .unwrap();
        assert!(!target.exists());

        perform_redo(redo_op).await.unwrap();
        assert!(target.is_dir());
    }

    #[tokio::test]
    async fn created_items_round_trip() {
        let dir = scratch_dir("created");
        let file = dir.join("New File");
        let copy = dir.join("src (copy)");
        let link = dir.join("src (link)");
        let src = dir.join("src");
        std::fs::write(&src, b"data").unwrap();
        std::fs::write(&file, b"").unwrap();
        std::fs::write(&copy, b"data").unwrap();
        std::os::unix::fs::symlink(&src, &link).unwrap();

        let op = UndoOp::Created(vec![
            CreatedItem::EmptyFile(file.clone()),
            CreatedItem::Copy {
                src: src.clone(),
                dst: copy.clone(),
            },
            CreatedItem::Symlink {
                target: src.clone(),
                link: link.clone(),
            },
        ]);
        let redo_op = perform_undo(op).await.unwrap();
        assert!(!file.exists() && !copy.exists() && link.symlink_metadata().is_err());
        assert!(src.exists(), "undo must never touch the original");

        perform_redo(redo_op).await.unwrap();
        assert!(file.exists());
        assert_eq!(std::fs::read(&copy).unwrap(), b"data");
        assert_eq!(std::fs::read_link(&link).unwrap(), src);
    }

    #[tokio::test]
    async fn rename_round_trip() {
        let dir = scratch_dir("rename");
        let from = dir.join("original.txt");
        let to = dir.join("renamed.txt");
        std::fs::write(&from, b"content").unwrap();
        std::fs::rename(&from, &to).unwrap();
        assert!(to.exists() && !from.exists());

        let redo_op = perform_undo(UndoOp::Rename {
            from: from.clone(),
            to: to.clone(),
        })
        .await
        .unwrap();
        assert!(from.exists() && !to.exists());

        perform_redo(redo_op).await.unwrap();
        assert!(to.exists() && !from.exists());
    }

    #[tokio::test]
    async fn batch_round_trip_undoes_all_as_one_step() {
        let dir = scratch_dir("batch");
        let a_from = dir.join("a.txt");
        let a_to = dir.join("a_renamed.txt");
        let b_from = dir.join("b.txt");
        let b_to = dir.join("b_renamed.txt");
        std::fs::write(&a_from, b"a").unwrap();
        std::fs::write(&b_from, b"b").unwrap();
        std::fs::rename(&a_from, &a_to).unwrap();
        std::fs::rename(&b_from, &b_to).unwrap();
        assert!(a_to.exists() && b_to.exists());

        let batch = UndoOp::Batch(vec![
            UndoOp::Rename {
                from: a_from.clone(),
                to: a_to.clone(),
            },
            UndoOp::Rename {
                from: b_from.clone(),
                to: b_to.clone(),
            },
        ]);
        // A single pop_undo/perform_undo call must reverse both renames -
        // this is the whole point of Batch: bulk rename undoes in one
        // Ctrl+Z, not N.
        let redo_op = perform_undo(batch).await.unwrap();
        assert!(
            a_from.exists() && b_from.exists(),
            "both renames must be undone"
        );
        assert!(!a_to.exists() && !b_to.exists());

        perform_redo(redo_op).await.unwrap();
        assert!(
            a_to.exists() && b_to.exists(),
            "both renames must be redone"
        );
        assert!(!a_from.exists() && !b_from.exists());
    }

    #[tokio::test]
    async fn move_round_trip() {
        let dir = scratch_dir("move");
        let src_dir = dir.join("src");
        let dst_dir = dir.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src_file = src_dir.join("a.txt");
        let dst_file = dst_dir.join("a.txt");
        std::fs::write(&src_file, b"content").unwrap();
        std::fs::rename(&src_file, &dst_file).unwrap();
        assert!(dst_file.exists() && !src_file.exists());

        let pairs = vec![(src_file.clone(), dst_file.clone())];
        let redo_op = perform_undo(UndoOp::Move { pairs }).await.unwrap();
        assert!(
            src_file.exists() && !dst_file.exists(),
            "undo should move back to src"
        );

        perform_redo(redo_op).await.unwrap();
        assert!(
            dst_file.exists() && !src_file.exists(),
            "redo should move to dst again"
        );
    }

    #[tokio::test]
    async fn copy_round_trip() {
        let dir = scratch_dir("copy");
        let src_file = dir.join("a.txt");
        std::fs::write(&src_file, b"content").unwrap();
        let dest_dir = dir.join("dest");
        std::fs::create_dir_all(&dest_dir).unwrap();
        let created = dest_dir.join("a.txt");
        std::fs::copy(&src_file, &created).unwrap();
        assert!(src_file.exists() && created.exists());

        let op = UndoOp::Copy {
            sources: vec![src_file.clone()],
            dest: dest_dir.clone(),
            created: vec![created.clone()],
        };
        let redo_op = perform_undo(op).await.unwrap();
        assert!(
            src_file.exists(),
            "undo of a copy must never touch the source"
        );
        assert!(!created.exists(), "undo of a copy deletes only the copy");

        perform_redo(redo_op).await.unwrap();
        assert!(created.exists(), "redo re-creates the copy");
    }

    #[test]
    fn undo_stack_push_clears_redo() {
        let stack = UndoStack::new();
        stack.push(UndoOp::CreateFolder(PathBuf::from("/tmp/a")));
        stack.push_redo(UndoOp::CreateFolder(PathBuf::from("/tmp/b")));
        assert!(stack.can_redo());

        // A brand-new user action (push) must invalidate any pending redo -
        // otherwise "undo, do something else, redo" would resurrect a stale
        // branch of history.
        stack.push(UndoOp::CreateFolder(PathBuf::from("/tmp/c")));
        assert!(!stack.can_redo());
        assert!(stack.can_undo());
    }

    #[test]
    fn undo_stack_caps_at_max_size() {
        let stack = UndoStack::new();
        for i in 0..(MAX_STACK + 10) {
            stack.push(UndoOp::CreateFolder(PathBuf::from(format!("/tmp/{i}"))));
        }
        assert_eq!(stack.undo.borrow().len(), MAX_STACK);
        // Oldest entries should have been dropped, newest kept.
        let newest = stack.pop_undo().unwrap();
        match newest {
            UndoOp::CreateFolder(p) => {
                assert_eq!(p, PathBuf::from(format!("/tmp/{}", MAX_STACK + 9)))
            }
            _ => panic!("unexpected op"),
        }
    }

    #[tokio::test]
    async fn undo_created_ignores_missing_paths() {
        let dir = scratch_dir("created_missing");
        let gone = dir.join("gone.txt");
        let kept = dir.join("kept.txt");
        std::fs::write(&kept, b"x").unwrap();
        let op = UndoOp::Created(vec![
            CreatedItem::EmptyFile(gone),
            CreatedItem::EmptyFile(kept.clone()),
        ]);
        perform_undo(op).await.unwrap();
        assert!(!kept.exists());
    }

    #[tokio::test]
    async fn batch_undo_failure_returns_remaining() {
        let dir = scratch_dir("batch_partial");
        let (a, a2, b, b2) = (dir.join("a"), dir.join("a2"), dir.join("b"), dir.join("b2"));
        std::fs::write(&a2, b"a").unwrap();
        // b2 is missing, so undoing the second rename fails first (reverse
        // order) and the first rename must be handed back untouched.
        let batch = UndoOp::Batch(vec![
            UndoOp::Rename {
                from: a.clone(),
                to: a2.clone(),
            },
            UndoOp::Rename { from: b, to: b2 },
        ]);
        let err = perform_undo(batch).await.unwrap_err();
        assert!(err.completed.is_none());
        let Some(UndoOp::Batch(rem)) = err.remaining else {
            panic!("expected remaining batch");
        };
        assert_eq!(rem.len(), 2);
        assert!(a2.exists() && !a.exists());
    }
}
