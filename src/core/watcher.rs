use std::path::Path;
use std::time::Duration;

use notify_debouncer_full::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache};

/// Starts watching `dir` (non-recursively) and calls `on_change` whenever a
/// debounced batch of filesystem events fires.
///
/// Non-recursive is deliberate: this is a single-pane app, only one directory
/// is ever shown at a time, so watching subtrees would just cause irrelevant
/// event storms for folders the user isn't even looking at.
///
/// The debouncer callback fires on `notify`'s own background thread and must
/// not touch GTK objects directly; callers bridge into the GTK main thread
/// via a channel (see `AppState::start_watching`).
///
/// The returned `Debouncer` must be kept alive by the caller for as long as
/// watching should continue — dropping it stops the underlying watcher.
pub fn watch(
    dir: &Path,
    debounce_ms: u64,
    on_change: impl Fn() + Send + 'static,
) -> notify::Result<Debouncer<RecommendedWatcher, RecommendedCache>> {
    let mut debouncer = notify_debouncer_full::new_debouncer(
        Duration::from_millis(debounce_ms),
        None,
        move |result: DebounceEventResult| {
            if result.is_ok() {
                on_change();
            }
        },
    )?;

    debouncer.watch(dir, RecursiveMode::NonRecursive)?;

    Ok(debouncer)
}
