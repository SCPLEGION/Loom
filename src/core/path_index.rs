use std::path::{Path, PathBuf};
use std::sync::Mutex;

// Pure data layer, no GTK/glib imports: same layering discipline as
// fs_model.rs / indexer.rs.

/// How many rows one `insert_batch` transaction carries. Sized so a full
/// home-directory walk streams through a few thousand strings at a time
/// instead of materializing the whole tree in memory first, which is the
/// entire reason this module exists.
pub const INSERT_BATCH_SIZE: usize = 4096;

/// Persistent index of every path under the configured index roots, backing
/// Quick Open's fuzzy path search.
///
/// This used to be a `Vec<IndexedPath>` held in memory *per tab*, where each
/// entry stored the same text twice (a `PathBuf` and a `String`), and every
/// directory change deep-copied the whole vector. On a real home directory
/// that was hundreds of megabytes resident, transiently doubled on every
/// navigation, and the replaced copy was then freed on the GTK main thread.
/// Keeping it on disk instead makes the resident cost a bounded SQLite page
/// cache and turns "refresh one folder" into two statements against an
/// indexed column.
///
/// **Threading**: unlike `FolderDb`/`IndexDb` - which are small, per-folder
/// lookups and stay synchronous on the GTK main thread, see their doc
/// comments and `CLAUDE.md` - this one is a deliberate exception. Its
/// queries scan a table with a million-plus rows, which is exactly the kind
/// of main-thread stall this app is meant not to have. Every method here is
/// synchronous and blocking and must be called from
/// `tokio::task::spawn_blocking` (via `crate::core::runtime::RUNTIME`), with
/// results bridged back through `async_channel` like all other I/O. The
/// `Mutex` makes `Arc<PathIndexDb>` `Send + Sync` so it can cross into those
/// tasks; `rusqlite::Connection` is `Send` but not `Sync` on its own.
pub struct PathIndexDb {
    conn: Mutex<rusqlite::Connection>,
}

impl PathIndexDb {
    /// Opens (creating if needed) the default path index. Never panics: any
    /// failure is returned as `Err` so callers can fall back via `.ok()` and
    /// simply run without path search, matching `FolderDb`/`IndexDb`.
    ///
    /// Lives in the XDG *cache* directory, not the data directory: it is a
    /// derived index that can be rebuilt from the filesystem at any time, so
    /// it is safe (and correct) for a cache cleaner to delete it. That also
    /// keeps it in a separate file from `IndexDb`'s `index.db`, which is
    /// still driven from the main thread - two connections to one file would
    /// have them blocking each other.
    pub fn open_default() -> rusqlite::Result<Self> {
        let proj_dirs = directories::ProjectDirs::from("io.github.scplegion", "", "Loom")
            .ok_or_else(|| {
                rusqlite::Error::InvalidPath(PathBuf::from(
                    "could not determine project cache directory",
                ))
            })?;

        let cache_dir = proj_dirs.cache_dir();
        std::fs::create_dir_all(cache_dir).map_err(|e| {
            rusqlite::Error::InvalidPath(PathBuf::from(format!(
                "failed to create cache directory {:?}: {}",
                cache_dir, e
            )))
        })?;

        Self::open_at(&cache_dir.join("paths.db"))
    }

    /// Opens the index at an explicit path - the testable seam behind
    /// `open_default`, and what the unit tests below use against a scratch
    /// file instead of the user's real cache.
    pub fn open_at(db_path: &Path) -> rusqlite::Result<Self> {
        let conn = rusqlite::Connection::open(db_path)?;

        // WAL + NORMAL so the bulk rebuild isn't fsync-bound, and a bounded
        // page cache so SQLite's own buffering can't quietly become the
        // memory problem this module was written to remove.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "cache_size", -8_000i64)?;

        conn.execute(
            "CREATE TABLE IF NOT EXISTS paths (
                path TEXT PRIMARY KEY,
                name_lower TEXT NOT NULL,
                path_lower TEXT NOT NULL,
                parent TEXT NOT NULL
            )",
            [],
        )?;
        // The only index that earns its keep: `replace_dir` below rewrites
        // exactly one directory's rows on every navigation, and without this
        // that `DELETE ... WHERE parent = ?` is a full table scan.
        conn.execute(
            "CREATE INDEX IF NOT EXISTS paths_parent ON paths(parent)",
            [],
        )?;

        Ok(PathIndexDb {
            conn: Mutex::new(conn),
        })
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, rusqlite::Connection> {
        // A panic while holding this lock would poison it; recovering the
        // inner connection is strictly better than making every later search
        // panic too - the worst case is one inconsistent rebuild, and the
        // next rebuild replaces the table wholesale anyway.
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Empties the table ahead of a full rebuild. Searches run against a
    /// partially-filled index while the rebuild streams in, which is a
    /// better failure mode than the old in-memory index's "nothing at all
    /// until the entire walk finishes".
    pub fn begin_rebuild(&self) -> rusqlite::Result<()> {
        self.locked().execute("DELETE FROM paths", [])?;
        Ok(())
    }

    /// Inserts one batch of paths in a single transaction. Called
    /// repeatedly by the indexer walk - see `INSERT_BATCH_SIZE`.
    pub fn insert_batch(&self, paths: &[PathBuf]) -> rusqlite::Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let conn = self.locked();
        let tx = conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO paths (path, name_lower, path_lower, parent) \
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for path in paths {
                let row = PathRow::new(path);
                stmt.execute(rusqlite::params![
                    row.path,
                    row.name_lower,
                    row.path_lower,
                    row.parent
                ])?;
            }
        }
        tx.commit()
    }

    /// Replaces exactly one directory's entries - the incremental update
    /// `app_state::reload` performs whenever a folder's contents change.
    ///
    /// This is the operation the old in-memory index got badly wrong: it
    /// filtered and deep-cloned the *entire* path list to drop one folder's
    /// worth of entries. Here it is an indexed `DELETE` plus one insert of
    /// however many files that single folder holds.
    pub fn replace_dir(&self, dir: &Path, paths: &[PathBuf]) -> rusqlite::Result<()> {
        let conn = self.locked();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM paths WHERE parent = ?1",
            [dir.to_string_lossy().as_ref()],
        )?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO paths (path, name_lower, path_lower, parent) \
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for path in paths {
                let row = PathRow::new(path);
                stmt.execute(rusqlite::params![
                    row.path,
                    row.name_lower,
                    row.path_lower,
                    row.parent
                ])?;
            }
        }
        tx.commit()
    }

    /// Narrows the index down to at most `limit` plausible candidates for
    /// `query`, cheaply, in SQL - the caller then scores and ranks them with
    /// nucleo exactly as before (see `AppState::search_quick_open`).
    ///
    /// Correctness rests on one property: for each whitespace-separated atom
    /// of the query, a `%f%o%o%`-style `LIKE` pattern matches every string
    /// that contains those characters *as a subsequence*, which is a strict
    /// superset of what nucleo's fuzzy matcher can score. So this can return
    /// rows nucleo will reject, but never drops a row nucleo would have
    /// matched - the ranking stays exactly as good as it was, only the
    /// number of strings nucleo has to look at shrinks.
    ///
    /// Rows whose *basename* matches sort first (what a user typing a file
    /// name almost always wants), then shorter paths, so the `limit` cut
    /// falls on the least interesting candidates.
    pub fn search_candidates(&self, query: &str, limit: usize) -> Vec<String> {
        let patterns = subsequence_patterns(query);
        if patterns.is_empty() {
            return Vec::new();
        }

        let where_clause = patterns
            .iter()
            .enumerate()
            .map(|(i, _)| format!("path_lower LIKE ?{} ESCAPE '\\'", i + 1))
            .collect::<Vec<_>>()
            .join(" AND ");
        let name_param = patterns.len() + 1;
        let limit_param = patterns.len() + 2;
        let sql = format!(
            "SELECT path FROM paths WHERE {where_clause} \
             ORDER BY (CASE WHEN name_lower LIKE ?{name_param} ESCAPE '\\' THEN 0 ELSE 1 END), \
             length(path) ASC LIMIT ?{limit_param}"
        );

        let mut params: Vec<Box<dyn rusqlite::ToSql>> = patterns
            .iter()
            .map(|p| Box::new(p.clone()) as Box<dyn rusqlite::ToSql>)
            .collect();
        // Basename bonus keyed off the first atom only - a second atom is
        // usually a directory-name filter, not part of the file name.
        params.push(Box::new(patterns[0].clone()));
        params.push(Box::new(limit as i64));

        let conn = self.locked();
        let mut stmt = match conn.prepare_cached(&sql) {
            Ok(stmt) => stmt,
            Err(e) => {
                tracing::warn!("Failed to prepare path candidate query: {}", e);
                return Vec::new();
            }
        };
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            row.get::<_, String>(0)
        });
        match rows {
            Ok(rows) => rows.filter_map(Result::ok).collect(),
            Err(e) => {
                tracing::warn!("Failed to run path candidate query: {}", e);
                Vec::new()
            }
        }
    }

    /// Number of indexed paths - used for the post-rebuild log line, and by
    /// the tests below.
    pub fn count(&self) -> u64 {
        self.locked()
            .query_row("SELECT COUNT(*) FROM paths", [], |row| row.get::<_, i64>(0))
            .map(|n| n.max(0) as u64)
            .unwrap_or(0)
    }
}

/// The four column values one indexed path expands into.
struct PathRow {
    path: String,
    name_lower: String,
    path_lower: String,
    parent: String,
}

impl PathRow {
    fn new(path: &Path) -> Self {
        let path_str = path.to_string_lossy().into_owned();
        let name_lower = path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let parent = path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        PathRow {
            path_lower: path_str.to_lowercase(),
            path: path_str,
            name_lower,
            parent,
        }
    }
}

/// Turns a Quick Open query into one `LIKE` subsequence pattern per
/// whitespace-separated atom, mirroring how nucleo treats a multi-word
/// query (every atom must match, order between atoms irrelevant - hence one
/// pattern each rather than a single combined one, which would wrongly
/// demand the atoms appear in the typed order).
///
/// nucleo's own pattern syntax is honored only to the extent needed to stay
/// a superset: leading `^`/`'` and trailing `$` anchors are stripped (an
/// anchored match is still a subsequence match), and a negated `!atom` is
/// dropped entirely rather than turned into a requirement it would invert.
/// Returns empty for a query with nothing left to constrain on, which
/// callers treat as "no candidates".
fn subsequence_patterns(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter(|atom| !atom.starts_with('!'))
        .filter_map(|atom| {
            let atom = atom.trim_start_matches(['^', '\'']).trim_end_matches('$');
            if atom.is_empty() {
                return None;
            }
            let mut pattern = String::with_capacity(atom.len() * 3 + 1);
            pattern.push('%');
            for ch in atom.to_lowercase().chars() {
                if matches!(ch, '%' | '_' | '\\') {
                    pattern.push('\\');
                }
                pattern.push(ch);
                pattern.push('%');
            }
            Some(pattern)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_db(tag: &str) -> (PathIndexDb, PathBuf) {
        let path =
            std::env::temp_dir().join(format!("loom_path_index_{}_{}.db", tag, std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = PathIndexDb::open_at(&path).unwrap();
        (db, path)
    }

    fn cleanup(path: &Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn subsequence_patterns_match_the_way_a_fuzzy_matcher_would() {
        assert_eq!(subsequence_patterns("foo"), vec!["%f%o%o%".to_string()]);
        // One pattern per atom, so "src main" also matches "main/src" -
        // matching nucleo, which doesn't require atoms in the typed order.
        assert_eq!(subsequence_patterns("ab cd").len(), 2);
        // LIKE wildcards in the query are literal characters, not wildcards.
        assert_eq!(subsequence_patterns("a%b"), vec!["%a%\\%%b%".to_string()]);
        // Negated atoms constrain nothing rather than being inverted.
        assert!(subsequence_patterns("!skip").is_empty());
        assert!(subsequence_patterns("   ").is_empty());
    }

    #[test]
    fn search_candidates_is_a_superset_of_fuzzy_matches_and_prefers_basename_hits() {
        let (db, db_path) = scratch_db("search");
        db.insert_batch(&[
            PathBuf::from("/home/u/projects/report.txt"),
            PathBuf::from("/home/u/r/e/p/o/r/t/deeply/nested/other.md"),
            PathBuf::from("/home/u/unrelated.bin"),
        ])
        .unwrap();

        let hits = db.search_candidates("report", 10);
        assert!(
            hits.contains(&"/home/u/projects/report.txt".to_string()),
            "a direct basename match must be found: {hits:?}"
        );
        assert!(
            !hits.contains(&"/home/u/unrelated.bin".to_string()),
            "a path without the characters as a subsequence must be excluded: {hits:?}"
        );
        // Both remaining paths contain r-e-p-o-r-t as a subsequence, but the
        // one whose *file name* matches has to come first or the LIMIT would
        // cut exactly the row the user meant.
        assert_eq!(hits.first().unwrap(), "/home/u/projects/report.txt");

        assert!(db.search_candidates("", 10).is_empty());
        cleanup(&db_path);
    }

    #[test]
    fn replace_dir_only_touches_that_one_directory() {
        let (db, db_path) = scratch_db("replace");
        db.insert_batch(&[
            PathBuf::from("/a/one.txt"),
            PathBuf::from("/a/two.txt"),
            PathBuf::from("/b/three.txt"),
        ])
        .unwrap();
        assert_eq!(db.count(), 3);

        db.replace_dir(
            Path::new("/a"),
            &[PathBuf::from("/a/one.txt"), PathBuf::from("/a/new.txt")],
        )
        .unwrap();

        assert_eq!(db.count(), 3);
        let all = db.search_candidates("txt", 10);
        assert!(all.contains(&"/a/new.txt".to_string()));
        assert!(
            !all.contains(&"/a/two.txt".to_string()),
            "the entry that disappeared from /a must be gone"
        );
        assert!(
            all.contains(&"/b/three.txt".to_string()),
            "a sibling directory must be untouched"
        );
        cleanup(&db_path);
    }

    #[test]
    fn begin_rebuild_empties_the_table() {
        let (db, db_path) = scratch_db("rebuild");
        db.insert_batch(&[PathBuf::from("/a/one.txt")]).unwrap();
        assert_eq!(db.count(), 1);
        db.begin_rebuild().unwrap();
        assert_eq!(db.count(), 0);
        cleanup(&db_path);
    }
}
