use std::cell::RefCell;
use std::path::PathBuf;

use crate::core::indexer::ConfigFileEntry;

/// A single content-search hit: which file, which line, and a truncated
/// snippet of that line for display.
#[derive(Debug, Clone)]
pub struct ConfigMatch {
    pub path: PathBuf,
    pub line_number: usize,
    pub snippet: String,
}

const SNIPPET_MAX_LEN: usize = 120;

/// Persistent store of small config-like file contents for substring search,
/// backed by a small local sqlite database.
///
/// **Threading constraint**: identical to `FolderDb` (see `folder_db.rs`).
/// `rusqlite::Connection` is deliberately *not* treated like the rest of this
/// codebase's I/O — everywhere else, filesystem work is offloaded to
/// `crate::core::runtime::RUNTIME` (a tokio thread pool) and bridged back to
/// the GTK main thread via `async_channel`. `IndexDb` is a narrow, intentional
/// exception: its queries are small/local-file sqlite operations and must
/// always be called synchronously and directly from the GTK main thread.
/// Never move an `IndexDb`/`rusqlite::Connection` into a `RUNTIME.spawn(...)`
/// closure.
pub struct IndexDb {
    conn: RefCell<rusqlite::Connection>,
}

impl IndexDb {
    /// Opens (creating if needed) the default index database. Never panics:
    /// any failure (missing project dirs, unwritable disk, sqlite error) is
    /// surfaced as `Err` so callers can fall back gracefully via `.ok()`.
    pub fn open_default() -> rusqlite::Result<Self> {
        let proj_dirs = directories::ProjectDirs::from("io.github.scplegion", "", "FileManager")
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

        let db_path = data_dir.join("index.db");
        let conn = rusqlite::Connection::open(db_path)?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS config_content (
                path TEXT PRIMARY KEY,
                content TEXT NOT NULL
            )",
            [],
        )?;

        Ok(IndexDb {
            conn: RefCell::new(conn),
        })
    }

    /// Replaces the entire config-content table with `entries`, in a single
    /// transaction. Intended to run as a one-time cost per index rebuild.
    pub fn replace_all(&self, entries: &[ConfigFileEntry]) {
        let conn = self.conn.borrow();
        let tx = match conn.unchecked_transaction() {
            Ok(tx) => tx,
            Err(e) => {
                tracing::warn!("Failed to start index_db transaction: {}", e);
                return;
            }
        };

        if let Err(e) = tx.execute("DELETE FROM config_content", []) {
            tracing::warn!("Failed to clear config_content table: {}", e);
            return;
        }

        for entry in entries {
            let path_str = entry.path.to_string_lossy();
            if let Err(e) = tx.execute(
                "INSERT OR REPLACE INTO config_content (path, content) VALUES (?1, ?2)",
                rusqlite::params![path_str.as_ref(), entry.content],
            ) {
                tracing::warn!(
                    "Failed to insert config content for {:?}: {}",
                    entry.path,
                    e
                );
            }
        }

        if let Err(e) = tx.commit() {
            tracing::warn!("Failed to commit index_db transaction: {}", e);
        }
    }

    /// Case-insensitive substring search over stored config file content.
    /// Never panics on malformed rows - skips and continues.
    pub fn search_content(&self, query: &str, limit: usize) -> Vec<ConfigMatch> {
        let conn = self.conn.borrow();
        let mut stmt = match conn.prepare(
            "SELECT path, content FROM config_content \
             WHERE LOWER(content) LIKE '%' || LOWER(?1) || '%' LIMIT ?2",
        ) {
            Ok(stmt) => stmt,
            Err(e) => {
                tracing::warn!("Failed to prepare content search query: {}", e);
                return Vec::new();
            }
        };

        let rows = stmt.query_map(rusqlite::params![query, limit as i64], |row| {
            let path: String = row.get(0)?;
            let content: String = row.get(1)?;
            Ok((path, content))
        });

        let rows = match rows {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("Failed to run content search query: {}", e);
                return Vec::new();
            }
        };

        let query_lower = query.to_lowercase();
        let mut results = Vec::new();
        for row in rows {
            let (path, content) = match row {
                Ok(r) => r,
                Err(_) => continue,
            };

            let mut matched_line: Option<(usize, &str)> = None;
            for (idx, line) in content.split('\n').enumerate() {
                if line.to_lowercase().contains(&query_lower) {
                    matched_line = Some((idx + 1, line));
                    break;
                }
            }

            let (line_number, snippet_source) = match matched_line {
                Some((line_number, line)) => (line_number, line),
                // Fallback: match spans a newline or otherwise wasn't found
                // on a single line - use line 1 / start of content.
                None => (1, content.as_str()),
            };

            let snippet: String = if snippet_source.chars().count() > SNIPPET_MAX_LEN {
                snippet_source.chars().take(SNIPPET_MAX_LEN).collect()
            } else {
                snippet_source.to_string()
            };

            results.push(ConfigMatch {
                path: PathBuf::from(path),
                line_number,
                snippet,
            });
        }

        results
    }
}
