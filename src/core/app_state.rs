use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gio::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;

use crate::core::fs_model::FileEntry;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClipboardMode {
    Copy,
    Cut,
}

/// How many rows the SQL stage of a quick-open search hands to nucleo for
/// scoring. Large enough that the ranked result list is indistinguishable
/// from scoring the entire index (which only ever surfaces its top ~50),
/// small enough that the fuzzy match itself stays microseconds rather than
/// the hundreds of milliseconds it took over a million-entry in-memory Vec.
const QUICK_OPEN_CANDIDATE_LIMIT: usize = 4096;

/// How many config files' contents are written to `IndexDb` per main-loop
/// turn by `AppState::replace_config_content`. The whole point is that no
/// single turn is long enough to drop a frame - see that method's doc
/// comment.
const CONFIG_CONTENT_CHUNK: usize = 200;

/// Reads the file list another app offers on the system clipboard
/// (preferring `x-special/gnome-copied-files`, which carries cut vs copy).
/// Capped so a hostile/huge payload can't balloon memory.
async fn read_system_file_payload(clipboard: &gtk::gdk::Clipboard) -> Option<(bool, Vec<PathBuf>)> {
    use crate::core::clipboard_fmt as fmt;
    const MAX_BYTES: usize = 4 * 1024 * 1024;
    let (stream, _mime) = clipboard
        .read_future(
            &[fmt::MIME_GNOME_COPIED_FILES, fmt::MIME_URI_LIST],
            glib::Priority::DEFAULT,
        )
        .await
        .ok()?;
    let mut data: Vec<u8> = Vec::new();
    loop {
        let chunk = stream
            .read_bytes_future(65536, glib::Priority::DEFAULT)
            .await
            .ok()?;
        if chunk.is_empty() {
            break;
        }
        data.extend_from_slice(&chunk);
        if data.len() > MAX_BYTES {
            return None;
        }
    }
    fmt::parse_file_payload(&String::from_utf8_lossy(&data))
}

/// True if moving `src` into `dest_dir` is either a no-op (already there)
/// or would require moving a directory into itself/one of its own
/// descendants - both must be filtered out by `AppState::move_paths_into`
/// before ever reaching `file_ops::move_paths`, since the latter's
/// rename-then-copy-fallback would try to recursively copy a directory into
/// itself once the initial `std::fs::rename` correctly fails with EINVAL.
fn is_move_into_self_or_descendant(src: &Path, dest_dir: &Path) -> bool {
    src.parent() == Some(dest_dir) || dest_dir.starts_with(src)
}

/// Drops sources that no longer exist and those that can't go into `dest`
/// (the folder itself/an ancestor of it, or already inside it).
fn transferable_paths(paths: Vec<PathBuf>, dest: &Path) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|p| p.symlink_metadata().is_ok())
        .filter(|p| !is_move_into_self_or_descendant(p, dest))
        .collect()
}

/// Navigation state captured just before a history-changing navigation, so a
/// failed scan of the new directory can put everything back exactly.
#[derive(Debug, Clone, PartialEq)]
struct NavSnapshot {
    current_dir: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    address_text: String,
}

impl NavSnapshot {
    fn capture(current_dir: &Path, back: &[PathBuf], forward: &[PathBuf]) -> Self {
        Self {
            current_dir: current_dir.to_path_buf(),
            back: back.to_vec(),
            forward: forward.to_vec(),
            address_text: current_dir.display().to_string(),
        }
    }

    /// Writes the captured directory and history back.
    fn restore(self, current: &mut PathBuf, back: &mut Vec<PathBuf>, forward: &mut Vec<PathBuf>) {
        *current = self.current_dir;
        *back = self.back;
        *forward = self.forward;
    }
}

/// What a `reload()` request should do given the scan already in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReloadPlan {
    /// Begin a new scan (invalidating any older one).
    Start,
    /// A scan of the same directory is already running: remember that
    /// another refresh is wanted and let the running one land.
    Coalesce,
}

fn plan_reload(in_flight: Option<&Path>, target: &Path) -> ReloadPlan {
    if in_flight == Some(target) {
        ReloadPlan::Coalesce
    } else {
        ReloadPlan::Start
    }
}

/// What `run_transfer` achieved: everything that completed is reported even
/// when the batch stopped early, so the caller can record undo and tell the
/// user exactly how far it got.
struct TransferResult {
    /// Pairs the batch set out to do.
    planned: usize,
    done: Vec<(PathBuf, PathBuf)>,
    /// Old files moved to the trash by `Replace` whose replacement completed
    /// (the ones still needed to undo).
    trashed: Vec<trash::TrashItem>,
    error: Option<std::io::Error>,
    /// Old files that could not be put back after their replacement failed.
    restore_errors: Vec<String>,
}

/// Runs one copy/move after resolving conflicts with `policy`, reporting
/// into `progress`.
async fn run_transfer(
    paths: Vec<PathBuf>,
    dest: PathBuf,
    mode: ClipboardMode,
    policy: crate::core::file_ops::ConflictPolicy,
    progress: std::sync::Arc<crate::core::file_ops::TransferProgress>,
) -> TransferResult {
    use crate::core::file_ops::{self, ConflictPolicy};
    use std::sync::atomic::Ordering;
    let items = file_ops::plan_transfer(&paths, &dest);
    let to_trash: Vec<PathBuf> = if policy == ConflictPolicy::Replace {
        items
            .iter()
            .filter(|i| i.conflict)
            .map(|i| i.dst.clone())
            .collect()
    } else {
        Vec::new()
    };
    let pairs = file_ops::resolve_transfer(items, policy);
    let planned = pairs.len();

    let measured = pairs.clone();
    if let Ok((files, bytes)) =
        tokio::task::spawn_blocking(move || file_ops::measure(&measured)).await
    {
        progress.files_total.store(files, Ordering::Relaxed);
        progress.bytes_total.store(bytes, Ordering::Relaxed);
    }

    let trashed = if to_trash.is_empty() {
        Vec::new()
    } else {
        match file_ops::delete_to_trash_mapped(to_trash).await {
            Ok(t) => t,
            Err(e) => {
                return TransferResult {
                    planned,
                    done: Vec::new(),
                    trashed: Vec::new(),
                    error: Some(std::io::Error::other(e)),
                    restore_errors: Vec::new(),
                };
            }
        }
    };
    let (done, error) = match mode {
        ClipboardMode::Copy => file_ops::copy_paths_with_progress(pairs, Some(progress)).await,
        ClipboardMode::Cut => file_ops::move_paths_with_progress(pairs, Some(progress)).await,
    };

    // Replace: only the old files whose replacement did not happen go back.
    let (kept, to_restore) = file_ops::partition_replaced(trashed, &done);
    let mut restore_errors = Vec::new();
    if !to_restore.is_empty()
        && let Err(e) = file_ops::restore_from_trash(to_restore).await
    {
        restore_errors.push(e.to_string());
    }
    TransferResult {
        planned,
        done,
        trashed: kept,
        error,
        restore_errors,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    SevenZ,
    Rar,
}

/// Formats `AppState::compress_selected` can create - deliberately a
/// smaller set than the six extraction formats `ArchiveKind` above
/// recognizes: `.rar` compression specifically isn't offered (no free
/// encoder exists to build one with - see `docs/comparison.md`'s Gaps
/// section), but the other three (matching the three formats this app's
/// own extractors are pure-Rust for) are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressFormat {
    Zip,
    TarGz,
    SevenZ,
}

impl CompressFormat {
    fn extension(self) -> &'static str {
        match self {
            CompressFormat::Zip => ".zip",
            CompressFormat::TarGz => ".tar.gz",
            CompressFormat::SevenZ => ".7z",
        }
    }
}

/// Recognizes `path` as an archive `extract_selected_archive` knows how to
/// handle and returns `(destination folder, kind)`. The destination is a
/// sibling folder named after the archive with its extension(s) stripped -
/// `.tar.gz`/`.tgz` need special-casing here since `Path::file_stem` only
/// ever strips one extension (`"archive.tar.gz".file_stem()` gives
/// `"archive.tar"`, not `"archive"`), unlike the single-extension `.zip`/
/// `.tar` cases where it's exactly right.
fn archive_dest_and_kind(path: &Path) -> Option<(PathBuf, ArchiveKind)> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_lowercase();

    // Strips a fixed-length ASCII suffix from the *original* (not
    // lowercased) name by byte count, not by slicing the lowercased copy -
    // `String::to_lowercase` can change a string's byte length for some
    // non-ASCII input, so slicing the original by an offset measured in
    // the lowercased copy could panic on a non-char-boundary or silently
    // cut the name wrong. Byte-length arithmetic on a known-ASCII suffix
    // has no such risk.
    let strip_ascii_suffix = |suffix_len: usize| -> Option<PathBuf> {
        let stem_len = name.len().checked_sub(suffix_len)?;
        Some(path.with_file_name(&name[..stem_len]))
    };

    if lower.ends_with(".tar.gz") {
        strip_ascii_suffix(".tar.gz".len()).map(|dest| (dest, ArchiveKind::TarGz))
    } else if lower.ends_with(".tgz") {
        strip_ascii_suffix(".tgz".len()).map(|dest| (dest, ArchiveKind::TarGz))
    } else if lower.ends_with(".tar.bz2") {
        strip_ascii_suffix(".tar.bz2".len()).map(|dest| (dest, ArchiveKind::TarBz2))
    } else if lower.ends_with(".tbz2") {
        strip_ascii_suffix(".tbz2".len()).map(|dest| (dest, ArchiveKind::TarBz2))
    } else if lower.ends_with(".tbz") {
        strip_ascii_suffix(".tbz".len()).map(|dest| (dest, ArchiveKind::TarBz2))
    } else if lower.ends_with(".zip") {
        strip_ascii_suffix(".zip".len()).map(|dest| (dest, ArchiveKind::Zip))
    } else if lower.ends_with(".tar") {
        strip_ascii_suffix(".tar".len()).map(|dest| (dest, ArchiveKind::Tar))
    } else if lower.ends_with(".7z") {
        strip_ascii_suffix(".7z".len()).map(|dest| (dest, ArchiveKind::SevenZ))
    } else if lower.ends_with(".rar") {
        strip_ascii_suffix(".rar".len()).map(|dest| (dest, ArchiveKind::Rar))
    } else {
        None
    }
}

thread_local! {
    // Every live tab's state, so view settings that live in the shared config
    // (hidden files, folders-first, zoom) can be applied to all open tabs
    // rather than only the one the user toggled them in. Weak: a closed tab
    // must not be kept alive by this list.
    static ALL_STATES: RefCell<Vec<std::rc::Weak<AppStateInner>>> = const { RefCell::new(Vec::new()) };
}

type DirChangedCallback = Rc<dyn Fn(&Path)>;
type DirSelectedCallback = Rc<dyn Fn(bool)>;

struct AppStateInner {
    current_dir: RefCell<PathBuf>,
    back_stack: RefCell<Vec<PathBuf>>,
    forward_stack: RefCell<Vec<PathBuf>>,
    store: gio::ListStore,
    selection_model: gtk::MultiSelection,
    back_button: gtk::Button,
    forward_button: gtk::Button,
    up_button: gtk::Button,
    address_entry: gtk::Entry,
    // The directory the address bar text was last synced to. `reload()`
    // uses this (not `address_entry.has_focus()` - a GTK4 gtk::Entry
    // delegates keyboard focus to its internal GtkText child, so
    // `has_focus()` is false the whole time the user is actually typing)
    // to tell a real navigation (which must resync the bar) apart from a
    // same-directory watcher-triggered reload (which must not clobber
    // whatever the user is mid-typing).
    address_bar_dir: RefCell<Option<PathBuf>>,
    status_label: gtk::Label,
    clipboard: RefCell<Option<(Vec<PathBuf>, ClipboardMode)>>,
    window: RefCell<Option<gtk::Window>>,
    // This tab's `"win"` action group, set once by `ui::window::build_tab`
    // right after construction (mirrors `window`/`toast_overlay`). Every
    // `win.*` action lives here, *not* on the window's own `GActionMap` -
    // so any code that needs to enable/disable an action or resync a
    // stateful one (`sync_undo_actions`, `apply_group_for_current_dir`)
    // must look it up here. Looking it up on `window` instead silently
    // returns `None` forever, which is exactly the bug that left
    // `win.undo`/`win.redo` permanently disabled.
    action_group: RefCell<Option<gio::SimpleActionGroup>>,
    config: Rc<crate::core::config::ConfigStore>,
    bookmarks_list_box: RefCell<Option<gtk::ListBox>>,
    starred_list_box: RefCell<Option<gtk::ListBox>>,
    column_view: gtk::ColumnView,
    name_column: gtk::ColumnViewColumn,
    size_column: gtk::ColumnViewColumn,
    modified_column: gtk::ColumnViewColumn,
    // The optional "Type" column - the only header that can drive
    // `SortColumn::Type`, so it must be reachable for restoring a remembered
    // sort and for (de)attaching its sorter on grouping changes.
    type_column: gtk::ColumnViewColumn,
    // Feeds `column_view` (via its `SelectionModel`, see `ui::file_view::
    // build_file_view`) - `apply_group_for_current_dir` toggles this model's
    // sorter/section-sorter directly for "group by date" instead of
    // interleaving synthetic rows into `store`. See `ui::file_view::
    // group_sorter`/`group_section_sorter`.
    sort_model: gtk::SortListModel,
    folder_db: Option<Rc<crate::core::folder_db::FolderDb>>,
    last_sorted_dir: RefCell<Option<PathBuf>>,
    last_entries: RefCell<Vec<FileEntry>>,
    // Alongside `last_entries`, these two make the flicker-fix "unchanged"
    // comparison in `reload()` also aware of the two purely-display-time
    // render toggles this feature adds (grouping, row density) - neither is
    // part of `FileEntry` content, so without tracking them here a
    // `refresh()` triggered by `set_group_by`/`set_compact_view` on an
    // otherwise-unchanged directory would hit the "unchanged, skip
    // store repopulation" fast path and silently fail to re-render.
    last_group_by: std::cell::Cell<crate::core::folder_db::GroupBy>,
    last_compact_view: std::cell::Cell<bool>,
    last_zoom: std::cell::Cell<i32>,
    // The last *unfiltered* scan of `current_dir` (path-sorted), tagged with
    // the directory it belongs to. Lets the hidden-files toggle, the Ctrl+F
    // filter and zoom repopulate `store` without touching the disk, and
    // lets `reload()` tell a real content change (-> re-patch the path
    // index) from a no-op rescan. Deliberately a cache beside `store`
    // rather than a `FilterListModel`, which would change how selection
    // indices map to items everywhere.
    last_scan: RefCell<Option<(PathBuf, Vec<FileEntry>)>>,
    // Ctrl+F in-folder filter text (empty = off) and the widgets that show
    // it, set once by `ui::window::build_tab` via `set_filter_widgets`.
    filter: RefCell<String>,
    filter_widgets: RefCell<Option<(gtk::SearchBar, gtk::SearchEntry)>>,
    // Placeholder overlaid on the file view when nothing is visible
    // ("Folder is empty" / "No matches" / "Only hidden files").
    empty_page: RefCell<Option<adw::StatusPage>>,
    // Free bytes on the filesystem of the tagged directory, cached per
    // folder so selection changes never hit the disk.
    free_space: RefCell<Option<(PathBuf, u64)>>,
    applying_remembered_sort: std::cell::Cell<bool>,
    watcher: RefCell<
        Option<
            notify_debouncer_full::Debouncer<
                notify_debouncer_full::notify::RecommendedWatcher,
                notify_debouncer_full::RecommendedCache,
            >,
        >,
    >,
    watched_dir: RefCell<Option<PathBuf>>,
    // `Arc`, not `Rc`: every access happens inside
    // `tokio::task::spawn_blocking`, so this has to be `Send + Sync`. Shared
    // by every tab (one index per process, built once) rather than per-tab,
    // which is what it effectively was when each `AppState` built and held
    // its own copy of the whole home directory.
    path_index: Option<std::sync::Arc<crate::core::path_index::PathIndexDb>>,
    index_db: Option<Rc<crate::core::index_db::IndexDb>>,
    // Bumped by every `replace_config_content` call; the idle-driven write
    // loop it starts checks this before each chunk and abandons itself if a
    // newer replace has begun. Without it, two overlapping index builds
    // (easy to trigger: the Settings dialog reschedules one on each change)
    // would interleave their chunks and the later build's `DELETE` would
    // strand rows from the earlier one in the corpus. Same
    // "generation counter guards a stale async continuation" idiom as
    // `ui::preview_pane::PreviewController::generation`.
    config_index_generation: std::cell::Cell<u64>,
    // Set by `navigate_and_select` (quick-open "reveal after navigating"),
    // consumed by `reload()`'s callback once the store for the target
    // directory is in its final state for that call.
    pending_select: RefCell<Option<PathBuf>>,
    // Called from `reload()` whenever the shown directory actually changes
    // (not on same-directory watcher refreshes); the window uses it to keep
    // the tab title/tooltip current. Holds only weak references on the
    // window side, so no cycle through the tab page's qdata.
    on_dir_changed: RefCell<Option<DirChangedCallback>>,
    // True while the *current folder itself* is the selection (set by a
    // click on empty space); only meaningful while the real selection is
    // empty. Cleared by any non-empty selection, navigation, Escape.
    dir_selected: std::cell::Cell<bool>,
    // Called whenever `dir_selected` flips, so the window can restyle the
    // path bar and re-sync selection-dependent actions.
    on_dir_selected_changed: RefCell<Option<DirSelectedCallback>>,
    // Set once by `ui::window::build_window` right after construction
    // (mirrors `window`). `None` until then, and permanently `None` if the
    // plugins directory can't be resolved - every call site treats absence
    // as "no plugins configured yet", never as an error.
    plugin_manager: RefCell<Option<Rc<crate::plugins::PluginManager>>>,
    // File-op events (`FilesDeleted`/`FilesPasted`/`FileRenamed`/
    // `DirChanged`) are queued here by their originating call sites instead
    // of being emitted directly, and only actually forwarded to
    // `plugin_manager` at the very end of `reload()`'s `spawn_local`
    // continuation - i.e. only once the store/index/watcher for the
    // resulting view are all consistent again. Queuing (rather than a
    // direct `plugin_manager.emit(...)` call) also means these events don't
    // require `plugin_manager` to be set yet: the very first `reload()` in
    // `AppState::new` runs before `set_plugin_manager` does, and simply
    // drains this into nothing (see `reload()`'s drain step).
    undo_stack: crate::core::undo::UndoStack,
    // Set once by `ui::window::build_window` (mirrors `window`/`set_window`).
    // `None` until then; every call site treats absence as "no toast surface
    // yet", never as an error - same precedent as `plugin_manager`.
    toast_overlay: RefCell<Option<adw::ToastOverlay>>,
    // Progress strip for running copies/moves, set once by `ui::window::build_tab`.
    transfer_widget: RefCell<Option<crate::ui::transfer_progress::TransferProgressBar>>,
    // Bumped at the start of every `reload()`; a scan continuation that finds
    // it changed was superseded (e.g. the user navigated elsewhere) and must
    // not touch the view.
    reload_generation: std::cell::Cell<u64>,
    // Kind of the most recent failed directory scan (cleared on success), so
    // the UI can pick an appropriate error presentation.
    last_scan_error: RefCell<Option<std::io::ErrorKind>>,
    // Generation of the newest scan whose result has been handled; the
    // delayed "Loading..." timer checks it so a scan that finished quickly
    // never flashes the spinner.
    scan_landed_generation: std::cell::Cell<u64>,
    // Set by `teardown()`: the tab was closed, skip it in `for_each_tab`.
    torn_down: std::cell::Cell<bool>,
    // Directory of the scan currently running, if any (see `plan_reload`).
    in_flight_dir: RefCell<Option<PathBuf>>,
    // A same-directory reload was requested while a scan was in flight; run
    // one more when it lands.
    reload_pending: std::cell::Cell<bool>,
    // State before the current not-yet-landed navigation (see `NavSnapshot`).
    nav_snapshot: RefCell<Option<NavSnapshot>>,
    pending_plugin_events: RefCell<Vec<(crate::plugins::EventKind, crate::plugins::EventPayload)>>,
}

/// The app's three optional persistent stores, opened once in `main.rs` and
/// handed to every tab together.
///
/// Grouped rather than passed as three separate parameters because they are
/// always created together, always cloned together, and always optional for
/// the same reason (any of them failing to open degrades one feature instead
/// of stopping the app). They travel through `ui::window::build_window` ->
/// `build_tab` -> `AppState::new` untouched.
///
/// Note the deliberately different smart pointers: `folder_db`/`index_db`
/// are `Rc` because they are main-thread-only by contract, while
/// `path_index` is `Arc` because it is only ever touched from tokio blocking
/// tasks - see `core::path_index`'s doc comment.
#[derive(Clone, Default)]
pub struct Stores {
    pub folder_db: Option<Rc<crate::core::folder_db::FolderDb>>,
    pub index_db: Option<Rc<crate::core::index_db::IndexDb>>,
    pub path_index: Option<std::sync::Arc<crate::core::path_index::PathIndexDb>>,
}

#[derive(Clone)]
pub struct AppState(Rc<AppStateInner>);

/// See [`AppState::downgrade`].
#[derive(Clone)]
pub struct WeakAppState(std::rc::Weak<AppStateInner>);

impl WeakAppState {
    /// `None` once the tab's state is gone or has been torn down.
    pub fn upgrade(&self) -> Option<AppState> {
        let inner = self.0.upgrade()?;
        if inner.torn_down.get() {
            return None;
        }
        Some(AppState(inner))
    }
}

impl AppState {
    // One call site (`ui::window::build_tab`), which already assembles every
    // one of these from freshly-built widgets/config in a fixed order - a
    // params struct would just move the same fields one indirection away
    // without reducing what the caller has to get right. The three
    // persistent stores are the exception and *are* grouped (see `Stores`):
    // those genuinely travel as a unit.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: gio::ListStore,
        selection_model: gtk::MultiSelection,
        start_dir: PathBuf,
        back_button: gtk::Button,
        forward_button: gtk::Button,
        up_button: gtk::Button,
        address_entry: gtk::Entry,
        status_label: gtk::Label,
        config: Rc<crate::core::config::ConfigStore>,
        column_view: gtk::ColumnView,
        name_column: gtk::ColumnViewColumn,
        size_column: gtk::ColumnViewColumn,
        modified_column: gtk::ColumnViewColumn,
        type_column: gtk::ColumnViewColumn,
        sort_model: gtk::SortListModel,
        stores: Stores,
    ) -> Self {
        let state = AppState(Rc::new(AppStateInner {
            current_dir: RefCell::new(start_dir),
            back_stack: RefCell::new(Vec::new()),
            forward_stack: RefCell::new(Vec::new()),
            store,
            selection_model,
            back_button,
            forward_button,
            up_button,
            address_entry,
            address_bar_dir: RefCell::new(None),
            status_label,
            clipboard: RefCell::new(None),
            window: RefCell::new(None),
            action_group: RefCell::new(None),
            config,
            bookmarks_list_box: RefCell::new(None),
            starred_list_box: RefCell::new(None),
            column_view,
            name_column,
            size_column,
            modified_column,
            type_column,
            sort_model,
            folder_db: stores.folder_db,
            last_sorted_dir: RefCell::new(None),
            last_entries: RefCell::new(Vec::new()),
            last_group_by: std::cell::Cell::new(crate::core::folder_db::GroupBy::None),
            last_compact_view: std::cell::Cell::new(false),
            last_zoom: std::cell::Cell::new(0),
            last_scan: RefCell::new(None),
            filter: RefCell::new(String::new()),
            filter_widgets: RefCell::new(None),
            empty_page: RefCell::new(None),
            free_space: RefCell::new(None),
            applying_remembered_sort: std::cell::Cell::new(false),
            watcher: RefCell::new(None),
            watched_dir: RefCell::new(None),
            path_index: stores.path_index,
            index_db: stores.index_db,
            config_index_generation: std::cell::Cell::new(0),
            pending_select: RefCell::new(None),
            on_dir_changed: RefCell::new(None),
            dir_selected: std::cell::Cell::new(false),
            on_dir_selected_changed: RefCell::new(None),
            plugin_manager: RefCell::new(None),
            pending_plugin_events: RefCell::new(Vec::new()),
            undo_stack: crate::core::undo::UndoStack::new(),
            toast_overlay: RefCell::new(None),
            transfer_widget: RefCell::new(None),
            reload_generation: std::cell::Cell::new(0),
            last_scan_error: RefCell::new(None),
            scan_landed_generation: std::cell::Cell::new(0),
            torn_down: std::cell::Cell::new(false),
            in_flight_dir: RefCell::new(None),
            reload_pending: std::cell::Cell::new(false),
            nav_snapshot: RefCell::new(None),
        }));
        ALL_STATES.with(|all| all.borrow_mut().push(Rc::downgrade(&state.0)));
        state.reload();
        state.apply_group_for_current_dir();
        let dir = state.current_dir();
        state.start_watching(&dir);
        // Deliberately *not* `build_index_now()` here. The index is one
        // shared, process-wide store now, so building it per `AppState`
        // meant every new tab kicked off another full home-directory walk
        // and another full rebuild of the same table.
        // `ui::window::build_window` triggers the single build instead.

        if let Some(sorter) = state
            .0
            .column_view
            .sorter()
            .and_downcast::<gtk::ColumnViewSorter>()
        {
            let state_col = state.clone();
            sorter.connect_primary_sort_column_notify(move |sorter| {
                state_col.handle_sort_change(sorter);
            });
            let state_order = state.clone();
            sorter.connect_primary_sort_order_notify(move |sorter| {
                state_order.handle_sort_change(sorter);
            });
        }

        state
    }

    fn column_for(&self, col: crate::core::folder_db::SortColumn) -> gtk::ColumnViewColumn {
        match col {
            crate::core::folder_db::SortColumn::Name => self.0.name_column.clone(),
            crate::core::folder_db::SortColumn::Size => self.0.size_column.clone(),
            crate::core::folder_db::SortColumn::Modified => self.0.modified_column.clone(),
            crate::core::folder_db::SortColumn::Type => self.0.type_column.clone(),
        }
    }

    /// Applies the remembered sort for the current directory (or the smart
    /// default — folders first, natural-order name — if nothing is
    /// remembered). Guards `applying_remembered_sort` around the programmatic
    /// sort change so the sorter-change persistence hook (connected in
    /// `AppState::new`) doesn't treat this as a user-driven header click and
    /// write it straight back to the database.
    fn apply_sort_for_current_dir(&self) {
        let dir = self.current_dir();
        let (column, direction) = match self.0.folder_db.as_ref().and_then(|db| db.get_sort(&dir)) {
            Some(state) => (
                self.column_for(state.column),
                if state.ascending {
                    gtk::SortType::Ascending
                } else {
                    gtk::SortType::Descending
                },
            ),
            None => (self.0.name_column.clone(), gtk::SortType::Ascending),
        };

        self.0.applying_remembered_sort.set(true);
        self.0.column_view.sort_by_column(Some(&column), direction);
        self.0.applying_remembered_sort.set(false);
    }

    /// Single point of truth for "what sort/grouping state should the
    /// current directory's column view be in" - callers (`AppState::new`,
    /// `reload()`'s is-new-dir branch) call this instead of
    /// `apply_sort_for_current_dir` directly.
    ///
    /// Looks up the remembered `GroupBy` for the current directory (default
    /// `GroupBy::None` if unavailable/unset) and:
    /// - `GroupBy::Date`: disables interactive column-click sorting - clears
    ///   the `ColumnView`'s primary sort column and detaches all three
    ///   columns' sorters - then points `sort_model` directly at
    ///   `ui::file_view::group_sorter`/`group_section_sorter` (bypassing the
    ///   now-inert `column_view.sorter()` link) and gives `column_view` a
    ///   `group_header_factory`, so GTK itself renders one "Today"/
    ///   "Yesterday"/... header per date bucket via `GtkSectionModel` -
    ///   nothing synthetic gets pushed into `store`.
    /// - `GroupBy::None`: reattaches each column's normal sorter, restores
    ///   `sort_model`'s sorter to `column_view.sorter()` (the live,
    ///   column-click-driven one), clears the section sorter/header factory,
    ///   and delegates to `apply_sort_for_current_dir` to restore the
    ///   remembered/default sort, exactly as before this feature existed.
    ///
    /// Either way, also resyncs the View menu's "group-by" stateful action
    /// (if the window has been set yet - harmlessly skipped during the very
    /// first call from `AppState::new`, before `set_window` has run) so its
    /// radio selection reflects *this* folder's grouping rather than
    /// whatever folder was open before a navigation.
    fn apply_group_for_current_dir(&self) {
        let dir = self.current_dir();
        let group_by = self
            .0
            .folder_db
            .as_ref()
            .and_then(|db| db.get_group_by(&dir))
            .unwrap_or(crate::core::folder_db::GroupBy::None);
        let folders_first = self.0.config.snapshot().settings.folders_first;

        self.0.applying_remembered_sort.set(true);
        match group_by {
            crate::core::folder_db::GroupBy::Date => {
                self.0
                    .column_view
                    .sort_by_column(None, gtk::SortType::Ascending);
                self.0.name_column.set_sorter(None::<&gtk::Sorter>);
                self.0.size_column.set_sorter(None::<&gtk::Sorter>);
                self.0.modified_column.set_sorter(None::<&gtk::Sorter>);
                self.0.type_column.set_sorter(None::<&gtk::Sorter>);
                self.0
                    .sort_model
                    .set_sorter(Some(&crate::ui::file_view::group_sorter(folders_first)));
                self.0
                    .sort_model
                    .set_section_sorter(Some(&crate::ui::file_view::group_section_sorter()));
                self.0
                    .column_view
                    .set_header_factory(Some(&crate::ui::file_view::group_header_factory()));
            }
            crate::core::folder_db::GroupBy::None => {
                self.0
                    .name_column
                    .set_sorter(Some(&crate::ui::file_view::default_sorter(folders_first)));
                self.0
                    .size_column
                    .set_sorter(Some(&crate::ui::file_view::size_sorter()));
                self.0
                    .modified_column
                    .set_sorter(Some(&crate::ui::file_view::modified_sorter()));
                self.0
                    .type_column
                    .set_sorter(Some(&crate::ui::file_view::type_sorter(folders_first)));
                self.0
                    .sort_model
                    .set_sorter(self.0.column_view.sorter().as_ref());
                self.0.sort_model.set_section_sorter(None::<&gtk::Sorter>);
                self.0
                    .column_view
                    .set_header_factory(None::<&gtk::ListItemFactory>);
            }
        }
        self.0.applying_remembered_sort.set(false);

        if group_by == crate::core::folder_db::GroupBy::None {
            self.apply_sort_for_current_dir();
        }

        if let Some(action) = self.win_action("group-by") {
            let state_str = match group_by {
                crate::core::folder_db::GroupBy::Date => "date",
                crate::core::folder_db::GroupBy::None => "none",
            };
            action.set_state(&state_str.to_variant());
        }
    }

    /// Shared handler for both `ColumnViewSorter::primary-sort-column` and
    /// `primary-sort-order` notify signals: persists the new sort for the
    /// current directory, unless the change was triggered programmatically
    /// by `apply_sort_for_current_dir` (guarded via `applying_remembered_sort`)
    /// — otherwise every remembered-sort restore would immediately get
    /// re-persisted as a pointless (if harmless) extra write.
    fn handle_sort_change(&self, sorter: &gtk::ColumnViewSorter) {
        if self.0.applying_remembered_sort.get() {
            return;
        }
        let Some(folder_db) = self.0.folder_db.as_ref() else {
            return;
        };
        let Some(column) = sorter.primary_sort_column() else {
            return;
        };
        let Some(id) = column.id() else {
            return;
        };
        let Some(sort_column) = crate::core::folder_db::SortColumn::from_str(&id) else {
            return;
        };
        let ascending = sorter.primary_sort_order() == gtk::SortType::Ascending;
        folder_db.set_sort(
            &self.current_dir(),
            crate::core::folder_db::FolderSortState {
                column: sort_column,
                ascending,
            },
        );
    }

    /// (Re)starts the filesystem watcher for `dir`, replacing (and thereby
    /// dropping/stopping) any previously active watcher. Watch failures
    /// (network mounts, unsupported filesystems, etc.) are logged and
    /// degrade gracefully — `win.refresh`/F5 remains the fallback.
    fn start_watching(&self, dir: &Path) {
        let (sender, receiver) = async_channel::unbounded::<()>();
        let debounce_ms = self.0.config.snapshot().settings.watcher_debounce_ms;

        match crate::core::watcher::watch(dir, debounce_ms, move || {
            let _ = sender.send_blocking(());
        }) {
            Ok(debouncer) => {
                *self.0.watcher.borrow_mut() = Some(debouncer);
                *self.0.watched_dir.borrow_mut() = Some(dir.to_path_buf());
            }
            Err(e) => {
                tracing::warn!("Failed to watch directory {:?}: {}", dir, e);
                *self.0.watcher.borrow_mut() = None;
                // Not recorded as watched, so the next reload retries.
                *self.0.watched_dir.borrow_mut() = None;
            }
        }

        // Weak: this loop must not keep a closed tab's state alive.
        let weak = self.downgrade();
        glib::MainContext::default().spawn_local(async move {
            while receiver.recv().await.is_ok() {
                let Some(state) = weak.upgrade() else { break };
                state.reload();
            }
        });
    }

    /// A non-owning handle for long-lived callbacks (process-wide signal
    /// handlers, background loops) that must not keep a closed tab alive.
    pub fn downgrade(&self) -> WeakAppState {
        WeakAppState(Rc::downgrade(&self.0))
    }

    /// Releases everything that would keep this tab's state alive after its
    /// page is closed: the filesystem watcher, the stored action group (whose
    /// closures capture this state) and the directory-changed callback.
    pub fn teardown(&self) {
        self.0.torn_down.set(true);
        *self.0.watcher.borrow_mut() = None;
        *self.0.watched_dir.borrow_mut() = None;
        *self.0.action_group.borrow_mut() = None;
        *self.0.on_dir_changed.borrow_mut() = None;
        *self.0.on_dir_selected_changed.borrow_mut() = None;
        self.0.dir_selected.set(false);
        self.0.reload_pending.set(false);
        *self.0.in_flight_dir.borrow_mut() = None;
        // Invalidate any in-flight scan continuation.
        self.0
            .reload_generation
            .set(self.0.reload_generation.get().wrapping_add(1));
    }

    /// Kind of the last failed directory scan, if the most recent scan failed.
    pub fn last_scan_error(&self) -> Option<std::io::ErrorKind> {
        *self.0.last_scan_error.borrow()
    }

    pub fn set_window(&self, window: &impl IsA<gtk::Window>) {
        *self.0.window.borrow_mut() = Some(window.clone().upcast());
    }

    /// Records this tab's `"win"` action group - see the field's doc comment
    /// on `AppStateInner`. Called once by `ui::window::build_tab`, in the
    /// same "populate after construction" style as `set_window`/
    /// `set_toast_overlay`.
    pub fn set_action_group(&self, group: &gio::SimpleActionGroup) {
        *self.0.action_group.borrow_mut() = Some(group.clone());
    }

    /// This tab's `"win"` action group, if `set_action_group` has run yet.
    /// `ui::window::build_window` uses it to install the *selected* tab's
    /// group on the window, which is what makes `app.set_accels_for_action
    /// ("win.…")` accelerators resolve at all (they activate the named
    /// action from the window root, which can't see a group inserted on a
    /// descendant widget).
    pub fn action_group(&self) -> Option<gio::SimpleActionGroup> {
        self.0.action_group.borrow().clone()
    }

    /// Looks up one of this tab's `win.*` actions as a `SimpleAction`.
    /// `None` before `set_action_group` has run (e.g. during the very first
    /// `reload()`/`apply_group_for_current_dir` inside `AppState::new`) or
    /// for an unknown name - every caller treats absence as "nothing to
    /// sync yet", never as an error.
    fn win_action(&self, name: &str) -> Option<gio::SimpleAction> {
        self.0
            .action_group
            .borrow()
            .as_ref()
            .and_then(|group| group.lookup_action(name))
            .and_downcast::<gio::SimpleAction>()
    }

    /// The app's main window, if `set_window` has run yet - used by plugin
    /// dialogs (Phase 4) as their transient parent.
    pub fn window(&self) -> Option<gtk::Window> {
        self.0.window.borrow().clone()
    }

    /// Registers the strip `ui::window` packs into the tab; transfers that
    /// outlast half a second show their progress and Cancel button there.
    pub fn set_transfer_widget(&self, widget: &crate::ui::transfer_progress::TransferProgressBar) {
        *self.0.transfer_widget.borrow_mut() = Some(widget.clone());
    }

    pub fn set_toast_overlay(&self, overlay: &adw::ToastOverlay) {
        *self.0.toast_overlay.borrow_mut() = Some(overlay.clone());
    }

    /// Registers the callback `reload()` invokes when the directory changes.
    pub fn set_on_dir_changed(&self, f: impl Fn(&std::path::Path) + 'static) {
        *self.0.on_dir_changed.borrow_mut() = Some(Rc::new(f));
    }

    /// Registers the callback invoked when "current folder is selected"
    /// flips (a separate slot from `set_on_dir_changed`).
    pub fn set_on_dir_selected_changed(&self, f: impl Fn(bool) + 'static) {
        *self.0.on_dir_selected_changed.borrow_mut() = Some(Rc::new(f));
    }

    pub fn is_dir_selected(&self) -> bool {
        self.0.dir_selected.get()
    }

    /// Marks the current folder as (not) the selection. No-op if unchanged.
    pub fn set_dir_selected(&self, on: bool) {
        if self.0.dir_selected.replace(on) == on {
            return;
        }
        self.update_status();
        // Cloned out so a callback re-entering `AppState` can't hit a held
        // `RefCell` borrow.
        let callback = self.0.on_dir_selected_changed.borrow().clone();
        if let Some(callback) = callback {
            callback(on);
        }
    }

    /// Empty-space click: drops the item selection and selects the folder.
    pub fn select_current_dir(&self) {
        self.0.selection_model.unselect_all();
        self.set_dir_selected(true);
    }

    /// Context-click on an item: makes it the only selection unless it is
    /// already selected (then the selection is kept).
    pub fn select_for_context_menu(&self, position: u32) {
        let model = &self.0.selection_model;
        if !model.is_selected(position) {
            model.select_item(position, true);
        }
        self.set_dir_selected(false);
    }

    /// Shows a toast with a "Show" button that navigates to `path`'s parent
    /// and selects `path` - used after extract/compress to reveal the result.
    pub fn show_toast_with_reveal(&self, message: &str, path: PathBuf) {
        let overlay = self.0.toast_overlay.borrow().clone();
        let Some(overlay) = overlay else {
            return;
        };
        let toast = adw::Toast::builder()
            .title(message)
            .button_label("Show")
            .timeout(6u32)
            .build();
        let state = self.clone();
        toast.connect_button_clicked(move |_| {
            state.reveal_path(path.clone());
        });
        overlay.add_toast(toast);
    }

    /// Like `navigate_and_select`, but always selects `path` inside its
    /// *parent* even when `path` is itself a directory (an extracted
    /// folder should be highlighted, not entered).
    pub fn reveal_path(&self, path: PathBuf) {
        let Some(parent) = path.parent().map(|p| p.to_path_buf()) else {
            return;
        };
        *self.0.pending_select.borrow_mut() = Some(path);
        self.navigate_to(parent);
        self.apply_pending_select();
    }

    /// Shows a plain informational toast (no action button).
    pub fn show_toast(&self, message: &str) {
        let overlay = self.0.toast_overlay.borrow().clone();
        let Some(overlay) = overlay else {
            return;
        };
        overlay.add_toast(adw::Toast::new(message));
    }

    /// Shows a toast with an "Undo" button wired directly to `self.undo()`.
    /// Used after a trash-delete, mirroring Nautilus/Files' delete-toast UX.
    pub fn show_toast_with_undo(&self, message: &str) {
        let overlay = self.0.toast_overlay.borrow().clone();
        let Some(overlay) = overlay else {
            return;
        };
        let toast = adw::Toast::builder()
            .title(message)
            .button_label("Undo")
            .timeout(6u32)
            .build();
        let state = self.clone();
        toast.connect_button_clicked(move |_| {
            state.undo();
        });
        overlay.add_toast(toast);
    }

    /// Enables/disables the `win.undo`/`win.redo` actions to match current
    /// stack state - same "look the action up in this tab's action group,
    /// set its state" idiom `apply_group_for_current_dir` uses for
    /// `win.group-by`. Both actions are created *disabled*
    /// (`ui::window::build_tab`), so this is the only thing that ever turns
    /// Ctrl+Z/Ctrl+Y on: resolving against the wrong action map here means
    /// undo/redo never work at all, not merely that a menu item looks stale.
    pub fn sync_undo_actions(&self) {
        if let Some(undo_action) = self.win_action("undo") {
            undo_action.set_enabled(self.0.undo_stack.can_undo());
        }
        if let Some(redo_action) = self.win_action("redo") {
            redo_action.set_enabled(self.0.undo_stack.can_redo());
        }
    }

    /// Pops and executes the top undo entry (if any), then pushes its
    /// inverse onto the redo stack. No-op if the undo stack is empty.
    pub fn undo(&self) {
        let Some(op) = self.0.undo_stack.pop_undo() else {
            return;
        };
        let description = op.description();
        let (sender, receiver) = async_channel::unbounded::<
            Result<crate::core::undo::UndoOp, Box<crate::core::undo::UndoError>>,
        >();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::undo::perform_undo(op).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(result) = receiver.recv().await {
                match result {
                    Ok(redo_op) => {
                        state.0.undo_stack.push_redo(redo_op);
                        state.show_toast(&format!("Undid {description}"));
                    }
                    Err(err) => {
                        if let Some(rem) = err.remaining {
                            state.0.undo_stack.push_undo_silent(rem);
                        }
                        if let Some(done) = err.completed {
                            state.0.undo_stack.push_redo(done);
                        }
                        state.show_toast(&format!("Undo failed: {}", err.message));
                    }
                }
                state.sync_undo_actions();
                state.reload();
            }
        });
    }

    /// Pops and executes the top redo entry (if any), then pushes it back
    /// onto the undo stack. No-op if the redo stack is empty.
    pub fn redo(&self) {
        let Some(op) = self.0.undo_stack.pop_redo() else {
            return;
        };
        let description = op.description();
        let (sender, receiver) = async_channel::unbounded::<
            Result<crate::core::undo::UndoOp, Box<crate::core::undo::UndoError>>,
        >();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::undo::perform_redo(op).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(result) = receiver.recv().await {
                match result {
                    Ok(undo_op) => {
                        state.0.undo_stack.push_undo_silent(undo_op);
                        state.show_toast(&format!("Redid {description}"));
                    }
                    Err(err) => {
                        if let Some(rem) = err.remaining {
                            state.0.undo_stack.push_redo(rem);
                        }
                        if let Some(done) = err.completed {
                            state.0.undo_stack.push_undo_silent(done);
                        }
                        state.show_toast(&format!("Redo failed: {}", err.message));
                    }
                }
                state.sync_undo_actions();
                state.reload();
            }
        });
    }

    pub fn set_plugin_manager(&self, manager: Rc<crate::plugins::PluginManager>) {
        *self.0.plugin_manager.borrow_mut() = Some(manager);
    }

    pub fn plugin_manager(&self) -> Option<Rc<crate::plugins::PluginManager>> {
        self.0.plugin_manager.borrow().clone()
    }

    /// Queues a plugin event for later forwarding - deliberately never emits
    /// directly. See `pending_plugin_events`'s doc comment on
    /// `AppStateInner` for why: file-op call sites (`delete_selected`,
    /// `paste`, `rename_selected`) call this from their async completion
    /// handlers, *before* calling `self.reload()`, so the event is queued
    /// but not yet visible to plugins; `reload()`'s `spawn_local`
    /// continuation drains and forwards this buffer as its very last step,
    /// once the store is consistent again.
    fn queue_plugin_event(
        &self,
        kind: crate::plugins::EventKind,
        payload: crate::plugins::EventPayload,
    ) {
        self.0
            .pending_plugin_events
            .borrow_mut()
            .push((kind, payload));
    }

    /// Drains `pending_plugin_events` and forwards each queued event to
    /// `plugin_manager` (if one has been set yet - see
    /// `pending_plugin_events`'s doc comment on `AppStateInner` for why
    /// absence is a normal, harmless case, e.g. the very first `reload()` in
    /// `AppState::new`). Called as the very last step of `reload()`'s
    /// `spawn_local` continuation, once the store/index/watcher for the
    /// resulting view are all consistent again - `PluginManager::emit` only
    /// enqueues + idle-schedules a drain, so this never invokes a hook
    /// synchronously either.
    fn drain_plugin_events(&self) {
        let events: Vec<_> = self
            .0
            .pending_plugin_events
            .borrow_mut()
            .drain(..)
            .collect();
        let Some(manager) = self.plugin_manager() else {
            return;
        };
        for (kind, payload) in events {
            manager.emit(kind, payload);
        }
    }

    pub fn set_bookmarks_list_box(&self, lb: &gtk::ListBox) {
        *self.0.bookmarks_list_box.borrow_mut() = Some(lb.clone());
        let state = self.clone();
        lb.connect_row_activated(move |_, row| {
            let index = row.index();
            if index >= 0
                && let Some(bookmark) = state.bookmarks().get(index as usize)
            {
                state.navigate_to(bookmark.path.clone());
            }
        });
    }

    pub fn bookmarks(&self) -> Vec<crate::core::config::Bookmark> {
        let mut bookmarks = self.0.config.snapshot().bookmarks.clone();
        bookmarks.sort_by_key(|b| b.order);
        bookmarks
    }

    pub fn add_bookmark(&self, name: String, path: PathBuf) {
        self.0.config.update(|c| {
            if c.bookmarks.iter().any(|b| b.path == path) {
                return;
            }
            let order = c
                .bookmarks
                .iter()
                .map(|b| b.order)
                .max()
                .map(|m| m + 1)
                .unwrap_or(0);
            c.bookmarks
                .push(crate::core::config::Bookmark { name, path, order });
        });
        self.refresh_bookmarks();
    }

    pub fn remove_bookmark(&self, path: &std::path::Path) {
        self.0
            .config
            .update(|c| c.bookmarks.retain(|b| b.path != path));
        self.refresh_bookmarks();
    }

    pub fn move_bookmark(&self, path: &std::path::Path, delta: i32) {
        let sorted = self.bookmarks();
        let len = sorted.len() as i32;
        let Some(index) = sorted.iter().position(|b| b.path == path) else {
            return;
        };
        let target_index = index as i32 + delta;
        if target_index < 0 || target_index >= len {
            return;
        }
        let order_a = sorted[index].order;
        let order_b = sorted[target_index as usize].order;
        let path_a = sorted[index].path.clone();
        let path_b = sorted[target_index as usize].path.clone();
        self.0.config.update(|c| {
            for b in c.bookmarks.iter_mut() {
                if b.path == path_a {
                    b.order = order_b;
                } else if b.path == path_b {
                    b.order = order_a;
                }
            }
        });
        self.refresh_bookmarks();
    }

    pub fn refresh_bookmarks(&self) {
        let list_box_opt = self.0.bookmarks_list_box.borrow().clone();
        let Some(list_box) = list_box_opt else {
            return;
        };

        while let Some(child) = list_box.first_child() {
            list_box.remove(&child);
        }

        for bookmark in self.bookmarks() {
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .margin_start(8)
                .margin_end(8)
                .margin_top(4)
                .margin_bottom(4)
                .build();

            let icon = gtk::Image::from_icon_name("folder-symbolic");
            let label = gtk::Label::builder()
                .label(&bookmark.name)
                .halign(gtk::Align::Start)
                .hexpand(true)
                .build();
            row_box.append(&icon);
            row_box.append(&label);

            let gesture = gtk::GestureClick::new();
            gesture.set_button(3);
            let state_ctx = self.clone();
            let path_ctx = bookmark.path.clone();
            let row_box_for_popover = row_box.clone();
            gesture.connect_pressed(move |_, _, x, y| {
                let popover = gtk::Popover::new();
                popover.set_parent(&row_box_for_popover);
                let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 4);

                let up_btn = gtk::Button::with_label("Move Up");
                let state_up = state_ctx.clone();
                let path_up = path_ctx.clone();
                let popover_up = popover.clone();
                up_btn.connect_clicked(move |_| {
                    popover_up.popdown();
                    state_up.move_bookmark(&path_up, -1);
                });
                menu_box.append(&up_btn);

                let down_btn = gtk::Button::with_label("Move Down");
                let state_down = state_ctx.clone();
                let path_down = path_ctx.clone();
                let popover_down = popover.clone();
                down_btn.connect_clicked(move |_| {
                    popover_down.popdown();
                    state_down.move_bookmark(&path_down, 1);
                });
                menu_box.append(&down_btn);

                let remove_btn = gtk::Button::with_label("Remove");
                let state_remove = state_ctx.clone();
                let path_remove = path_ctx.clone();
                let popover_remove = popover.clone();
                remove_btn.connect_clicked(move |_| {
                    popover_remove.popdown();
                    state_remove.remove_bookmark(&path_remove);
                });
                menu_box.append(&remove_btn);

                popover.set_child(Some(&menu_box));
                popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                popover.popup();
            });
            row_box.add_controller(gesture);

            list_box.append(&row_box);
        }
    }

    pub fn set_starred_list_box(&self, lb: &gtk::ListBox) {
        *self.0.starred_list_box.borrow_mut() = Some(lb.clone());
        let state = self.clone();
        lb.connect_row_activated(move |_, row| {
            let index = row.index();
            if index < 0 {
                return;
            }
            let Some(path) = state.starred().get(index as usize).cloned() else {
                return;
            };
            // Same dir-vs-file activation split `window.rs`'s file-view
            // `connect_activate` and `ui::recent_dialog` use: a starred
            // folder navigates in, a starred file opens with its default
            // app - starring works on either, unlike Bookmarks (folders
            // only).
            if path.is_dir() {
                state.navigate_to(path);
            } else {
                let _ = gio::AppInfo::launch_default_for_uri(
                    &gio::File::for_path(&path).uri(),
                    None::<&gio::AppLaunchContext>,
                );
            }
        });
    }

    pub fn starred(&self) -> Vec<PathBuf> {
        self.0.config.snapshot().starred.clone()
    }

    /// Toggles starred status for each of `paths` independently - a
    /// multi-selection with a mix of starred/unstarred items ends up with
    /// each one flipped, not forced to a single shared state. Simple and
    /// predictable rather than clever: matches what "toggle" literally
    /// means per item.
    pub fn toggle_starred(&self, paths: Vec<PathBuf>) {
        self.0.config.update(|c| {
            for path in &paths {
                if let Some(pos) = c.starred.iter().position(|p| p == path) {
                    c.starred.remove(pos);
                } else {
                    c.starred.push(path.clone());
                }
            }
        });
        self.refresh_starred();
    }

    pub fn remove_starred(&self, path: &std::path::Path) {
        self.0.config.update(|c| c.starred.retain(|p| p != path));
        self.refresh_starred();
    }

    pub fn refresh_starred(&self) {
        let list_box_opt = self.0.starred_list_box.borrow().clone();
        let Some(list_box) = list_box_opt else {
            return;
        };

        while let Some(child) = list_box.first_child() {
            list_box.remove(&child);
        }

        for path in self.starred() {
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .margin_start(8)
                .margin_end(8)
                .margin_top(4)
                .margin_bottom(4)
                .build();

            let icon_name = if path.is_dir() {
                "folder-symbolic"
            } else {
                "text-x-generic-symbolic"
            };
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let icon = gtk::Image::from_icon_name(icon_name);
            let label = gtk::Label::builder()
                .label(&name)
                .halign(gtk::Align::Start)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .build();
            row_box.append(&icon);
            row_box.append(&label);

            let gesture = gtk::GestureClick::new();
            gesture.set_button(3);
            let state_ctx = self.clone();
            let path_ctx = path.clone();
            let row_box_for_popover = row_box.clone();
            gesture.connect_pressed(move |_, _, x, y| {
                let popover = gtk::Popover::new();
                popover.set_parent(&row_box_for_popover);
                let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 4);

                let remove_btn = gtk::Button::with_label("Remove from Starred");
                let state_remove = state_ctx.clone();
                let path_remove = path_ctx.clone();
                let popover_remove = popover.clone();
                remove_btn.connect_clicked(move |_| {
                    popover_remove.popdown();
                    state_remove.remove_starred(&path_remove);
                });
                menu_box.append(&remove_btn);

                popover.set_child(Some(&menu_box));
                popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                popover.popup();
            });
            row_box.add_controller(gesture);

            list_box.append(&row_box);
        }
    }

    pub fn current_dir(&self) -> PathBuf {
        self.0.current_dir.borrow().clone()
    }

    pub fn navigate_to(&self, path: PathBuf) {
        let current = self.0.current_dir.borrow().clone();
        if current == path {
            return;
        }
        if !path.is_dir() {
            self.0.status_label.set_label(&format!(
                "Cannot open \"{}\": not a valid directory",
                path.display()
            ));
            self.0
                .address_entry
                .set_text(&current.display().to_string());
            return;
        }
        self.begin_navigation();
        self.0.back_stack.borrow_mut().push(current);
        self.0.forward_stack.borrow_mut().clear();
        *self.0.current_dir.borrow_mut() = path;
        self.reload();
    }

    /// Navigates to `path`'s containing directory (or `path` itself if it's
    /// already a directory) and arranges for `path` to end up selected once
    /// the target directory's contents are loaded - used by quick-open so
    /// activating a result both opens the right folder and highlights the
    /// specific file/folder the user picked.
    ///
    /// `navigate_to` no-ops (does not call `reload()`) when the target
    /// directory is already the current one, so `apply_pending_select` is
    /// also called directly here for that case - `reload()`'s callback
    /// covers every other case (an actual navigation, or a watcher-triggered
    /// reload that happens to land after this call).
    pub fn navigate_and_select(&self, path: PathBuf) {
        *self.0.pending_select.borrow_mut() = Some(path.clone());
        let target_dir = if path.is_dir() {
            path
        } else {
            path.parent().map(|p| p.to_path_buf()).unwrap_or(path)
        };
        self.navigate_to(target_dir);
        self.apply_pending_select();
    }

    /// Consumes `pending_select` (set by `navigate_and_select`) if its parent
    /// matches the current directory: walks the current (post-sort)
    /// selection model looking for a matching path and, if found, selects
    /// it. No-ops harmlessly if there's nothing pending, the pending path
    /// isn't in this directory (navigation elsewhere already happened
    /// underneath), or the walk simply doesn't find it - a best-effort
    /// polish detail, not load-bearing for quick-open's core functionality.
    fn apply_pending_select(&self) {
        let Some(target) = self.0.pending_select.borrow().clone() else {
            return;
        };
        let dir = self.current_dir();
        if target.parent() != Some(dir.as_path()) {
            return;
        }

        let model = &self.0.selection_model;
        let n = model.n_items();
        for i in 0..n {
            let Some(obj) = model.item(i) else { continue };
            let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>() else {
                continue;
            };
            let matches = boxed.borrow::<FileEntry>().path == target;
            if matches {
                model.select_item(i, true);
                *self.0.pending_select.borrow_mut() = None;
                return;
            }
        }
    }

    /// Snapshots directory + history before a navigation mutates them. Kept
    /// from the first navigation after the last landed scan, so chained
    /// navigations that never landed all roll back to what is on screen.
    fn begin_navigation(&self) {
        let mut slot = self.0.nav_snapshot.borrow_mut();
        if slot.is_none() {
            *slot = Some(NavSnapshot::capture(
                &self.0.current_dir.borrow(),
                &self.0.back_stack.borrow(),
                &self.0.forward_stack.borrow(),
            ));
        }
    }

    pub fn go_back(&self) {
        // `.pop()`'s `RefMut` temporary must be dropped before `reload()` runs
        // (which itself borrows `back_stack`) - binding it in its own `let`
        // first, rather than in the `if let` scrutinee, drops it at the end
        // of this statement instead of keeping it alive through the whole
        // `if let` body. Without this, back_stack ends up double-borrowed
        // and panics.
        if self.0.back_stack.borrow().is_empty() {
            return;
        }
        self.begin_navigation();
        let prev = self.0.back_stack.borrow_mut().pop();
        if let Some(prev) = prev {
            let current = self.0.current_dir.replace(prev);
            self.0.forward_stack.borrow_mut().push(current);
            self.reload();
        }
    }

    pub fn go_forward(&self) {
        // Same `RefMut` temporary-lifetime fix as `go_back()` above.
        if self.0.forward_stack.borrow().is_empty() {
            return;
        }
        self.begin_navigation();
        let next = self.0.forward_stack.borrow_mut().pop();
        if let Some(next) = next {
            let current = self.0.current_dir.replace(next);
            self.0.back_stack.borrow_mut().push(current);
            self.reload();
        }
    }

    pub fn go_up(&self) {
        let current = self.0.current_dir.borrow().clone();
        if let Some(parent) = current.parent() {
            self.navigate_to(parent.to_path_buf());
        }
    }

    pub fn update_status(&self) {
        let model = &self.0.selection_model;
        let total = model.n_items();
        let selection = model.selection();
        if selection.is_empty() && self.0.dir_selected.get() {
            let dir = self.0.current_dir.borrow().clone();
            let free = self
                .0
                .free_space
                .borrow()
                .as_ref()
                .filter(|(d, _)| *d == dir)
                .map(|(_, bytes)| *bytes);
            self.0
                .status_label
                .set_label(&crate::core::fs_model::dir_selected_status(
                    &dir, total, free,
                ));
            return;
        }
        let (mut dirs, mut files, mut total_size) = (0u32, 0u32, 0u64);
        for i in 0..selection.size() {
            let pos = selection.nth(i as u32);
            if let Some(obj) = model.item(pos)
                && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
            {
                let entry = boxed.borrow::<FileEntry>();
                if entry.is_dir {
                    dirs += 1;
                } else {
                    files += 1;
                    total_size += entry.size;
                }
            }
        }
        // Only trust the cached free space if it belongs to the folder on
        // screen - right after a navigation it still describes the old one.
        let free = self
            .0
            .free_space
            .borrow()
            .as_ref()
            .filter(|(dir, _)| *dir == *self.0.current_dir.borrow())
            .map(|(_, bytes)| *bytes);
        self.0
            .status_label
            .set_label(&crate::core::fs_model::status_text(
                total, dirs, files, total_size, free,
            ));
    }

    /// Re-queries free space for the current folder off the main thread and
    /// refreshes the status bar when it lands. Called on navigation and after
    /// anything that changed the folder's contents - never on selection
    /// changes, which just reuse the cached value.
    fn refresh_free_space(&self) {
        let dir = self.current_dir();
        let (sender, receiver) = async_channel::unbounded::<Option<u64>>();
        let query_dir = dir.clone();
        crate::core::runtime::RUNTIME.spawn(async move {
            let free = tokio::task::spawn_blocking(move || {
                crate::core::fs_model::free_space_blocking(&query_dir)
            })
            .await
            .ok()
            .flatten();
            let _ = sender.send(free).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(free) = receiver.recv().await
                && state.current_dir() == dir
            {
                *state.0.free_space.borrow_mut() = free.map(|bytes| (dir, bytes));
                state.update_status();
            }
        });
    }

    /// What selection-based actions act on: the real selection, or the
    /// current folder when it was selected by clicking empty space.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        crate::core::fs_model::effective_selection(
            self.selected_items(),
            self.0.dir_selected.get(),
            &self.0.current_dir.borrow(),
        )
    }

    /// The raw item selection only - never the current-folder fallback.
    pub fn selected_items(&self) -> Vec<PathBuf> {
        let bitset = self.0.selection_model.selection();
        let mut paths = Vec::new();
        for i in 0..bitset.size() {
            let pos = bitset.nth(i as u32);
            if let Some(obj) = self.0.selection_model.item(pos)
                && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
            {
                let entry = boxed.borrow::<FileEntry>();
                paths.push(entry.path.clone());
            }
        }
        paths
    }

    /// Visible (filtered/sorted) items as `(position, entry name, is_dir)`.
    fn visible_entries(&self) -> Vec<(u32, String, bool)> {
        let model = &self.0.selection_model;
        (0..model.n_items())
            .filter_map(|i| {
                let boxed = model.item(i)?.downcast::<glib::BoxedAnyObject>().ok()?;
                let entry = boxed.borrow::<FileEntry>();
                Some((i, entry.name.clone(), entry.is_dir))
            })
            .collect()
    }

    fn select_positions(&self, positions: &[u32], add: bool) {
        let model = &self.0.selection_model;
        let target = gtk::Bitset::new_empty();
        for p in positions {
            target.add(*p);
        }
        if add {
            target.union(&model.selection());
        }
        // The mask covers every row so rows outside `target` get deselected.
        let mask = gtk::Bitset::new_range(0, model.n_items());
        model.set_selection(&target, &mask);
    }

    /// Selects visible items whose name matches any `;`-separated glob.
    pub fn select_by_pattern(&self, patterns: &str, add: bool) {
        let globs = crate::core::glob::parse_patterns(patterns);
        let matched: Vec<u32> = self
            .visible_entries()
            .into_iter()
            .filter(|(_, name, _)| crate::core::glob::matches_any(&globs, name))
            .map(|(i, _, _)| i)
            .collect();
        if matched.is_empty() {
            if !add {
                self.0.selection_model.unselect_all();
            }
            self.show_toast("No items match");
            return;
        }
        self.select_positions(&matched, add);
        let n = matched.len();
        self.show_toast(&format!(
            "Selected {n} item{}",
            if n == 1 { "" } else { "s" }
        ));
    }

    pub fn invert_selection(&self) {
        let model = &self.0.selection_model;
        let current = model.selection();
        let inverted: Vec<u32> = (0..model.n_items())
            .filter(|i| !current.contains(*i))
            .collect();
        self.select_positions(&inverted, false);
    }

    /// With exactly one item selected, selects every visible item of the
    /// same kind: same lowercase extension, or all folders for a folder.
    pub fn select_same_type(&self) {
        let paths = self.selected_items();
        if paths.len() != 1 {
            return;
        }
        let key = |name: &str, is_dir: bool| -> (bool, String) {
            if is_dir {
                (true, String::new())
            } else {
                let ext = std::path::Path::new(name)
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                (false, ext)
            }
        };
        let path = &paths[0];
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let wanted = key(&name, path.is_dir());
        let matched: Vec<u32> = self
            .visible_entries()
            .into_iter()
            .filter(|(_, n, d)| key(n, *d) == wanted)
            .map(|(i, _, _)| i)
            .collect();
        self.select_positions(&matched, false);
    }

    pub fn set_clipboard(&self, mode: ClipboardMode) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        self.publish_to_system_clipboard(&paths, mode == ClipboardMode::Cut);
        *self.0.clipboard.borrow_mut() = Some((paths, mode));
    }

    fn system_clipboard(&self) -> Option<gtk::gdk::Clipboard> {
        self.window().map(|w| w.clipboard())
    }

    /// Mirrors a copy/cut onto the GDK clipboard so other apps can paste
    /// the files (`x-special/gnome-copied-files` + `text/uri-list`) or just
    /// their paths as text. The internal clipboard stays the source of truth
    /// for in-app pastes: `paste` only consults the system one when someone
    /// else owns it.
    fn publish_to_system_clipboard(&self, paths: &[PathBuf], cut: bool) {
        use crate::core::clipboard_fmt as fmt;
        let Some(clipboard) = self.system_clipboard() else {
            return;
        };
        let provider = |mime: &str, text: String| {
            gtk::gdk::ContentProvider::for_bytes(mime, &glib::Bytes::from_owned(text.into_bytes()))
        };
        let union = gtk::gdk::ContentProvider::new_union(&[
            provider(
                fmt::MIME_GNOME_COPIED_FILES,
                fmt::gnome_copied_files(paths, cut),
            ),
            provider(fmt::MIME_URI_LIST, fmt::uri_list(paths)),
            provider("text/plain;charset=utf-8", fmt::plain_paths(paths)),
        ]);
        if let Err(err) = clipboard.set_content(Some(&union)) {
            tracing::warn!("could not publish selection to the system clipboard: {err}");
        }
    }

    /// Puts newline-joined absolute paths (or bare names) of the selection
    /// on the system clipboard as text. `Copy Path` with nothing selected
    /// copies the current directory; `Copy Name` needs a selection.
    pub fn copy_selection_text(&self, names: bool) {
        let mut paths = self.selected_paths();
        if paths.is_empty() {
            if names {
                return;
            }
            paths.push(self.current_dir());
        }
        let text = if names {
            paths
                .iter()
                .map(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.display().to_string())
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            crate::core::clipboard_fmt::plain_paths(&paths)
        };
        let Some(clipboard) = self.system_clipboard() else {
            return;
        };
        clipboard.set_text(&text);
        let n = paths.len();
        let noun = if names { "name" } else { "path" };
        self.show_toast(&if n == 1 {
            format!("Copied {noun}")
        } else {
            format!("Copied {n} {noun}s")
        });
    }

    /// Pastes into the current directory. Files another application put on
    /// the system clipboard win over the internal clipboard (detected via
    /// `is_local()` - if we still own it, our own copy/cut is current);
    /// otherwise falls back to the internal clipboard.
    pub fn paste(&self) {
        use crate::core::clipboard_fmt as fmt;
        if let Some(clipboard) = self.system_clipboard() {
            let formats = clipboard.formats();
            if !clipboard.is_local()
                && (formats.contain_mime_type(fmt::MIME_GNOME_COPIED_FILES)
                    || formats.contain_mime_type(fmt::MIME_URI_LIST))
            {
                let state = self.clone();
                glib::MainContext::default().spawn_local(async move {
                    match read_system_file_payload(&clipboard).await {
                        Some((cut, paths)) => {
                            let mode = if cut {
                                ClipboardMode::Cut
                            } else {
                                ClipboardMode::Copy
                            };
                            state.transfer_paths(paths, mode, false);
                        }
                        None => state.paste_internal(),
                    }
                });
                return;
            }
        }
        self.paste_internal();
    }

    fn paste_internal(&self) {
        let clipboard = self.0.clipboard.borrow().clone();
        match clipboard {
            Some((paths, mode)) if !paths.is_empty() => self.transfer_paths(paths, mode, true),
            _ => {}
        }
    }

    /// Copies `paths` into `dest_dir`, undoable like a paste. Backs
    /// "Copy To...".
    pub fn copy_paths_into(&self, paths: Vec<PathBuf>, dest_dir: PathBuf) {
        self.transfer_paths_to(paths, dest_dir, ClipboardMode::Copy, false);
    }

    fn transfer_paths(&self, paths: Vec<PathBuf>, mode: ClipboardMode, from_internal: bool) {
        self.transfer_paths_to(paths, self.current_dir(), mode, from_internal);
    }

    /// Shared copy/move core behind paste (internal and system clipboard)
    /// and Copy To. If any target name already exists the user is asked
    /// (Skip / Keep Both / Replace) before anything runs; otherwise it goes
    /// straight through.
    fn transfer_paths_to(
        &self,
        paths: Vec<PathBuf>,
        dest: PathBuf,
        mode: ClipboardMode,
        from_internal: bool,
    ) {
        let paths = transferable_paths(paths, &dest);
        if paths.is_empty() {
            self.show_toast("Nothing to paste");
            return;
        }
        self.transfer_checking_conflicts(paths, dest, mode, from_internal);
    }

    /// Plans the transfer and either runs it (no conflicts) or asks the user
    /// which policy to apply to the conflicting names first.
    fn transfer_checking_conflicts(
        &self,
        paths: Vec<PathBuf>,
        dest: PathBuf,
        mode: ClipboardMode,
        from_internal: bool,
    ) {
        use crate::core::file_ops::{ConflictPolicy, plan_transfer};
        let conflicts: Vec<_> = plan_transfer(&paths, &dest)
            .into_iter()
            .filter(|i| i.conflict)
            .collect();
        if conflicts.is_empty() {
            self.transfer_with_policy(paths, dest, mode, from_internal, ConflictPolicy::KeepBoth);
            return;
        }
        let weak = self.downgrade();
        crate::ui::conflict_dialog::ask_conflicts(
            self.window().as_ref(),
            &conflicts,
            move |policy| {
                // The tab may have been closed while the dialog was open.
                let Some(state) = weak.upgrade() else {
                    return;
                };
                state.transfer_with_policy(
                    paths.clone(),
                    dest.clone(),
                    mode,
                    from_internal,
                    policy,
                );
            },
        );
    }

    /// Copies/moves `paths` into `dest`, resolving name conflicts with
    /// `policy`. `from_internal` clears the internal clipboard after a
    /// successful cut, since the moved sources no longer exist. Existing
    /// files are never overwritten: `Replace` first moves the old target to
    /// the trash and records that step in the same undo batch. Runs on the
    /// shared runtime with a progress bar (shown after 500 ms) and Cancel.
    pub fn transfer_with_policy(
        &self,
        paths: Vec<PathBuf>,
        dest: PathBuf,
        mode: ClipboardMode,
        from_internal: bool,
        policy: crate::core::file_ops::ConflictPolicy,
    ) {
        // Clipboards can outlive the files they name (deleted since, or an
        // unmounted drive); a folder can't go into itself, and a move into
        // the folder it is already in is a no-op.
        let paths = transferable_paths(paths, &dest);
        if paths.is_empty() {
            self.show_toast("Nothing to paste");
            return;
        }
        let event_sources = paths.clone();
        let event_dest = dest.clone();
        let undo_dest = dest.clone();

        let progress = crate::core::file_ops::TransferProgress::new();
        let token = self.0.transfer_widget.borrow().as_ref().map(|w| {
            w.begin(
                progress.clone(),
                match mode {
                    ClipboardMode::Copy => "Copying",
                    ClipboardMode::Cut => "Moving",
                },
            )
        });

        let (sender, receiver) = async_channel::unbounded::<TransferResult>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = run_transfer(paths, dest, mode, policy, progress).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let received = receiver.recv().await;
            if let (Some(token), Some(w)) = (token, state.0.transfer_widget.borrow().as_ref()) {
                w.end(token);
            }
            if let Ok(result) = received {
                let TransferResult {
                    planned,
                    done,
                    trashed,
                    error,
                    restore_errors,
                } = result;
                let count = done.len();
                let plural = if count == 1 { "" } else { "s" };
                if count > 0 {
                    if mode == ClipboardMode::Cut && from_internal && error.is_none() {
                        *state.0.clipboard.borrow_mut() = None;
                    }
                    state.queue_plugin_event(
                        crate::plugins::EventKind::FilesPasted,
                        crate::plugins::EventPayload::Pasted {
                            sources: event_sources,
                            dest: event_dest,
                        },
                    );
                    let verb = if mode == ClipboardMode::Copy {
                        "Copied"
                    } else {
                        "Moved"
                    };
                    let op = match mode {
                        ClipboardMode::Copy => crate::core::undo::UndoOp::Copy {
                            sources: done.iter().map(|(s, _)| s.clone()).collect(),
                            dest: undo_dest,
                            created: done.iter().map(|(_, d)| d.clone()).collect(),
                        },
                        ClipboardMode::Cut => crate::core::undo::UndoOp::Move { pairs: done },
                    };
                    let op = if trashed.is_empty() {
                        op
                    } else {
                        crate::core::undo::UndoOp::Batch(vec![
                            crate::core::undo::UndoOp::Trash { items: trashed },
                            op,
                        ])
                    };
                    state.0.undo_stack.push(op);
                    state.sync_undo_actions();
                    let restore_note = if restore_errors.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " (could not restore replaced files: {})",
                            restore_errors.join("; ")
                        )
                    };
                    match error {
                        None => state.show_toast(&format!("{verb} {count} item{plural}")),
                        Some(e) if e.kind() == std::io::ErrorKind::Interrupted => state
                            .show_toast_with_undo(&format!(
                                "Cancelled \u{2014} {count} item{plural} transferred{restore_note}"
                            )),
                        Some(e) => state.show_toast_with_undo(&format!(
                            "Pasted {count} of {planned}: {e}{restore_note}"
                        )),
                    }
                } else {
                    let restore_note = if restore_errors.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " (could not restore replaced files: {})",
                            restore_errors.join("; ")
                        )
                    };
                    match error {
                        None => state.show_toast("Nothing to paste"),
                        Some(e) if e.kind() == std::io::ErrorKind::Interrupted => state.show_toast(
                            &format!("Cancelled \u{2014} 0 items transferred{restore_note}"),
                        ),
                        Some(e) => state.show_toast(&format!("Paste failed: {e}{restore_note}")),
                    }
                }
                state.reload();
            } else {
                // The worker task panicked or its sender was dropped.
                state.show_toast("Transfer failed unexpectedly");
                state.reload();
            }
        });
    }

    /// Moves `sources` into `dest_dir` - backs drag-and-drop drops (both
    /// onto a folder row and onto the general file-view background; see
    /// `ui/file_view.rs`), undoable as a single batch like a Cut paste, with
    /// the same conflict dialog and progress/cancel handling.
    ///
    /// Filters out any source that is `dest_dir` itself or an ancestor of
    /// it before doing anything else: without this, dropping a folder onto
    /// itself (or one of its own descendants) would have `move_paths`'
    /// rename-then-copy-fallback try to recursively copy a directory into
    /// itself once the initial `std::fs::rename` correctly fails with
    /// EINVAL - unbounded disk growth, not just a no-op. A source whose
    /// parent already *is* `dest_dir` is filtered out too since that drop
    /// is a genuine no-op (already there).
    pub fn move_paths_into(&self, sources: Vec<PathBuf>, dest_dir: PathBuf) {
        let sources = transferable_paths(sources, &dest_dir);
        if sources.is_empty() {
            return;
        }
        self.transfer_checking_conflicts(sources, dest_dir, ClipboardMode::Cut, false);
    }

    pub fn create_new_folder(&self) {
        let parent = self.current_dir();

        let (sender, receiver) = async_channel::unbounded::<std::io::Result<PathBuf>>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::file_ops::create_unique_folder(parent).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(result) = receiver.recv().await {
                match result {
                    Ok(path) => {
                        state
                            .0
                            .undo_stack
                            .push(crate::core::undo::UndoOp::CreateFolder(path));
                        state.sync_undo_actions();
                        state.show_toast("Folder created");
                    }
                    Err(err) => {
                        eprintln!("create folder failed: {err}");
                    }
                }
                state.reload();
            }
        });
    }

    /// Creates an empty "New File" in the current directory, selects it and
    /// opens the rename prompt so it can be named straight away.
    pub fn create_new_file(&self) {
        let parent = self.current_dir();

        let (sender, receiver) = async_channel::unbounded::<std::io::Result<PathBuf>>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::file_ops::create_unique_file(parent).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(result) = receiver.recv().await {
                match result {
                    Ok(path) => {
                        state.push_created(vec![crate::core::undo::CreatedItem::EmptyFile(
                            path.clone(),
                        )]);
                        *state.0.pending_select.borrow_mut() = Some(path.clone());
                        state.reload();
                        state.rename_path(path);
                    }
                    Err(err) => {
                        eprintln!("create file failed: {err}");
                        state.show_toast(&format!("Could not create file: {err}"));
                        state.reload();
                    }
                }
            }
        });
    }

    fn push_created(&self, items: Vec<crate::core::undo::CreatedItem>) {
        if items.is_empty() {
            return;
        }
        self.0
            .undo_stack
            .push(crate::core::undo::UndoOp::Created(items));
        self.sync_undo_actions();
    }

    /// Duplicates every selected item next to itself as `name (copy).ext`,
    /// copying recursively off the main thread.
    pub fn duplicate_selected(&self) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let (sender, receiver) =
            async_channel::unbounded::<(Vec<(PathBuf, PathBuf)>, Option<std::io::Error>)>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::file_ops::duplicate_paths(paths).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok((done, err)) = receiver.recv().await {
                let count = done.len();
                state.push_created(
                    done.into_iter()
                        .map(|(src, dst)| crate::core::undo::CreatedItem::Copy { src, dst })
                        .collect(),
                );
                match err {
                    Some(err) => state.show_toast(&format!("Duplicate failed: {err}")),
                    None => state.show_toast(&format!(
                        "Duplicated {} item{}",
                        count,
                        if count == 1 { "" } else { "s" }
                    )),
                }
                state.reload();
            }
        });
    }

    /// Creates a `name (link)` symlink in the current directory for every
    /// selected item, pointing at its absolute path.
    pub fn create_links_selected(&self) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let dir = self.current_dir();
        let (sender, receiver) =
            async_channel::unbounded::<(Vec<(PathBuf, PathBuf)>, Option<std::io::Error>)>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::file_ops::create_links(paths, dir).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok((done, err)) = receiver.recv().await {
                let count = done.len();
                state.push_created(
                    done.into_iter()
                        .map(|(target, link)| crate::core::undo::CreatedItem::Symlink {
                            target,
                            link,
                        })
                        .collect(),
                );
                match err {
                    Some(err) => state.show_toast(&format!("Create link failed: {err}")),
                    None => state.show_toast(&format!(
                        "Created {} link{}",
                        count,
                        if count == 1 { "" } else { "s" }
                    )),
                }
                state.reload();
            }
        });
    }

    /// Opens a terminal in the single selected folder, else in the current
    /// directory. See `core::terminal` for how the program is chosen.
    pub fn open_terminal_here(&self) {
        let selected = self.selected_paths();
        let dir = match selected.as_slice() {
            [only] if only.is_dir() => only.clone(),
            _ => self.current_dir(),
        };
        let configured = self.0.config.snapshot().settings.terminal_command.clone();
        let env_terminal = std::env::var("TERMINAL").ok();
        let path_var = std::env::var("PATH").unwrap_or_default();
        let Some(command) = crate::core::terminal::resolve_command(
            configured.as_deref(),
            env_terminal.as_deref(),
            &path_var,
        ) else {
            self.show_toast("No terminal found - set one in Settings");
            return;
        };

        let (sender, receiver) = async_channel::unbounded::<std::io::Result<()>>();
        let program = command[0].clone();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::terminal::spawn(&command, &dir);
            let _ = sender.send(result).await;
        });
        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(Err(err)) = receiver.recv().await {
                state.show_toast(&format!("Could not start {program}: {err}"));
            }
        });
    }

    /// Asks for a destination folder, then copies (`mv == false`) or moves
    /// the selection there through the same undoable paths as paste/drop.
    pub fn transfer_selected_to(&self, mv: bool) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let dialog = gtk::FileDialog::builder()
            .title(if mv { "Move To" } else { "Copy To" })
            .accept_label(if mv { "Move" } else { "Copy" })
            .modal(true)
            .build();
        dialog.set_initial_folder(Some(&gio::File::for_path(self.current_dir())));
        let state = self.clone();
        let window = self.window();
        dialog.select_folder(window.as_ref(), gio::Cancellable::NONE, move |result| {
            // Cancelling the dialog is an Err; nothing to do.
            let Some(dest) = result.ok().and_then(|f| f.path()) else {
                return;
            };
            if mv {
                state.move_paths_into(paths, dest);
            } else {
                state.copy_paths_into(paths, dest);
            }
        });
    }

    /// Extracts a single selected `.zip`/`.tar`/`.tar.gz`/`.tgz`/
    /// `.tar.bz2`/`.tbz`/`.tbz2`/`.7z`/`.rar` file into a new sibling folder
    /// named after the archive (matching Nautilus/
    /// Thunar's "Extract Here" behavior - a dedicated subfolder, not a flat
    /// dump into the current directory, so extraction can never silently
    /// overwrite unrelated files already there). No-op if the selection
    /// isn't exactly one recognized archive file.
    pub fn extract_selected_archive(&self) {
        let paths = self.selected_paths();
        if paths.len() != 1 {
            return;
        }
        let archive_path = paths.into_iter().next().unwrap();
        let Some((dest_dir, kind)) = archive_dest_and_kind(&archive_path) else {
            return;
        };
        // Never merge into a folder that is already there.
        let dest_dir = crate::core::file_ops::unique_sibling(&dest_dir, true);
        self.extract_archive_attempt(archive_path, dest_dir, kind, None);
    }

    /// Runs one extraction attempt and reacts to its `ExtractOutcome`:
    /// `Done` reloads the view and shows a toast, a hard I/O error shows an
    /// error toast, and `PasswordRequired`/`WrongPassword` opens
    /// `ui::archive_password_dialog` and recurses with whatever password the
    /// user submits - the same attempt loop runs again, so a second wrong
    /// guess re-prompts rather than giving up. Split out of
    /// `extract_selected_archive` so that recursive retry has something to
    /// call without re-deriving `dest_dir`/`kind` from the current selection
    /// (which may have changed by the time the user answers the prompt).
    fn extract_archive_attempt(
        &self,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        kind: ArchiveKind,
        password: Option<String>,
    ) {
        let (sender, receiver) =
            async_channel::unbounded::<std::io::Result<crate::core::archive::ExtractOutcome>>();
        let archive_path_for_task = archive_path.clone();
        let dest_dir_for_task = dest_dir.clone();
        let password_for_task = password;
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = match kind {
                ArchiveKind::Zip => {
                    crate::core::archive::extract_zip(
                        archive_path_for_task,
                        dest_dir_for_task,
                        password_for_task,
                    )
                    .await
                }
                ArchiveKind::Tar => crate::core::archive::extract_tar(
                    archive_path_for_task,
                    dest_dir_for_task,
                    crate::core::archive::TarCompression::Plain,
                )
                .await
                .map(|()| crate::core::archive::ExtractOutcome::Done),
                ArchiveKind::TarGz => crate::core::archive::extract_tar(
                    archive_path_for_task,
                    dest_dir_for_task,
                    crate::core::archive::TarCompression::Gzip,
                )
                .await
                .map(|()| crate::core::archive::ExtractOutcome::Done),
                ArchiveKind::TarBz2 => crate::core::archive::extract_tar(
                    archive_path_for_task,
                    dest_dir_for_task,
                    crate::core::archive::TarCompression::Bzip2,
                )
                .await
                .map(|()| crate::core::archive::ExtractOutcome::Done),
                ArchiveKind::SevenZ => {
                    crate::core::archive::extract_7z(
                        archive_path_for_task,
                        dest_dir_for_task,
                        password_for_task,
                    )
                    .await
                }
                ArchiveKind::Rar => {
                    crate::core::archive::extract_rar(
                        archive_path_for_task,
                        dest_dir_for_task,
                        password_for_task,
                    )
                    .await
                }
            };
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            use crate::core::archive::ExtractOutcome;
            if let Ok(result) = receiver.recv().await {
                match result {
                    Ok(ExtractOutcome::Done) => {
                        state.show_toast_with_reveal("Extracted archive", dest_dir.clone());
                        state.reload();
                    }
                    Ok(
                        outcome
                        @ (ExtractOutcome::PasswordRequired | ExtractOutcome::WrongPassword),
                    ) => {
                        let archive_name = archive_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let state_submit = state.clone();
                        crate::ui::archive_password_dialog::show_archive_password_prompt(
                            state.window().as_ref(),
                            &archive_name,
                            outcome == ExtractOutcome::WrongPassword,
                            move |password| {
                                state_submit.extract_archive_attempt(
                                    archive_path.clone(),
                                    dest_dir.clone(),
                                    kind,
                                    Some(password),
                                );
                            },
                        );
                    }
                    Err(err) => {
                        eprintln!("extract failed: {err}");
                        state.show_toast(&format!("Extract failed: {err}"));
                    }
                }
            }
        });
    }

    /// Compresses every currently selected file/folder into a single
    /// `Archive.zip`/`Archive.tar.gz` (or `Archive (2).zip` etc. if that
    /// name is already taken) in the current directory. No-op if nothing is
    /// selected. `password`, when `Some`, AES-256-encrypts the result -
    /// meaningful for `Zip`/`SevenZ` only; `.tar.gz` has no native
    /// encryption format, so a password passed alongside `CompressFormat::
    /// TarGz` is silently ignored rather than erroring (the "Compress with
    /// Password\u{2026}" dialog in `ui::window` only offers Zip/7z as format
    /// choices for exactly this reason - this fallback is a defensive
    /// backstop, not a real code path).
    pub fn compress_selected(&self, format: CompressFormat, password: Option<String>) {
        let sources = self.selected_paths();
        if sources.is_empty() {
            return;
        }
        let mut dir = self.current_dir();
        // Compressing the current folder itself: put the archive beside it,
        // not inside the tree being archived.
        if sources.contains(&dir)
            && let Some(parent) = dir.parent()
        {
            dir = parent.to_path_buf();
        }
        let extension = format.extension();
        let mut dest = dir.join(format!("Archive{extension}"));
        let mut n = 2;
        while dest.exists() {
            dest = dir.join(format!("Archive ({n}){extension}"));
            n += 1;
        }

        let (sender, receiver) = async_channel::unbounded::<std::io::Result<()>>();
        let dest_for_task = dest.clone();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = match format {
                CompressFormat::Zip => {
                    crate::core::archive::create_zip(sources, dest_for_task, password).await
                }
                CompressFormat::TarGz => {
                    crate::core::archive::create_tar_gz(sources, dest_for_task).await
                }
                CompressFormat::SevenZ => {
                    crate::core::archive::create_7z(sources, dest_for_task, password).await
                }
            };
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(result) = receiver.recv().await {
                match result {
                    Ok(()) => state.show_toast_with_reveal("Created archive", dest.clone()),
                    Err(err) => {
                        eprintln!("compress failed: {err}");
                        state.show_toast(&format!("Compress failed: {err}"));
                    }
                }
                state.reload();
            }
        });
    }

    pub fn delete_selected(&self, permanent: bool) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        let heading = format!(
            "Delete {} item{}?",
            count,
            if count == 1 { "" } else { "s" }
        );
        let body = if permanent {
            "This will permanently delete the selected items. This action cannot be undone."
        } else {
            "The selected items will be moved to Trash."
        };

        let state = self.clone();
        let window = self.0.window.borrow().clone();
        crate::ui::dialogs::confirm(window.as_ref(), &heading, body, "Delete", true, move || {
            let paths = paths.clone();
            // Cloned before `RUNTIME.spawn` below moves `paths` - same
            // reasoning as `paste()`'s `event_sources`: the plugin event
            // needs its own copy of exactly what was requested, queued
            // only once the operation actually succeeds.
            let event_paths = paths.clone();
            let (sender, receiver) =
                async_channel::unbounded::<Result<Option<Vec<trash::TrashItem>>, String>>();
            crate::core::runtime::RUNTIME.spawn(async move {
                let result = if permanent {
                    crate::core::file_ops::delete_permanently(paths)
                        .await
                        .map(|_| None)
                        .map_err(|e| e.to_string())
                } else {
                    crate::core::file_ops::delete_to_trash(paths)
                        .await
                        .map(Some)
                        .map_err(|e| e.to_string())
                };
                let _ = sender.send(result).await;
            });

            let state = state.clone();
            glib::MainContext::default().spawn_local(async move {
                if let Ok(result) = receiver.recv().await {
                    match result {
                        Ok(trashed) => {
                            state.queue_plugin_event(
                                crate::plugins::EventKind::FilesDeleted,
                                crate::plugins::EventPayload::Paths(event_paths),
                            );
                            if let Some(items) = trashed {
                                let count = items.len();
                                state
                                    .0
                                    .undo_stack
                                    .push(crate::core::undo::UndoOp::Trash { items });
                                state.sync_undo_actions();
                                state.show_toast_with_undo(&format!(
                                    "{} item{} moved to Trash",
                                    count,
                                    if count == 1 { "" } else { "s" }
                                ));
                            }
                        }
                        Err(err) => {
                            eprintln!("delete failed: {err}");
                        }
                    }
                    state.reload();
                }
            });
        });
    }

    pub fn rename_selected(&self) {
        let paths = self.selected_paths();
        if paths.len() != 1 {
            return;
        }
        self.rename_path(paths.into_iter().next().unwrap());
    }

    /// Opens the rename prompt for `path` (not necessarily selected - used
    /// right after New File so the user can name it immediately).
    fn rename_path(&self, path: PathBuf) {
        let current_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();

        let state = self.clone();
        let window = self.0.window.borrow().clone();
        // Preselect only the stem so typing keeps the extension.
        let selection = crate::core::rename_name::stem_selection(&current_name, path.is_dir());
        crate::ui::dialogs::prompt_text_selecting(
            window.as_ref(),
            "Rename",
            &current_name,
            "Rename",
            Some(selection),
            move |new_name| {
                let path = path.clone();
                // Cloned before `RUNTIME.spawn` below moves `path` - the
                // plugin event's `from` needs the pre-rename path, and
                // `rename()` only hands back the new one on success.
                let event_from = path.clone();
                let (sender, receiver) = async_channel::unbounded::<std::io::Result<PathBuf>>();
                crate::core::runtime::RUNTIME.spawn(async move {
                    let result = crate::core::file_ops::rename(path, new_name).await;
                    let _ = sender.send(result).await;
                });

                let state = state.clone();
                glib::MainContext::default().spawn_local(async move {
                    if let Ok(result) = receiver.recv().await {
                        let mut renamed_current = None;
                        match result {
                            Ok(new_path) => {
                                if event_from == state.current_dir() {
                                    renamed_current = Some(new_path.clone());
                                }
                                state.queue_plugin_event(
                                    crate::plugins::EventKind::FileRenamed,
                                    crate::plugins::EventPayload::Renamed {
                                        from: event_from.clone(),
                                        to: new_path.clone(),
                                    },
                                );
                                state.0.undo_stack.push(crate::core::undo::UndoOp::Rename {
                                    from: event_from,
                                    to: new_path,
                                });
                                state.sync_undo_actions();
                                state.show_toast("Renamed");
                            }
                            Err(err) => {
                                eprintln!("rename failed: {err}");
                            }
                        }
                        // The folder being viewed was renamed: follow it.
                        match renamed_current {
                            Some(new_path) => state.navigate_to(new_path),
                            None => state.reload(),
                        }
                    }
                });
            },
        );
    }

    /// Renames every `(from, to)` pair in one batch, undoable as a single
    /// Ctrl+Z (`UndoOp::Batch`) rather than N separate entries. Used by the
    /// bulk rename dialog. Two-phase (see `file_ops::rename_batch`), so
    /// swaps and shifts are safe; on a failure the untouched items are put
    /// back and the toast reports exactly how many were renamed.
    pub fn bulk_rename(&self, renames: Vec<(PathBuf, PathBuf)>) {
        if renames.is_empty() {
            return;
        }
        let (sender, receiver) =
            async_channel::unbounded::<(Vec<(PathBuf, PathBuf)>, Option<String>)>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let (succeeded, error) = crate::core::file_ops::rename_batch(renames).await;
            let error = error.map(|e| e.to_string());
            let _ = sender.send((succeeded, error)).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok((succeeded, error)) = receiver.recv().await {
                let count = succeeded.len();
                if count > 0 {
                    let ops: Vec<crate::core::undo::UndoOp> = succeeded
                        .iter()
                        .map(|(from, to)| crate::core::undo::UndoOp::Rename {
                            from: from.clone(),
                            to: to.clone(),
                        })
                        .collect();
                    for (from, to) in &succeeded {
                        state.queue_plugin_event(
                            crate::plugins::EventKind::FileRenamed,
                            crate::plugins::EventPayload::Renamed {
                                from: from.clone(),
                                to: to.clone(),
                            },
                        );
                    }
                    state
                        .0
                        .undo_stack
                        .push(crate::core::undo::UndoOp::Batch(ops));
                    state.sync_undo_actions();
                }
                let message = match error {
                    Some(err) if count == 0 => format!("Bulk rename failed: {err}"),
                    Some(err) => format!(
                        "Renamed {count} item{}, then failed: {err}",
                        if count == 1 { "" } else { "s" }
                    ),
                    None => format!("Renamed {count} item{}", if count == 1 { "" } else { "s" }),
                };
                state.show_toast(&message);
                state.reload();
            }
        });
    }

    pub fn config(&self) -> Rc<crate::core::config::ConfigStore> {
        self.0.config.clone()
    }

    /// Persists `group_by` as the current directory's remembered grouping
    /// (per-folder, like the remembered sort) and re-renders.
    ///
    /// Calls both `apply_group_for_current_dir` (detaches/reattaches column
    /// sorters so `SortListModel` doesn't fight the manually-grouped row
    /// order, and resyncs the View menu's radio state) and `refresh`
    /// (re-runs `reload()`, which is what actually recomputes and pushes the
    /// grouped-or-not row list into the store - `last_group_by` tracking on
    /// `AppStateInner` ensures `reload()`'s flicker-fix "unchanged" check
    /// doesn't skip that repopulation just because the underlying file list
    /// itself hasn't changed). Deliberately does *not* try to hand-roll a
    /// shortcut straight from `last_entries` - `refresh()` is cheap enough
    /// here (grouping toggles are not a hot path) and reuses the exact same
    /// store-repopulation logic every other reload goes through.
    pub fn set_group_by(&self, group_by: crate::core::folder_db::GroupBy) {
        if let Some(db) = self.0.folder_db.as_ref() {
            db.set_group_by(&self.current_dir(), group_by);
        }
        self.apply_group_for_current_dir();
        self.refresh();
    }

    /// Persists the global "compact view" row-density setting and
    /// re-renders so every currently-visible row rebinds with the new
    /// density (see `last_compact_view` doc comment for why `refresh()`
    /// alone would otherwise no-op when the file list itself is unchanged).
    pub fn set_compact_view(&self, compact: bool) {
        self.0.config.update(|c| c.settings.compact_view = compact);
        self.refresh();
    }

    /// Kicks off a full background index rebuild (path list + small
    /// config-file contents) rooted at the configured `index_roots`.
    /// Fire-and-forget: the app must not block startup on this, so the
    /// actual walk runs on `RUNTIME` and results are applied to the main
    /// thread only once they arrive, via the same
    /// `RUNTIME.spawn` + `async_channel` + `spawn_local` pattern used
    /// everywhere else in this file.
    pub fn build_index_now(&self) {
        let settings = self.0.config.snapshot().settings.clone();
        let roots = settings.index_roots.clone();
        let options = crate::core::indexer::IndexOptions::from_settings(&settings);
        let path_index = self.0.path_index.clone();

        let (sender, receiver) = async_channel::unbounded::<crate::core::indexer::BuildResult>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::indexer::build_index(roots, options, path_index).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(result) = receiver.recv().await {
                let path_count = result.path_count;
                let config_count = result.config_files.len();
                if result.truncated {
                    tracing::warn!(
                        "Index build hit the {} path cap (Settings: index_max_paths) - \
                         quick open will not see everything under the index roots",
                        path_count
                    );
                }
                tracing::info!(
                    "Index build complete: {} paths, {} config files indexed",
                    path_count,
                    config_count
                );
                // The path list already went to disk in batches as the walk
                // ran; only the config-file *contents* still need writing,
                // and that goes in chunks so no single main-loop turn is
                // long enough to be visible - see `replace_config_content`.
                state.replace_config_content(result.config_files);
            }
        });
    }

    /// Keeps the index "live" for the currently open directory by
    /// piggybacking on the existing per-folder watcher rather than adding a
    /// new recursive filesystem watch: drops this directory's stale rows and
    /// replaces them with fresh ones built from `entries` (the
    /// just-rescanned `FileEntry` list for `dir`).
    ///
    /// This used to filter and deep-clone the *entire* in-memory index to
    /// remove one folder's worth of entries - hundreds of megabytes copied,
    /// and the replaced copy then freed on the GTK main thread, on every
    /// single navigation. It is now an indexed `DELETE ... WHERE parent = ?`
    /// plus an insert of just this folder's files, and nothing about it
    /// touches the main thread at all.
    fn patch_index_for_dir(&self, dir: &Path, entries: &[FileEntry]) {
        let Some(path_index) = self.0.path_index.clone() else {
            return;
        };
        let dir = dir.to_path_buf();
        let paths: Vec<PathBuf> = entries.iter().map(|entry| entry.path.clone()).collect();

        crate::core::runtime::RUNTIME.spawn(async move {
            let result = tokio::task::spawn_blocking(move || path_index.replace_dir(&dir, &paths))
                .await
                .map_err(|e| e.to_string());
            match result {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!("Failed to patch the path index: {e}"),
                Err(e) => tracing::error!("patch_index_for_dir task panicked: {e}"),
            }
        });
    }

    /// Fuzzy-searches the path index for `query` in the background and
    /// invokes `on_results` with up to `limit` best-scoring paths.
    ///
    /// Two stages, both inside one `spawn_blocking`: SQL narrows the index
    /// down to at most `QUICK_OPEN_CANDIDATE_LIMIT` plausible rows (see
    /// `PathIndexDb::search_candidates` for why that can't drop a row nucleo
    /// would have matched), then nucleo scores and ranks exactly as it
    /// always did - just over a bounded candidate set instead of a
    /// million-entry `Vec` held in memory for the whole session.
    ///
    /// Never runs on the GTK main thread: nucleo-matcher's `match_list` is
    /// explicitly documented as unsuitable for large item counts on the
    /// calling thread, and the SQL stage scans an on-disk table.
    pub fn search_quick_open(
        &self,
        query: String,
        limit: usize,
        on_results: impl Fn(Vec<PathBuf>) + 'static,
    ) {
        let Some(path_index) = self.0.path_index.clone() else {
            on_results(Vec::new());
            return;
        };

        let (sender, receiver) = async_channel::unbounded::<Vec<PathBuf>>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = match tokio::task::spawn_blocking(move || {
                use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
                use nucleo_matcher::{Config as NucleoConfig, Matcher};

                let candidates = path_index.search_candidates(&query, QUICK_OPEN_CANDIDATE_LIMIT);
                let mut matcher = Matcher::new(NucleoConfig::DEFAULT);
                let pattern = Pattern::parse(&query, CaseMatching::Smart, Normalization::Smart);
                let matches = pattern.match_list(candidates.iter(), &mut matcher);
                matches
                    .into_iter()
                    .take(limit)
                    .map(|(item, _score)| PathBuf::from(item))
                    .collect::<Vec<PathBuf>>()
            })
            .await
            {
                Ok(result) => result,
                Err(e) => {
                    // Never let a panicked/cancelled background match task
                    // abort the whole GTK app - log and report "no matches"
                    // for this one search instead.
                    tracing::error!("search_quick_open background task failed: {}", e);
                    Vec::new()
                }
            };
            let _ = sender.send(result).await;
        });

        glib::MainContext::default().spawn_local(async move {
            if let Ok(result) = receiver.recv().await {
                on_results(result);
            }
        });
    }

    /// Replaces the content-search corpus with `entries`, a few hundred rows
    /// per main-loop turn.
    ///
    /// This used to be a single `IndexDb::replace_all` call straight from
    /// the index-build continuation: one `DELETE` plus one `INSERT` per
    /// config file - tens of thousands of rows, each up to
    /// `index_max_config_bytes` of text - in one synchronous transaction on
    /// the GTK main thread, and repeated once per open tab. That was the
    /// single longest stall in the app.
    ///
    /// `IndexDb` still stays on the main thread (its documented threading
    /// contract, unchanged - see `index_db.rs`); what changed is that the
    /// work is spread across idle turns instead of done in one, so the main
    /// loop keeps servicing input throughout. Each chunk is dropped as soon
    /// as it is written, so the whole corpus is never resident alongside the
    /// database's copy of it.
    fn replace_config_content(&self, entries: Vec<crate::core::indexer::ConfigFileEntry>) {
        let Some(db) = self.0.index_db.clone() else {
            return;
        };
        if let Err(e) = db.begin_replace() {
            tracing::warn!("Failed to start the content index replace: {}", e);
            return;
        }

        let generation = self.0.config_index_generation.get() + 1;
        self.0.config_index_generation.set(generation);
        let state = self.clone();

        // Reversed so each turn can `pop` its chunk off the end - `remove(0)`
        // or `drain(..n)` would shift the remaining tens of thousands of
        // entries every single turn.
        let mut remaining = entries;
        remaining.reverse();
        let remaining = std::cell::RefCell::new(remaining);
        glib::source::idle_add_local(move || {
            // A newer replace has started and already cleared the table -
            // continuing would write this build's rows back into the new
            // build's corpus.
            if state.0.config_index_generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            let mut chunk = Vec::with_capacity(CONFIG_CONTENT_CHUNK);
            {
                let mut remaining = remaining.borrow_mut();
                for _ in 0..CONFIG_CONTENT_CHUNK {
                    match remaining.pop() {
                        Some(entry) => chunk.push(entry),
                        None => break,
                    }
                }
            }
            if chunk.is_empty() {
                if let Err(e) = db.finish_replace() {
                    tracing::warn!("Failed to commit the content index replace: {}", e);
                }
                return glib::ControlFlow::Break;
            }
            if let Err(e) = db.insert_chunk(&chunk) {
                tracing::warn!("Failed to write a content index chunk: {}", e);
            }
            glib::ControlFlow::Continue
        });
    }

    /// Searches indexed small config-file contents for `query`. Synchronous:
    /// `IndexDb` queries must stay on the main thread per its own documented
    /// constraint, and small-config-file row counts keep this fast enough to
    /// call directly from a debounced UI callback.
    pub fn search_config_content(
        &self,
        query: &str,
        limit: usize,
    ) -> Vec<crate::core::index_db::ConfigMatch> {
        self.0
            .index_db
            .as_ref()
            .map(|db| db.search_content(query, limit))
            .unwrap_or_default()
    }

    /// Plans, confirms, and (only after explicit confirmation) executes an
    /// "Organize now" pass: on-demand only, never triggered by the file
    /// watcher or any background/automatic path. `auto_organize` on a rule
    /// means "eligible when Organize is explicitly run", not "runs
    /// unattended" - see core::organize for the planning/execution split.
    /// Renames a mounted drive's filesystem label via UDisks2
    /// (`core::drives::set_drive_label`). `device` is the bare `lsblk` name
    /// (e.g. "sdb1") the sidebar's Drives row captured when it was built.
    /// Shows a toast either way; the sidebar row's own label text is
    /// updated by the caller (`ui::sidebar`) directly on success, matching
    /// how this app treats the Drives list generally - auto-populated, not
    /// stored on `AppState` the way Bookmarks/Starred are, so there's no
    /// `refresh_drives()` to call here.
    pub fn rename_drive(&self, device: String, new_label: String, on_success: impl Fn() + 'static) {
        let (sender, receiver) = async_channel::unbounded::<zbus::Result<()>>();
        let device_for_task = device.clone();
        let new_label_for_task = new_label.clone();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result =
                crate::core::drives::set_drive_label(&device_for_task, &new_label_for_task).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(result) = receiver.recv().await {
                match result {
                    Ok(()) => {
                        state.show_toast("Drive renamed");
                        on_success();
                    }
                    Err(err) => {
                        eprintln!("rename drive failed: {err}");
                        state.show_toast(&format!("Rename failed: {err}"));
                    }
                }
            }
        });
    }

    pub fn organize_now(&self) {
        let dir = self.current_dir();
        let rules = self.0.config.snapshot().category_rules.clone();
        let window = self.0.window.borrow().clone();
        let state = self.clone();

        let (sender, receiver) = async_channel::unbounded::<
            std::io::Result<Vec<crate::core::organize::OrganizePlanItem>>,
        >();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::organize::plan_organize(dir, rules).await;
            let _ = sender.send(result).await;
        });

        glib::MainContext::default().spawn_local(async move {
            if let Ok(Ok(plan)) = receiver.recv().await {
                if plan.is_empty() {
                    state.0.status_label.set_label(
                        "Nothing to organize \u{2014} no files match an auto-organize rule.",
                    );
                    return;
                }
                let subfolders: std::collections::BTreeSet<String> = plan
                    .iter()
                    .filter_map(|item| {
                        item.to
                            .parent()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().into_owned())
                    })
                    .collect();
                let body = format!(
                    "{} file{} will be organized into {} subfolder{} ({}).",
                    plan.len(),
                    if plan.len() == 1 { "" } else { "s" },
                    subfolders.len(),
                    if subfolders.len() == 1 { "" } else { "s" },
                    subfolders.into_iter().collect::<Vec<_>>().join(", ")
                );
                let state_confirm = state.clone();
                crate::ui::dialogs::confirm(
                    window.as_ref(),
                    "Organize files?",
                    &body,
                    "Organize",
                    false,
                    move || {
                        let plan = plan.clone();
                        let state_execute = state_confirm.clone();
                        let (sender2, receiver2) =
                            async_channel::unbounded::<std::io::Result<usize>>();
                        crate::core::runtime::RUNTIME.spawn(async move {
                            let result = crate::core::organize::execute_organize(plan).await;
                            let _ = sender2.send(result).await;
                        });
                        glib::MainContext::default().spawn_local(async move {
                            if let Ok(result) = receiver2.recv().await {
                                match result {
                                    Ok(0) => {}
                                    Ok(n) => state_execute.show_toast(&format!(
                                        "Skipped {n} file{} that already exist{}",
                                        if n == 1 { "" } else { "s" },
                                        if n == 1 { "s" } else { "" }
                                    )),
                                    Err(err) => eprintln!("organize failed: {err}"),
                                }
                                state_execute.reload();
                            }
                        });
                    },
                );
            }
        });
    }

    pub fn refresh(&self) {
        self.reload();
    }

    /// Turns a full (path-sorted) scan of `dir` into what the file view
    /// shows: applies the hidden-files toggle and the Ctrl+F filter,
    /// repopulates `store` if the result differs from what is displayed, and
    /// updates the empty-state placeholder. Returns whether `store` was
    /// actually rewritten.
    ///
    /// This is the one place scan results become list items (deliberately
    /// not `fs_model::scan_directory`, so the indexer and any other scanner
    /// are unaffected by view toggles).
    fn populate_store(
        &self,
        dir: &Path,
        all: Vec<FileEntry>,
        selection_to_restore: Option<std::collections::HashSet<PathBuf>>,
    ) -> bool {
        let settings = self.0.config.snapshot().settings.clone();
        let compact_view = settings.compact_view;
        let zoom = settings.zoom_level;
        let filter = self.0.filter.borrow().clone();
        let entries =
            crate::core::view_filter::visible_entries(&all, settings.show_hidden, &filter);

        let group_by = self
            .0
            .folder_db
            .as_ref()
            .and_then(|db| db.get_group_by(dir))
            .unwrap_or(crate::core::folder_db::GroupBy::None);

        // Grouping/density/zoom are pure display-time toggles, not part of
        // `FileEntry` content, so the flicker-fix comparison must fold them
        // in too - otherwise toggling one on an otherwise-unchanged
        // directory would hit the "unchanged" fast path and silently fail to
        // re-render (see `last_group_by`/`last_compact_view`). The hidden
        // toggle and the filter need no tracking: they change `entries`.
        let unchanged = *self.0.last_entries.borrow() == entries
            && self.0.last_group_by.get() == group_by
            && self.0.last_compact_view.get() == compact_view
            && self.0.last_zoom.get() == zoom;

        if !unchanged {
            // Plugin column values are cached per (column_id, path) - see
            // `PluginRegistry::column_value`'s doc comment. Real content
            // changes must invalidate the whole cache; a no-op reload never
            // reaches this branch.
            if let Some(manager) = self.plugin_manager() {
                manager.registry().clear_column_cache();
            }

            // The store only ever holds real, scanned entries - "group by
            // date" is a display-time transform applied by
            // `apply_group_for_current_dir` via `sort_model`'s section
            // sorter and the `ColumnView`'s header factory.
            let objects: Vec<glib::BoxedAnyObject> = entries
                .iter()
                .cloned()
                .map(glib::BoxedAnyObject::new)
                .collect();
            self.0.store.remove_all();
            self.0.store.extend_from_slice(&objects);

            // Restore whatever was selected before the store was wiped,
            // matching by path rather than index. `select_item(pos, false)`
            // - not unselecting the rest - so each match accumulates onto
            // the same multi-selection.
            if let Some(paths) = &selection_to_restore
                && !paths.is_empty()
            {
                let model = &self.0.selection_model;
                for i in 0..model.n_items() {
                    if let Some(obj) = model.item(i)
                        && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
                        && paths.contains(&boxed.borrow::<FileEntry>().path)
                    {
                        model.select_item(i, false);
                    }
                }
            }

            *self.0.last_entries.borrow_mut() = entries.clone();
            self.0.last_group_by.set(group_by);
            self.0.last_compact_view.set(compact_view);
            self.0.last_zoom.set(zoom);
        }

        let kind = crate::core::view_filter::empty_kind(
            &all,
            entries.len(),
            settings.show_hidden,
            &filter,
        );
        *self.0.last_scan.borrow_mut() = Some((dir.to_path_buf(), all));
        self.update_empty_state(kind);
        !unchanged
    }

    fn update_empty_state(&self, kind: crate::core::view_filter::EmptyKind) {
        use crate::core::view_filter::EmptyKind;
        let Some(page) = self.0.empty_page.borrow().clone() else {
            return;
        };
        let (icon, title, description) = match kind {
            EmptyKind::NotEmpty => {
                page.set_visible(false);
                page.set_child(None::<&gtk::Widget>);
                return;
            }
            EmptyKind::Empty => ("folder-symbolic", "Folder is empty", None),
            EmptyKind::NoMatches => ("system-search-symbolic", "No matches", None),
            EmptyKind::OnlyHidden => (
                "folder-symbolic",
                "Folder is empty",
                Some("Only hidden files \u{2014} press Ctrl+H to show them"),
            ),
        };
        Self::present_page(&page, Some(icon), title, description);
    }

    /// Fills the overlay status page; clears any spinner a previous
    /// "Loading..." state left in it.
    fn present_page(
        page: &adw::StatusPage,
        icon: Option<&str>,
        title: &str,
        description: Option<&str>,
    ) {
        page.set_child(None::<&gtk::Widget>);
        page.set_icon_name(icon);
        page.set_title(title);
        page.set_description(description);
        page.set_visible(true);
    }

    /// Shown only when a navigation's scan is still running after a short
    /// grace period (see `reload`).
    fn show_loading_page(&self) {
        let Some(page) = self.0.empty_page.borrow().clone() else {
            return;
        };
        Self::present_page(&page, None, "Loading\u{2026}", None);
        let spinner = adw::Spinner::new();
        spinner.set_width_request(32);
        spinner.set_height_request(32);
        spinner.set_halign(gtk::Align::Center);
        page.set_child(Some(&spinner));
    }

    /// Error presentation for a folder that can't be listed (permissions
    /// removed, deleted underneath us, ...), based on `last_scan_error`.
    fn show_error_page(&self, detail: &str) {
        let Some(page) = self.0.empty_page.borrow().clone() else {
            return;
        };
        let Some(kind) = self.last_scan_error() else {
            return;
        };
        let (icon, title, description) = scan_error_text(kind, detail);
        Self::present_page(&page, Some(icon), title, Some(&description));
    }

    /// Re-presents the cached scan under the current view settings (hidden
    /// toggle, filter, zoom) without touching the disk. A no-op until the
    /// first scan of the current folder has landed - that scan will pick the
    /// settings up itself.
    fn reapply_cached(&self) {
        let dir = self.current_dir();
        let cached = match self.0.last_scan.borrow().as_ref() {
            Some((scan_dir, all)) if *scan_dir == dir => Some(all.clone()),
            _ => None,
        };
        let Some(all) = cached else {
            return;
        };
        let selected: std::collections::HashSet<PathBuf> =
            self.selected_items().into_iter().collect();
        self.populate_store(&dir, all, Some(selected));
        self.update_status();
    }

    /// Runs `f` on every live tab's state (this one included).
    fn for_each_tab(f: impl Fn(&AppState)) {
        let live: Vec<AppState> = ALL_STATES.with(|all| {
            let mut all = all.borrow_mut();
            all.retain(|weak| weak.strong_count() > 0);
            all.iter()
                .filter_map(|weak| weak.upgrade())
                .filter(|inner| !inner.torn_down.get())
                .map(AppState)
                .collect()
        });
        for state in &live {
            f(state);
        }
    }

    /// Pushes the persisted toggle states into this tab's stateful actions
    /// (a toggle made in another tab must show up in this tab's View menu).
    fn sync_view_actions(&self) {
        let settings = self.0.config.snapshot().settings.clone();
        if let Some(action) = self.win_action("show-hidden") {
            action.set_state(&settings.show_hidden.to_variant());
        }
        if let Some(action) = self.win_action("folders-first") {
            action.set_state(&settings.folders_first.to_variant());
        }
    }

    pub fn set_show_hidden(&self, show: bool) {
        self.0.config.update(|c| c.settings.show_hidden = show);
        Self::for_each_tab(|tab| {
            tab.sync_view_actions();
            tab.reapply_cached();
        });
    }

    pub fn set_folders_first(&self, first: bool) {
        self.0.config.update(|c| c.settings.folders_first = first);
        // The sorters capture the flag, so they must be rebuilt;
        // `apply_group_for_current_dir` reinstalls them and then restores the
        // folder's remembered sort.
        Self::for_each_tab(|tab| {
            tab.sync_view_actions();
            tab.apply_group_for_current_dir();
        });
    }

    /// Sets the icon zoom step (clamped) for every tab.
    pub fn set_zoom_level(&self, level: i32) {
        let level = level.clamp(crate::core::config::ZOOM_MIN, crate::core::config::ZOOM_MAX);
        if level == self.0.config.snapshot().settings.zoom_level {
            return;
        }
        self.0.config.update(|c| c.settings.zoom_level = level);
        Self::for_each_tab(|tab| tab.reapply_cached());
    }

    pub fn zoom_by(&self, delta: i32) {
        let current = self.0.config.snapshot().settings.zoom_level;
        self.set_zoom_level(current + delta);
    }

    /// Wires up the Ctrl+F filter bar (see `ui::window::build_tab`).
    pub fn set_filter_widgets(&self, bar: gtk::SearchBar, entry: gtk::SearchEntry) {
        *self.0.filter_widgets.borrow_mut() = Some((bar, entry));
    }

    pub fn set_empty_page(&self, page: adw::StatusPage) {
        *self.0.empty_page.borrow_mut() = Some(page);
    }

    /// Applies a new name filter (case-insensitive substring; empty = off) to
    /// the cached scan.
    pub fn set_filter(&self, text: &str) {
        if *self.0.filter.borrow() == text {
            return;
        }
        *self.0.filter.borrow_mut() = text.to_string();
        self.reapply_cached();
    }

    /// Drops the filter during a navigation `reload()`: the filter state is
    /// reset first (so the widgets' change handlers see "no change" and do
    /// not trigger a redundant repopulation of the folder being left).
    fn reset_filter_for_navigation(&self) {
        if self.0.filter.borrow().is_empty() {
            return;
        }
        self.0.filter.borrow_mut().clear();
        let widgets = self.0.filter_widgets.borrow().clone();
        if let Some((bar, entry)) = widgets {
            entry.set_text("");
            bar.set_search_mode(false);
        }
    }

    /// After a failed scan of a newly-entered directory: restores the
    /// snapshot taken when the navigation began (directory, both history
    /// stacks, address bar), then reloads the directory still on screen.
    fn roll_back_failed_navigation(&self, failed: &Path) {
        if self.0.current_dir.borrow().as_path() != failed {
            return;
        }
        let Some(snapshot) = self.0.nav_snapshot.borrow_mut().take() else {
            return;
        };
        if snapshot.current_dir == failed {
            return;
        }
        self.0.address_entry.set_text(&snapshot.address_text);
        snapshot.restore(
            &mut self.0.current_dir.borrow_mut(),
            &mut self.0.back_stack.borrow_mut(),
            &mut self.0.forward_stack.borrow_mut(),
        );
        // `reload` resyncs the address bar (address_bar_dir != prev) and the
        // nav buttons.
        self.reload();
    }

    fn reload(&self) {
        if self.0.torn_down.get() {
            return;
        }
        let dir = self.0.current_dir.borrow().clone();
        // Continuous fs events in a slow directory used to supersede every
        // scan before it could land; a same-directory request now just marks
        // one more refresh as wanted. Only a different directory bumps the
        // generation and invalidates the older scan.
        if plan_reload(self.0.in_flight_dir.borrow().as_deref(), &dir) == ReloadPlan::Coalesce {
            self.0.reload_pending.set(true);
            return;
        }
        self.0.reload_pending.set(false);
        *self.0.in_flight_dir.borrow_mut() = Some(dir.clone());
        let generation = self.0.reload_generation.get().wrapping_add(1);
        self.0.reload_generation.set(generation);
        // `reload` runs on *every* watcher-triggered refresh (every
        // `watcher_debounce_ms`, on any fs event in the watched dir) as well
        // as on real navigation, so it can't just always resync the address
        // bar - that would wipe out whatever the user is mid-typing there.
        // A focus check doesn't work as the guard: a GTK4 gtk::Entry
        // delegates keyboard focus to its internal GtkText child, so
        // `address_entry.has_focus()` is false the whole time the user is
        // actually typing. Instead we track the directory the address bar
        // was last synced to (`address_bar_dir`): real navigation always
        // changes `current_dir`, so it always updates both the bar and this
        // field together; a same-directory watcher reload sees the field
        // already matching `dir` and leaves the entry alone, so it never
        // clobbers an in-progress edit. The text-equality check on top
        // avoids resetting the entry's cursor/selection (`set_text` does
        // that unconditionally) on a redundant sync.
        if self.0.address_bar_dir.borrow().as_deref() != Some(dir.as_path()) {
            let dir_text = dir.display().to_string();
            if self.0.address_entry.text() != dir_text {
                self.0.address_entry.set_text(&dir_text);
            }
            *self.0.address_bar_dir.borrow_mut() = Some(dir.clone());
            self.set_dir_selected(false);
            // Cloned out so a callback that re-enters `AppState` can't hit
            // a held `RefCell` borrow.
            let callback = self.0.on_dir_changed.borrow().clone();
            if let Some(callback) = callback {
                callback(&dir);
            }
        }
        self.0
            .back_button
            .set_sensitive(!self.0.back_stack.borrow().is_empty());
        self.0
            .forward_button
            .set_sensitive(!self.0.forward_stack.borrow().is_empty());
        self.0.up_button.set_sensitive(dir.parent().is_some());

        // Computed synchronously, before any async hand-off, so a
        // watcher-triggered reload of the *same* directory (dir unchanged)
        // is correctly distinguished from an actual navigation - the former
        // must not re-trigger sort-reapplication (would fight a just-clicked
        // column sort).
        let is_new_dir = self.0.last_sorted_dir.borrow().as_deref() != Some(dir.as_path());

        if is_new_dir {
            // Only a slow scan (network mount, huge folder) gets a spinner;
            // a fast one lands before the timer fires and never flashes it.
            let state = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                if state.0.reload_generation.get() == generation
                    && state.0.scan_landed_generation.get() != generation
                {
                    state.show_loading_page();
                }
            });
        }

        let scan_dir = dir.clone();
        // A `Result`, not a bare `Vec`: a failed scan (unreadable directory,
        // deleted mid-navigation) used to send nothing at all, so the
        // continuation below never ran and the view silently kept showing
        // the *previous* directory - indistinguishable from the app hanging.
        let (sender, receiver) =
            async_channel::unbounded::<Result<Vec<FileEntry>, std::io::Error>>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = crate::core::fs_model::scan_directory(scan_dir).await;
            let _ = sender.send(result).await;
        });

        let state = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let received = receiver.recv().await;
            // Superseded by a newer reload (or the tab was closed).
            if state.0.reload_generation.get() != generation {
                return;
            }
            *state.0.in_flight_dir.borrow_mut() = None;
            let Ok(scanned) = received else {
                return;
            };
            state.0.scan_landed_generation.set(generation);
            let entries = match scanned {
                Ok(entries) => {
                    *state.0.last_scan_error.borrow_mut() = None;
                    if state.current_dir() == dir {
                        // The navigation (if any) landed: nothing to roll back.
                        *state.0.nav_snapshot.borrow_mut() = None;
                    }
                    Some(entries)
                }
                Err(err) => {
                    tracing::warn!("Failed to scan {:?}: {}", dir, err);
                    *state.0.last_scan_error.borrow_mut() = Some(err.kind());
                    // The folder on screen vanished (trashed, deleted, moved
                    // away): fall back to the nearest ancestor that exists.
                    if !is_new_dir
                        && err.kind() == std::io::ErrorKind::NotFound
                        && state.current_dir() == dir
                        && let Some(ancestor) =
                            crate::core::fs_model::nearest_existing_ancestor(&dir)
                    {
                        state.navigate_to(ancestor);
                        return;
                    }
                    if is_new_dir {
                        state.show_toast(&format!("Couldn't open {}: {err}", dir.display()));
                        state.roll_back_failed_navigation(&dir);
                    }
                    // Still on the broken folder (it became unreadable or was
                    // deleted while shown, or there was nowhere to roll back
                    // to): replace the stale listing with an error page.
                    if state.current_dir() == dir {
                        state.0.store.remove_all();
                        state.0.last_entries.borrow_mut().clear();
                        *state.0.last_scan.borrow_mut() = None;
                        state.update_status();
                        state.show_error_page(&err.to_string());
                    }
                    None
                }
            };
            if let Some(mut entries) = entries {
                // read_dir order isn't stable across calls even when nothing
                // changed, so compare sorted snapshots - otherwise every
                // watcher-triggered reload (every debounce_ms, on any fs
                // event) would look "different" and force a destructive
                // store.remove_all() + repopulate, flashing the view empty
                // and wiping the current selection even when nothing
                // actually changed on disk.
                entries.sort_by(|a, b| a.path.cmp(&b.path));

                // A real navigation drops the Ctrl+F filter before anything
                // is populated, so the new folder never appears pre-filtered.
                if is_new_dir {
                    state.reset_filter_for_navigation();
                }

                // A watcher-triggered reload of the *same* directory used to
                // silently drop the multi-selection: `store.remove_all()` +
                // `extend_from_slice()` always produces a fresh, unselected
                // model, even when the fs event that triggered this reload
                // had nothing to do with the selected rows. Snapshot the
                // selected *paths* (not indices) before the store is
                // touched, so they can be restored by identity afterwards -
                // sort/insertion order into the store isn't guaranteed
                // stable across a rescan. Only for `!is_new_dir`: an actual
                // navigation should legitimately start with nothing
                // selected.
                let selection_to_restore: Option<std::collections::HashSet<PathBuf>> =
                    if !is_new_dir {
                        Some(state.selected_items().into_iter().collect())
                    } else {
                        None
                    };

                let scan_changed = state
                    .0
                    .last_scan
                    .borrow()
                    .as_ref()
                    .is_none_or(|(d, previous)| d != &dir || *previous != entries);
                let displayed_changed =
                    state.populate_store(&dir, entries.clone(), selection_to_restore);
                if scan_changed {
                    state.patch_index_for_dir(&dir, &entries);
                }
                if is_new_dir || displayed_changed {
                    state.refresh_free_space();
                }
                state.update_status();
                state.apply_pending_select();

                if is_new_dir {
                    state.apply_group_for_current_dir();
                    *state.0.last_sorted_dir.borrow_mut() = Some(dir.clone());
                    // Only a real navigation, never a same-dir watcher
                    // refresh - `is_new_dir` was computed above, before this
                    // async hand-off, precisely so it reflects the directory
                    // that was current *before* this reload started.
                    state.queue_plugin_event(
                        crate::plugins::EventKind::DirChanged,
                        crate::plugins::EventPayload::Dir(dir.clone()),
                    );
                }
                // Re-checked here rather than alongside `is_new_dir` above:
                // `AppState::new` calls `reload()` and *then*
                // `start_watching()`, so a flag computed before the async
                // hand-off is always stale by the time this runs and made
                // startup tear down the just-created watcher and spawn a
                // second receive loop for it. Reading `watched_dir` now
                // still correctly skips the re-watch on a same-directory
                // watcher refresh, which is what the flag was for.
                let needs_rewatch = state.0.watched_dir.borrow().as_deref() != Some(dir.as_path());
                if needs_rewatch {
                    state.start_watching(&dir);
                }

                // Very last step: the store/index/watcher for this view are
                // all consistent again now, so any events queued above (or
                // earlier, by delete/paste/rename call sites, before they
                // called `reload()`) are safe to forward to plugins.
                state.drain_plugin_events();
            }
            // A same-directory refresh was requested while this scan ran.
            if state.0.reload_pending.replace(false) {
                state.reload();
            }
        });
    }
}

/// Icon, title and description for the error page of a failed folder scan.
fn scan_error_text(kind: std::io::ErrorKind, detail: &str) -> (&'static str, &'static str, String) {
    use std::io::ErrorKind;
    match kind {
        ErrorKind::PermissionDenied => (
            "dialog-password-symbolic",
            "No Permission",
            "You don't have access to this folder".to_string(),
        ),
        ErrorKind::NotFound => (
            "action-unavailable-symbolic",
            "Folder Not Found",
            "It may have been moved or deleted".to_string(),
        ),
        _ => (
            "dialog-error-symbolic",
            "Couldn't Open Folder",
            detail.to_string(),
        ),
    }
}

#[cfg(test)]
mod scan_error_tests {
    use super::scan_error_text;
    use std::io::ErrorKind;

    #[test]
    fn maps_error_kinds_to_titles() {
        assert_eq!(
            scan_error_text(ErrorKind::PermissionDenied, "x").1,
            "No Permission"
        );
        assert_eq!(
            scan_error_text(ErrorKind::NotFound, "x").1,
            "Folder Not Found"
        );
        let other = scan_error_text(ErrorKind::TimedOut, "timed out");
        assert_eq!(other.1, "Couldn't Open Folder");
        assert_eq!(other.2, "timed out");
    }
}

#[cfg(test)]
mod move_guard_tests {
    use super::is_move_into_self_or_descendant;
    use std::path::PathBuf;

    #[test]
    fn allows_moving_into_a_genuinely_different_directory() {
        let src = PathBuf::from("/a/file.txt");
        let dest = PathBuf::from("/b");
        assert!(!is_move_into_self_or_descendant(&src, &dest));
    }

    #[test]
    fn rejects_no_op_drop_onto_current_parent() {
        let src = PathBuf::from("/a/file.txt");
        let dest = PathBuf::from("/a");
        assert!(is_move_into_self_or_descendant(&src, &dest));
    }

    #[test]
    fn rejects_dropping_a_folder_onto_itself() {
        let src = PathBuf::from("/a/dir");
        let dest = PathBuf::from("/a/dir");
        assert!(is_move_into_self_or_descendant(&src, &dest));
    }

    #[test]
    fn rejects_dropping_a_folder_onto_its_own_descendant() {
        // This is the dangerous case: without the guard, `move_paths`'
        // rename-then-copy-fallback would try to recursively copy "/a/dir"
        // into "/a/dir/nested" - i.e. into itself - once the initial
        // `std::fs::rename` correctly fails with EINVAL.
        let src = PathBuf::from("/a/dir");
        let dest = PathBuf::from("/a/dir/nested");
        assert!(is_move_into_self_or_descendant(&src, &dest));
    }

    #[test]
    fn allows_moving_a_folder_into_an_unrelated_folder_with_a_similar_prefix() {
        // "/a/dir2" is NOT a descendant of "/a/dir" even though it shares a
        // string prefix - `Path::starts_with` is component-wise, not a
        // naive string prefix check, and this guards against a regression
        // to the naive (wrong) version.
        let src = PathBuf::from("/a/dir");
        let dest = PathBuf::from("/a/dir2");
        assert!(!is_move_into_self_or_descendant(&src, &dest));
    }
}

#[cfg(test)]
mod archive_kind_tests {
    use super::{ArchiveKind, archive_dest_and_kind};
    use std::path::PathBuf;

    #[test]
    fn zip_strips_the_single_extension() {
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/photos.zip")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/photos"));
        assert_eq!(kind, ArchiveKind::Zip);
    }

    #[test]
    fn seven_z_strips_the_single_extension() {
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/backup.7z")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/backup"));
        assert_eq!(kind, ArchiveKind::SevenZ);
    }

    #[test]
    fn plain_tar_strips_the_single_extension() {
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/backup.tar")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/backup"));
        assert_eq!(kind, ArchiveKind::Tar);
    }

    #[test]
    fn tar_gz_strips_the_compound_extension_not_just_the_last_one() {
        // The whole reason this needs its own function instead of
        // `Path::file_stem` (which only ever strips one extension):
        // "archive.tar.gz".file_stem() gives "archive.tar", not "archive".
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/archive.tar.gz")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/archive"));
        assert_eq!(kind, ArchiveKind::TarGz);
    }

    #[test]
    fn tgz_short_form_is_recognized_as_tar_gz() {
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/archive.tgz")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/archive"));
        assert_eq!(kind, ArchiveKind::TarGz);
    }

    #[test]
    fn matching_is_case_insensitive() {
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/Archive.TAR.GZ")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/Archive"));
        assert_eq!(kind, ArchiveKind::TarGz);
    }

    #[test]
    fn tar_bz2_strips_the_compound_extension_not_just_the_last_one() {
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/archive.tar.bz2")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/archive"));
        assert_eq!(kind, ArchiveKind::TarBz2);
    }

    #[test]
    fn tbz2_and_tbz_short_forms_are_recognized_as_tar_bz2() {
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/archive.tbz2")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/archive"));
        assert_eq!(kind, ArchiveKind::TarBz2);

        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/archive.tbz")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/archive"));
        assert_eq!(kind, ArchiveKind::TarBz2);
    }

    #[test]
    fn rar_strips_the_single_extension() {
        let (dest, kind) = archive_dest_and_kind(&PathBuf::from("/x/downloaded.rar")).unwrap();
        assert_eq!(dest, PathBuf::from("/x/downloaded"));
        assert_eq!(kind, ArchiveKind::Rar);
    }

    #[test]
    fn unrecognized_extension_returns_none() {
        assert!(archive_dest_and_kind(&PathBuf::from("/x/document.pdf")).is_none());
        assert!(archive_dest_and_kind(&PathBuf::from("/x/no_extension")).is_none());
    }

    #[test]
    fn a_directory_named_like_an_archive_does_not_confuse_stripping_with_the_full_path() {
        // Regression guard: the extension check/strip must operate on the
        // file name alone, not accidentally match against a parent
        // directory in the path that happens to contain ".tar.gz".
        let (dest, kind) =
            archive_dest_and_kind(&PathBuf::from("/home/user/my.tar.gz.folder/data.zip")).unwrap();
        assert_eq!(dest, PathBuf::from("/home/user/my.tar.gz.folder/data"));
        assert_eq!(kind, ArchiveKind::Zip);
    }
}

#[cfg(test)]
mod nav_reload_tests {
    use super::*;

    #[test]
    fn same_dir_reload_coalesces_and_other_dir_supersedes() {
        let a = Path::new("/a");
        assert_eq!(plan_reload(None, a), ReloadPlan::Start);
        assert_eq!(plan_reload(Some(a), a), ReloadPlan::Coalesce);
        assert_eq!(plan_reload(Some(Path::new("/b")), a), ReloadPlan::Start);
    }

    #[test]
    fn nav_snapshot_restores_dir_and_both_stacks_exactly() {
        let mut current = PathBuf::from("/a/b");
        let mut back = vec![PathBuf::from("/"), PathBuf::from("/a")];
        let mut fwd = vec![PathBuf::from("/a/b/c")];
        let snap = NavSnapshot::capture(&current, &back, &fwd);
        assert_eq!(snap.address_text, "/a/b");
        back.push(current.clone());
        fwd.clear();
        current = PathBuf::from("/x");
        snap.restore(&mut current, &mut back, &mut fwd);
        assert_eq!(current, PathBuf::from("/a/b"));
        assert_eq!(back, vec![PathBuf::from("/"), PathBuf::from("/a")]);
        assert_eq!(fwd, vec![PathBuf::from("/a/b/c")]);
    }
}
