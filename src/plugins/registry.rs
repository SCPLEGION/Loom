//! Language-agnostic plugin registry.
//!
//! Nothing in this file knows about Lua/mlua - it only deals in plain Rust
//! types and `Box<dyn Fn>` callbacks. `src/plugins/lua_backend.rs` is the one
//! and only file that bridges these callbacks to actual Lua functions, so a
//! future JS/Python backend could plug into the exact same registry without
//! touching this file.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::core::app_state::AppState;

/// Cap on `PluginApi::read_file` - plugin scripts are meant to read small
/// text/config files (see `docs`/plan v1 scope), not act as a general
/// blocking-I/O sink on the GTK main thread.
const MAX_PLUGIN_READ_BYTES: u64 = 1024 * 1024; // 1 MiB

/// Metadata about a loaded (or failed-to-load, or disabled) plugin - shown
/// verbatim on the future Settings "Plugins" page.
#[derive(Clone, Debug)]
pub struct PluginInfo {
    /// File stem of the plugin's `.lua` file - stable identity used for
    /// `Settings.disabled_plugins` membership and error attribution.
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// `false` for plugins listed in `Settings.disabled_plugins` - those are
    /// never evaluated at all (see `PluginManager::load_all`), so their
    /// `name`/`version`/`description` are left blank.
    pub enabled: bool,
    /// Set when the file failed to load/parse/run its `setup()` - a fatal,
    /// one-time error.
    pub load_error: Option<String>,
    /// Set/overwritten by `record_plugin_error` whenever a hook (or, later,
    /// a menu action/column provider) errors after a successful load.
    pub last_error: Option<String>,
}

/// Events plugins can subscribe to via `api.on(event_name, fn)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// Fired once, right after all plugins have loaded, before the window
    /// is presented.
    Startup,
    /// Fired when the current directory actually changes (never on a
    /// same-directory watcher-triggered refresh) - see `reload()`'s
    /// `is_new_dir` guard.
    DirChanged,
    FilesDeleted,
    FilesPasted,
    FileRenamed,
}

impl EventKind {
    pub fn name(self) -> &'static str {
        match self {
            EventKind::Startup => "startup",
            EventKind::DirChanged => "dir-changed",
            EventKind::FilesDeleted => "files-deleted",
            EventKind::FilesPasted => "files-pasted",
            EventKind::FileRenamed => "file-renamed",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "startup" => Some(EventKind::Startup),
            "dir-changed" => Some(EventKind::DirChanged),
            "files-deleted" => Some(EventKind::FilesDeleted),
            "files-pasted" => Some(EventKind::FilesPasted),
            "file-renamed" => Some(EventKind::FileRenamed),
            _ => None,
        }
    }
}

/// Payload carried alongside an `EventKind`. Each backend is responsible for
/// converting this into its own language's representation (the Lua backend
/// turns these into plain tables of lossy path strings).
#[derive(Clone, Debug)]
pub enum EventPayload {
    /// No data (currently only `Startup`).
    None,
    Dir(PathBuf),
    Paths(Vec<PathBuf>),
    Pasted { sources: Vec<PathBuf>, dest: PathBuf },
    Renamed { from: PathBuf, to: PathBuf },
}

/// A single registered event hook. Owned by `PluginRegistry::hooks` behind an
/// `Rc` so the drain loop can clone the whole hook list *out* of the
/// `RefCell` before invoking anything (see `PluginRegistry::dispatch_event`).
pub struct HookReg {
    pub plugin_id: String,
    pub kind: EventKind,
    /// Backend-supplied callback. Returning `Err` records a plugin error and
    /// counts toward the 5-strikes auto-disable; it must never panic (the
    /// Lua backend maps every `mlua::Error` to `Err(String)` rather than
    /// letting anything unwind).
    pub callback: Box<dyn Fn(&EventPayload) -> Result<(), String>>,
    pub error_count: Cell<u32>,
    pub disabled: Cell<bool>,
}

/// How many consecutive errors a single hook tolerates before it's disabled
/// (with one log line) so a persistently-broken plugin can't spam every
/// future event forever.
const MAX_CONSECUTIVE_HOOK_ERRORS: u32 = 5;

/// Hard cap on events processed within a single drain pass. Without this, a
/// pair of hooks that each re-emit an event in response to the other's
/// (e.g. two `dir-changed` handlers calling `api.navigate` back and forth)
/// would keep re-populating the queue and the `while` loop below would never
/// return, freezing the GTK main thread. Capping means such a cascade gets
/// cut off after 64 events per idle-loop turn; `drain_scheduled` still gets
/// reset either way so a fresh idle callback (scheduled by any subsequent
/// `emit`, including leftovers rescheduled by this very function) keeps
/// draining without ever doing unbounded work synchronously.
const MAX_EVENTS_PER_DRAIN: usize = 64;

/// Selection/directory snapshot handed to a menu action's callback -
/// computed fresh at dispatch (click) time, not at registration time.
pub struct MenuContext {
    pub selected: Vec<PathBuf>,
    pub current_dir: PathBuf,
}

/// A single registered context-menu action. Owned by
/// `PluginRegistry::menu_actions` behind an `Rc` so `dispatch_menu_action`
/// can clone the matching entry *out* of the `RefCell` before invoking its
/// callback (see that function's doc comment for why).
pub struct MenuActionReg {
    pub plugin_id: String,
    pub label: String,
    /// `format!("{plugin_id}.{n}")`, `n` = how many menu actions this
    /// plugin had already registered - collision-free by construction
    /// (never derived from the user-facing, possibly-duplicate `label`).
    pub action_id: String,
    pub callback: Box<dyn Fn(&MenuContext) -> Result<(), String>>,
}

/// A single registered custom-column provider. Owned by
/// `PluginRegistry::columns` behind an `Rc` so `column_value` can clone the
/// matching entry *out* of the `RefCell` before invoking its `provider` -
/// same reasoning as `MenuActionReg`/`dispatch_menu_action`: a provider is
/// arbitrary plugin (Lua) code that could itself re-enter the registry (e.g.
/// register another column), and holding the borrow across that call risks
/// the same `RefCell` double-borrow panic class this codebase's history has
/// already hit and fixed elsewhere.
pub struct ColumnReg {
    pub plugin_id: String,
    pub title: String,
    /// `format!("{plugin_id}.{n}")`, `n` = how many columns this plugin had
    /// already registered - collision-free by construction, same scheme as
    /// `MenuActionReg::action_id`.
    pub id: String,
    /// Computes this column's display string for a given file path. Must be
    /// cheap - called synchronously, on the GTK main thread, for every
    /// distinct (column, path) pair not already in `column_cache` (see
    /// `column_value`). A provider doing per-file I/O will jank scrolling;
    /// docs must steer plugin authors toward computing from the path string
    /// alone or precomputing in an event hook instead (async column support
    /// is out of v1 scope).
    pub provider: Box<dyn Fn(&Path) -> String>,
}

/// Owns the plugin metadata list, the event-hook table, the pending event
/// queue, the registered context-menu actions, and the registered custom
/// columns (+ their value cache). Language-agnostic: everything here is
/// plain Rust.
pub struct PluginRegistry {
    plugins: RefCell<Vec<PluginInfo>>,
    hooks: RefCell<Vec<Rc<HookReg>>>,
    pending_events: RefCell<Vec<(EventKind, EventPayload)>>,
    drain_scheduled: Cell<bool>,
    menu_actions: RefCell<Vec<Rc<MenuActionReg>>>,
    columns: RefCell<Vec<Rc<ColumnReg>>>,
    /// Keyed by `(column_id, path)` - see `column_value`'s doc comment for
    /// the full cache-hit/miss/invalidation story. Cleared wholesale by
    /// `clear_column_cache`, called from `app_state::reload()`'s "content
    /// actually changed" branch.
    column_cache: RefCell<HashMap<(String, PathBuf), String>>,
}

impl PluginRegistry {
    pub fn new() -> Rc<Self> {
        Rc::new(PluginRegistry {
            plugins: RefCell::new(Vec::new()),
            hooks: RefCell::new(Vec::new()),
            pending_events: RefCell::new(Vec::new()),
            drain_scheduled: Cell::new(false),
            menu_actions: RefCell::new(Vec::new()),
            columns: RefCell::new(Vec::new()),
            column_cache: RefCell::new(HashMap::new()),
        })
    }

    pub fn add_plugin(&self, info: PluginInfo) {
        self.plugins.borrow_mut().push(info);
    }

    pub fn plugin_infos(&self) -> Vec<PluginInfo> {
        self.plugins.borrow().clone()
    }

    /// Records a post-load runtime error (e.g. a hook that raised) as the
    /// named plugin's `last_error`. No-ops silently if the id isn't known
    /// (shouldn't happen - hooks are only ever registered with a real
    /// plugin's own id).
    pub fn record_plugin_error(&self, id: &str, err: String) {
        if let Some(plugin) = self.plugins.borrow_mut().iter_mut().find(|p| p.id == id) {
            plugin.last_error = Some(err);
        }
    }

    pub fn register_hook(
        &self,
        plugin_id: String,
        kind: EventKind,
        callback: Box<dyn Fn(&EventPayload) -> Result<(), String>>,
    ) {
        self.hooks.borrow_mut().push(Rc::new(HookReg {
            plugin_id,
            kind,
            callback,
            error_count: Cell::new(0),
            disabled: Cell::new(false),
        }));
    }

    /// Enqueues `(kind, payload)` and schedules a drain on the next
    /// iteration of the GTK main loop via `glib::source::idle_add_local_once`
    /// - **never** invokes a hook synchronously. This is what lets a hook
    /// itself call `emit` (directly, or indirectly via e.g. `api.navigate` ->
    /// `reload` -> `emit`) with zero risk of a `RefCell` double-borrow: by
    /// the time any hook runs, this call has long since returned and no
    /// borrow from it is outstanding.
    pub fn emit(self: &Rc<Self>, kind: EventKind, payload: EventPayload) {
        self.pending_events.borrow_mut().push((kind, payload));
        self.schedule_drain();
    }

    fn schedule_drain(self: &Rc<Self>) {
        if self.drain_scheduled.get() {
            return;
        }
        self.drain_scheduled.set(true);
        let registry = Rc::clone(self);
        glib::source::idle_add_local_once(move || {
            registry.drain_events();
        });
    }

    fn drain_events(self: &Rc<Self>) {
        // Reset up front: whatever happens below, a later `emit()` (from a
        // hook running in this very pass, or from anything else) must be
        // able to schedule a fresh drain rather than seeing a stale `true`
        // and silently no-op'ing forever.
        self.drain_scheduled.set(false);

        let mut processed = 0usize;
        while processed < MAX_EVENTS_PER_DRAIN {
            let next = {
                let mut pending = self.pending_events.borrow_mut();
                if pending.is_empty() {
                    None
                } else {
                    Some(pending.remove(0))
                }
            };
            let Some((kind, payload)) = next else {
                break;
            };
            processed += 1;
            self.dispatch_event(kind, &payload);
        }

        // Cap hit with events still queued (a genuine cascade, or just a
        // large legitimate batch): yield to the main loop once instead of
        // looping synchronously, then keep draining on the next idle turn.
        if !self.pending_events.borrow().is_empty() {
            self.schedule_drain();
        }
    }

    /// Invokes every non-disabled hook registered for `kind`. Clones the
    /// `Vec<Rc<HookReg>>` out of `self.hooks`'s `RefCell` *before* invoking
    /// anything (dropping the borrow) so a hook that registers another hook
    /// (or otherwise re-enters the registry) mid-dispatch never double-borrows
    /// `hooks`.
    fn dispatch_event(&self, kind: EventKind, payload: &EventPayload) {
        let hooks: Vec<Rc<HookReg>> = self
            .hooks
            .borrow()
            .iter()
            .filter(|h| h.kind == kind && !h.disabled.get())
            .cloned()
            .collect();

        for hook in hooks {
            match (hook.callback)(payload) {
                Ok(()) => hook.error_count.set(0),
                Err(err) => {
                    tracing::warn!(
                        "plugin '{}' hook for '{}' errored: {}",
                        hook.plugin_id,
                        kind.name(),
                        err
                    );
                    self.record_plugin_error(&hook.plugin_id, err);
                    let count = hook.error_count.get() + 1;
                    hook.error_count.set(count);
                    if count >= MAX_CONSECUTIVE_HOOK_ERRORS {
                        hook.disabled.set(true);
                        tracing::warn!(
                            "plugin '{}' hook for '{}' disabled after {} consecutive errors",
                            hook.plugin_id,
                            kind.name(),
                            count
                        );
                    }
                }
            }
        }
    }

    /// Registers a context-menu action for `plugin_id`, returning the
    /// generated `action_id` (`"{plugin_id}.{n}"`). Callers don't need to do
    /// anything with the return value beyond logging - the id is
    /// discoverable again via `menu_snapshot`.
    pub fn register_menu_action(
        &self,
        plugin_id: String,
        label: String,
        callback: Box<dyn Fn(&MenuContext) -> Result<(), String>>,
    ) -> String {
        let mut actions = self.menu_actions.borrow_mut();
        let n = actions.iter().filter(|a| a.plugin_id == plugin_id).count();
        let action_id = format!("{plugin_id}.{n}");
        actions.push(Rc::new(MenuActionReg {
            plugin_id,
            label,
            action_id: action_id.clone(),
            callback,
        }));
        action_id
    }

    /// Snapshot of `(action_id, label)` for every registered menu action, in
    /// registration order - used exactly once, right after
    /// `PluginManager::load_all` returns, to populate the "Plugins"
    /// context-menu section. Menu actions must therefore be registered
    /// synchronously from `setup()`; anything registered later would never
    /// appear (documented plugin-API contract, not enforced in code).
    pub fn menu_snapshot(&self) -> Vec<(String, String)> {
        self.menu_actions
            .borrow()
            .iter()
            .map(|a| (a.action_id.clone(), a.label.clone()))
            .collect()
    }

    /// Invokes the menu action matching `action_id` (logs and no-ops if
    /// unknown). Clones the matching `Rc<MenuActionReg>` *out* of
    /// `self.menu_actions`'s `RefCell` - dropping the borrow - before
    /// calling its callback: the callback runs arbitrary plugin code that
    /// may itself call back into `AppState`/this registry (e.g.
    /// `api.navigate`, or registering another menu action), and holding the
    /// borrow across that call risks the same `RefCell` double-borrow panic
    /// class this codebase has hit and fixed elsewhere.
    pub fn dispatch_menu_action(&self, action_id: &str, ctx: &MenuContext) {
        let action = self
            .menu_actions
            .borrow()
            .iter()
            .find(|a| a.action_id == action_id)
            .cloned();
        let Some(action) = action else {
            tracing::warn!("plugin-action dispatch: unknown action id '{action_id}'");
            return;
        };
        if let Err(err) = (action.callback)(ctx) {
            tracing::warn!(
                "plugin '{}' menu action '{}' errored: {}",
                action.plugin_id,
                action.label,
                err
            );
            self.record_plugin_error(&action.plugin_id, err);
        }
    }

    /// Registers a custom display-only column for `plugin_id`, returning the
    /// generated `column_id` (`"{plugin_id}.{n}"`) - same collision-free
    /// scheme as `register_menu_action`. Must be called from `setup()`; see
    /// `columns_snapshot`'s doc comment.
    pub fn register_column(
        &self,
        plugin_id: String,
        title: String,
        provider: Box<dyn Fn(&Path) -> String>,
    ) -> String {
        let mut columns = self.columns.borrow_mut();
        let n = columns.iter().filter(|c| c.plugin_id == plugin_id).count();
        let id = format!("{plugin_id}.{n}");
        columns.push(Rc::new(ColumnReg { plugin_id, title, id: id.clone(), provider }));
        id
    }

    /// Snapshot of `(column_id, title)` for every registered custom column,
    /// in registration order - used exactly once, right after
    /// `PluginManager::load_all` returns, to append each as a real
    /// `gtk::ColumnViewColumn` (see `ui::file_view::append_plugin_column`).
    /// Same "must register in `setup()`" contract as `menu_snapshot`:
    /// anything registered later would never appear as a column.
    pub fn columns_snapshot(&self) -> Vec<(String, String)> {
        self.columns.borrow().iter().map(|c| (c.id.clone(), c.title.clone())).collect()
    }

    /// Returns the display string for `column_id` at `path`, using
    /// `column_cache` so every rebind after the first one for a given
    /// (column, path) pair - e.g. scrolling a recycled `ListItem` back into
    /// view - is a free `HashMap` lookup instead of re-invoking the plugin
    /// provider.
    ///
    /// On a cache miss, clones the matching `Rc<ColumnReg>` *out* of
    /// `self.columns`'s `RefCell` - dropping the borrow - before invoking
    /// `provider`: the provider is arbitrary plugin (Lua) code that could
    /// itself re-enter the registry (e.g. register another column), and
    /// holding the borrow across that call risks the same `RefCell`
    /// double-borrow panic class this codebase has hit and fixed elsewhere.
    /// A provider error is the Lua backend's responsibility to translate
    /// into `""` (and record as `last_error`) *before* it ever reaches this
    /// function - the `Box<dyn Fn(&Path) -> String>` signature is
    /// intentionally infallible, so a broken provider still only runs once
    /// per (dir-load, path): the `""` result gets cached exactly like any
    /// other value.
    ///
    /// Unknown `column_id` (shouldn't happen - only ever called with ids
    /// from `columns_snapshot`) returns an empty string without touching the
    /// cache.
    pub fn column_value(&self, column_id: &str, path: &Path) -> String {
        let key = (column_id.to_string(), path.to_path_buf());
        if let Some(cached) = self.column_cache.borrow().get(&key) {
            return cached.clone();
        }

        let column = self.columns.borrow().iter().find(|c| c.id == column_id).cloned();
        let Some(column) = column else {
            return String::new();
        };

        let value = (column.provider)(path);
        self.column_cache.borrow_mut().insert(key, value.clone());
        value
    }

    /// Invalidates every cached column value. Called from `app_state::reload()`'s
    /// "content actually changed" branch, before it repopulates the store -
    /// so a real filesystem change causes every plugin column provider to
    /// run again for the paths it's asked about, while a same-directory
    /// watcher no-op reload (which never reaches that branch) leaves the
    /// cache warm.
    pub fn clear_column_cache(&self) {
        self.column_cache.borrow_mut().clear();
    }
}

/// Pure-Rust facade a `ScriptBackend` hands to plugin code - the only way
/// plugin code ever touches `AppState`. Cheaply `Clone` (an `AppState`
/// clone + an `Rc<PluginRegistry>` clone + a `String`), so backends are free
/// to clone one per callback closure.
///
/// Deliberate `Rc` cycle: `AppStateInner` holds `Rc<PluginManager>` (which
/// holds this registry); hook closures built from a `PluginApi` hold a
/// strong `AppState` clone. Both sides are app-lifetime singletons (same
/// precedent as `AppStateInner::window`), so this is never freed until
/// process exit anyway - documented here rather than switched to `Weak`.
#[derive(Clone)]
pub struct PluginApi {
    state: AppState,
    registry: Rc<PluginRegistry>,
    plugin_id: String,
}

impl PluginApi {
    pub fn new(state: AppState, registry: Rc<PluginRegistry>, plugin_id: String) -> Self {
        PluginApi { state, registry, plugin_id }
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// `api.log(msg)` - routed through `tracing::info!` (visible with
    /// `RUST_LOG=info`), prefixed with the plugin id so multi-plugin logs
    /// stay attributable.
    pub fn log(&self, message: &str) {
        tracing::info!("[plugin:{}] {}", self.plugin_id, message);
    }

    pub fn current_dir(&self) -> PathBuf {
        self.state.current_dir()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.state.selected_paths()
    }

    pub fn navigate(&self, path: PathBuf) {
        self.state.navigate_to(path);
    }

    pub fn refresh(&self) {
        self.state.refresh();
    }

    pub fn register_hook(
        &self,
        kind: EventKind,
        callback: Box<dyn Fn(&EventPayload) -> Result<(), String>>,
    ) {
        self.registry.register_hook(self.plugin_id.clone(), kind, callback);
    }

    /// Records a post-load runtime error against this plugin's own id -
    /// used by the Lua backend when e.g. `api.on` is called with an unknown
    /// event name from outside the normal `setup()` error path.
    pub fn record_error(&self, err: String) {
        self.registry.record_plugin_error(&self.plugin_id, err);
    }

    /// `api.add_menu_action(label, fn)` - registers a right-click
    /// context-menu entry under this plugin's id. Returns the generated
    /// `action_id` (backends generally don't need it - the menu is
    /// populated from `PluginRegistry::menu_snapshot` after every plugin
    /// has loaded).
    pub fn register_menu_action(
        &self,
        label: String,
        callback: Box<dyn Fn(&MenuContext) -> Result<(), String>>,
    ) -> String {
        self.registry.register_menu_action(self.plugin_id.clone(), label, callback)
    }

    /// `api.add_column(title, fn)` - registers a custom, display-only column
    /// under this plugin's id. `fn(path) -> string` is invoked (and its
    /// result cached) at most once per (directory load, path) - see
    /// `PluginRegistry::column_value`. No sorter is attached (v1 scope):
    /// plugin columns never participate in click-to-sort or grouping, so
    /// they can't interfere with `handle_sort_change`/`apply_group_for_current_dir`,
    /// which only ever touch the three built-in columns.
    pub fn register_column(&self, title: String, provider: Box<dyn Fn(&Path) -> String>) -> String {
        self.registry.register_column(self.plugin_id.clone(), title, provider)
    }

    /// `api.confirm(heading, body, fn)` - a Yes/No dialog; `fn` runs with no
    /// arguments if the user confirms, and not at all otherwise. Parented to
    /// the main window (always set by the time any plugin code that could
    /// reach this runs).
    pub fn confirm(&self, heading: String, body: String, callback: Box<dyn Fn()>) {
        let window = self.state.window();
        crate::ui::dialogs::confirm(window.as_ref(), &heading, &body, "OK", false, move || {
            callback();
        });
    }

    /// `api.prompt(heading, initial, fn)` - a single-line text-entry
    /// dialog; `fn(text)` runs with the entered text if the user confirms
    /// (button click or Enter in the entry), and not at all if cancelled.
    pub fn prompt(&self, heading: String, initial: String, callback: Box<dyn Fn(String)>) {
        let window = self.state.window();
        crate::ui::dialogs::prompt_text(window.as_ref(), &heading, &initial, "OK", move |text| {
            callback(text);
        });
    }

    /// `api.read_file(path)` - synchronous `std::fs` read on the GTK main
    /// thread (a deliberate, documented v1 tradeoff - small text/config
    /// files only), hard-capped at `MAX_PLUGIN_READ_BYTES`. Returns
    /// `Err(message)` rather than panicking/propagating a Rust error, so the
    /// Lua backend can translate this into the idiomatic `nil, err`
    /// multi-return instead of raising.
    pub fn read_file(&self, path: &Path) -> Result<String, String> {
        let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if metadata.len() > MAX_PLUGIN_READ_BYTES {
            return Err(format!(
                "file too large ({} bytes, limit {})",
                metadata.len(),
                MAX_PLUGIN_READ_BYTES
            ));
        }
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }

    /// `api.write_file(path, contents)` - synchronous `std::fs::write`, same
    /// main-thread-blocking tradeoff as `read_file`.
    pub fn write_file(&self, path: &Path, contents: &str) -> Result<(), String> {
        std::fs::write(path, contents).map_err(|e| e.to_string())
    }

    /// `api.spawn(program, args, fn)` - runs `program` asynchronously via
    /// `tokio::process::Command` and calls `fn(exit_code, stdout, stderr)`
    /// once it exits. Mirrors `AppState::paste`'s bridge shape exactly: only
    /// plain `Send` data (`String`s) crosses into `RUNTIME.spawn`; `on_exit`
    /// (which may hold a `!Send` Lua `Function`) never leaves the GTK main
    /// thread - it lives entirely inside `glib::MainContext::default()
    /// .spawn_local`, invoked only after the result comes back over the
    /// `async_channel`, so it never has to be `Send` itself.
    pub fn spawn_command(
        &self,
        program: String,
        args: Vec<String>,
        on_exit: Box<dyn Fn(i32, String, String)>,
    ) {
        let (sender, receiver) = async_channel::unbounded::<(i32, String, String)>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let output = tokio::process::Command::new(&program).args(&args).output().await;
            let result = match output {
                Ok(output) => (
                    output.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&output.stdout).into_owned(),
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                ),
                Err(e) => (-1, String::new(), e.to_string()),
            };
            let _ = sender.send(result).await;
        });

        glib::MainContext::default().spawn_local(async move {
            if let Ok((code, stdout, stderr)) = receiver.recv().await {
                on_exit(code, stdout, stderr);
            }
        });
    }
}
