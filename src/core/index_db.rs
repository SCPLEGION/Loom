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

        let db_path = data_dir.join("index.db");
        Self::open_at(&db_path)
    }

    /// Opens the index at an explicit path - the testable seam behind
    /// `open_default`, so tests can exercise the chunked replace against a
    /// scratch file instead of the user's real database.
    pub fn open_at(db_path: &std::path::Path) -> rusqlite::Result<Self> {
        let conn = rusqlite::Connection::open(db_path)?;
        // `content_lower` is stored rather than computed per row at query
        // time: `search_content`'s scan used to call `LOWER(content)` on
        // every row of every search, re-lowercasing the entire corpus on
        // each keystroke.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS config_content (
                path TEXT PRIMARY KEY,
                content TEXT NOT NULL,
                content_lower TEXT NOT NULL DEFAULT ''
            )",
            [],
        )?;
        // Databases written before `content_lower` existed lack the column;
        // adding it is the whole migration, since the table is rebuilt from
        // scratch on the next index build anyway. An error here means the
        // column is already present.
        let _ = conn.execute(
            "ALTER TABLE config_content ADD COLUMN content_lower TEXT NOT NULL DEFAULT ''",
            [],
        );

        Ok(IndexDb {
            conn: RefCell::new(conn),
        })
    }

    /// Starts a full replace of the config-content table by clearing it.
    ///
    /// The replace is deliberately split into `begin_replace` /
    /// `insert_chunk` / `finish_replace` rather than the single
    /// `replace_all` transaction this used to be: the caller
    /// (`AppState::replace_config_content`) drives it a few hundred rows per
    /// main-loop turn, because writing tens of thousands of rows of file
    /// content in one go froze the UI for seconds. Each chunk commits on its
    /// own, so an interrupted replace leaves a partially-populated corpus
    /// rather than a corrupt one - acceptable for a derived search index
    /// that the next build replaces wholesale.
    pub fn begin_replace(&self) -> rusqlite::Result<()> {
        self.conn
            .borrow()
            .execute("DELETE FROM config_content", [])?;
        Ok(())
    }

    /// Writes one chunk of config-file contents, in a single transaction.
    pub fn insert_chunk(&self, entries: &[ConfigFileEntry]) -> rusqlite::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let conn = self.conn.borrow();
        let tx = conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO config_content (path, content, content_lower) \
                 VALUES (?1, ?2, ?3)",
            )?;
            for entry in entries {
                let path_str = entry.path.to_string_lossy();
                if let Err(e) = stmt.execute(rusqlite::params![
                    path_str.as_ref(),
                    entry.content,
                    entry.content.to_lowercase()
                ]) {
                    tracing::warn!(
                        "Failed to insert config content for {:?}: {}",
                        entry.path,
                        e
                    );
                }
            }
        }
        tx.commit()
    }

    /// Ends a chunked replace, reclaiming disk space if the file has become
    /// mostly free pages.
    ///
    /// `begin_replace`'s `DELETE` frees pages inside the database file but
    /// never shrinks the file itself, so a database written before the
    /// corpus was capped stays as large as the largest corpus ever indexed -
    /// measured at 405 MB of file holding 34 MB of live rows on a real home
    /// directory. A `VACUUM` is a full rewrite, so it's gated on the file
    /// actually being bloated: with the corpus now bounded this fires once,
    /// on the first run after the upgrade, and then never again.
    ///
    /// Deliberately here rather than in `begin_replace`: at this point the
    /// new corpus is already written, so the rewrite is over the final,
    /// small dataset instead of a mix of live and about-to-be-inserted rows.
    pub fn finish_replace(&self) -> rusqlite::Result<()> {
        let conn = self.conn.borrow();
        let free: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let total: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        if total > 0 && free > 2_000 && free * 4 > total {
            tracing::info!(
                "Compacting the content index: {} of {} pages are free",
                free,
                total
            );
            conn.execute_batch("VACUUM")?;
        }
        Ok(())
    }

    /// Case-insensitive substring search over stored config file content.
    /// Never panics on malformed rows - skips and continues.
    pub fn search_content(&self, query: &str, limit: usize) -> Vec<ConfigMatch> {
        let conn = self.conn.borrow();
        let mut stmt = match conn.prepare_cached(
            "SELECT path, content FROM config_content \
             WHERE instr(content_lower, ?1) > 0 LIMIT ?2",
        ) {
            Ok(stmt) => stmt,
            Err(e) => {
                tracing::warn!("Failed to prepare content search query: {}", e);
                return Vec::new();
            }
        };

        // Lowercased here, not by `LOWER(?1)` in SQL, to match the stored
        // `content_lower` column - the comparison has to have both sides
        // normalized the same way.
        let query_lower = query.to_lowercase();

        let rows = stmt.query_map(rusqlite::params![query_lower, limit as i64], |row| {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_wildcards_in_the_query_are_literal() {
        let path =
            std::env::temp_dir().join(format!("loom_index_db_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = IndexDb::open_at(&path).unwrap();
        db.insert_chunk(&[
            ConfigFileEntry {
                path: PathBuf::from("/a"),
                content: "value 1000".to_string(),
            },
            ConfigFileEntry {
                path: PathBuf::from("/b"),
                content: "value 100% done".to_string(),
            },
        ])
        .unwrap();
        let hits = db.search_content("100%", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, PathBuf::from("/b"));
        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
