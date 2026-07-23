//! The one and only file in this crate that imports `mlua`. Everything else
//! (`registry.rs`, `mod.rs`, and all plugin-facing call sites in
//! `core`/`ui`) works purely in terms of `registry::{PluginApi, PluginInfo,
//! EventKind, EventPayload}` - so a future JS/Python backend can be added
//! alongside this one without touching the registry at all.

use std::path::Path;

use mlua::{Lua, Table, Value};

use super::registry::{EventKind, EventPayload, MenuContext, PluginApi, PluginInfo};
use super::ScriptBackend;

/// Plugin source files are small, hand-written scripts, not arbitrary
/// payloads - a generous but finite cap guards against e.g. accidentally
/// pointing the plugins directory at something huge.
const MAX_PLUGIN_FILE_BYTES: u64 = 1024 * 1024; // 1 MiB

pub struct LuaBackend;

impl ScriptBackend for LuaBackend {
    fn language(&self) -> &'static str {
        "lua"
    }

    fn can_load(&self, path: &Path) -> bool {
        path.extension().and_then(|ext| ext.to_str()) == Some("lua")
    }

    /// Reads and evaluates `path`, extracts `{name, version, description}`
    /// metadata from the returned table, and calls `setup(api)`. Every
    /// fallible step funnels into `PluginInfo::load_error` instead of
    /// propagating - a syntax error, a missing `setup` function, or
    /// `setup` itself calling `error(...)` all land here as a message, not
    /// a crash. mlua also converts any Rust panic raised from inside a
    /// `create_function`/`create_function_mut` body into a Lua error before
    /// it can unwind past this function, so a bug in the closures below
    /// can't take the process down either.
    fn load(&self, path: &Path, api: PluginApi) -> PluginInfo {
        let id = plugin_id(path);
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| id.clone());

        let mut info = PluginInfo {
            id: id.clone(),
            name: id.clone(),
            version: String::new(),
            description: String::new(),
            enabled: true,
            load_error: None,
            last_error: None,
        };

        let metadata = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                let msg = format!("failed to stat plugin file: {e}");
                tracing::warn!("plugin '{id}': {msg}");
                info.load_error = Some(msg);
                return info;
            }
        };
        if metadata.len() > MAX_PLUGIN_FILE_BYTES {
            let msg = format!(
                "plugin file too large ({} bytes, limit {})",
                metadata.len(),
                MAX_PLUGIN_FILE_BYTES
            );
            tracing::warn!("plugin '{id}': {msg}");
            info.load_error = Some(msg);
            return info;
        }

        let src = match std::fs::read_to_string(path) {
            Ok(src) => src,
            Err(e) => {
                let msg = format!("failed to read plugin file: {e}");
                tracing::warn!("plugin '{id}': {msg}");
                info.load_error = Some(msg);
                return info;
            }
        };

        let lua = Lua::new();

        let api_table = match install_api_table(&lua, &api) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("failed to install plugin API: {e}");
                tracing::error!("plugin '{id}': {msg}");
                info.load_error = Some(msg);
                return info;
            }
        };

        let table: Table = match lua.load(&src).set_name(file_name).eval::<Table>() {
            Ok(t) => t,
            Err(e) => {
                let msg = e.to_string();
                tracing::warn!("plugin '{id}' failed to load: {msg}");
                info.load_error = Some(msg);
                return info;
            }
        };

        if let Ok(name) = table.get::<String>("name") {
            info.name = name;
        }
        if let Ok(version) = table.get::<String>("version") {
            info.version = version;
        }
        if let Ok(description) = table.get::<String>("description") {
            info.description = description;
        }

        match table.get::<mlua::Function>("setup") {
            Ok(setup) => {
                if let Err(e) = setup.call::<()>(api_table) {
                    let msg = e.to_string();
                    tracing::warn!("plugin '{id}' setup() failed: {msg}");
                    info.load_error = Some(msg);
                }
            }
            Err(_) => {
                let msg = "plugin table has no 'setup' function".to_string();
                tracing::warn!("plugin '{id}': {msg}");
                info.load_error = Some(msg);
            }
        }

        info
    }
}

fn plugin_id(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Builds the Lua `api` table passed as `setup(api)`'s single argument.
/// Every function closes over a `PluginApi` clone (cheap: `AppState` clone +
/// `Rc` clone + `String` clone) rather than any raw `AppState`/GTK type, so
/// this file stays the only place that has to reconcile Rust <-> Lua types.
fn install_api_table(lua: &Lua, api: &PluginApi) -> mlua::Result<Table> {
    let table = lua.create_table()?;

    let api_log = api.clone();
    table.set(
        "log",
        lua.create_function(move |_, message: String| {
            api_log.log(&message);
            Ok(())
        })?,
    )?;

    let api_dir = api.clone();
    table.set(
        "current_dir",
        lua.create_function(move |_, ()| Ok(api_dir.current_dir().to_string_lossy().into_owned()))?,
    )?;

    let api_selected = api.clone();
    table.set(
        "selected_paths",
        lua.create_function(move |lua, ()| {
            let paths = api_selected.selected_paths();
            let arr = lua.create_table()?;
            for (i, p) in paths.iter().enumerate() {
                arr.set(i + 1, p.to_string_lossy().into_owned())?;
            }
            Ok(arr)
        })?,
    )?;

    let api_nav = api.clone();
    table.set(
        "navigate",
        lua.create_function(move |_, path: String| {
            api_nav.navigate(std::path::PathBuf::from(path));
            Ok(())
        })?,
    )?;

    let api_refresh = api.clone();
    table.set(
        "refresh",
        lua.create_function(move |_, ()| {
            api_refresh.refresh();
            Ok(())
        })?,
    )?;

    // `api.on(event_name, fn)` - registers `fn` as a hook for `event_name`.
    // The hook closure captures a clone of `lua` (mlua's `Lua` handle is a
    // cheap `Clone` over the same underlying interpreter state) alongside
    // the Lua `Function` itself, because the closure is only ever invoked
    // later, from `PluginRegistry`'s idle-scheduled drain loop - at that
    // point there is no `&Lua` parameter to borrow the way there is inside a
    // `create_function` body, so a fresh handle has to already be in hand to
    // build the payload table.
    let api_on = api.clone();
    let lua_for_on = lua.clone();
    table.set(
        "on",
        lua.create_function(move |_, (event_name, callback): (String, mlua::Function)| {
            let Some(kind) = EventKind::from_name(&event_name) else {
                return Err(mlua::Error::RuntimeError(format!(
                    "unknown event '{event_name}'"
                )));
            };
            let lua_for_hook = lua_for_on.clone();
            api_on.register_hook(
                kind,
                Box::new(move |payload: &EventPayload| {
                    let value = payload_to_lua(&lua_for_hook, payload).map_err(|e| e.to_string())?;
                    callback.call::<()>(value).map_err(|e| e.to_string())
                }),
            );
            Ok(())
        })?,
    )?;

    // `api.add_menu_action(label, fn)` - registers a context-menu entry.
    // `fn(ctx)` receives `{selected = {...}, dir = "..."}` computed fresh at
    // dispatch time (not registration time). Must be called from `setup()`
    // - see `PluginRegistry::menu_snapshot`'s doc comment: the "Plugins"
    // menu section is populated exactly once, right after every plugin has
    // loaded.
    let api_menu = api.clone();
    let lua_for_menu = lua.clone();
    table.set(
        "add_menu_action",
        lua.create_function(move |_, (label, callback): (String, mlua::Function)| {
            let lua_for_cb = lua_for_menu.clone();
            api_menu.register_menu_action(
                label,
                Box::new(move |ctx: &MenuContext| {
                    let ctx_table = menu_context_to_lua(&lua_for_cb, ctx).map_err(|e| e.to_string())?;
                    callback.call::<()>(ctx_table).map_err(|e| e.to_string())
                }),
            );
            Ok(())
        })?,
    )?;

    // `api.add_column(title, fn)` - registers a custom column. `fn(path) ->
    // string` receives the file's path as a lossy string and must return a
    // string; a Lua error inside `fn` is logged, recorded as this plugin's
    // `last_error`, and mapped to `""` - `PluginRegistry::column_value`
    // caches that `""` exactly like any other result, so a broken provider
    // still only ever runs once per (dir-load, path), not once per scroll
    // rebind. No `&Lua` capture needed here (unlike `on`/`add_menu_action`):
    // the provider only ever passes/returns plain strings, never builds a
    // table.
    let api_column = api.clone();
    table.set(
        "add_column",
        lua.create_function(move |_, (title, callback): (String, mlua::Function)| {
            let api_err = api_column.clone();
            api_column.register_column(
                title,
                Box::new(move |path: &Path| {
                    let path_str = path.to_string_lossy().into_owned();
                    match callback.call::<String>(path_str) {
                        Ok(value) => value,
                        Err(e) => {
                            let msg = e.to_string();
                            tracing::warn!(
                                "plugin '{}' column provider errored: {}",
                                api_err.plugin_id(),
                                msg
                            );
                            api_err.record_error(msg);
                            String::new()
                        }
                    }
                }),
            );
            Ok(())
        })?,
    )?;

    // `api.confirm(heading, body, fn)` - `fn()` runs only if the user
    // confirms. A Lua error raised inside `fn` is logged and recorded as
    // this plugin's `last_error` rather than propagating - there's nothing
    // sensible to propagate *to* by the time this runs (the dialog has
    // already closed).
    let api_confirm = api.clone();
    table.set(
        "confirm",
        lua.create_function(move |_, (heading, body, callback): (String, String, mlua::Function)| {
            let api_err = api_confirm.clone();
            api_confirm.confirm(
                heading,
                body,
                Box::new(move || {
                    if let Err(e) = callback.call::<()>(()) {
                        let msg = e.to_string();
                        tracing::warn!("plugin '{}' confirm callback errored: {}", api_err.plugin_id(), msg);
                        api_err.record_error(msg);
                    }
                }),
            );
            Ok(())
        })?,
    )?;

    // `api.prompt(heading, initial, fn)` - `fn(text)` runs only if the user
    // confirms; same error-containment note as `confirm` above.
    let api_prompt = api.clone();
    table.set(
        "prompt",
        lua.create_function(move |_, (heading, initial, callback): (String, String, mlua::Function)| {
            let api_err = api_prompt.clone();
            api_prompt.prompt(
                heading,
                initial,
                Box::new(move |text: String| {
                    if let Err(e) = callback.call::<()>(text) {
                        let msg = e.to_string();
                        tracing::warn!("plugin '{}' prompt callback errored: {}", api_err.plugin_id(), msg);
                        api_err.record_error(msg);
                    }
                }),
            );
            Ok(())
        })?,
    )?;

    // `api.read_file(path) -> contents | nil, err` - Lua-idiomatic
    // multi-return on failure (missing file, over the 1 MiB cap, etc.)
    // rather than raising, since plugin authors typically want to check
    // existence/size without wrapping every call in `pcall`.
    let api_read = api.clone();
    table.set(
        "read_file",
        lua.create_function(move |_, path: String| {
            Ok(match api_read.read_file(std::path::Path::new(&path)) {
                Ok(contents) => (Some(contents), None::<String>),
                Err(e) => (None::<String>, Some(e)),
            })
        })?,
    )?;

    // `api.write_file(path, contents) -> true | nil, err` - same
    // nil-on-failure idiom as `read_file`.
    let api_write = api.clone();
    table.set(
        "write_file",
        lua.create_function(move |_, (path, contents): (String, String)| {
            Ok(match api_write.write_file(std::path::Path::new(&path), &contents) {
                Ok(()) => (Some(true), None::<String>),
                Err(e) => (None::<bool>, Some(e)),
            })
        })?,
    )?;

    // `api.spawn(program, args_table, fn)` - `fn(code, stdout, stderr)` runs
    // once `program` exits, asynchronously (the UI stays responsive while it
    // runs). `args_table` is a plain Lua array of strings.
    let api_spawn = api.clone();
    table.set(
        "spawn",
        lua.create_function(move |_, (program, args_table, callback): (String, Table, mlua::Function)| {
            let args: Vec<String> = args_table
                .sequence_values::<String>()
                .collect::<mlua::Result<Vec<String>>>()?;
            let api_err = api_spawn.clone();
            api_spawn.spawn_command(
                program,
                args,
                Box::new(move |code, stdout, stderr| {
                    if let Err(e) = callback.call::<()>((code, stdout, stderr)) {
                        let msg = e.to_string();
                        tracing::warn!("plugin '{}' spawn callback errored: {}", api_err.plugin_id(), msg);
                        api_err.record_error(msg);
                    }
                }),
            );
            Ok(())
        })?,
    )?;

    Ok(table)
}

/// Converts a `MenuContext` into the plain Lua table shape documented for
/// `api.add_menu_action` callbacks: `{selected = {...}, dir = "..."}`.
fn menu_context_to_lua(lua: &Lua, ctx: &MenuContext) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    let selected = lua.create_table()?;
    for (i, p) in ctx.selected.iter().enumerate() {
        selected.set(i + 1, p.to_string_lossy().into_owned())?;
    }
    table.set("selected", selected)?;
    table.set("dir", ctx.current_dir.to_string_lossy().into_owned())?;
    Ok(table)
}

/// Converts an `EventPayload` into the plain Lua table shape documented for
/// `api.on` handlers: `{dir=...}`, `{paths={...}}`, `{paths={...},
/// dest=...}`, `{from=..., to=...}`, or an empty table for `None`. Paths are
/// converted via `to_string_lossy` - deliberately lossy, matching every
/// other path-to-Lua-string boundary in this backend.
fn payload_to_lua(lua: &Lua, payload: &EventPayload) -> mlua::Result<Value> {
    let table = lua.create_table()?;
    match payload {
        EventPayload::None => {}
        EventPayload::Dir(dir) => {
            table.set("dir", dir.to_string_lossy().into_owned())?;
        }
        EventPayload::Paths(paths) => {
            let arr = lua.create_table()?;
            for (i, p) in paths.iter().enumerate() {
                arr.set(i + 1, p.to_string_lossy().into_owned())?;
            }
            table.set("paths", arr)?;
        }
        EventPayload::Pasted { sources, dest } => {
            let arr = lua.create_table()?;
            for (i, p) in sources.iter().enumerate() {
                arr.set(i + 1, p.to_string_lossy().into_owned())?;
            }
            table.set("paths", arr)?;
            table.set("dest", dest.to_string_lossy().into_owned())?;
        }
        EventPayload::Renamed { from, to } => {
            table.set("from", from.to_string_lossy().into_owned())?;
            table.set("to", to.to_string_lossy().into_owned())?;
        }
    }
    Ok(Value::Table(table))
}
