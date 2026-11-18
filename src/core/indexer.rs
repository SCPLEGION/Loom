use std::path::PathBuf;
use std::sync::Arc;

use crate::core::path_index::{INSERT_BATCH_SIZE, PathIndexDb};

// Pure data/background-work layer, no GTK/glib imports: same layering
// discipline as fs_model.rs / file_ops.rs so this module is reusable from any
// future view and safe to call from tokio tasks.

/// A small config-like file whose full text content was small enough to read
/// and keep in the content-search index.
#[derive(Debug, Clone)]
pub struct ConfigFileEntry {
    pub path: PathBuf,
    pub content: String,
}

/// Everything a full index build produces that isn't streamed straight to
/// disk. The path list deliberately isn't here: it goes to `PathIndexDb` in
/// batches as the walk runs (see `build_index_blocking`'s `on_paths`), so a
/// million-path home directory never exists in memory all at once.
#[derive(Debug, Clone, Default)]
pub struct BuildResult {
    pub config_files: Vec<ConfigFileEntry>,
    pub path_count: u64,
    /// True when the walk stopped early because `IndexOptions::max_paths`
    /// was reached - surfaced so the caller can say so rather than silently
    /// presenting a partial index as complete.
    pub truncated: bool,
}

/// Bounds and filters for one index build, derived from `Settings`.
#[derive(Debug, Clone)]
pub struct IndexOptions {
    /// Lowercased on construction so the per-entry comparison doesn't have
    /// to normalize both sides.
    pub config_extensions: Vec<String>,
    pub max_config_bytes: u64,
    pub exclude_names: Vec<String>,
    pub max_paths: u64,
    pub max_config_files: usize,
    pub max_config_total_bytes: u64,
}

impl IndexOptions {
    pub fn from_settings(settings: &crate::core::config::Settings) -> Self {
        IndexOptions {
            config_extensions: settings
                .index_config_extensions
                .iter()
                .map(|e| e.to_lowercase())
                .collect(),
            max_config_bytes: settings.index_max_config_bytes,
            exclude_names: settings.index_exclude_names.clone(),
            max_paths: settings.index_max_paths,
            max_config_files: settings.index_max_config_files,
            max_config_total_bytes: settings.index_max_config_total_bytes,
        }
    }
}

/// Walks `roots` in the background (off the GTK main thread), streaming every
/// path into `path_index` in batches and returning the small config files
/// whose content goes into the separate content index.
pub async fn build_index(
    roots: Vec<PathBuf>,
    options: IndexOptions,
    path_index: Option<Arc<PathIndexDb>>,
) -> BuildResult {
    match tokio::task::spawn_blocking(move || {
        if let Some(db) = &path_index
            && let Err(e) = db.begin_rebuild()
        {
            tracing::warn!("Failed to clear the path index before rebuild: {}", e);
        }
        let result = build_index_blocking(roots, &options, |batch| {
            if let Some(db) = &path_index
                && let Err(e) = db.insert_batch(&batch)
            {
                tracing::warn!("Failed to write a path index batch: {}", e);
            }
        });
        // What actually landed on disk, logged from inside the blocking task
        // where the COUNT is free to run.
        //
        // Deliberately *not* asserted equal to `result.path_count`: the two
        // legitimately differ in both directions. `AppState::reload` patches
        // the open directory's rows concurrently with this walk, which can
        // add rows the walk hasn't reached yet (stored > walked) or
        // `INSERT OR REPLACE` over ones it already wrote (stored < walked).
        // Comparing them produced a warning on every single startup.
        if let Some(db) = &path_index {
            tracing::debug!(
                "Path index holds {} rows after a walk of {} paths",
                db.count(),
                result.path_count
            );
        }
        result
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

/// The walk itself. `on_paths` receives every indexed path in batches of
/// `INSERT_BATCH_SIZE` (plus a final short one) - taking a sink rather than
/// returning a `Vec` is what keeps peak memory at one batch instead of the
/// whole tree, and it keeps this function testable without a database.
fn build_index_blocking(
    roots: Vec<PathBuf>,
    options: &IndexOptions,
    mut on_paths: impl FnMut(Vec<PathBuf>),
) -> BuildResult {
    let mut result = BuildResult::default();
    let mut batch: Vec<PathBuf> = Vec::with_capacity(INSERT_BATCH_SIZE);
    let mut config_bytes_used: u64 = 0;
    // Iterative work-stack walk (not recursion) so a deep home directory
    // tree can't blow the stack.
    let mut work_stack: Vec<PathBuf> = roots;

    'walk: while let Some(dir) = work_stack.pop() {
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

            if result.path_count >= options.max_paths {
                result.truncated = true;
                break 'walk;
            }

            // `entry.metadata()` is a real `fstatat()` syscall; `file_type()`
            // above (already fetched, for the symlink check) is normally
            // served straight from readdir's own d_type on Linux with no
            // extra syscall. Measured with `bench_build_index_against_home`
            // below against this machine's real ~1.4M file home directory:
            // unconditionally calling `.metadata()` for every entry (as
            // this used to) meant paying that syscall ~1.35M times to
            // answer `is_dir()` (which `file_type` already answers for
            // free) even though the *only* other thing `metadata` is ever
            // used for - `.len()` for the config-content index - applies to
            // under 4% of entries. Deferring the call to only that <4%
            // measured 3.5x faster: 7.13s -> 2.04s (195,754 -> 684,566
            // paths/sec) on the same real directory, same machine.
            let path = entry.path();
            let is_dir = file_type.is_dir();

            result.path_count += 1;
            batch.push(path.clone());
            if batch.len() >= INSERT_BATCH_SIZE {
                on_paths(std::mem::take(&mut batch));
                batch.reserve(INSERT_BATCH_SIZE);
            }

            if is_dir {
                // Don't descend into hidden directories: on a real home
                // directory these are almost entirely package-manager/app
                // caches (`.cargo`, `.rustup`, `.npm`, `.cache`,
                // `.local/share/Steam`, ...) whose subtrees can outnumber
                // every other file in the home directory combined. Indexing
                // all of `~` with no exclusion measured 1.68M paths / 58k
                // config files read fully into memory on a real dev machine
                // - enough to lag the UI and eventually get the process
                // OOM-killed. The directory entry itself is still indexed
                // above (so e.g. `.config` is still quick-open-able by
                // name), just not walked into. `exclude_names` extends the
                // same treatment to the *non*-hidden equivalents
                // (`node_modules`, `target`, ...) - see
                // `Settings::index_exclude_names`.
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let skip = name.starts_with('.')
                    || options
                        .exclude_names
                        .iter()
                        .any(|excluded| excluded == name.as_ref());
                if !skip {
                    work_stack.push(path);
                }
                continue;
            }

            let ext_matches = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .map(|e| options.config_extensions.contains(&e))
                .unwrap_or(false);

            if !ext_matches
                || result.config_files.len() >= options.max_config_files
                || config_bytes_used >= options.max_config_total_bytes
            {
                continue;
            }

            let fits_size_budget = match entry.metadata() {
                Ok(m) => m.len() <= options.max_config_bytes,
                Err(e) => {
                    tracing::debug!("Failed to get metadata for {:?}: {}", path, e);
                    continue;
                }
            };
            if fits_size_budget {
                // `open_regular`, not `read_to_string`: a FIFO named
                // `*.conf` would otherwise block the whole index build.
                let read = crate::core::file_ops::open_regular(&path).and_then(|mut f| {
                    let mut content = String::new();
                    std::io::Read::read_to_string(&mut f, &mut content).map(|_| content)
                });
                match read {
                    Ok(content) => {
                        config_bytes_used += content.len() as u64;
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

    if !batch.is_empty() {
        on_paths(batch);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_options() -> IndexOptions {
        IndexOptions {
            config_extensions: Vec::new(),
            max_config_bytes: 0,
            exclude_names: Vec::new(),
            max_paths: u64::MAX,
            max_config_files: 0,
            max_config_total_bytes: 0,
        }
    }

    /// Runs a walk and collects everything the sink was handed, so the
    /// assertions below can stay written in terms of "which paths were
    /// indexed" without needing a database.
    fn collect(roots: Vec<PathBuf>, options: &IndexOptions) -> (Vec<PathBuf>, BuildResult) {
        let mut collected = Vec::new();
        let result = build_index_blocking(roots, options, |batch| collected.extend(batch));
        (collected, result)
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("loom_indexer_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn build_index_blocking_does_not_descend_into_hidden_directories() {
        let dir = scratch_dir("hidden");
        std::fs::create_dir_all(dir.join(".cache/nested")).unwrap();
        std::fs::write(dir.join(".cache/nested/big.bin"), b"content").unwrap();
        std::fs::write(dir.join("visible.txt"), b"content").unwrap();

        let (paths, _) = collect(vec![dir.clone()], &test_options());

        // The hidden directory itself is still indexed (quick-open can
        // still find it by name)...
        assert!(paths.contains(&dir.join(".cache")));
        // ...but nothing inside it is - that subtree is never walked.
        assert!(!paths.contains(&dir.join(".cache/nested/big.bin")));
        assert!(paths.contains(&dir.join("visible.txt")));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn build_index_blocking_does_not_descend_into_excluded_directories() {
        let dir = scratch_dir("excluded");
        std::fs::create_dir_all(dir.join("node_modules/some-package")).unwrap();
        std::fs::write(
            dir.join("node_modules/some-package/index.js"),
            b"module.exports = {}",
        )
        .unwrap();
        std::fs::write(dir.join("app.js"), b"content").unwrap();

        let options = IndexOptions {
            exclude_names: vec!["node_modules".to_string()],
            ..test_options()
        };
        let (paths, _) = collect(vec![dir.clone()], &options);

        assert!(paths.contains(&dir.join("node_modules")));
        assert!(!paths.contains(&dir.join("node_modules/some-package/index.js")));
        assert!(paths.contains(&dir.join("app.js")));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn build_index_blocking_stops_at_max_paths_and_says_so() {
        let dir = scratch_dir("cap");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..20 {
            std::fs::write(dir.join(format!("file{i}.txt")), b"x").unwrap();
        }

        let options = IndexOptions {
            max_paths: 5,
            ..test_options()
        };
        let (paths, result) = collect(vec![dir.clone()], &options);

        assert_eq!(result.path_count, 5);
        assert_eq!(paths.len(), 5, "the sink must see exactly the capped count");
        assert!(result.truncated, "hitting the cap must be reported");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn build_index_blocking_bounds_the_config_content_corpus() {
        let dir = scratch_dir("configcap");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..10 {
            std::fs::write(dir.join(format!("conf{i}.toml")), b"key = 1").unwrap();
        }

        let by_count = IndexOptions {
            config_extensions: vec!["toml".to_string()],
            max_config_bytes: 1024,
            max_config_files: 3,
            max_config_total_bytes: u64::MAX,
            ..test_options()
        };
        let (_, result) = collect(vec![dir.clone()], &by_count);
        assert_eq!(result.config_files.len(), 3);

        // The byte budget is checked before reading the next file, so it
        // stops once already-read content has exhausted it.
        let by_bytes = IndexOptions {
            config_extensions: vec!["toml".to_string()],
            max_config_bytes: 1024,
            max_config_files: usize::MAX,
            max_config_total_bytes: 10,
            ..test_options()
        };
        let (_, result) = collect(vec![dir.clone()], &by_bytes);
        assert!(
            result.config_files.len() < 10,
            "the total-bytes budget must cut the corpus short"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn build_index_blocking_never_follows_symlinks_into_a_cycle() {
        let dir = scratch_dir("cycle");
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::fs::write(dir.join("real/file.txt"), b"content").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir, dir.join("real/cycle")).unwrap();

        // Must terminate at all (a cyclic symlink followed into itself would
        // hang or grow the work stack unboundedly) and must still find the
        // one real file.
        let (paths, _) = collect(vec![dir.clone()], &test_options());
        assert!(paths.contains(&dir.join("real/file.txt")));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    // `#[ignore]`d deliberately: walks a REAL, large directory tree on
    // whatever machine runs it (not a synthetic fixture) to get honest
    // throughput numbers rather than a claim. Never run by default
    // `cargo test` - a CI runner's filesystem shape is unknown and this
    // is meant to be run explicitly against a real home directory:
    //   cargo test --bin loom -- --ignored --nocapture bench_build_index_against_home
    #[test]
    #[ignore]
    fn bench_build_index_against_home() {
        let Some(base_dirs) = directories::BaseDirs::new() else {
            eprintln!("no home directory resolvable - skipping");
            return;
        };
        let home = base_dirs.home_dir().to_path_buf();
        eprintln!("indexing {home:?} ...");

        let options = IndexOptions::from_settings(&crate::core::config::Settings::default());
        let start = std::time::Instant::now();
        // Counts batches instead of retaining them: the point of the
        // streaming sink is that a real home directory's paths never all
        // exist in memory at once, so the benchmark must not undo that.
        let mut streamed = 0u64;
        let result = build_index_blocking(vec![home], &options, |batch| {
            streamed += batch.len() as u64;
        });
        let elapsed = start.elapsed();

        let paths_per_sec = result.path_count as f64 / elapsed.as_secs_f64();
        eprintln!(
            "indexed {} paths ({} streamed, {} config files matched, truncated: {}) \
             in {:.2}s ({:.0} paths/sec)",
            result.path_count,
            streamed,
            result.config_files.len(),
            result.truncated,
            elapsed.as_secs_f64(),
            paths_per_sec,
        );
    }
}
