# Plugin Wiki: Writing a Loom Plugin

This is the full guide to Loom's Lua plugin system — everything from "where do I put a
`.lua` file" through the complete `api.*` surface, the permission model, and worked
examples. If you just need a quick lookup once you already know the shape of things, see
[`plugin-api.md`](plugin-api.md) instead; this document is the one to read first.

Everything here is verified against the actual implementation (`src/plugins/mod.rs`,
`src/plugins/lua_backend.rs`, `src/plugins/registry.rs`) as of the current codebase, not
aspirational — if something changes, those three files are the source of truth.

## 1. Quick start

The smallest possible plugin is a table with just a `setup` function:

```lua
-- ~/.config/Loom/plugins/hello.lua
return {
  setup = function(api)
    api.log("hello plugin loaded, cwd is " .. api.current_dir())
  end,
}
```

**Where it goes:** Loom loads every `*.lua` file directly inside its plugins directory,
which resolves to `~/.config/Loom/plugins/` on a typical Linux desktop (the exact path is
`directories::ProjectDirs::from("io.github.scplegion", "", "Loom").config_dir().join("plugins")`
— see `src/core/config.rs`'s `plugins_dir()`). The directory is created automatically at
startup if it doesn't exist yet, so you can just drop a file in and restart Loom (or start
it fresh) to have it picked up.

Files are loaded in filename-sorted order, and a plugin's **id** is its filename without
the `.lua` extension — `hello.lua` becomes id `hello`. That id is what shows up if the
plugin later gets disabled from Settings, and what every log line and error message about
this plugin is tagged with.

**How to verify it loaded:** open Settings → Plugins. Every file in the plugins directory
gets one row:

- If your plugin has no `name` field, the row title falls back to its id (`hello`).
- If it loaded cleanly, the subtitle is `v{version} — {description}` (both blank if you
  didn't set them).
- If it failed to load — syntax error, `setup()` raised, no `setup` function at all — the
  row's subtitle becomes `Error: {the actual error message}` and the row is styled in red.
  This is a **load error**: fatal, one-time, and it stops that plugin's `setup()` from
  finishing, but never blocks the app or any other plugin.
- If the plugins directory is empty, the page shows "No plugins found" with the real
  resolved plugins directory path as the subtitle — useful for confirming you dropped the
  file in the right place.

You can also just watch the terminal/journal: every successful load logs `plugin '{id}'
({name}) loaded` and every failure logs a warning, both via `tracing` (visible with
`RUST_LOG=info` or `RUST_LOG=warn`).

## 2. The manifest format

A plugin file must `return` a table. The loader (`LuaBackend::load` in
`src/plugins/lua_backend.rs`) reads exactly five top-level fields from it — nothing else
is recognized:

```lua
return {
  name = "My Plugin",              -- optional, shown in Settings; falls back to the id
  version = "1.0",                 -- optional, shown in Settings; blank if omitted
  description = "What it does",    -- optional, shown in Settings; blank if omitted
  permissions = { "fs.write" },    -- optional, see section 3; absent = no permissions
  setup = function(api) ... end,   -- required
}
```

- `name`, `version`, `description` must be strings (via `table.get::<String>`) or they're
  silently left blank — there's no type-checking error for e.g. `version = 1.0` (a number),
  it just doesn't get picked up.
- `permissions`, if present, must be a plain array (Lua sequence) of strings. A missing or
  malformed `permissions` table is treated as "declares nothing" — not a load error.
- `setup` is the only field whose absence is fatal: a table with no `setup` function fails
  to load with the exact error `plugin table has no 'setup' function`.
- **Everything you register — hooks, menu actions, columns — must happen synchronously
  inside `setup()`.** The context-menu "Plugins" section and the column list are each built
  from a one-time snapshot taken right after every plugin has finished loading
  (`PluginRegistry::menu_snapshot` / `columns_snapshot`). Anything registered later — say,
  from inside an event hook — is silently accepted by the registry's `register_*` calls but
  will never actually appear anywhere, since the snapshot was already taken. Event hooks
  (`api.on`) are the one registration that *does* keep working no matter when you call it,
  since hooks are looked up by kind at dispatch time rather than snapshotted — but as a
  matter of style, register everything in `setup()` regardless.

A plugin whose id is listed in `Settings.disabled_plugins` (i.e. toggled off from the
Settings page) is **never evaluated at all** on the next load — not even its top-level Lua
code runs, because even reading just the metadata would require executing the file.
Disabling only takes effect on restart; there's no live unload.

## 3. The permission model

Two `api.*` calls are gated behind capability strings a plugin must declare up front:

| Permission string | Gates | Denied behavior |
|---|---|---|
| `"fs.write"` | `api.write_file` | Returns `nil, "permission denied: plugin '{id}' must declare \"fs.write\" in its permissions table to call write_file"` |
| `"process"` | `api.spawn` | Raises a Lua error: `"permission denied: plugin '{id}' must declare \"process\" in its permissions table to call spawn"` |

Both denial messages are quoted verbatim from `PluginApi::write_file`/`spawn_command` in
`src/plugins/registry.rs` — they're stable strings, not paraphrases.

This is **deny-by-default**: a plugin that doesn't declare a `permissions` table at all
gets *neither* capability, not both. There's no install-time consent prompt in v1 —
declaring a permission is just a statement of "this file is allowed to do this", the same
trust boundary as the file being in the plugins directory in the first place.

The permission set is parsed once, right after the manifest table is read and *before*
`setup()` runs, so it's already in effect for every call `setup()` (or anything it
registers) could ever make.

Why the two denial shapes differ: `write_file` already has an established `nil, err`
Lua-idiomatic failure convention (same as any other I/O failure), so a permission denial
just uses that same shape — check the return value, no `pcall` needed. `spawn` has no such
convention (its normal "return value" is nothing; the actual outcome only ever reaches Lua
later, via the completion callback), so a denial is raised as an ordinary Lua error instead
— synchronously, before anything is spawned and before the callback is ever touched. If
this happens during `setup()`, it becomes that plugin's `load_error`, exactly like any
other `setup()` failure (see section 8).

**`api.read_file` is deliberately *not* gated by any permission.** Reading a file whose
path the plugin already has to know or construct is judged materially lower-risk than
writing arbitrary files or spawning arbitrary processes, and gating it would break the
common "read a config file, compute something" pattern for every zero-permission plugin.
Practical implication if you're evaluating what a plugin can do to your system without your
consent: **any plugin, with zero declared permissions, can already read anything the
process's user can read.** Only writing and process execution require an explicit opt-in.

An unrecognized/typo'd permission string (e.g. `"fs.wrote"`) is simply never granted —
there's no separate "invalid permission name" load error, it just behaves identically to
not declaring it.

## 4. The `api` reference

This is the complete surface handed to `setup(api)`, enumerated straight from
`install_api_table` in `src/plugins/lua_backend.rs` — 13 functions, no more.

### App state

**`api.log(message)`**
Logs `message` via `tracing::info!`, prefixed `[plugin:{id}]`. Visible with `RUST_LOG=info`.

```lua
api.log("processed " .. #api.selected_paths() .. " selected item(s)")
```

**`api.current_dir() -> string`**
Returns the file view's current directory as a string.

```lua
local here = api.current_dir()
```

**`api.selected_paths() -> { string, ... }`**
Returns an array of the currently-selected file/folder paths as strings. Never includes
synthetic "group by date" header rows.

```lua
for _, path in ipairs(api.selected_paths()) do
  api.log("selected: " .. path)
end
```

**`api.navigate(path)`**
Navigates to `path`. No-ops if `path` isn't a directory, or is already the current
directory (so calling it redundantly is always safe).

```lua
api.navigate("/home/me/Documents")
```

**`api.refresh()`**
Re-scans and re-renders the current directory — use after your plugin changes something on
disk that the view needs to pick up (e.g. after writing a new file into the current
directory).

```lua
api.refresh()
```

### Event hooks

**`api.on(event_name, fn)`**
Registers `fn(event)` for `event_name`. Raises a Lua error immediately (`unknown event
'{name}'`) if `event_name` isn't one of the five recognized kinds — see section 5 for the
full list and payload shapes. Multiple hooks can be registered for the same event, even
across different plugins; all of them run.

```lua
api.on("dir-changed", function(ev)
  api.log("now in " .. ev.dir)
end)
```

### Context-menu actions

**`api.add_menu_action(label, fn)`**
Adds `label` to a "Plugins" section of the file view's right-click context menu.
**Must be called from `setup()`** (see section 2). `fn(ctx)` runs on click — see section 6.

```lua
api.add_menu_action("Say Hello", function(ctx)
  api.log("clicked with " .. #ctx.selected .. " selected in " .. ctx.dir)
end)
```

### Dialogs

**`api.confirm(heading, body, fn)`**
Shows a Yes/No dialog. `fn()` (no arguments) runs only if the user confirms — not at all if
they cancel.

```lua
api.confirm("Delete Notes?", "This removes all .note files here.", function()
  api.log("user confirmed")
end)
```

**`api.prompt(heading, initial_text, fn)`**
Shows a single-line text-entry dialog pre-filled with `initial_text`. `fn(text)` runs with
the entered text only if the user confirms (button click or Enter).

```lua
api.prompt("Rename tag", "todo", function(text)
  api.log("new tag: " .. text)
end)
```

### Files

**`api.read_file(path) -> contents | nil, err`**
Synchronously reads a text file, capped at 1 MiB. On success returns `contents`; on
failure (missing file, over the cap, etc.) returns `nil, "error message"` — the idiomatic
Lua multi-return, not a raised error. **Not permission-gated** (see section 3).

```lua
local contents, err = api.read_file("/home/me/notes.txt")
if contents then
  api.log("read " .. #contents .. " bytes")
else
  api.log("read failed: " .. err)
end
```

**`api.write_file(path, contents) -> true | nil, err`**
Synchronously writes `contents` to `path` (overwrites; there's no append mode — read-modify
-write if you need to append, see the Activity Log example in section 9). Same `nil,
err`-on-failure idiom. **Requires `"fs.write"`** — without it, always returns `nil,
"permission denied: ..."` (exact text in section 3).

```lua
local ok, err = api.write_file("/home/me/out.txt", "hello")
if not ok then api.log("write failed: " .. err) end
```

Both `read_file` and `write_file` run synchronously on the GTK main thread — a deliberate
v1 tradeoff, fine for small config/text files, but don't reach for them on a hot path or
for anything large.

### Running external commands

**`api.spawn(program, args, fn)`**
Runs `program` with `args` (a plain array of strings) asynchronously via
`tokio::process::Command` — the UI stays responsive while it runs. `fn(exit_code, stdout,
stderr)` is called once, when the process exits, with output captured as strings.
**Requires `"process"`** — without it, raises a Lua error immediately instead of running
anything (exact text in section 3).

```lua
api.spawn("git", { "status", "--short" }, function(code, stdout, stderr)
  api.log("git exited " .. code .. ": " .. stdout)
end)
```

### Custom columns

**`api.add_column(title, fn)`**
Adds a new, always-visible, display-only column titled `title` to the file view.
**Must be called from `setup()`.** `fn(path) -> string` receives each visible file's path
and must return the cell's display string — see section 7 for the caching behavior that
governs when `fn` actually runs.

```lua
api.add_column("Ext", function(path)
  return path:match("%.([%w]+)$") or ""
end)
```

## 5. Hooks in depth

| `event_name` | Fires when | `event` table |
|---|---|---|
| `"startup"` | Once, right after every plugin has finished loading, before the window is shown. | `{}` |
| `"dir-changed"` | The user navigates to a genuinely *different* directory — never on a same-directory filesystem-watcher refresh. | `{ dir = "/path" }` |
| `"files-deleted"` | After a delete (Trash or permanent) completes and the view has re-rendered. | `{ paths = { "/a", "/b" } }` |
| `"files-pasted"` | After a copy/cut-paste completes and the view has re-rendered. | `{ paths = { "/src/a" }, dest = "/dest/dir" }` |
| `"file-renamed"` | After a rename completes and the view has re-rendered. | `{ from = "/old", to = "/new" }` |

Every event fires only *after* the file-list view is already consistent with the change —
so `api.current_dir()`/`api.selected_paths()` called from inside a hook reflect the
post-change state, not the pre-change one.

**Dispatch is never synchronous.** `PluginRegistry::emit` (the internal call every
event-producing action in the app goes through) only enqueues `(kind, payload)` and
schedules a deferred drain via `glib::source::idle_add_local_once` — it never invokes a
hook directly from whatever code triggered the event. This is deliberate: it's what makes
it safe for a hook to register another hook, or to call `api.navigate`/`api.refresh` (which
can themselves cause more events) — by the time any hook actually runs, the code that
enqueued it has long since returned, so there's no re-entrant call stack to worry about.
Practically, this means **your hook does not run in the same tick as the triggering
action** — it runs on the next turn of the GTK main loop, which for a human-perceptible
event (a paste, a rename) is imperceptibly fast, but is worth knowing if you're trying to
reason precisely about ordering.

Two safety caps protect the app from a misbehaving hook:

- **64 events per drain pass** (`MAX_EVENTS_PER_DRAIN`). A pair of hooks that keep
  re-triggering each other (e.g. two `dir-changed` handlers each calling `api.navigate`)
  gets cut off after 64 events in one main-loop turn; the rest are processed on the next
  turn rather than freezing the UI. You'll never see this as an error — it's just extra
  latency for you if you build a cascade.
- **5 consecutive errors auto-disables a hook** (`MAX_CONSECUTIVE_HOOK_ERRORS`). If a single
  registered hook throws 5 times in a row, it's disabled (logged once) so a persistently
  broken hook can't spam every future event forever. A single success resets the counter to
  zero. Disabling is per-hook, not per-plugin — your other hooks, menu actions, and columns
  keep working.

## 6. Context-menu actions in depth

`api.add_menu_action(label, fn)` adds an entry to a "Plugins" submenu in the right-click
menu. `fn(ctx)` runs when the user clicks it, where `ctx` is computed **fresh at click
time**, not at registration time:

```lua
ctx = {
  selected = { "/path/one", "/path/two" }, -- currently-selected paths, as strings
  dir = "/current/directory",
}
```

Internally, each registered action gets a collision-free id (`"{plugin_id}.{n}"`, `n`
counting up per-plugin) — you never see or need this id as a plugin author, but it's why
two plugins (or two actions in the same plugin) never clash even with identical labels.

## 7. Custom columns in depth

`api.add_column(title, fn)` adds a new, always-visible, **display-only** column. `fn(path)
-> string` is called with each file's path (as a string) and must return the cell text.

**Caching, and why it matters for how you write `fn`:** results are cached per `(column,
file path)` pair (`PluginRegistry::column_value`'s `column_cache`). A *cache hit* — the
common case, e.g. scrolling a row back into view, or re-rendering after a selection change
— is a free `HashMap` lookup and never touches your Lua function again. A *cache miss* —
the first time a given file is shown after a directory (re)load — calls `fn` synchronously,
**on the GTK main thread, in the render path**. The cache is only invalidated wholesale
(`clear_column_cache`) when the directory's content actually changes (a real filesystem
event), not on a same-directory watcher no-op reload — so a cache miss genuinely means
"first time we've needed this value since the data last changed," not "every scroll."

The practical rule this implies: **`fn` must be cheap.** Compute the value from the path
string alone (string matching, extension checks, that kind of thing) — a provider that does
per-file I/O (reading file contents, spawning a process per file) will visibly stutter
scrolling on a cache miss, because that's synchronous work on the thread that's also trying
to paint the UI. If you need data that requires I/O, **precompute it in an event hook**
(typically `"dir-changed"`) into a Lua table your column provider then does a cheap lookup
against — see the Git Status Column example in section 9. There's no async
column-provider protocol in v1 (compute off-thread, backfill the cell later) — that's out
of scope for now.

A provider that raises a Lua error is caught by the backend, logged, recorded as the
plugin's `last_error`, and mapped to an empty string for that cell — and that empty-string
result is cached exactly like any other value, so a broken provider still only runs (and
fails) once per `(dir-load, path)`, not once per scroll.

Plugin columns are purely for display: no sorter is attached, they're not selectable as a
sort column, and they're unaffected by "group by date" grouping — only the built-in
Name/Size/Modified columns participate in sorting/grouping.

## 8. Debugging your plugin

**Load errors** (fatal, during file parse or `setup()`): shown on Settings → Plugins as a
red row with subtitle `Error: {message}`, and logged as a `tracing::warn!` line. This
covers a Lua syntax error, a non-table return value, a missing `setup` function, `setup()`
itself calling `error(...)`, and a denied `api.spawn` call reached during `setup()`.

**Runtime errors** (after a successful load — inside a hook, a menu action callback, a
`confirm`/`prompt` callback, a `spawn` completion callback, or a column provider): logged
via `tracing::warn!` and recorded as that plugin's `last_error` inside `PluginInfo`. The
call that triggered the error is otherwise a no-op — e.g. a failing hook just doesn't run
its effect for that event; a failing column provider renders `""` for that cell.

**Verified gap worth knowing:** `last_error` is tracked internally by the registry
(`PluginRegistry::record_plugin_error`), but as of this writing, `src/ui/settings_dialog.rs`
only ever reads and displays `load_error` — `last_error` is not currently surfaced anywhere
in the Settings UI. In practice this means: if your plugin loaded fine but a hook or menu
action is silently failing at runtime, the Settings page won't show it. Run Loom with
`RUST_LOG=info` (or `warn`) from a terminal and watch for `plugin '{id}' hook for '{event}'
errored: ...` / `plugin '{id}' menu action '{label}' errored: ...` / `plugin '{id}' column
provider errored: ...` lines instead.

A hook that fails 5 times in a row is auto-disabled (see section 5) — that also only shows
up as a log line (`plugin '{id}' hook for '{event}' disabled after 5 consecutive errors`),
not in the UI.

## 9. Complete example plugins

These are additional to [`examples/plugins/demo.lua`](../examples/plugins/demo.lua), which
already exercises every capability once. The three below go deeper on specific patterns:
hooks doing real work, precomputed columns, and a read/write-based menu action. Every
function they call is documented in section 4 above — nothing here is invented.

### Activity log (hooks + read/write)

Appends a line to a log file in the current directory every time something happens in it.
Demonstrates the read-then-write append pattern (there's no native append), and hooking
every event kind.

```lua
-- ~/.config/Loom/plugins/activity-log.lua
return {
  name = "Activity Log",
  version = "1.0",
  description = "Appends navigation and file events to .loom-activity.log",
  permissions = { "fs.write" },

  setup = function(api)
    local function append_line(line)
      local path = api.current_dir() .. "/.loom-activity.log"
      local existing = api.read_file(path) or ""
      local ok, err = api.write_file(path, existing .. line .. "\n")
      if not ok then
        api.log("activity-log: write failed: " .. err)
      end
    end

    api.on("startup", function()
      api.log("activity-log: plugin active")
    end)

    api.on("dir-changed", function(ev)
      append_line("dir-changed -> " .. ev.dir)
    end)

    api.on("files-deleted", function(ev)
      append_line(#ev.paths .. " file(s) deleted")
    end)

    api.on("files-pasted", function(ev)
      append_line(#ev.paths .. " file(s) pasted into " .. ev.dest)
    end)

    api.on("file-renamed", function(ev)
      append_line(ev.from .. " -> " .. ev.to)
    end)
  end,
}
```

### Git status column (precompute-in-hook + columns)

Adds a "Git" column showing each file's one-letter `git status --short` code. Runs `git
status` once per directory change (via `api.spawn`, asynchronously) and caches the results
in a plain Lua table; the column provider itself only ever does a table lookup, exactly the
pattern section 7 recommends for anything that needs I/O.

```lua
-- ~/.config/Loom/plugins/git-status-column.lua
return {
  name = "Git Status Column",
  version = "1.0",
  description = "Shows git status --short codes in a column",
  permissions = { "process" },

  setup = function(api)
    local status_by_path = {}

    local function refresh_git_status(dir)
      api.spawn("git", { "-C", dir, "status", "--short" }, function(code, stdout, stderr)
        if code ~= 0 then
          -- Not a git repo, or git isn't installed — leave the table empty
          -- rather than logging noise on every non-repo directory.
          return
        end
        local new_status = {}
        for line in stdout:gmatch("[^\r\n]+") do
          local flag, rel_path = line:match("^(..) (.+)$")
          if flag and rel_path then
            new_status[dir .. "/" .. rel_path] = flag
          end
        end
        status_by_path = new_status
        api.refresh()
      end)
    end

    -- Populate on startup for whatever directory we open into, and again
    -- every time the user navigates.
    api.on("startup", function()
      refresh_git_status(api.current_dir())
    end)
    api.on("dir-changed", function(ev)
      refresh_git_status(ev.dir)
    end)

    api.add_column("Git", function(path)
      return status_by_path[path] or ""
    end)
  end,
}
```

Note the `api.refresh()` call once the async `git status` result comes back: the column
cache is only invalidated on a real content-changing reload, so without this, values
already rendered before the git status finished loading would stay cached as empty until
the next actual filesystem change.

### Backup selected files (menu action + read/write)

Adds "Backup as .bak" to the right-click menu: copies every selected file to
`{name}.bak` next to it.

```lua
-- ~/.config/Loom/plugins/backup-selected.lua
return {
  name = "Backup Selected",
  version = "1.0",
  description = "Right-click action to back up selected files as .bak copies",
  permissions = { "fs.write" },

  setup = function(api)
    api.add_menu_action("Backup as .bak", function(ctx)
      if #ctx.selected == 0 then
        return
      end
      api.confirm(
        "Backup Selected",
        "Create a .bak copy of " .. #ctx.selected .. " file(s)?",
        function()
          local failures = 0
          for _, path in ipairs(ctx.selected) do
            local contents, read_err = api.read_file(path)
            if contents then
              local ok, write_err = api.write_file(path .. ".bak", contents)
              if not ok then
                api.log("backup failed for " .. path .. ": " .. write_err)
                failures = failures + 1
              end
            else
              api.log("could not read " .. path .. ": " .. read_err)
              failures = failures + 1
            end
          end
          api.refresh()
          if failures > 0 then
            api.log(failures .. " file(s) failed to back up")
          end
        end
      )
    end)
  end,
}
```

`api.read_file`'s 1 MiB cap means this action silently skips (logs a read failure for)
anything larger — fine for config/text files, not a general backup tool.
