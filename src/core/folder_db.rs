use std::cell::RefCell;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Which column a folder's remembered sort applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    Size,
    Modified,
    Type,
}

impl SortColumn {
    pub fn as_str(self) -> &'static str {
        match self {
            SortColumn::Name => "name",
            SortColumn::Size => "size",
            SortColumn::Modified => "modified",
            SortColumn::Type => "type",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "name" => Some(SortColumn::Name),
            "size" => Some(SortColumn::Size),
            "modified" => Some(SortColumn::Modified),
            "type" => Some(SortColumn::Type),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FolderSortState {
    pub column: SortColumn,
    pub ascending: bool,
}

/// Which grouping (if any) a folder's view is broken into, remembered
/// per-folder just like `SortColumn`/`FolderSortState` above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    None,
    Date,
}

impl GroupBy {
    pub fn as_str(self) -> &'static str {
        match self {
            GroupBy::None => "none",
            GroupBy::Date => "date",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "none" => Some(GroupBy::None),
            "date" => Some(GroupBy::Date),
            _ => None,
        }
    }
}

/// Per-folder view state (currently just the remembered sort column/direction),
/// backed by a small local sqlite database.
///
/// **Threading constraint**: `rusqlite::Connection` is deliberately *not*
/// treated like the rest of this codebase's I/O. Everywhere else, filesystem
/// work is offloaded to `crate::core::runtime::RUNTIME` (a tokio thread pool)
/// and bridged back to the GTK main thread via `async_channel`, so the main
/// loop is never blocked. `FolderDb` is a narrow, intentional exception:
/// `get_sort`/`set_sort` are single indexed-row lookups/writes against a tiny
/// local sqlite file — sub-millisecond in practice — and are always called
/// synchronously and directly from the GTK main thread. Never move a
/// `FolderDb`/`rusqlite::Connection` into a `RUNTIME.spawn(...)` closure.
pub struct FolderDb {
    conn: RefCell<rusqlite::Connection>,
}

impl FolderDb {
    /// Opens (creating if needed) the default per-user folder-state database.
    /// Never panics: any failure (missing project dirs, unwritable disk,
    /// sqlite error) is surfaced as `Err` so callers can fall back to smart
    /// defaults via `.ok()`.
    pub fn open_default() -> rusqlite::Result<Self> {
        let proj_dirs = directories::ProjectDirs::from("io.github.scplegion", "", "Loom")
            .ok_or_else(|| {
                rusqlite::Error::InvalidPath(std::path::PathBuf::from(
                    "could not determine project data directory",
                ))
            })?;

        let data_dir = proj_dirs.data_dir();
        std::fs::create_dir_all(data_dir).map_err(|e| {
            rusqlite::Error::InvalidPath(std::path::PathBuf::from(format!(
                "failed to create data directory {:?}: {}",
                data_dir, e
            )))
        })?;

        let db_path = data_dir.join("folder_state.db");
        let conn = rusqlite::Connection::open(db_path)?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS folder_view_state (
                path TEXT PRIMARY KEY,
                sort_column TEXT NOT NULL,
                sort_ascending INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            )",
            [],
        )?;

        // Added after the table already shipped in an earlier session's
        // feature work, so a pre-existing `folder_state.db` on disk may
        // still have the old schema (no `group_by` column) - "CREATE TABLE
        // IF NOT EXISTS" above is a no-op against such a table, so the new
        // column has to be added explicitly here. This fails harmlessly
        // with a "duplicate column name" error on every run after the
        // first time it succeeds (once the column exists, re-adding it is
        // always an error, never a no-op) - that's expected steady-state
        // behavior, not a real failure, so the `Result` is deliberately
        // discarded rather than logged or propagated.
        let _ = conn.execute("ALTER TABLE folder_view_state ADD COLUMN group_by TEXT", []);

        Ok(FolderDb {
            conn: RefCell::new(conn),
        })
    }

    pub fn get_sort(&self, folder: &Path) -> Option<FolderSortState> {
        let conn = self.conn.borrow();
        let path_str = folder.to_string_lossy();
        let result = conn.query_row(
            "SELECT sort_column, sort_ascending FROM folder_view_state WHERE path = ?1",
            [path_str.as_ref()],
            |row| {
                let column: String = row.get(0)?;
                let ascending: i64 = row.get(1)?;
                Ok((column, ascending))
            },
        );

        match result {
            Ok((column, ascending)) => {
                SortColumn::from_str(&column).map(|column| FolderSortState {
                    column,
                    ascending: ascending != 0,
                })
            }
            Err(_) => None,
        }
    }

    /// Persists the remembered sort for `folder`.
    ///
    /// Uses an `INSERT ... ON CONFLICT(path) DO UPDATE` (upsert) rather than
    /// `INSERT OR REPLACE`: `INSERT OR REPLACE` deletes-then-reinserts the
    /// whole row, which would silently reset `group_by` back to `NULL` (i.e.
    /// "no grouping") every time the sort changes, clobbering whatever
    /// `set_group_by` had previously written for this folder. The
    /// `DO UPDATE SET` clause here only touches `sort_column`,
    /// `sort_ascending`, and `updated_at` - `group_by` is intentionally
    /// absent from both the insert column list and the update clause, so an
    /// existing row's `group_by` is left completely untouched. On a genuine
    /// first insert for a folder (no prior row at all), `group_by` simply
    /// takes its column default of `NULL`, which `get_group_by` already
    /// treats as "no grouping" - exactly the right bootstrap state.
    pub fn set_sort(&self, folder: &Path, state: FolderSortState) {
        let conn = self.conn.borrow();
        let path_str = folder.to_string_lossy();
        let updated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        if let Err(e) = conn.execute(
            "INSERT INTO folder_view_state (path, sort_column, sort_ascending, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET
                 sort_column = excluded.sort_column,
                 sort_ascending = excluded.sort_ascending,
                 updated_at = excluded.updated_at",
            rusqlite::params![
                path_str.as_ref(),
                state.column.as_str(),
                state.ascending as i64,
                updated_at,
            ],
        ) {
            tracing::warn!(
                "Failed to persist folder sort state for {:?}: {}",
                folder,
                e
            );
        }
    }

    /// Reads the remembered grouping for `folder`. Returns `None` (meaning:
    /// caller should treat this as `GroupBy::None`, the default) uniformly
    /// for a missing row, a `NULL` `group_by` column (folder has a
    /// remembered sort but no remembered grouping), and an unrecognized
    /// string - never panics or errors out to the caller.
    pub fn get_group_by(&self, folder: &Path) -> Option<GroupBy> {
        let conn = self.conn.borrow();
        let path_str = folder.to_string_lossy();
        let result = conn.query_row(
            "SELECT group_by FROM folder_view_state WHERE path = ?1",
            [path_str.as_ref()],
            |row| row.get::<_, Option<String>>(0),
        );

        match result {
            Ok(Some(group_by)) => GroupBy::from_str(&group_by),
            Ok(None) => None,
            Err(_) => None,
        }
    }

    /// Persists the remembered grouping for `folder`.
    ///
    /// Mirrors `set_sort`'s upsert shape for the same non-clobbering reason,
    /// in the opposite direction: the `DO UPDATE SET` clause here only
    /// touches `group_by` and `updated_at`, so an existing row's
    /// `sort_column`/`sort_ascending` (written by `set_sort`) survive
    /// untouched. On a genuine first insert for a folder (no prior row),
    /// `sort_column`/`sort_ascending` are seeded with `'name'`/`1`
    /// (ascending) - the same "folders first, natural-order name ascending"
    /// smart default `apply_sort_for_current_dir` falls back to when nothing
    /// is remembered - so a subsequent `get_sort` sees a sensible value
    /// rather than a made-up placeholder.
    pub fn set_group_by(&self, folder: &Path, group_by: GroupBy) {
        let conn = self.conn.borrow();
        let path_str = folder.to_string_lossy();
        let updated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        if let Err(e) = conn.execute(
            "INSERT INTO folder_view_state (path, group_by, sort_column, sort_ascending, updated_at)
             VALUES (?1, ?2, 'name', 1, ?3)
             ON CONFLICT(path) DO UPDATE SET
                 group_by = excluded.group_by,
                 updated_at = excluded.updated_at",
            rusqlite::params![path_str.as_ref(), group_by.as_str(), updated_at],
        ) {
            tracing::warn!("Failed to persist folder group-by state for {:?}: {}", folder, e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_column_string_roundtrips() {
        for col in [
            SortColumn::Name,
            SortColumn::Size,
            SortColumn::Modified,
            SortColumn::Type,
        ] {
            assert_eq!(SortColumn::from_str(col.as_str()), Some(col));
        }
        assert_eq!(SortColumn::Type.as_str(), "type");
        assert_eq!(SortColumn::from_str("bogus"), None);
    }
}
