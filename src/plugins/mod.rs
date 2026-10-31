//! Plugin system entry point.
//!
//! Three layers (see `docs`/plan for the full picture):
//! - `registry` (language-agnostic): what a plugin *can do* - metadata,
//!   events, the `PluginApi` facade plugin code is handed.
//! - `lua_backend` (the only file importing `mlua`): how a `.lua` file's
//!   `api` table calls back into `registry` types.
//! - This file: `ScriptBackend` (the seam a future JS/Python backend would
//!   implement) and `PluginManager`, which owns the registry plus every
//!   backend and drives `*.lua` discovery/loading at startup.

pub mod lua_backend;
pub mod registry;

use std::path::Path;
use std::rc::Rc;

pub use registry::{EventKind, EventPayload, MenuContext, PluginApi, PluginInfo, PluginRegistry};

use crate::core::app_state::AppState;
use crate::core::config::ConfigStore;

/// Seam between the language-agnostic registry and a concrete scripting
/// language. `LuaBackend` is the only implementation today; a JS/Python
/// backend would just add another one to `PluginManager::new`'s backend
/// list.
pub trait ScriptBackend {
    /// Human-readable language name, for logging.
    #[allow(dead_code)]
    fn language(&self) -> &'static str;
    /// Whether this backend recognizes `path` as one of its own plugin
    /// files (e.g. by extension).
    fn can_load(&self, path: &Path) -> bool;
    /// Loads and runs `path`'s `setup(api)`, returning metadata/error
    /// status for the Settings page. Must never panic - all failures are
    /// reported via `PluginInfo::load_error`.
    fn load(&self, path: &Path, api: PluginApi) -> PluginInfo;
}

/// Owns the plugin registry and every available `ScriptBackend`; discovers
/// and loads `~/.config/Loom/plugins/*` at startup.
pub struct PluginManager {
    registry: Rc<PluginRegistry>,
    backends: Vec<Box<dyn ScriptBackend>>,
}

impl PluginManager {
    pub fn new() -> Rc<Self> {
        Rc::new(PluginManager {
            registry: PluginRegistry::new(),
            backends: vec![Box::new(lua_backend::LuaBackend)],
        })
    }

    pub fn registry(&self) -> Rc<PluginRegistry> {
        self.registry.clone()
    }

    /// Enqueues `(kind, payload)` on the registry and schedules an
    /// idle-deferred drain - see `PluginRegistry::emit` for the full
    /// reentrancy-safety rationale. Never invokes a hook synchronously.
    pub fn emit(&self, kind: EventKind, payload: EventPayload) {
        self.registry.emit(kind, payload);
    }

    /// Discovers and loads every `*.lua` file directly inside the plugins
    /// directory (`crate::core::config::plugins_dir()`), in deterministic
    /// (filename-sorted) order. Plugins listed in `Settings.disabled_plugins`
    /// are recorded with `enabled: false` and otherwise skipped entirely -
    /// their file is never read, let alone evaluated, since even a
    /// metadata-only eval would run the file's top-level Lua code.
    ///
    /// Missing/unreadable plugin directory, or any single plugin's load
    /// failure, is logged and skipped - never fatal to startup or to any
    /// other plugin.
    pub fn load_all(&self, state: &AppState, config: &ConfigStore) {
        let Some(dir) = crate::core::config::plugins_dir() else {
            tracing::warn!("could not resolve a plugins directory - skipping plugin load");
            return;
        };

        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("failed to create plugins directory {:?}: {}", dir, e);
            return;
        }

        let mut entries: Vec<std::path::PathBuf> = match std::fs::read_dir(&dir) {
            Ok(read_dir) => read_dir
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| path.is_file())
                .collect(),
            Err(e) => {
                tracing::warn!("failed to read plugins directory {:?}: {}", dir, e);
                return;
            }
        };
        // Deterministic load order, independent of the OS's readdir order.
        entries.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

        let disabled_plugins = config.snapshot().settings.disabled_plugins.clone();

        for path in entries {
            let Some(backend) = self.backends.iter().find(|b| b.can_load(&path)) else {
                continue;
            };
            let id = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());

            if disabled_plugins.contains(&id) {
                tracing::info!("plugin '{id}' is disabled - not loaded");
                self.registry.add_plugin(PluginInfo {
                    id,
                    name: String::new(),
                    version: String::new(),
                    description: String::new(),
                    enabled: false,
                    load_error: None,
                    last_error: None,
                    auto_disabled: false,
                });
                continue;
            }

            let api = PluginApi::new(state.clone(), self.registry.clone(), id.clone());
            let info = backend.load(&path, api);
            if let Some(err) = &info.load_error {
                tracing::warn!("plugin '{}' failed to load: {}", info.id, err);
            } else {
                tracing::info!("plugin '{}' ({}) loaded", info.id, info.name);
            }
            self.registry.add_plugin(info);
        }
    }
}
