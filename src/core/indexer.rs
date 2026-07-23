use std::path::PathBuf;

// Pure data/background-work layer, no GTK/glib imports: same layering
// discipline as fs_model.rs / file_ops.rs so this module is reusable from any
// future view and safe to call from tokio tasks.

/// A single indexed filesystem entry (file or directory), with its display
/// string precomputed once at build time so repeated fuzzy-match calls don't
/// pay for a lossy UTF-8 conversion on every search.
#[derive(Debug, Clone)]
pub struct IndexedPath {
    pub path: PathBuf,
    pub display: String,
}

impl AsRef<str> for IndexedPath {
    fn as_ref(&self) -> &str {
        &self.display
    }
}

/// A small config-like file whose full text content was small enough to read
/// and keep in the content-search index.
#[derive(Debug, Clone)]
pub struct ConfigFileEntry {
    pub path: PathBuf,
    pub content: String,
}

/// Result of a full index build: the flat path list (for fuzzy quick-open)
/// plus the subset of small config-like files with their content (for
/// content search).
#[derive(Debug, Clone, Default)]
pub struct BuildResult {
    pub paths: Vec<IndexedPath>,
    pub config_files: Vec<ConfigFileEntry>,
}

/// Walks `roots` in the background (off the GTK main thread) and builds a
/// flat index of every path plus the content of small config-like files.
pub async fn build_index(
    roots: Vec<PathBuf>,
    config_extensions: Vec<String>,
    max_config_bytes: u64,
) -> BuildResult {
    match tokio::task::spawn_blocking(move || {
        build_index_blocking(roots, config_extensions, max_config_bytes)
    })
    .await
    {
        Ok(result) => result,
        Err(e) => {
            // The blocking closure panicked (or the task was cancelled).
            // Never let that unwind into the caller / abort the whole GTK
            // app - log and hand back an empty result so this behaves like
            // "the index build failed" rather than a crash.
            tracing::error!("build_index background task failed: {}", e);
            BuildResult::default()
        }
    }
}

fn build_index_blocking(
    roots: Vec<PathBuf>,
    config_extensions: Vec<String>,
    max_config_bytes: u64,
) -> BuildResult {
    let config_extensions: Vec<String> = config_extensions
        .iter()
        .map(|e| e.to_lowercase())
        .collect();

    let mut result = BuildResult::default();
    // Iterative work-stack walk (not recursion) so a deep home directory
    // tree can't blow the stack.
    let mut work_stack: Vec<PathBuf> = roots;

    while let Some(dir) = work_stack.pop() {
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                // Permission denied, deleted mid-walk, etc: skip this
                // subdirectory and keep going, never abort the whole build.
                tracing::debug!("Failed to read directory {:?}: {}", dir, e);
                continue;
            }
        };

        for entry in read_dir {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    tracing::debug!("Failed to read directory entry in {:?}: {}", dir, e);
                    continue;
                }
            };

            // Symlinks are detected via file_type() (which does NOT follow
            // the link) and skipped entirely - both to avoid infinite loops
            // from cyclic symlinks and to keep the index scope sane.
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(e) => {
                    tracing::debug!("Failed to get file type for {:?}: {}", entry.path(), e);
                    continue;
                }
            };
            if file_type.is_symlink() {
                continue;
            }

            let metadata = match entry.metadata() {
                Ok(m) => m,
                Err(e) => {
                    tracing::debug!("Failed to get metadata for {:?}: {}", entry.path(), e);
                    continue;
                }
            };

            let path = entry.path();
            let is_dir = metadata.is_dir();
            let display = path.to_string_lossy().into_owned();

            result.paths.push(IndexedPath {
                path: path.clone(),
                display,
            });

            if is_dir {
                work_stack.push(path);
                continue;
            }

            let ext_matches = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .map(|e| config_extensions.contains(&e))
                .unwrap_or(false);

            if ext_matches && metadata.len() <= max_config_bytes {
                match std::fs::read_to_string(&path) {
                    Ok(content) => {
                        result.config_files.push(ConfigFileEntry { path, content });
                    }
                    Err(_) => {
                        // Binary/invalid-utf8/permission-denied: skip this
                        // file silently, don't abort the walk.
                    }
                }
            }
        }
    }

    result
}
