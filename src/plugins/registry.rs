//! Language-agnostic plugin registry.
//!
//! Nothing in this file knows about Lua/mlua - it only deals in plain Rust
//! types and `Box<dyn Fn>` callbacks. `src/plugins/lua_backend.rs` is the one
//! and only file that bridges these callbacks to actual Lua functions, so a
//! future JS/Python backend could plug into the exact same registry without
//! touching this file.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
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
    /// Set when the registry switched off at least one of this plugin's
    /// hooks, menu actions or column providers after too many consecutive
    /// errors (or broke an event cascade it started). A UI can use this to
    /// tell the user the plugin was auto-disabled.
    pub auto_disabled: bool,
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
    Pasted {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
}

/// Callback for a subscribed event hook - see `HookReg::callback`.
type HookCallback = Box<dyn Fn(&EventPayload) -> Result<(), String>>;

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
    pub callback: HookCallback,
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

/// Hard cap on queued, not-yet-dispatched events. Beyond this the newest
/// events are dropped (with a warning) so a runaway emitter can't grow the
/// queue without bound.
const MAX_PENDING_EVENTS: usize = 1024;

/// How many drain passes in a row may hit `MAX_EVENTS_PER_DRAIN` before the
/// queue is treated as a runaway cascade and cleared.
const MAX_SATURATED_DRAINS: u32 = 10;

/// Upper bound on cached column values; the cache is cleared when exceeded.
const MAX_COLUMN_CACHE_ENTRIES: usize = 10_000;

/// Selection/directory snapshot handed to a menu action's callback -
/// computed fresh at dispatch (click) time, not at registration time.
pub struct MenuContext {
    pub selected: Vec<PathBuf>,
    pub current_dir: PathBuf,
}

/// Callback for a registered context-menu action - see
/// `MenuActionReg::callback`.
type MenuActionCallback = Box<dyn Fn(&MenuContext) -> Result<(), String>>;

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
    pub callback: MenuActionCallback,
    pub error_count: Cell<u32>,
    pub disabled: Cell<bool>,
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
    pub provider: ColumnProvider,
    pub error_count: Cell<u32>,
    pub disabled: Cell<bool>,
}

/// Callback computing a column's display string; `Err` counts toward the
/// same consecutive-error auto-disable as hooks.
pub type ColumnProvider = Box<dyn Fn(&Path) -> Result<String, String>>;

/// Owns the plugin metadata list, the event-hook table, the pending event
/// queue, the registered context-menu actions, and the registered custom
/// columns (+ their value cache). Language-agnostic: everything here is
/// plain Rust.
pub struct PluginRegistry {
    plugins: RefCell<Vec<PluginInfo>>,
    hooks: RefCell<Vec<Rc<HookReg>>>,
    /// `(kind, payload, plugin that was running when it was emitted)`.
    pending_events: RefCell<VecDeque<(EventKind, EventPayload, Option<String>)>>,
    drain_scheduled: Cell<bool>,
    /// Consecutive drain passes that processed `MAX_EVENTS_PER_DRAIN`.
    saturated_drains: Cell<u32>,
    /// Plugin whose Rust-side callback is currently executing, for
    /// attributing events emitted re-entrantly.
    current_plugin: RefCell<Option<String>>,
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
            pending_events: RefCell::new(VecDeque::new()),
            drain_scheduled: Cell::new(false),
            saturated_drains: Cell::new(0),
            current_plugin: RefCell::new(None),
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

    /// Number of registered hooks (all plugins).
    #[cfg(test)]
    pub(crate) fn hook_count(&self) -> usize {
        self.hooks.borrow().len()
    }

    /// Flags `id` as having had something auto-disabled.
    fn mark_auto_disabled(&self, id: &str) {
        if let Some(plugin) = self.plugins.borrow_mut().iter_mut().find(|p| p.id == id) {
            plugin.auto_disabled = true;
        }
    }

    /// Removes every hook, menu action and column registered by
    /// `plugin_id` (used when a plugin's `setup()` fails part-way). The
    /// registrations are moved out and dropped only after every borrow is
    /// released; no plugin callback is invoked.
    pub fn unregister_plugin(&self, plugin_id: &str) {
        let removed_hooks: Vec<Rc<HookReg>> = {
            let mut hooks = self.hooks.borrow_mut();
            let (gone, keep) = hooks.drain(..).partition(|h| h.plugin_id == plugin_id);
            *hooks = keep;
            gone
        };
        let removed_actions: Vec<Rc<MenuActionReg>> = {
            let mut actions = self.menu_actions.borrow_mut();
            let (gone, keep) = actions.drain(..).partition(|a| a.plugin_id == plugin_id);
            *actions = keep;
            gone
        };
        let removed_columns: Vec<Rc<ColumnReg>> = {
            let mut columns = self.columns.borrow_mut();
            let (gone, keep) = columns.drain(..).partition(|c| c.plugin_id == plugin_id);
            *columns = keep;
            gone
        };
        if !removed_columns.is_empty() {
            self.column_cache.borrow_mut().clear();
        }
        drop(removed_hooks);
        drop(removed_actions);
        drop(removed_columns);
    }

    /// Shared consecutive-error bookkeeping for hooks, menu actions and
    /// column providers. Returns `true` when this failure tripped the
    /// auto-disable threshold.
    fn note_failure(
        &self,
        plugin_id: &str,
        what: &str,
        err: String,
        error_count: &Cell<u32>,
        disabled: &Cell<bool>,
    ) -> bool {
        tracing::warn!("plugin '{plugin_id}' {what} errored: {err}");
        self.record_plugin_error(plugin_id, err);
        let count = error_count.get() + 1;
        error_count.set(count);
        if count >= MAX_CONSECUTIVE_HOOK_ERRORS && !disabled.get() {
            disabled.set(true);
            self.mark_auto_disabled(plugin_id);
            tracing::warn!("plugin '{plugin_id}' {what} disabled after {count} consecutive errors");
            return true;
        }
        false
    }

    /// Runs `f` with `plugin_id` recorded as the currently executing plugin.
    fn with_current_plugin<R>(&self, plugin_id: &str, f: impl FnOnce() -> R) -> R {
        let previous = self.current_plugin.replace(Some(plugin_id.to_string()));
        let result = f();
        *self.current_plugin.borrow_mut() = previous;
        result
    }

    pub fn register_hook(&self, plugin_id: String, kind: EventKind, callback: HookCallback) {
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
    ///   itself call `emit` (directly, or indirectly via e.g. `api.navigate` ->
    ///   `reload` -> `emit`) with zero risk of a `RefCell` double-borrow: by
    ///   the time any hook runs, this call has long since returned and no
    ///   borrow from it is outstanding.
    pub fn emit(self: &Rc<Self>, kind: EventKind, payload: EventPayload) {
        let origin = self.current_plugin.borrow().clone();
        {
            let mut pending = self.pending_events.borrow_mut();
            if pending.len() >= MAX_PENDING_EVENTS {
                tracing::warn!(
                    "plugin event queue full ({MAX_PENDING_EVENTS}); dropping '{}' event",
                    kind.name()
                );
                return;
            }
            pending.push_back((kind, payload, origin));
        }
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
                    pending.pop_front()
                }
            };
            let Some((kind, payload, _origin)) = next else {
                break;
            };
            processed += 1;
            self.dispatch_event(kind, &payload);
        }

        // Cap hit with events still queued (a genuine cascade, or just a
        // large legitimate batch): yield to the main loop once instead of
        // looping synchronously, then keep draining on the next idle turn.
        if self.pending_events.borrow().is_empty() {
            self.saturated_drains.set(0);
            return;
        }
        if processed >= MAX_EVENTS_PER_DRAIN {
            let passes = self.saturated_drains.get() + 1;
            self.saturated_drains.set(passes);
            if passes >= MAX_SATURATED_DRAINS {
                self.break_cascade();
                return;
            }
        } else {
            self.saturated_drains.set(0);
        }
        self.schedule_drain();
    }

    /// Clears a runaway event queue and disables the hooks of the plugins
    /// whose callbacks emitted the leftover events (when known).
    fn break_cascade(&self) {
        let leftover: Vec<(EventKind, EventPayload, Option<String>)> =
            self.pending_events.borrow_mut().drain(..).collect();
        self.saturated_drains.set(0);
        tracing::warn!(
            "plugin event cascade: {MAX_SATURATED_DRAINS} full drain passes in a row; \
             discarding {} queued events",
            leftover.len()
        );
        let mut culprits: Vec<String> = leftover.iter().filter_map(|(_, _, o)| o.clone()).collect();
        culprits.sort();
        culprits.dedup();
        for plugin_id in culprits {
            let hooks: Vec<Rc<HookReg>> = self
                .hooks
                .borrow()
                .iter()
                .filter(|h| h.plugin_id == plugin_id)
                .cloned()
                .collect();
            for hook in hooks {
                hook.disabled.set(true);
            }
            self.record_plugin_error(
                &plugin_id,
                "runaway event cascade: plugin hooks disabled".to_string(),
            );
            self.mark_auto_disabled(&plugin_id);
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
            // A cascade breaker may have disabled it since the snapshot.
            if hook.disabled.get() {
                continue;
            }
            let result = self.with_current_plugin(&hook.plugin_id, || (hook.callback)(payload));
            match result {
                Ok(()) => hook.error_count.set(0),
                Err(err) => {
                    let what = format!("hook for '{}'", kind.name());
                    self.note_failure(
                        &hook.plugin_id,
                        &what,
                        err,
                        &hook.error_count,
                        &hook.disabled,
                    );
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
        callback: MenuActionCallback,
    ) -> String {
        let mut actions = self.menu_actions.borrow_mut();
        let n = actions.iter().filter(|a| a.plugin_id == plugin_id).count();
        let action_id = format!("{plugin_id}.{n}");
        actions.push(Rc::new(MenuActionReg {
            plugin_id,
            label,
            action_id: action_id.clone(),
            callback,
            error_count: Cell::new(0),
            disabled: Cell::new(false),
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
        if action.disabled.get() {
            tracing::warn!(
                "plugin '{}' menu action '{}' is disabled after repeated errors",
                action.plugin_id,
                action.label
            );
            return;
        }
        match self.with_current_plugin(&action.plugin_id, || (action.callback)(ctx)) {
            Ok(()) => action.error_count.set(0),
            Err(err) => {
                let what = format!("menu action '{}'", action.label);
                self.note_failure(
                    &action.plugin_id,
                    &what,
                    err,
                    &action.error_count,
                    &action.disabled,
                );
            }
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
        provider: ColumnProvider,
    ) -> String {
        let mut columns = self.columns.borrow_mut();
        let n = columns.iter().filter(|c| c.plugin_id == plugin_id).count();
        let id = format!("{plugin_id}.{n}");
        columns.push(Rc::new(ColumnReg {
            plugin_id,
            title,
            id: id.clone(),
            provider,
            error_count: Cell::new(0),
            disabled: Cell::new(false),
        }));
        id
    }

    /// Snapshot of `(column_id, title)` for every registered custom column,
    /// in registration order - used exactly once, right after
    /// `PluginManager::load_all` returns, to append each as a real
    /// `gtk::ColumnViewColumn` (see `ui::file_view::append_plugin_column`).
    /// Same "must register in `setup()`" contract as `menu_snapshot`:
    /// anything registered later would never appear as a column.
    pub fn columns_snapshot(&self) -> Vec<(String, String)> {
        self.columns
            .borrow()
            .iter()
            .map(|c| (c.id.clone(), c.title.clone()))
            .collect()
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
    /// A provider error is recorded as the plugin's `last_error`, counted
    /// toward the consecutive-error auto-disable, and mapped to `""`, which
    /// is cached like any other value - so a broken provider still only
    /// runs once per (dir-load, path).
    ///
    /// Unknown `column_id` (shouldn't happen - only ever called with ids
    /// from `columns_snapshot`) returns an empty string without touching the
    /// cache.
    pub fn column_value(&self, column_id: &str, path: &Path) -> String {
        let key = (column_id.to_string(), path.to_path_buf());
        if let Some(cached) = self.column_cache.borrow().get(&key) {
            return cached.clone();
        }

        let column = self
            .columns
            .borrow()
            .iter()
            .find(|c| c.id == column_id)
            .cloned();
        let Some(column) = column else {
            return String::new();
        };

        if column.disabled.get() {
            return String::new();
        }
        let value = match self.with_current_plugin(&column.plugin_id, || (column.provider)(path)) {
            Ok(value) => {
                column.error_count.set(0);
                value
            }
            Err(err) => {
                let what = format!("column provider '{}'", column.title);
                self.note_failure(
                    &column.plugin_id,
                    &what,
                    err,
                    &column.error_count,
                    &column.disabled,
                );
                String::new()
            }
        };
        let mut cache = self.column_cache.borrow_mut();
        if cache.len() >= MAX_COLUMN_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(key, value.clone());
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
    /// Capability strings this plugin declared in its `permissions = {...}`
    /// table (see `Self::set_permissions`). `Rc<RefCell<_>>`, not a plain
    /// field, because every clone of a `PluginApi` (one per closure the Lua
    /// backend builds in `install_api_table`) must see the *same* set once
    /// it's populated - `set_permissions` is called once, on the original
    /// `PluginApi` handed to `LuaBackend::load`, strictly *after*
    /// `install_api_table` has already cloned it into every closure but
    /// *before* `setup()` (which is the earliest point any of those
    /// closures could actually run) - see `LuaBackend::load`'s doc comment
    /// for the exact ordering and why.
    ///
    /// Empty (deny-by-default) until set: a plugin that doesn't declare
    /// `permissions` at all gets none of the gated capabilities below, not
    /// all of them - the safer failure mode for something a reviewer would
    /// reasonably flag first (arbitrary filesystem writes / arbitrary
    /// process execution, both available to every plugin unconditionally
    /// before this existed).
    permissions: Rc<RefCell<std::collections::HashSet<String>>>,
}

/// Capability string gating `PluginApi::write_file` - see
/// `PluginApi::permissions`.
pub const PERMISSION_FS_WRITE: &str = "fs.write";
/// Capability string gating `PluginApi::spawn_command` - see
/// `PluginApi::permissions`.
pub const PERMISSION_PROCESS: &str = "process";

impl PluginApi {
    pub fn new(state: AppState, registry: Rc<PluginRegistry>, plugin_id: String) -> Self {
        PluginApi {
            state,
            registry,
            plugin_id,
            permissions: Rc::new(RefCell::new(std::collections::HashSet::new())),
        }
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// Replaces this plugin's declared capability set. Called exactly once,
    /// by the backend, after parsing the plugin's own `permissions` table
    /// (if any) and before `setup()` runs - see `PluginApi::permissions`'s
    /// doc comment for why the ordering matters. Every clone of this
    /// `PluginApi` (already captured by the closures `install_api_table`
    /// built) observes the update, since the underlying `HashSet` is shared
    /// via `Rc<RefCell<_>>`.
    pub fn set_permissions(&self, permissions: impl IntoIterator<Item = String>) {
        *self.permissions.borrow_mut() = permissions.into_iter().collect();
    }

    /// Whether this plugin declared `permission` in its `permissions`
    /// table. Unknown/unrecognized strings are simply never granted -
    /// there's no separate "invalid permission name" error, a typo'd
    /// permission just behaves like an undeclared one.
    pub fn has_permission(&self, permission: &str) -> bool {
        self.permissions.borrow().contains(permission)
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

    pub fn register_hook(&self, kind: EventKind, callback: HookCallback) {
        self.registry
            .register_hook(self.plugin_id.clone(), kind, callback);
    }

    /// Records a post-load runtime error against this plugin's own id -
    /// used by the Lua backend when e.g. `api.on` is called with an unknown
    /// event name from outside the normal `setup()` error path.
    pub fn record_error(&self, err: String) {
        self.registry.record_plugin_error(&self.plugin_id, err);
    }

    /// Removes everything this plugin registered so far (hooks, menu
    /// actions, columns); used when its `setup()` fails.
    pub fn unregister_plugin(&self) {
        self.registry.unregister_plugin(&self.plugin_id);
    }

    /// `api.add_menu_action(label, fn)` - registers a right-click
    /// context-menu entry under this plugin's id. Returns the generated
    /// `action_id` (backends generally don't need it - the menu is
    /// populated from `PluginRegistry::menu_snapshot` after every plugin
    /// has loaded).
    pub fn register_menu_action(&self, label: String, callback: MenuActionCallback) -> String {
        self.registry
            .register_menu_action(self.plugin_id.clone(), label, callback)
    }

    /// `api.add_column(title, fn)` - registers a custom, display-only column
    /// under this plugin's id. `fn(path) -> string` is invoked (and its
    /// result cached) at most once per (directory load, path) - see
    /// `PluginRegistry::column_value`. No sorter is attached (v1 scope):
    /// plugin columns never participate in click-to-sort or grouping, so
    /// they can't interfere with `handle_sort_change`/`apply_group_for_current_dir`,
    /// which only ever touch the three built-in columns.
    pub fn register_column(&self, title: String, provider: ColumnProvider) -> String {
        self.registry
            .register_column(self.plugin_id.clone(), title, provider)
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
    ///
    /// Deliberately **not** gated by a permission, unlike `write_file`/
    /// `spawn_command` below: reading a file whose path the plugin author
    /// already has to know/construct is materially lower-risk than writing
    /// arbitrary files or executing arbitrary processes, and gating it too
    /// would break the common "read a config file, compute something"
    /// pattern for zero-permission plugins. If that tradeoff turns out to
    /// be wrong, add a `PERMISSION_FS_READ` following the exact same
    /// pattern as the two constants below.
    pub fn read_file(&self, path: &Path) -> Result<String, String> {
        use std::io::Read;
        let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            return Err("not a regular file".to_string());
        }
        if metadata.len() > MAX_PLUGIN_READ_BYTES {
            return Err(format!(
                "file too large ({} bytes, limit {})",
                metadata.len(),
                MAX_PLUGIN_READ_BYTES
            ));
        }
        // Bounded read: the file may grow between the metadata check and
        // the read, so never trust the size alone.
        let mut contents = String::new();
        std::fs::File::open(path)
            .map_err(|e| e.to_string())?
            .take(MAX_PLUGIN_READ_BYTES + 1)
            .read_to_string(&mut contents)
            .map_err(|e| e.to_string())?;
        if contents.len() as u64 > MAX_PLUGIN_READ_BYTES {
            return Err(format!(
                "file too large (limit {MAX_PLUGIN_READ_BYTES} bytes)"
            ));
        }
        Ok(contents)
    }

    /// `api.write_file(path, contents)` - synchronous `std::fs::write`, same
    /// main-thread-blocking tradeoff as `read_file`. Gated behind the
    /// `"fs.write"` permission (see `PluginApi::permissions`): a plugin that
    /// doesn't declare it gets a plain `Err`, the same shape as any other
    /// I/O failure, rather than a crash or a silently-ignored write.
    pub fn write_file(&self, path: &Path, contents: &str) -> Result<(), String> {
        if !self.has_permission(PERMISSION_FS_WRITE) {
            return Err(format!(
                "permission denied: plugin '{}' must declare \"{PERMISSION_FS_WRITE}\" in its permissions table to call write_file",
                self.plugin_id
            ));
        }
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
    ///
    /// Gated behind the `"process"` permission (see `PluginApi::permissions`):
    /// unlike every other `PluginApi` method, this one can return `Err`
    /// *before* ever touching `RUNTIME`/`on_exit` - a denied call never
    /// spawns anything and never invokes the callback, so a caller (the Lua
    /// backend) must check the `Result` rather than assuming `on_exit` will
    /// eventually run.
    pub fn spawn_command(
        &self,
        program: String,
        args: Vec<String>,
        on_exit: Box<dyn Fn(i32, String, String)>,
    ) -> Result<(), String> {
        if !self.has_permission(PERMISSION_PROCESS) {
            return Err(format!(
                "permission denied: plugin '{}' must declare \"{PERMISSION_PROCESS}\" in its permissions table to call spawn",
                self.plugin_id
            ));
        }
        let (sender, receiver) = async_channel::unbounded::<(i32, String, String)>();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = run_capped_process(&program, &args).await;
            let _ = sender.send(result).await;
        });

        glib::MainContext::default().spawn_local(async move {
            if let Ok((code, stdout, stderr)) = receiver.recv().await {
                on_exit(code, stdout, stderr);
            }
        });
        Ok(())
    }
}

/// Wall-clock limit for a plugin-spawned process.
const SPAWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Cap on captured stdout and on captured stderr of a plugin-spawned process.
const MAX_SPAWN_OUTPUT_BYTES: u64 = 1024 * 1024; // 1 MiB each

/// Reads at most `MAX_SPAWN_OUTPUT_BYTES` from `reader`, then keeps draining
/// (discarding) so the child never blocks on a full pipe.
async fn read_capped<R: tokio::io::AsyncRead + Unpin>(reader: Option<R>) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    if let Some(mut reader) = reader {
        let _ = (&mut reader)
            .take(MAX_SPAWN_OUTPUT_BYTES)
            .read_to_end(&mut buf)
            .await;
        let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
    }
    buf
}

/// Runs `program` with a timeout and capped output. The child is killed if
/// the future is dropped (timeout included).
async fn run_capped_process(program: &str, args: &[String]) -> (i32, String, String) {
    use std::process::Stdio;
    let mut child = match tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return (-1, String::new(), e.to_string()),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let work = async {
        let (out, err, status) =
            tokio::join!(read_capped(stdout), read_capped(stderr), child.wait());
        (out, err, status)
    };
    match tokio::time::timeout(SPAWN_TIMEOUT, work).await {
        Ok((out, err, status)) => match status {
            Ok(status) => (
                status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out).into_owned(),
                String::from_utf8_lossy(&err).into_owned(),
            ),
            Err(e) => (-1, String::new(), e.to_string()),
        },
        Err(_) => (
            -1,
            String::new(),
            format!(
                "process timed out after {}s and was killed",
                SPAWN_TIMEOUT.as_secs()
            ),
        ),
    }
}

/// Shared lock for every test in this crate that pumps
/// `glib::MainContext::default()`. `PluginRegistry::emit` schedules its drain
/// via the free function `glib::source::idle_add_local_once`, which targets
/// the *global* default main context (`g_main_context_default()`), not a
/// context private to the calling thread. `cargo test`'s default parallel
/// harness runs tests on a pool of OS threads, so two such tests running at
/// once could dispatch or interfere with each other's pending idle sources.
/// Acquiring this lock first (see `glib_test_lock` below and its callers in
/// `lua_backend.rs`) serializes every test that touches the main loop,
/// regardless of which backend (this registry directly, or a real `AppState`
/// via the Lua bridge) is under test.
///
/// Always acquire it *inside* the closure handed to the shared test thread
/// (`dispatch_to_shared_test_thread`/`run_on_gtk_test_thread`), never on the
/// calling test thread before dispatching: a test that holds the lock while
/// blocked waiting for the single shared thread deadlocks against a queued
/// job that is itself waiting on the lock *on* that thread.
#[cfg(test)]
pub(crate) static GLIB_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn glib_test_lock() -> std::sync::MutexGuard<'static, ()> {
    GLIB_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A single, lazily-spawned OS thread shared by **every** test in this
/// crate that touches `glib::MainContext::default()` - whether or not it
/// also touches GTK. Declared once at module scope (not inside either
/// function below) specifically so `run_on_gtk_test_thread` and
/// `dispatch_to_shared_test_thread` hand work to the *same* physical
/// thread, never two independent ones.
///
/// Why this has to be one thread for *everyone*, not just "one thread per
/// GTK-touching file": a real `AppState` (built by `lua_backend.rs`'s tests
/// via `run_on_gtk_test_thread`) unconditionally arms a couple of
/// thread-affine `glib::MainContext::default().spawn_local(...)` futures
/// that are meant to live for the `AppState`'s whole lifetime (the
/// filesystem-watcher loop, the background-indexer bridge) - `glib-rs`
/// pins each such future to whichever OS thread first polls it via an
/// internal `ThreadGuard`. If a *different* thread (e.g. one of this file's
/// own `#[test]` fns, on whatever worker `cargo test`'s harness assigned
/// it) later calls `.iteration()` on the same shared default context and
/// that poll ends up touching one of those pinned futures, `ThreadGuard`
/// panics from inside a non-unwind-safe C callback - which **aborts the
/// whole process** (`SIGABRT`), not just failing one test. Confirmed
/// empirically: this crate's own `plugins::registry::tests` (this file),
/// despite never touching GTK or `AppState` at all, still hit exactly this
/// abort intermittently before every `.iteration()` call anywhere in the
/// test binary was routed through this one thread.
#[cfg(test)]
type SharedTestThreadJob = Box<dyn FnOnce() + Send>;

#[cfg(test)]
fn shared_test_thread_sender() -> &'static std::sync::mpsc::Sender<SharedTestThreadJob> {
    use std::sync::OnceLock;
    use std::sync::mpsc;

    static SENDER: OnceLock<mpsc::Sender<SharedTestThreadJob>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SharedTestThreadJob>();
        std::thread::spawn(move || {
            for job in rx {
                job();
            }
        });
        tx
    })
}

/// Runs `f` on the shared test thread and blocks for its result - the raw
/// primitive both `run_on_gtk_test_thread` and every
/// `glib::MainContext::default()`-touching test helper in this module are
/// built on. Unlike `run_on_gtk_test_thread`, this never checks or requires
/// GTK - a pure-Rust test that only needs to pump the main context (no
/// widgets, no `AppState`) can use this directly and still keep working on
/// a machine with no display at all.
#[cfg(test)]
fn dispatch_to_shared_test_thread<R>(
    f: impl FnOnce() -> R + Send + std::panic::UnwindSafe + 'static,
) -> R
where
    R: Send + 'static,
{
    use std::sync::mpsc;

    let (tx, rx) = mpsc::channel::<std::thread::Result<R>>();
    shared_test_thread_sender()
        .send(Box::new(move || {
            let result = std::panic::catch_unwind(f);
            let _ = tx.send(result);
        }))
        .expect("shared test thread should still be alive");
    match rx
        .recv()
        .expect("shared test thread should send a result back")
    {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Runs `f` on the shared test thread (see `dispatch_to_shared_test_thread`),
/// first confirming GTK is safe to use there - returning `Some(result)`, or
/// `None` if GTK isn't usable at all (no display, or some other,
/// uncoordinated code elsewhere already claimed it on a *different*
/// thread).
///
/// `gtk4-rs` has a hard constraint (see `gtk4-0.11.4/src/rt.rs`, `fn init`/
/// `fn set_initialized`): once one OS thread successfully calls
/// `gtk::init()`, GTK may only ever be touched from that exact thread for
/// the rest of the process - a *different* thread calling `gtk::init()`
/// afterward doesn't get a recoverable `Err`, it **panics unconditionally**
/// (`"Attempted to initialize GTK from two different threads."`). `cargo
/// test`'s default harness runs each `#[test]` fn on a pool of OS worker
/// threads, so any two GTK-touching tests in *different* files (e.g.
/// `lua_backend.rs`'s plugin-loading tests and `ui/recent_dialog.rs`'s own
/// test) that each called `gtk::init()` directly would race and reliably
/// crash the whole test binary rather than failing one test - confirmed
/// empirically. Every GTK-touching test anywhere in this crate must go
/// through this function instead of calling `gtk::init()` itself.
///
/// The ownership check inside (`gtk::is_initialized_main_thread()` /
/// `gtk::is_initialized()`, both public via gtk4-rs's `pub use rt::*;`)
/// additionally makes even the very first call panic-free: if some other,
/// uncoordinated GTK-touching code elsewhere in the binary somehow already
/// claimed GTK first on a different thread, every caller here just
/// gracefully self-skips (returns `None`) instead of panicking - the same
/// outward behavior as "no display available". Any panic from *inside* `f`
/// itself (a genuine assertion failure) is still propagated back to the
/// calling test thread via `resume_unwind`, so a real bug still shows up as
/// that test failing, not as a silent skip.
#[cfg(test)]
pub(crate) fn run_on_gtk_test_thread<R>(
    f: impl FnOnce() -> R + Send + std::panic::UnwindSafe + 'static,
) -> Option<R>
where
    R: Send + 'static,
{
    use std::sync::OnceLock;

    static AVAILABLE: OnceLock<bool> = OnceLock::new();

    let available = *AVAILABLE.get_or_init(|| {
        dispatch_to_shared_test_thread(|| {
            if gtk::is_initialized_main_thread() {
                true
            } else if gtk::is_initialized() {
                // Some other OS thread in this process already owns GTK -
                // calling `gtk::init()` here would panic.
                false
            } else {
                match std::panic::catch_unwind(gtk::init) {
                    Ok(Ok(())) => {
                        // `gtk::init()` internally does a one-time
                        // `g_main_context_acquire` on the default main
                        // context and deliberately never releases it (see
                        // gtk4-rs's `rt.rs`, citing
                        // https://github.com/gtk-rs/gtk-rs-core/issues/186).
                        // Left as-is, that permanently blocks every *other*
                        // OS thread in this process from ever
                        // `.acquire()`-ing/`.iteration()`-ing the same
                        // context again - including this module's own pure
                        // tests, which pump `glib::MainContext::default()`
                        // directly (see `pump_until`/`pump_until_idle` in
                        // `mod tests` below, both run via
                        // `dispatch_to_shared_test_thread`) and don't touch
                        // GTK at all. Releasing it
                        // immediately here restores normal acquire/release
                        // semantics for everyone; safe because nothing that
                        // runs through this function needs sustained
                        // ownership of the loop - every `.iteration()` call
                        // is already a self-contained acquire/dispatch/
                        // release.
                        unsafe {
                            glib::ffi::g_main_context_release(glib::ffi::g_main_context_default());
                        }
                        true
                    }
                    _ => false,
                }
            }
        })
    });

    if !available {
        return None;
    }

    Some(dispatch_to_shared_test_thread(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs main-loop turns (never blocking to wait for anything new) until
    /// `done` returns true, or `max_iterations` is hit. Not a single
    /// `iteration()`: the shared default context can still hold ready
    /// sources left behind by earlier GTK-backed tests (`lua_backend.rs`'s
    /// real `AppState`s), and one turn may dispatch one of those instead of
    /// our own drain, so "exactly one turn" isn't a reliable proxy for
    /// "exactly one drain pass".
    ///
    /// Invariant: every caller of this function must itself be running
    /// *inside* a `dispatch_to_shared_test_thread(...)` closure - i.e. the
    /// whole body of the test, from constructing the `PluginRegistry` and
    /// calling `emit` through to the final assertion, runs as one closure
    /// dispatched to the shared test thread. `PluginRegistry::emit` schedules
    /// its drain via `glib::source::idle_add_local_once`, which pins the
    /// resulting source (via `glib-rs`'s `ThreadGuard`) to whichever OS
    /// thread first creates it. Calling this function directly on the
    /// test's own `cargo test` worker thread - while the registry that
    /// scheduled the source was itself also created there - would still be
    /// consistent by itself, but would break the instant any *other* test in
    /// this crate (e.g. `lua_backend.rs`'s GTK-backed tests via
    /// `run_on_gtk_test_thread`) needs the same shared default main context
    /// pumped from the one thread it's pinned to. Keeping every pump inside
    /// `dispatch_to_shared_test_thread` guarantees the source is always
    /// created and dispatched on that same single shared thread, no matter
    /// which test or file is involved. Pumping from the wrong thread trips
    /// `ThreadGuard` into an unrecoverable process abort (`SIGABRT`), not
    /// just a failed assertion.
    fn pump_until(max_iterations: usize, done: impl Fn() -> bool) {
        let ctx = glib::MainContext::default();
        for _ in 0..max_iterations {
            if done() || !ctx.iteration(false) {
                break;
            }
        }
    }

    /// Pumps repeatedly until nothing is left ready, or `max_iterations` is
    /// hit (a safety bound, not a real limit - a healthy drain loop finishes
    /// in a handful of turns even for a deliberately large event batch). Same
    /// shared-thread invariant as `pump_until`, same reason.
    fn pump_until_idle(max_iterations: usize) {
        let ctx = glib::MainContext::default();
        for _ in 0..max_iterations {
            if !ctx.iteration(false) {
                break;
            }
        }
    }

    fn sample_plugin(id: &str) -> PluginInfo {
        PluginInfo {
            id: id.to_string(),
            name: String::new(),
            version: String::new(),
            description: String::new(),
            enabled: true,
            load_error: None,
            last_error: None,
            auto_disabled: false,
        }
    }

    #[test]
    fn emit_does_not_invoke_the_hook_synchronously() {
        dispatch_to_shared_test_thread(|| {
            let _guard = glib_test_lock();
            let registry = PluginRegistry::new();
            let calls = Rc::new(Cell::new(0u32));
            let calls_hook = calls.clone();
            registry.register_hook(
                "p".to_string(),
                EventKind::DirChanged,
                Box::new(move |_payload| {
                    calls_hook.set(calls_hook.get() + 1);
                    Ok(())
                }),
            );

            registry.emit(
                EventKind::DirChanged,
                EventPayload::Dir(PathBuf::from("/tmp")),
            );
            assert_eq!(
                calls.get(),
                0,
                "emit() must never invoke a hook synchronously"
            );

            pump_until(100, || calls.get() > 0);
            assert_eq!(
                calls.get(),
                1,
                "the hook should run once the main loop is pumped"
            );
        });
    }

    #[test]
    fn hooks_only_fire_for_their_registered_event_kind() {
        dispatch_to_shared_test_thread(|| {
            let _guard = glib_test_lock();
            let registry = PluginRegistry::new();
            let dir_changed_calls = Rc::new(Cell::new(0u32));
            let renamed_calls = Rc::new(Cell::new(0u32));
            {
                let c = dir_changed_calls.clone();
                registry.register_hook(
                    "p".into(),
                    EventKind::DirChanged,
                    Box::new(move |_| {
                        c.set(c.get() + 1);
                        Ok(())
                    }),
                );
            }
            {
                let c = renamed_calls.clone();
                registry.register_hook(
                    "p".into(),
                    EventKind::FileRenamed,
                    Box::new(move |_| {
                        c.set(c.get() + 1);
                        Ok(())
                    }),
                );
            }

            registry.emit(
                EventKind::DirChanged,
                EventPayload::Dir(PathBuf::from("/tmp")),
            );
            pump_until_idle(10);

            assert_eq!(dir_changed_calls.get(), 1);
            assert_eq!(
                renamed_calls.get(),
                0,
                "a hook must not fire for an event kind it wasn't registered for"
            );
        });
    }

    #[test]
    fn reentrant_emit_from_inside_a_hook_does_not_panic_and_still_dispatches() {
        dispatch_to_shared_test_thread(|| {
            let _guard = glib_test_lock();
            let registry = PluginRegistry::new();
            let second_calls = Rc::new(Cell::new(0u32));
            let second_calls_hook = second_calls.clone();

            registry.register_hook("p".to_string(), EventKind::FilesDeleted, {
                let registry = registry.clone();
                Box::new(move |_payload| {
                    // Re-enters the registry from inside a hook callback - must
                    // not double-borrow `pending_events`/`hooks`.
                    registry.emit(EventKind::FileRenamed, EventPayload::None);
                    Ok(())
                })
            });
            registry.register_hook(
                "p".to_string(),
                EventKind::FileRenamed,
                Box::new(move |_payload| {
                    second_calls_hook.set(second_calls_hook.get() + 1);
                    Ok(())
                }),
            );

            registry.emit(EventKind::FilesDeleted, EventPayload::Paths(vec![]));
            pump_until_idle(10);

            assert_eq!(
                second_calls.get(),
                1,
                "an event emitted from inside a hook must still reach its own hooks"
            );
        });
    }

    #[test]
    fn drain_caps_events_processed_per_main_loop_turn_then_continues_on_the_next() {
        dispatch_to_shared_test_thread(|| {
            let _guard = glib_test_lock();
            let registry = PluginRegistry::new();
            let calls = Rc::new(Cell::new(0u32));
            let calls_hook = calls.clone();
            registry.register_hook(
                "p".to_string(),
                EventKind::FileRenamed,
                Box::new(move |_payload| {
                    calls_hook.set(calls_hook.get() + 1);
                    Ok(())
                }),
            );

            let total_events = MAX_EVENTS_PER_DRAIN + 10;
            for _ in 0..total_events {
                registry.emit(EventKind::FileRenamed, EventPayload::None);
            }

            // Our single scheduled idle source processes at most
            // MAX_EVENTS_PER_DRAIN before yielding; the drain it reschedules
            // can't run in the same turn, so stopping at the first turn that
            // made progress observes exactly one pass.
            pump_until(100, || calls.get() > 0);
            assert_eq!(
                calls.get(),
                MAX_EVENTS_PER_DRAIN as u32,
                "a single drain pass must not process more than the per-turn cap"
            );

            // The remainder was left queued and a fresh drain rescheduled -
            // further turns finish it off without losing any events.
            pump_until_idle(10);
            assert_eq!(calls.get(), total_events as u32);
        });
    }

    #[test]
    fn hook_auto_disables_after_max_consecutive_errors() {
        dispatch_to_shared_test_thread(|| {
            let _guard = glib_test_lock();
            let registry = PluginRegistry::new();
            registry.add_plugin(sample_plugin("flaky"));
            let calls = Rc::new(Cell::new(0u32));
            let calls_hook = calls.clone();
            registry.register_hook(
                "flaky".to_string(),
                EventKind::DirChanged,
                Box::new(move |_payload| {
                    calls_hook.set(calls_hook.get() + 1);
                    Err("boom".to_string())
                }),
            );

            for _ in 0..(MAX_CONSECUTIVE_HOOK_ERRORS as usize + 5) {
                registry.emit(
                    EventKind::DirChanged,
                    EventPayload::Dir(PathBuf::from("/tmp")),
                );
                pump_until_idle(10);
            }

            assert_eq!(
                calls.get(),
                MAX_CONSECUTIVE_HOOK_ERRORS,
                "the hook must stop being invoked once it's auto-disabled"
            );
            let info = registry
                .plugin_infos()
                .into_iter()
                .find(|p| p.id == "flaky")
                .unwrap();
            assert_eq!(info.last_error.as_deref(), Some("boom"));
        });
    }

    #[test]
    fn hook_error_count_resets_after_a_successful_call() {
        dispatch_to_shared_test_thread(|| {
            let _guard = glib_test_lock();
            let registry = PluginRegistry::new();
            registry.add_plugin(sample_plugin("flaky2"));
            let should_fail = Rc::new(Cell::new(true));
            let calls = Rc::new(Cell::new(0u32));
            let should_fail_hook = should_fail.clone();
            let calls_hook = calls.clone();
            registry.register_hook(
                "flaky2".to_string(),
                EventKind::DirChanged,
                Box::new(move |_payload| {
                    calls_hook.set(calls_hook.get() + 1);
                    if should_fail_hook.get() {
                        Err("boom".to_string())
                    } else {
                        Ok(())
                    }
                }),
            );

            let just_under_threshold = MAX_CONSECUTIVE_HOOK_ERRORS as usize - 1;

            // One short of the disable threshold.
            for _ in 0..just_under_threshold {
                registry.emit(
                    EventKind::DirChanged,
                    EventPayload::Dir(PathBuf::from("/tmp")),
                );
                pump_until_idle(10);
            }
            // A success resets the streak.
            should_fail.set(false);
            registry.emit(
                EventKind::DirChanged,
                EventPayload::Dir(PathBuf::from("/tmp")),
            );
            pump_until_idle(10);
            should_fail.set(true);

            // One short of the threshold again - if the reset hadn't happened,
            // this alone would already have disabled the hook.
            for _ in 0..just_under_threshold {
                registry.emit(
                    EventKind::DirChanged,
                    EventPayload::Dir(PathBuf::from("/tmp")),
                );
                pump_until_idle(10);
            }
            let expected_so_far = (just_under_threshold * 2 + 1) as u32;
            assert_eq!(
                calls.get(),
                expected_so_far,
                "a success between failure streaks must reset the counter, not disable the hook early"
            );

            // One more failure completes a fresh streak of MAX_CONSECUTIVE_HOOK_ERRORS.
            registry.emit(
                EventKind::DirChanged,
                EventPayload::Dir(PathBuf::from("/tmp")),
            );
            pump_until_idle(10);
            assert_eq!(calls.get(), expected_so_far + 1);

            // Now disabled - further emits must not reach it.
            registry.emit(
                EventKind::DirChanged,
                EventPayload::Dir(PathBuf::from("/tmp")),
            );
            pump_until_idle(10);
            assert_eq!(
                calls.get(),
                expected_so_far + 1,
                "hook should be disabled now"
            );
        });
    }

    #[test]
    fn register_menu_action_generates_collision_free_ids_per_plugin() {
        let registry = PluginRegistry::new();
        let id_a1 = registry.register_menu_action("a".into(), "First".into(), Box::new(|_| Ok(())));
        let id_a2 =
            registry.register_menu_action("a".into(), "Second".into(), Box::new(|_| Ok(())));
        let id_b1 =
            registry.register_menu_action("b".into(), "Other plugin".into(), Box::new(|_| Ok(())));

        assert_eq!(id_a1, "a.0");
        assert_eq!(id_a2, "a.1");
        assert_eq!(id_b1, "b.0");

        assert_eq!(
            registry.menu_snapshot(),
            vec![
                ("a.0".to_string(), "First".to_string()),
                ("a.1".to_string(), "Second".to_string()),
                ("b.0".to_string(), "Other plugin".to_string()),
            ]
        );
    }

    #[test]
    fn dispatch_menu_action_invokes_the_matching_callback_with_a_fresh_context() {
        type Seen = Rc<RefCell<Option<(Vec<PathBuf>, PathBuf)>>>;

        let registry = PluginRegistry::new();
        let seen: Seen = Rc::new(RefCell::new(None));
        let seen_cb = seen.clone();
        let id = registry.register_menu_action(
            "p".into(),
            "Do Thing".into(),
            Box::new(move |ctx: &MenuContext| {
                *seen_cb.borrow_mut() = Some((ctx.selected.clone(), ctx.current_dir.clone()));
                Ok(())
            }),
        );

        let ctx = MenuContext {
            selected: vec![PathBuf::from("/a"), PathBuf::from("/b")],
            current_dir: PathBuf::from("/dir"),
        };
        registry.dispatch_menu_action(&id, &ctx);

        let seen = seen.borrow();
        let (selected, dir) = seen.as_ref().expect("callback should have run");
        assert_eq!(selected, &vec![PathBuf::from("/a"), PathBuf::from("/b")]);
        assert_eq!(dir, &PathBuf::from("/dir"));
    }

    #[test]
    fn dispatch_menu_action_on_an_unknown_id_is_a_safe_no_op() {
        let registry = PluginRegistry::new();
        let ctx = MenuContext {
            selected: vec![],
            current_dir: PathBuf::from("/"),
        };
        registry.dispatch_menu_action("does.not.exist", &ctx); // must not panic
    }

    #[test]
    fn dispatch_menu_action_records_last_error_on_failure() {
        let registry = PluginRegistry::new();
        registry.add_plugin(sample_plugin("p"));
        let id = registry.register_menu_action(
            "p".into(),
            "Fails".into(),
            Box::new(|_| Err("nope".to_string())),
        );
        let ctx = MenuContext {
            selected: vec![],
            current_dir: PathBuf::from("/"),
        };
        registry.dispatch_menu_action(&id, &ctx);

        let info = registry
            .plugin_infos()
            .into_iter()
            .find(|p| p.id == "p")
            .unwrap();
        assert_eq!(info.last_error.as_deref(), Some("nope"));
    }

    #[test]
    fn register_column_generates_collision_free_ids_and_snapshot_preserves_order() {
        let registry = PluginRegistry::new();
        let id_a1 =
            registry.register_column("a".into(), "Ext".into(), Box::new(|_| Ok(String::new())));
        let id_a2 =
            registry.register_column("a".into(), "Git".into(), Box::new(|_| Ok(String::new())));
        assert_eq!(id_a1, "a.0");
        assert_eq!(id_a2, "a.1");
        assert_eq!(
            registry.columns_snapshot(),
            vec![
                ("a.0".to_string(), "Ext".to_string()),
                ("a.1".to_string(), "Git".to_string()),
            ]
        );
    }

    #[test]
    fn column_value_caches_after_the_first_lookup_and_does_not_call_the_provider_again() {
        let registry = PluginRegistry::new();
        let calls = Rc::new(Cell::new(0u32));
        let calls_provider = calls.clone();
        let id = registry.register_column(
            "p".into(),
            "Ext".into(),
            Box::new(move |path| {
                calls_provider.set(calls_provider.get() + 1);
                Ok(path
                    .extension()
                    .map(|e| e.to_string_lossy().into_owned())
                    .unwrap_or_default())
            }),
        );

        let path = PathBuf::from("/some/file.txt");
        assert_eq!(registry.column_value(&id, &path), "txt");
        assert_eq!(registry.column_value(&id, &path), "txt");
        assert_eq!(registry.column_value(&id, &path), "txt");
        assert_eq!(
            calls.get(),
            1,
            "a repeated lookup for the same (column, path) must hit the cache, not re-invoke the provider"
        );

        let other_path = PathBuf::from("/some/other.md");
        assert_eq!(registry.column_value(&id, &other_path), "md");
        assert_eq!(calls.get(), 2, "a different path is a fresh cache miss");
    }

    #[test]
    fn clear_column_cache_forces_the_provider_to_run_again() {
        let registry = PluginRegistry::new();
        let calls = Rc::new(Cell::new(0u32));
        let calls_provider = calls.clone();
        let id = registry.register_column(
            "p".into(),
            "Ext".into(),
            Box::new(move |_path| {
                calls_provider.set(calls_provider.get() + 1);
                Ok("x".to_string())
            }),
        );
        let path = PathBuf::from("/f");
        registry.column_value(&id, &path);
        registry.column_value(&id, &path);
        assert_eq!(calls.get(), 1);

        registry.clear_column_cache();
        registry.column_value(&id, &path);
        assert_eq!(
            calls.get(),
            2,
            "clearing the cache must cause the next lookup to re-invoke the provider"
        );
    }

    #[test]
    fn column_value_for_an_unknown_column_id_returns_empty_string_without_caching() {
        let registry = PluginRegistry::new();
        assert_eq!(
            registry.column_value("nonexistent.0", &PathBuf::from("/f")),
            ""
        );
    }

    #[test]
    fn plugin_infos_reflects_added_plugins_in_registration_order() {
        let registry = PluginRegistry::new();
        registry.add_plugin(sample_plugin("one"));
        let mut two = sample_plugin("two");
        two.enabled = false;
        two.load_error = Some("bad".to_string());
        registry.add_plugin(two);

        let infos = registry.plugin_infos();
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].id, "one");
        assert_eq!(infos[1].id, "two");
        assert!(!infos[1].enabled);
        assert_eq!(infos[1].load_error.as_deref(), Some("bad"));
    }

    #[test]
    fn record_plugin_error_on_an_unknown_id_is_a_safe_no_op() {
        let registry = PluginRegistry::new();
        registry.record_plugin_error("ghost", "boom".to_string()); // must not panic
        assert!(registry.plugin_infos().is_empty());
    }

    #[test]
    fn event_kind_name_and_from_name_round_trip_for_every_variant() {
        for kind in [
            EventKind::Startup,
            EventKind::DirChanged,
            EventKind::FilesDeleted,
            EventKind::FilesPasted,
            EventKind::FileRenamed,
        ] {
            assert_eq!(EventKind::from_name(kind.name()), Some(kind));
        }
        assert_eq!(EventKind::from_name("not-a-real-event"), None);
    }

    #[test]
    fn unregister_plugin_removes_only_that_plugins_registrations() {
        let registry = PluginRegistry::new();
        registry.add_plugin(sample_plugin("a"));
        registry.add_plugin(sample_plugin("b"));
        for id in ["a", "b"] {
            registry.register_hook(id.to_string(), EventKind::DirChanged, Box::new(|_| Ok(())));
            registry.register_menu_action(id.to_string(), "m".into(), Box::new(|_| Ok(())));
            registry.register_column(id.to_string(), "c".into(), Box::new(|_| Ok(String::new())));
        }
        registry.unregister_plugin("a");
        assert_eq!(registry.hook_count(), 1);
        assert_eq!(registry.menu_snapshot().len(), 1);
        assert_eq!(registry.columns_snapshot().len(), 1);
        assert_eq!(registry.menu_snapshot()[0].0, "b.0");
    }

    #[test]
    fn menu_action_and_column_auto_disable_after_consecutive_errors() {
        let registry = PluginRegistry::new();
        registry.add_plugin(sample_plugin("p"));
        let calls = Rc::new(Cell::new(0u32));
        let calls_a = calls.clone();
        let action = registry.register_menu_action(
            "p".into(),
            "Fails".into(),
            Box::new(move |_| {
                calls_a.set(calls_a.get() + 1);
                Err("nope".to_string())
            }),
        );
        let ctx = MenuContext {
            selected: vec![],
            current_dir: PathBuf::from("/"),
        };
        for _ in 0..(MAX_CONSECUTIVE_HOOK_ERRORS + 3) {
            registry.dispatch_menu_action(&action, &ctx);
        }
        assert_eq!(calls.get(), MAX_CONSECUTIVE_HOOK_ERRORS);

        let col_calls = Rc::new(Cell::new(0u32));
        let col_calls_p = col_calls.clone();
        let col = registry.register_column(
            "p".into(),
            "C".into(),
            Box::new(move |_| {
                col_calls_p.set(col_calls_p.get() + 1);
                Err("bad".to_string())
            }),
        );
        for i in 0..(MAX_CONSECUTIVE_HOOK_ERRORS + 3) {
            let value = registry.column_value(&col, &PathBuf::from(format!("/f{i}")));
            assert_eq!(value, "");
        }
        assert_eq!(col_calls.get(), MAX_CONSECUTIVE_HOOK_ERRORS);
        assert!(registry.plugin_infos()[0].auto_disabled);
    }

    #[test]
    fn column_cache_is_cleared_when_it_exceeds_its_cap() {
        let registry = PluginRegistry::new();
        let col = registry.register_column("p".into(), "C".into(), Box::new(|_| Ok("v".into())));
        for i in 0..(MAX_COLUMN_CACHE_ENTRIES + 5) {
            registry.column_value(&col, &PathBuf::from(format!("/f{i}")));
        }
        assert!(registry.column_cache.borrow().len() <= MAX_COLUMN_CACHE_ENTRIES);
    }

    #[test]
    fn pending_event_queue_is_capped() {
        dispatch_to_shared_test_thread(|| {
            let _guard = glib_test_lock();
            let registry = PluginRegistry::new();
            for _ in 0..(MAX_PENDING_EVENTS + 100) {
                registry.emit(EventKind::DirChanged, EventPayload::None);
            }
            assert_eq!(registry.pending_events.borrow().len(), MAX_PENDING_EVENTS);
            pump_until_idle(200);
        });
    }

    #[test]
    fn runaway_event_cascade_is_broken_and_the_emitter_disabled() {
        dispatch_to_shared_test_thread(|| {
            let _guard = glib_test_lock();
            let registry = PluginRegistry::new();
            registry.add_plugin(sample_plugin("loopy"));
            let reg = registry.clone();
            registry.register_hook(
                "loopy".to_string(),
                EventKind::DirChanged,
                Box::new(move |_| {
                    // Two events per event: the queue can only grow.
                    reg.emit(EventKind::DirChanged, EventPayload::None);
                    reg.emit(EventKind::DirChanged, EventPayload::None);
                    Ok(())
                }),
            );
            registry.emit(EventKind::DirChanged, EventPayload::None);
            pump_until_idle(500);
            assert!(registry.pending_events.borrow().is_empty());
            let info = registry.plugin_infos().into_iter().next().unwrap();
            assert!(info.auto_disabled);
            assert!(info.last_error.unwrap().contains("cascade"));
            // Break the Rc cycle so the test doesn't leak.
            registry.unregister_plugin("loopy");
        });
    }
}
