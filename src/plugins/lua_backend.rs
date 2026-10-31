//! The one and only file in this crate that imports `mlua`. Everything else
//! (`registry.rs`, `mod.rs`, and all plugin-facing call sites in
//! `core`/`ui`) works purely in terms of `registry::{PluginApi, PluginInfo,
//! EventKind, EventPayload}` - so a future JS/Python backend can be added
//! alongside this one without touching the registry at all.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState};

use super::ScriptBackend;
use super::registry::{EventKind, EventPayload, MenuContext, PluginApi, PluginInfo};

/// Plugin source files are small, hand-written scripts, not arbitrary
/// payloads - a generous but finite cap guards against e.g. accidentally
/// pointing the plugins directory at something huge.
const MAX_PLUGIN_FILE_BYTES: u64 = 1024 * 1024; // 1 MiB

/// Hard cap on a plugin interpreter's heap.
const LUA_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024; // 64 MiB

/// Wall-clock budget for one entry into Lua from a hook, menu action, column
/// provider or dialog/process callback. All Lua runs on the GTK main thread,
/// so an unbounded plugin would freeze the whole UI.
const CALL_BUDGET: Duration = Duration::from_millis(250);

/// Larger budget for evaluating the plugin chunk and running `setup()`.
const SETUP_BUDGET: Duration = Duration::from_millis(500);

/// The VM checks the deadline once per this many instructions.
const HOOK_INSTRUCTION_INTERVAL: u32 = 10_000;

/// Shared per-interpreter deadline checked by the instruction-count hook.
/// Must be re-armed before **every** entry into Lua; `None` means "no limit
/// currently armed".
#[derive(Clone, Default)]
struct Deadline(Rc<Cell<Option<Instant>>>);

impl Deadline {
    fn arm(&self, budget: Duration) {
        self.0.set(Some(Instant::now() + budget));
    }

    fn expired(&self) -> bool {
        self.0.get().is_some_and(|d| Instant::now() >= d)
    }

    /// Runs a synchronous Rust-side API call without charging its wall-clock
    /// time against the plugin's budget: whatever time `f` takes is added to
    /// the armed deadline afterwards (no-op if nothing is armed).
    fn paused<R>(&self, f: impl FnOnce() -> R) -> R {
        let start = Instant::now();
        let result = f();
        if let Some(d) = self.0.get() {
            self.0.set(Some(d + start.elapsed()));
        }
        result
    }
}

/// Clears the deadline on every exit path of `load`.
struct DeadlineGuard(Deadline);

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        self.0.0.set(None);
    }
}

/// Prefix of the error raised by the watchdog; `pcall`/`coroutine.resume`
/// wrappers re-raise errors carrying it so plugins cannot swallow it.
const TIMEOUT_MESSAGE: &str = "loom: time limit exceeded";

/// Longest `string.rep` result a plugin may build.
const MAX_STRING_REP_BYTES: usize = 16 * 1024 * 1024;
/// Longest subject a plugin may run a pattern match against.
const MAX_PATTERN_SUBJECT_BYTES: usize = 1024 * 1024;
/// Longest pattern a plugin may use.
const MAX_PATTERN_BYTES: usize = 256;

/// Lua source run once in the fresh sandbox, before any plugin code. It
/// closes over the original library functions in locals that plugins cannot
/// reach, and replaces the globals with guarded wrappers.
const SANDBOX_GUARDS: &str = r#"
local expired, marker, max_rep, max_subject, max_pattern = ...
local pcall0, xpcall0 = pcall, xpcall
local resume0 = coroutine.resume
local str = string
local find0, match0, gmatch0, gsub0, rep0 = str.find, str.match, str.gmatch, str.gsub, str.rep
local type, tostring, tonumber, error = type, tostring, tonumber, error

local function fatal(e)
    if expired() then return true end
    return type(e) == "string" and find0(e, marker, 1, true) ~= nil
end

local function check(ok, ...)
    if not ok and fatal((...)) then error(marker, 0) end
    return ok, ...
end

pcall = function(f, ...) return check(pcall0(f, ...)) end
xpcall = function(f, h, ...) return check(xpcall0(f, h, ...)) end
coroutine.resume = function(co, ...) return check(resume0(co, ...)) end

local function as_str(v)
    if type(v) == "number" then return tostring(v) end
    return v
end

local function guard_pattern(s, p)
    s, p = as_str(s), as_str(p)
    if type(s) == "string" and type(p) == "string" then
        if #p > max_pattern then error("pattern too long", 3) end
        if #s > max_subject then error("subject too long for pattern matching", 3) end
    end
    return s, p
end

str.find = function(s, p, init, plain)
    if plain then return find0(s, p, init, plain) end
    s, p = guard_pattern(s, p)
    return find0(s, p, init, plain)
end
str.match = function(s, p, init)
    s, p = guard_pattern(s, p)
    return match0(s, p, init)
end
str.gmatch = function(s, p, init)
    s, p = guard_pattern(s, p)
    return gmatch0(s, p, init)
end
str.gsub = function(s, p, repl, n)
    s, p = guard_pattern(s, p)
    return gsub0(s, p, repl, n)
end
str.rep = function(s, n, sep)
    s = as_str(s)
    local count = tonumber(n)
    if type(s) == "string" and count and count > 0 then
        local sl = type(sep) == "string" and #sep or 0
        if (#s + sl) * count > max_rep then error("resulting string too large", 2) end
    end
    return rep0(s, n, sep)
end
"#;

/// Creates a sandboxed interpreter: no `io`/`os`/`package`/`debug`, no way to
/// load code from disk or strings, a memory cap and a wall-clock watchdog.
fn new_sandboxed_lua(deadline: &Deadline) -> mlua::Result<Lua> {
    let lua = Lua::new_with(
        StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE,
        LuaOptions::default(),
    )?;
    lua.set_memory_limit(LUA_MEMORY_LIMIT_BYTES)?;

    let globals = lua.globals();
    for name in [
        "dofile",
        "loadfile",
        "load",
        "loadstring",
        "require",
        "package",
        "collectgarbage",
    ] {
        globals.set(name, Value::Nil)?;
    }
    if let Ok(string) = globals.get::<Table>("string") {
        string.set("dump", Value::Nil)?;
    }

    let hook_deadline = deadline.clone();
    lua.set_global_hook(
        HookTriggers::new().every_nth_instruction(HOOK_INSTRUCTION_INTERVAL),
        move |_, _| {
            if hook_deadline.expired() {
                Err(mlua::Error::runtime(TIMEOUT_MESSAGE))
            } else {
                Ok(VmState::Continue)
            }
        },
    )?;

    let expired_deadline = deadline.clone();
    let expired_fn = lua.create_function(move |_, ()| Ok(expired_deadline.expired()))?;
    lua.load(SANDBOX_GUARDS).call::<()>((
        expired_fn,
        TIMEOUT_MESSAGE,
        MAX_STRING_REP_BYTES,
        MAX_PATTERN_SUBJECT_BYTES,
        MAX_PATTERN_BYTES,
    ))?;
    Ok(lua)
}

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
            auto_disabled: false,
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

        let deadline = Deadline::default();
        let _deadline_guard = DeadlineGuard(deadline.clone());
        let lua = match new_sandboxed_lua(&deadline) {
            Ok(lua) => lua,
            Err(e) => {
                let msg = format!("failed to create Lua sandbox: {e}");
                tracing::error!("plugin '{id}': {msg}");
                info.load_error = Some(msg);
                return info;
            }
        };

        let api_table = match install_api_table(&lua, &api, &deadline) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("failed to install plugin API: {e}");
                tracing::error!("plugin '{id}': {msg}");
                info.load_error = Some(msg);
                return info;
            }
        };

        deadline.arm(SETUP_BUDGET);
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
                deadline.arm(SETUP_BUDGET);
                if let Err(e) = setup.call::<()>(api_table) {
                    let msg = e.to_string();
                    tracing::warn!("plugin '{id}' setup() failed: {msg}");
                    info.load_error = Some(msg);
                    // A half-run setup() may already have registered hooks,
                    // menu actions or columns - none of them may stay live.
                    api.unregister_plugin();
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
fn install_api_table(lua: &Lua, api: &PluginApi, deadline: &Deadline) -> mlua::Result<Table> {
    let table = lua.create_table()?;

    let api_log = api.clone();
    let d_log = deadline.clone();
    table.set(
        "log",
        lua.create_function(move |_, message: String| {
            d_log.paused(|| api_log.log(&message));
            Ok(())
        })?,
    )?;

    let api_dir = api.clone();
    table.set(
        "current_dir",
        lua.create_function(move |_, ()| Ok(api_dir.current_dir().to_string_lossy().into_owned()))?,
    )?;

    let api_selected = api.clone();
    let d_selected = deadline.clone();
    table.set(
        "selected_paths",
        lua.create_function(move |lua, ()| {
            let paths = d_selected.paused(|| api_selected.selected_paths());
            let arr = lua.create_table()?;
            for (i, p) in paths.iter().enumerate() {
                arr.set(i + 1, p.to_string_lossy().into_owned())?;
            }
            Ok(arr)
        })?,
    )?;

    let api_nav = api.clone();
    let d_nav = deadline.clone();
    table.set(
        "navigate",
        lua.create_function(move |_, path: String| {
            d_nav.paused(|| api_nav.navigate(std::path::PathBuf::from(path)));
            Ok(())
        })?,
    )?;

    let api_refresh = api.clone();
    let d_refresh = deadline.clone();
    table.set(
        "refresh",
        lua.create_function(move |_, ()| {
            d_refresh.paused(|| api_refresh.refresh());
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
    let deadline_on = deadline.clone();
    table.set(
        "on",
        lua.create_function(move |_, (event_name, callback): (String, mlua::Function)| {
            let Some(kind) = EventKind::from_name(&event_name) else {
                return Err(mlua::Error::RuntimeError(format!(
                    "unknown event '{event_name}'"
                )));
            };
            let lua_for_hook = lua_for_on.clone();
            let deadline = deadline_on.clone();
            api_on.register_hook(
                kind,
                Box::new(move |payload: &EventPayload| {
                    let value =
                        payload_to_lua(&lua_for_hook, payload).map_err(|e| e.to_string())?;
                    deadline.arm(CALL_BUDGET);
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
    let deadline_menu = deadline.clone();
    table.set(
        "add_menu_action",
        lua.create_function(move |_, (label, callback): (String, mlua::Function)| {
            let lua_for_cb = lua_for_menu.clone();
            let deadline = deadline_menu.clone();
            api_menu.register_menu_action(
                label,
                Box::new(move |ctx: &MenuContext| {
                    let ctx_table =
                        menu_context_to_lua(&lua_for_cb, ctx).map_err(|e| e.to_string())?;
                    deadline.arm(CALL_BUDGET);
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
    let deadline_column = deadline.clone();
    table.set(
        "add_column",
        lua.create_function(move |_, (title, callback): (String, mlua::Function)| {
            let deadline = deadline_column.clone();
            // Moved into the closure below purely to keep the interpreter
            // alive for as long as this provider is registered (see the
            // doc comment above) - never otherwise used.
            let _lua_for_column = lua_for_column.clone();
            api_column.register_column(
                title,
                Box::new(move |path: &Path| {
                    let _keep_lua_alive = &_lua_for_column;
                    let path_str = path.to_string_lossy().into_owned();
                    deadline.arm(CALL_BUDGET);
                    callback.call::<String>(path_str).map_err(|e| e.to_string())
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
    let deadline_confirm = deadline.clone();
    table.set(
        "confirm",
        lua.create_function(
            move |_, (heading, body, callback): (String, String, mlua::Function)| {
                let api_err = api_confirm.clone();
                let deadline = deadline_confirm.clone();
                let d_call = deadline.clone();
                d_call.paused(|| {
                    api_confirm.confirm(
                        heading,
                        body,
                        Box::new(move || {
                            deadline.arm(CALL_BUDGET);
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
                    )
                });
                Ok(())
            },
        )?,
    )?;

    // `api.prompt(heading, initial, fn)` - `fn(text)` runs only if the user
    // confirms; same error-containment note as `confirm` above.
    let api_prompt = api.clone();
    let deadline_prompt = deadline.clone();
    table.set(
        "prompt",
        lua.create_function(
            move |_, (heading, initial, callback): (String, String, mlua::Function)| {
                let api_err = api_prompt.clone();
                let deadline = deadline_prompt.clone();
                let d_call = deadline.clone();
                d_call.paused(|| {
                    api_prompt.prompt(
                        heading,
                        initial,
                        Box::new(move |text: String| {
                            deadline.arm(CALL_BUDGET);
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
                    )
                });
                Ok(())
            },
        )?,
    )?;

    // `api.read_file(path) -> contents | nil, err` - Lua-idiomatic
    // multi-return on failure (missing file, over the 1 MiB cap, etc.)
    // rather than raising, since plugin authors typically want to check
    // existence/size without wrapping every call in `pcall`.
    let api_read = api.clone();
    let d_read = deadline.clone();
    table.set(
        "read_file",
        lua.create_function(move |_, path: String| {
            Ok(
                match d_read.paused(|| api_read.read_file(std::path::Path::new(&path))) {
                    Ok(contents) => (Some(contents), None::<String>),
                    Err(e) => (None::<String>, Some(e)),
                },
            )
        })?,
    )?;

    // `api.write_file(path, contents) -> true | nil, err` - same
    // nil-on-failure idiom as `read_file`.
    let api_write = api.clone();
    let d_write = deadline.clone();
    table.set(
        "write_file",
        lua.create_function(move |_, (path, contents): (String, String)| {
            Ok(
                match d_write
                    .paused(|| api_write.write_file(std::path::Path::new(&path), &contents))
                {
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
    let deadline_spawn = deadline.clone();
    table.set(
        "spawn",
        lua.create_function(
            move |_, (program, args_table, callback): (String, Table, mlua::Function)| {
                let args: Vec<String> = args_table
                    .sequence_values::<String>()
                    .collect::<mlua::Result<Vec<String>>>()?;
                let api_err = api_spawn.clone();
                let deadline = deadline_spawn.clone();
                // Unlike `read_file`/`write_file`, `spawn` has no established
                // `nil, err` return convention (its normal return is nothing
                // at all - the outcome only ever reaches Lua later, via
                // `fn`), so a permission denial is raised as a Lua error
                // instead, the same way `api.on`'s unknown-event-name case
                // is - it happens synchronously, before anything is spawned
                // or `fn` is ever invoked.
                let d_call = deadline.clone();
                d_call
                    .paused(|| {
                        api_spawn.spawn_command(
                            program,
                            args,
                            Box::new(move |code, stdout, stderr| {
                                deadline.arm(CALL_BUDGET);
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
                    })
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
    use std::rc::Rc;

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

    /// Loads `src` as plugin `name` against a real `AppState` and hands the
    /// result to `check`. Self-skips without a display.
    fn with_loaded_plugin(
        name: &'static str,
        src: &'static str,
        check: impl FnOnce(&Rc<PluginRegistry>, PluginInfo) + Send + std::panic::UnwindSafe + 'static,
    ) {
        let ran = run_gtk_test(move || {
            let _guard = crate::plugins::registry::glib_test_lock();
            let dir = scratch_dir(name);
            let state = test_app_state(dir.clone()).expect("GTK was already confirmed available");
            settle_gtk_main_loop(std::time::Duration::from_millis(300));
            let registry = PluginRegistry::new();
            let api = PluginApi::new(state, registry.clone(), name.to_string());
            let path = dir.join(format!("{name}.lua"));
            std::fs::write(&path, src).unwrap();
            let info = LuaBackend.load(&path, api);
            registry.add_plugin(info.clone());
            check(&registry, info);
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }

    #[test]
    fn dangerous_globals_are_absent_from_the_plugin_environment() {
        with_loaded_plugin(
            "sandbox_globals",
            r#"
            local bad = {}
            for _, n in ipairs({"os","io","package","require","load","loadfile","dofile","collectgarbage","debug"}) do
                if _G[n] ~= nil then bad[#bad+1] = n end
            end
            if string.dump ~= nil then bad[#bad+1] = "string.dump" end
            return { setup = function(api)
                if #bad > 0 then error("leaked: " .. table.concat(bad, ",")) end
                if type(print) ~= "function" or type(string.format) ~= "function" then error("missing safe libs") end
            end }
            "#,
            |_, info| assert!(info.load_error.is_none(), "{:?}", info.load_error),
        );
    }

    #[test]
    fn infinite_loop_in_setup_returns_a_load_error_instead_of_hanging() {
        with_loaded_plugin(
            "loop_setup",
            "return { setup = function() while true do end end }",
            |registry, info| {
                let err = info.load_error.expect("setup must time out");
                assert!(err.contains("time limit"), "{err}");
                assert_eq!(registry.plugin_infos().len(), 1);
            },
        );
    }

    #[test]
    fn infinite_loop_in_hook_errors_out_and_disables_the_hook() {
        with_loaded_plugin(
            "loop_hook",
            "return { setup = function(api) api.on('dir-changed', function() while true do end end) end }",
            |registry, info| {
                assert!(info.load_error.is_none(), "{:?}", info.load_error);
                let start = std::time::Instant::now();
                for _ in 0..8 {
                    registry.emit(
                        crate::plugins::registry::EventKind::DirChanged,
                        EventPayload::Dir(PathBuf::from("/tmp")),
                    );
                    pump_until_idle(10);
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(5));
                let info = registry.plugin_infos().into_iter().next().unwrap();
                assert!(info.last_error.unwrap().contains("time limit"));
                assert!(info.auto_disabled);
            },
        );
    }

    #[test]
    fn pcall_cannot_swallow_the_time_limit() {
        with_loaded_plugin(
            "pcall_spin",
            "return { setup = function() while true do pcall(function() while true do end end) end end }",
            |_, info| {
                let err = info.load_error.expect("setup must time out");
                assert!(err.contains("time limit"), "{err}");
            },
        );
    }

    #[test]
    fn xpcall_and_resume_cannot_swallow_the_time_limit() {
        with_loaded_plugin(
            "resume_spin",
            r#"return { setup = function()
                while true do
                    local co = coroutine.create(function() while true do end end)
                    coroutine.resume(co)
                    xpcall(function() while true do end end, function(e) return e end)
                end
            end }"#,
            |_, info| {
                let err = info.load_error.expect("setup must time out");
                assert!(err.contains("time limit"), "{err}");
            },
        );
    }

    #[test]
    fn coroutine_wrap_cannot_swallow_the_time_limit() {
        with_loaded_plugin(
            "wrap_spin",
            r#"return { setup = function()
                while true do
                    pcall(coroutine.wrap(function() while true do end end))
                end
            end }"#,
            |_, info| {
                let err = info.load_error.expect("setup must time out");
                assert!(err.contains("time limit"), "{err}");
            },
        );
    }

    #[test]
    fn pcall_still_catches_ordinary_errors() {
        with_loaded_plugin(
            "pcall_ok",
            r#"return { setup = function()
                local ok, e = pcall(error, "boom")
                if ok or e ~= "boom" then error("pcall broken") end
                local co = coroutine.create(function() error("x") end)
                if coroutine.resume(co) then error("resume broken") end
            end }"#,
            |_, info| assert!(info.load_error.is_none(), "{:?}", info.load_error),
        );
    }

    #[test]
    fn string_rep_and_pattern_calls_are_bounded() {
        with_loaded_plugin(
            "string_limits",
            r#"return { setup = function()
                local ok = pcall(string.rep, "x", 20 * 1024 * 1024)
                if ok then error("rep not limited") end
                if pcall(function() return ("x"):rep(1 << 40) end) then error("method rep not limited") end
                if not pcall(string.rep, "x", 1024) then error("small rep rejected") end
                local big = string.rep("x", 2 * 1024 * 1024)
                if pcall(string.find, big, "x*y") then error("find not limited") end
                if pcall(string.match, big, "x") then error("match not limited") end
                if pcall(string.gsub, big, "x", "y") then error("gsub not limited") end
                if pcall(string.gmatch, big, "x") then error("gmatch not limited") end
                if pcall(string.find, "abc", string.rep("a", 300)) then error("long pattern accepted") end
                if not pcall(string.find, big, "xx", 1, true) then error("plain find rejected") end
                if string.find("hello world", "o w") ~= 5 then error("find broken") end
                if ("abc"):gsub("b", "X") ~= "aXc" then error("gsub broken") end
            end }"#,
            |_, info| assert!(info.load_error.is_none(), "{:?}", info.load_error),
        );
    }

    #[test]
    fn read_file_rejects_non_regular_files() {
        with_loaded_plugin(
            "read_devzero",
            r#"return { setup = function(api)
                local ok, err = api.read_file("/dev/zero")
                if ok ~= nil or err == nil then error("expected failure") end
            end }"#,
            |_, info| assert!(info.load_error.is_none(), "{:?}", info.load_error),
        );
    }

    #[test]
    fn failed_setup_leaves_nothing_registered() {
        with_loaded_plugin(
            "half_setup",
            r#"return { setup = function(api)
                api.on('dir-changed', function() end)
                api.add_menu_action('x', function() end)
                api.add_column('c', function() return '' end)
                error('boom')
            end }"#,
            |registry, info| {
                assert!(info.load_error.is_some());
                assert!(registry.menu_snapshot().is_empty());
                assert!(registry.columns_snapshot().is_empty());
                assert_eq!(registry.hook_count(), 0);
            },
        );
    }
}
