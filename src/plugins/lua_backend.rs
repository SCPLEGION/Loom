//! The one and only file in this crate that imports `mlua`. Everything else
//! (`registry.rs`, `mod.rs`, and all plugin-facing call sites in
//! `core`/`ui`) works purely in terms of `registry::{PluginApi, PluginInfo,
//! EventKind, EventPayload}` - so a future JS/Python backend can be added
//! alongside this one without touching the registry at all.

use std::path::Path;

use mlua::{Lua, Table, Value};

use super::ScriptBackend;
use super::registry::{EventKind, EventPayload, MenuContext, PluginApi, PluginInfo};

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

        // `permissions = { "fs.write", "process" }` (optional; missing or
        // malformed is treated as "declares nothing", not an error - the
        // gated calls themselves fail with a clear message if a plugin
        // reaches for a capability it never asked for). Parsed *before*
        // `setup()` runs but *after* `install_api_table` already built the
        // `api` table's closures (each holding a `PluginApi` clone that
        // shares this same permission set via `Rc<RefCell<_>>`) - see
        // `PluginApi::permissions`'s doc comment for why that ordering is
        // required: `setup()` is the earliest point any of those closures
        // could actually be invoked, so populating permissions right before
        // it runs is still in time for every gated call a plugin could ever
        // make.
        if let Ok(permissions_table) = table.get::<Table>("permissions") {
            let permissions: Vec<String> = permissions_table
                .sequence_values::<String>()
                .filter_map(|entry| entry.ok())
                .collect();
            api.set_permissions(permissions);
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
                    let value =
                        payload_to_lua(&lua_for_hook, payload).map_err(|e| e.to_string())?;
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
                    let ctx_table =
                        menu_context_to_lua(&lua_for_cb, ctx).map_err(|e| e.to_string())?;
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
    // rebind. Captures `lua.clone()` (cheap - mlua's `Lua` handle is a
    // refcounted handle to the same underlying interpreter) purely to keep
    // the interpreter alive for as long as this provider is registered: the
    // `Lua` value created in `LuaBackend::load` is local to that function
    // and drops as soon as `load` returns, and `callback: mlua::Function`
    // only holds a *weak* reference into that interpreter - without
    // something keeping it alive, every call to `callback.call(...)` here
    // (which by design happens long after `load` has returned - see
    // `PluginRegistry::column_value`) fails with "Lua instance is
    // destroyed" instead of running the provider. Same reasoning as the
    // `lua_for_on`/`lua_for_menu` clones above, even though - unlike
    // those - this closure never itself calls back into `lua` to build a
    // value.
    let api_column = api.clone();
    let lua_for_column = lua.clone();
    table.set(
        "add_column",
        lua.create_function(move |_, (title, callback): (String, mlua::Function)| {
            let api_err = api_column.clone();
            // Moved into the closure below purely to keep the interpreter
            // alive for as long as this provider is registered (see the
            // doc comment above) - never otherwise used.
            let _lua_for_column = lua_for_column.clone();
            api_column.register_column(
                title,
                Box::new(move |path: &Path| {
                    let _keep_lua_alive = &_lua_for_column;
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
        lua.create_function(
            move |_, (heading, body, callback): (String, String, mlua::Function)| {
                let api_err = api_confirm.clone();
                api_confirm.confirm(
                    heading,
                    body,
                    Box::new(move || {
                        if let Err(e) = callback.call::<()>(()) {
                            let msg = e.to_string();
                            tracing::warn!(
                                "plugin '{}' confirm callback errored: {}",
                                api_err.plugin_id(),
                                msg
                            );
                            api_err.record_error(msg);
                        }
                    }),
                );
                Ok(())
            },
        )?,
    )?;

    // `api.prompt(heading, initial, fn)` - `fn(text)` runs only if the user
    // confirms; same error-containment note as `confirm` above.
    let api_prompt = api.clone();
    table.set(
        "prompt",
        lua.create_function(
            move |_, (heading, initial, callback): (String, String, mlua::Function)| {
                let api_err = api_prompt.clone();
                api_prompt.prompt(
                    heading,
                    initial,
                    Box::new(move |text: String| {
                        if let Err(e) = callback.call::<()>(text) {
                            let msg = e.to_string();
                            tracing::warn!(
                                "plugin '{}' prompt callback errored: {}",
                                api_err.plugin_id(),
                                msg
                            );
                            api_err.record_error(msg);
                        }
                    }),
                );
                Ok(())
            },
        )?,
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
            Ok(
                match api_write.write_file(std::path::Path::new(&path), &contents) {
                    Ok(()) => (Some(true), None::<String>),
                    Err(e) => (None::<bool>, Some(e)),
                },
            )
        })?,
    )?;

    // `api.spawn(program, args_table, fn)` - `fn(code, stdout, stderr)` runs
    // once `program` exits, asynchronously (the UI stays responsive while it
    // runs). `args_table` is a plain Lua array of strings.
    let api_spawn = api.clone();
    table.set(
        "spawn",
        lua.create_function(
            move |_, (program, args_table, callback): (String, Table, mlua::Function)| {
                let args: Vec<String> = args_table
                    .sequence_values::<String>()
                    .collect::<mlua::Result<Vec<String>>>()?;
                let api_err = api_spawn.clone();
                // Unlike `read_file`/`write_file`, `spawn` has no established
                // `nil, err` return convention (its normal return is nothing
                // at all - the outcome only ever reaches Lua later, via
                // `fn`), so a permission denial is raised as a Lua error
                // instead, the same way `api.on`'s unknown-event-name case
                // is - it happens synchronously, before anything is spawned
                // or `fn` is ever invoked.
                api_spawn
                    .spawn_command(
                        program,
                        args,
                        Box::new(move |code, stdout, stderr| {
                            if let Err(e) = callback.call::<()>((code, stdout, stderr)) {
                                let msg = e.to_string();
                                tracing::warn!(
                                    "plugin '{}' spawn callback errored: {}",
                                    api_err.plugin_id(),
                                    msg
                                );
                                api_err.record_error(msg);
                            }
                        }),
                    )
                    .map_err(mlua::Error::RuntimeError)?;
                Ok(())
            },
        )?,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::app_state::AppState;
    use crate::plugins::registry::PluginRegistry;
    use std::path::PathBuf;

    /// Dispatches exactly whatever is ready on the default main context right
    /// now, without blocking to wait for anything new - mirrors one turn of
    /// the real GTK main loop. Private duplicate of the identical helper in
    /// `registry.rs`'s own test module (this codebase's convention: one copy
    /// per file, not a shared module).
    fn pump_once() {
        glib::MainContext::default().iteration(false);
    }

    /// Pumps repeatedly until nothing is left ready, or `max_iterations` is
    /// hit (a safety bound, not a real limit).
    fn pump_until_idle(max_iterations: usize) {
        let ctx = glib::MainContext::default();
        for _ in 0..max_iterations {
            if !ctx.iteration(false) {
                break;
            }
        }
    }

    /// Non-blocking-drains the default GLib main context repeatedly for up
    /// to `budget` of real wall-clock time, with a short sleep between
    /// passes so this doesn't busy-spin a whole CPU core.
    ///
    /// Exists specifically for the moment right after `test_app_state`
    /// constructs a real `AppState`: `AppState::new` starts a background
    /// index build on a real `tokio`-backed thread pool
    /// (`crate::core::runtime::RUNTIME`) and bridges its result back via
    /// `glib::MainContext::default().spawn_local(...)` once that thread
    /// actually finishes scanning the directory - a genuine, if normally
    /// tiny (empty scratch dir), amount of real time, not something a
    /// single non-blocking `iteration(false)` pass can be relied on to have
    /// already caught. Draining on a budget here (instead of just once)
    /// keeps that task's *completion* poll on this same worker thread too,
    /// alongside its already-covered first poll (see the call sites in the
    /// tests below) - both matter for the same `ThreadGuard`-abort reason
    /// documented there.
    fn settle_gtk_main_loop(budget: std::time::Duration) {
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + budget;
        loop {
            while ctx.iteration(false) {}
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Shared with every other GTK-touching test in the crate (e.g.
    /// `ui/recent_dialog.rs`'s test) via `registry.rs` - see
    /// `run_on_gtk_test_thread`'s doc comment there for why a *file-local*
    /// version of this would still be unsafe: two independent single-worker
    /// threads (one per file) would still race each other.
    use crate::plugins::registry::run_on_gtk_test_thread as run_gtk_test;

    /// Private duplicate of `src/core/archive.rs`'s `scratch_dir` helper,
    /// renamed to a distinct prefix so parallel test runs across files never
    /// collide on the same directory.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "loom_lua_backend_test_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Builds a real `AppState` backed by a real (but off-screen) GTK file
    /// view, for tests that need a genuine `PluginApi`. Returns `None` on a
    /// machine with no display to initialize GTK against - callers must
    /// self-skip in that case (see the GTK self-skip pattern used
    /// throughout, e.g. `src/ui/recent_dialog.rs`'s test module). CI runs
    /// under `xvfb-run`, so these tests actually execute there rather than
    /// being silently skipped.
    fn test_app_state(start_dir: PathBuf) -> Option<AppState> {
        if gtk::init().is_err() {
            return None;
        }
        let config = std::rc::Rc::new(crate::core::config::ConfigStore::load_or_default());
        let (
            _widget,
            store,
            selection_model,
            column_view,
            name_col,
            size_col,
            mod_col,
            _state_cell,
            _grid_view,
            _stack,
            optional_columns,
            sort_model,
        ) = crate::ui::file_view::build_file_view(config.clone());
        let type_col = optional_columns
            .iter()
            .find(|(id, _)| *id == "type")
            .map(|(_, column)| column.clone())
            .expect("type column exists");
        Some(AppState::new(
            store,
            selection_model,
            start_dir,
            gtk::Button::new(),
            gtk::Button::new(),
            gtk::Button::new(),
            gtk::Entry::new(),
            gtk::Label::new(None),
            config,
            column_view,
            name_col,
            size_col,
            mod_col,
            type_col,
            sort_model,
            // No persistent stores in tests: every call site treats all
            // three as optional, so this exercises the "running without
            // persistence" path rather than touching the user's real
            // databases from a unit test.
            crate::core::app_state::Stores::default(),
        ))
    }

    #[test]
    fn can_load_only_accepts_dot_lua_extension() {
        let backend = LuaBackend;
        assert!(backend.can_load(Path::new("x.lua")));
        assert!(!backend.can_load(Path::new("x.txt")));
        assert!(!backend.can_load(Path::new("x")));
        // Deliberately case-sensitive: `ext.to_str() == Some("lua")` does not
        // match an uppercase extension - a real, slightly-surprising
        // behavior worth pinning down here.
        assert!(!backend.can_load(Path::new("x.LUA")));
    }

    #[test]
    fn language_reports_lua() {
        assert_eq!(LuaBackend.language(), "lua");
    }

    #[test]
    fn load_extracts_name_version_description_and_runs_setup() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("meta");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "demo".to_string());
            let path = dir.join("demo.lua");
            std::fs::write(
                &path,
                r#"return {name="Demo", version="1.0", description="desc", setup=function(api) api.log("hi") end}"#,
            )
            .unwrap();

            let info = LuaBackend.load(&path, api);

            assert!(
                info.load_error.is_none(),
                "unexpected load_error: {:?}",
                info.load_error
            );
            assert_eq!(info.name, "Demo");
            assert_eq!(info.version, "1.0");
            assert_eq!(info.description, "desc");
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn load_defaults_name_to_the_plugin_id_when_metadata_is_missing() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("noname");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "noname".to_string());
            let path = dir.join("noname.lua");
            std::fs::write(&path, "return { setup = function(api) end }").unwrap();

            let info = LuaBackend.load(&path, api);

            assert!(
                info.load_error.is_none(),
                "unexpected load_error: {:?}",
                info.load_error
            );
            assert_eq!(info.id, "noname");
            assert_eq!(info.name, info.id);
            assert_eq!(info.version, "");
            assert_eq!(info.description, "");
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn load_reports_a_syntax_error_as_load_error() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("syntax_error");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "bad".to_string());
            let path = dir.join("bad.lua");
            std::fs::write(&path, "return { setup = function(api) ").unwrap();

            let info = LuaBackend.load(&path, api);

            assert!(info.load_error.is_some());
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn load_reports_a_non_table_return_as_load_error() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("non_table");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "num".to_string());
            let path = dir.join("num.lua");
            std::fs::write(&path, "return 42").unwrap();

            let info = LuaBackend.load(&path, api);

            assert!(info.load_error.is_some());
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn load_reports_a_missing_setup_function_as_load_error() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("no_setup");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "nosetup".to_string());
            let path = dir.join("nosetup.lua");
            std::fs::write(&path, r#"return { name = "NoSetup" }"#).unwrap();

            let info = LuaBackend.load(&path, api);

            assert_eq!(
                info.load_error.as_deref(),
                Some("plugin table has no 'setup' function")
            );
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn load_reports_setup_raising_an_error_as_load_error() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("setup_errors");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "boom".to_string());
            let path = dir.join("boom.lua");
            std::fs::write(
                &path,
                r#"return { setup = function(api) error("boom") end }"#,
            )
            .unwrap();

            let info = LuaBackend.load(&path, api);

            let err = info.load_error.expect("expected a load_error");
            assert!(
                err.contains("boom"),
                "error message did not contain 'boom': {err}"
            );
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn load_reports_an_oversized_file_as_load_error() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("oversized");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "huge".to_string());
            let path = dir.join("huge.lua");
            let filler = "x".repeat(2 * 1024 * 1024);
            std::fs::write(&path, format!("-- {filler}")).unwrap();

            let info = LuaBackend.load(&path, api);

            let err = info.load_error.expect("expected a load_error");
            assert!(
                err.contains("too large"),
                "error message did not mention size: {err}"
            );
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn a_loaded_hook_actually_fires_through_the_registry_and_produces_an_observable_side_effect() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("hook_e2e");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let marker_path = dir.join("marker.txt");
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "demo".to_string());
            let path = dir.join("demo.lua");
            let marker_str = marker_path
                .to_string_lossy()
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
            let source = format!(
                r#"return {{
    permissions = {{ "fs.write" }},
    setup = function(api)
        api.on("dir-changed", function(ev)
            api.write_file("{marker_str}", "reached:" .. ev.dir)
        end)
    end
}}"#
            );
            std::fs::write(&path, source).unwrap();

            let info = LuaBackend.load(&path, api);
            assert!(
                info.load_error.is_none(),
                "unexpected load_error: {:?}",
                info.load_error
            );

            let some_dir = dir.join("changed_to");
            registry.emit(EventKind::DirChanged, EventPayload::Dir(some_dir.clone()));
            pump_once();
            pump_until_idle(10);

            let contents = std::fs::read_to_string(&marker_path)
                .expect("marker file should have been written by the hook");
            assert_eq!(contents, format!("reached:{}", some_dir.to_string_lossy()));
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn a_loaded_menu_action_actually_dispatches_through_the_registry() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("menu_e2e");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let marker_path = dir.join("marker.txt");
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "demo".to_string());
            let path = dir.join("demo.lua");
            let marker_str = marker_path
                .to_string_lossy()
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
            let source = format!(
                r#"return {{
    permissions = {{ "fs.write" }},
    setup = function(api)
        api.add_menu_action("My Action", function(ctx)
            api.write_file("{marker_str}", "count:" .. #ctx.selected)
        end)
    end
}}"#
            );
            std::fs::write(&path, source).unwrap();

            let info = LuaBackend.load(&path, api);
            assert!(
                info.load_error.is_none(),
                "unexpected load_error: {:?}",
                info.load_error
            );

            let (action_id, _) = registry
                .menu_snapshot()
                .into_iter()
                .find(|(_, label)| label == "My Action")
                .expect("menu action should have been registered");

            let ctx = MenuContext {
                selected: vec![PathBuf::from("/a"), PathBuf::from("/b")],
                current_dir: dir.clone(),
            };
            registry.dispatch_menu_action(&action_id, &ctx);

            let contents = std::fs::read_to_string(&marker_path)
                .expect("marker file should have been written by the menu action");
            assert_eq!(contents, "count:2");
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn a_loaded_column_actually_computes_a_value_through_the_registry() {
        let ran = run_gtk_test(|| {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir("column_e2e");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            // `AppState::new` unconditionally arms a couple of thread-affine
            // `glib::MainContext::default().spawn_local(...)` futures (the fs
            // watcher loop, the background indexer bridge - see
            // `app_state.rs`'s `start_watching`/`build_index_now`). Their
            // *first* poll has to happen on this same worker thread, or a
            // later, unrelated `.iteration()` call from some other test's
            // thread (e.g. `registry.rs`'s own tests, which pump this exact
            // same process-global default context) could end up performing
            // that first poll itself and trip glib's `ThreadGuard` on the
            // `!Send` state it captures - a panic inside a non-unwind-safe C
            // callback, which aborts the whole process rather than failing
            // one test. Draining here, immediately, keeps every poll of
            // these tasks on this thread instead.
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), "demo".to_string());
            let path = dir.join("demo.lua");
            let source = r#"return {
    setup = function(api)
        api.add_column("Ext", function(path)
            return path:match("%.([%w]+)$") or ""
        end)
    end
}"#;
            std::fs::write(&path, source).unwrap();

            let info = LuaBackend.load(&path, api);
            assert!(
                info.load_error.is_none(),
                "unexpected load_error: {:?}",
                info.load_error
            );

            let (column_id, _) = registry
                .columns_snapshot()
                .into_iter()
                .find(|(_, title)| title == "Ext")
                .expect("column should have been registered");

            let value = registry.column_value(&column_id, &PathBuf::from("/some/file.txt"));
            assert_eq!(value, "txt");
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn write_file_is_denied_without_the_fs_write_permission() {
        let ran = run_gtk_test(|| {
            let dir = scratch_dir("write_denied");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry, "demo".to_string());
            let path = dir.join("demo.lua");
            let marker_path = dir.join("marker.txt");
            let marker_str = marker_path
                .to_string_lossy()
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
            let source = format!(
                r#"return {{
    setup = function(api)
        api.write_file("{marker_str}", "should not appear")
    end
}}"#
            );
            std::fs::write(&path, source).unwrap();

            let info = LuaBackend.load(&path, api);
            assert!(
                info.load_error.is_none(),
                "a denied write_file must return nil, err to Lua (and not raise), so setup() itself should still succeed: {:?}",
                info.load_error
            );
            assert!(
                !marker_path.exists(),
                "write_file must not have written anything without the fs.write permission declared"
            );
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn write_file_succeeds_with_the_fs_write_permission_declared() {
        let ran = run_gtk_test(|| {
            let dir = scratch_dir("write_allowed");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry, "demo".to_string());
            let path = dir.join("demo.lua");
            let marker_path = dir.join("marker.txt");
            let marker_str = marker_path
                .to_string_lossy()
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
            let source = format!(
                r#"return {{
    permissions = {{ "fs.write" }},
    setup = function(api)
        api.write_file("{marker_str}", "should appear")
    end
}}"#
            );
            std::fs::write(&path, source).unwrap();

            let info = LuaBackend.load(&path, api);
            assert!(
                info.load_error.is_none(),
                "unexpected load_error: {:?}",
                info.load_error
            );
            let contents = std::fs::read_to_string(&marker_path)
                .expect("write_file should have succeeded with the fs.write permission declared");
            assert_eq!(contents, "should appear");
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn spawn_is_denied_without_the_process_permission_and_surfaces_as_a_load_error() {
        let ran = run_gtk_test(|| {
            let dir = scratch_dir("spawn_denied");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry, "demo".to_string());
            let path = dir.join("demo.lua");
            let source = r#"return {
    setup = function(api)
        api.spawn("true", {}, function() end)
    end
}"#;
            std::fs::write(&path, source).unwrap();

            let info = LuaBackend.load(&path, api);
            let err = info
                .load_error
                .expect("spawn without the process permission should raise and fail setup()");
            assert!(
                err.contains("process"),
                "error should name the missing permission, got: {err}"
            );
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn spawn_is_accepted_with_the_process_permission_declared() {
        let ran = run_gtk_test(|| {
            let dir = scratch_dir("spawn_allowed");
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry, "demo".to_string());
            let path = dir.join("demo.lua");
            let source = r#"return {
    permissions = { "process" },
    setup = function(api)
        api.spawn("true", {}, function() end)
    end
}"#;
            std::fs::write(&path, source).unwrap();

            let info = LuaBackend.load(&path, api);
            assert!(
                info.load_error.is_none(),
                "spawn with the process permission declared should not fail setup(): {:?}",
                info.load_error
            );
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }
}
