# Plugin API

> For a full walkthrough — quick start, the permission model explained, every `api.*`
> function with usage snippets, and complete example plugins — see
> [`plugin-wiki.md`](plugin-wiki.md). This page stays a terse quick-reference.

The file manager loads Lua plugins from:

```
~/.config/Loom/plugins/*.lua
```

(the exact directory is `directories::ProjectDirs::from("io.github.scplegion", "",
"Loom").config_dir().join("plugins")` — on most Linux desktops this resolves to
`~/.config/Loom/plugins`, though the *actual* casing depends on your platform's
`directories` crate resolution; check the Settings → Plugins page's "No plugins found"
row, which always shows the real resolved path).

Every `.lua` file in that directory is loaded at startup, in filename-sorted order. A
broken plugin (syntax error, `setup()` raising, etc.) never blocks the app or any other
plugin — its error is shown on the Settings → Plugins page instead.

## Plugin file contract

A plugin file must `return` a table with this shape:

```lua
return {
  name = "My Plugin",
  version = "1.0",
  description = "What it does",
  permissions = { "fs.write", "process" },  -- optional; see "Permissions" below
  setup = function(api)
    -- register hooks / menu actions / columns here
  end,
}
```

- **`name`/`version`/`description`** are optional (default to blank / the file's id) but
  shown on the Settings → Plugins page — set them.
- **`setup(api)`** is called once, at load time, with the `api` table described below.
  All registration (`api.on`, `api.add_menu_action`, `api.add_column`) **must happen
  synchronously inside `setup()`** — the context-menu section and the column list are
  each built from a one-time snapshot taken right after every plugin has loaded.
  Anything registered later (e.g. from inside an event hook) will silently never appear.
- The plugin's **id** is its filename without the `.lua` extension (`demo.lua` → id
  `demo`). This id is what appears in `Settings.disabled_plugins` when a user disables it
  from the Settings → Plugins page — **disabling only takes effect on restart**, there is
  no live unload in v1.
- A plugin listed in `disabled_plugins` is **never evaluated at all** — not even its
  top-level code runs, since even a metadata-only load would execute the file.

## Permissions

`api.write_file` and `api.spawn` are gated behind capability strings the plugin must
declare in an optional `permissions` table:

```lua
return {
  ...
  permissions = { "fs.write", "process" },
  ...
}
```

| Permission | Gates | Default |
|---|---|---|
| `"fs.write"` | `api.write_file` | Denied if not declared |
| `"process"` | `api.spawn` | Denied if not declared |

A plugin that doesn't declare `permissions` at all gets **neither** — this is
deny-by-default, not allow-by-default. There's no prompt or install-time consent flow in
v1; declaring a permission just means "the code in this plugin file is allowed to call
this", the same trust boundary as installing the `.lua` file into the plugins directory
in the first place. The permission list is read once, right after the plugin's returned
table is parsed and before `setup()` runs, so it's in effect for every call `setup()` (or
anything it registers) could ever make.

What happens on a denied call:

- **`api.write_file(path, contents)`** returns its normal `nil, err` failure shape — the
  same as any other write failure (permissions, missing directory, etc.) — so a plugin
  that checks the return value sees an ordinary error, not a crash.
- **`api.spawn(...)`** raises a Lua error (it has no `nil, err` convention of its own,
  since its normal "return value" is nothing — the outcome only ever reaches Lua later,
  via the callback). If this happens during `setup()`, it's recorded as the plugin's
  `load_error` like any other `setup()` failure (see "Error handling" below); if it
  happens later, e.g. from a menu action, it's recorded as `last_error` and that one call
  is a no-op, same as any other post-load error.

`api.read_file` is **not** gated by a permission — reading a file whose path the plugin
already has to know/construct is materially lower-risk than writing arbitrary files or
executing arbitrary processes, and gating it too would break the common "read a config
file, compute something" pattern for every zero-permission plugin. This is a deliberate,
narrower scope than "every filesystem/process operation requires a permission" — worth
knowing if you're auditing what a plugin can do without your consent: it can always read
anything the running user can read.

## Error handling

Every `api.*` call is wrapped so a Lua error can never crash the app or block another
plugin:

- A failure during `setup()` itself is recorded as the plugin's `load_error` (shown in
  red on the Settings page) and stops that plugin's setup, but not the app or any other
  plugin.
- A failure *after* a successful load — inside an event hook, a menu action callback, a
  `confirm`/`prompt` callback, a `spawn` completion callback, or a column provider — is
  logged and recorded as the plugin's `last_error`, shown in Settings. The call that
  triggered it is otherwise a no-op (e.g. a column provider that errors just renders as
  an empty string for that cell).
- An event hook that errors **5 times in a row** is automatically disabled (with a log
  line) so a persistently broken plugin can't spam every future event forever. Other
  hooks, other plugins, and menu actions/columns are unaffected.

## `api` reference

### Logging & app state

| Function | Description |
|---|---|
| `api.log(message)` | Logs `message` via `tracing::info!`, prefixed with the plugin id. Visible with `RUST_LOG=info`. |
| `api.current_dir()` | Returns the current directory as a string. |
| `api.selected_paths()` | Returns an array of currently-selected file/folder paths as strings (never includes synthetic "group by date" header rows). |
| `api.navigate(path)` | Navigates to `path` (a string). No-ops if `path` isn't a directory or is already the current directory. |
| `api.refresh()` | Re-scans and re-renders the current directory. |

### Event hooks — `api.on(event_name, fn)`

Registers `fn(event)` to run whenever `event_name` fires. `fn` receives a single table
argument, shaped per event:

| `event_name` | When it fires | `event` table shape |
|---|---|---|
| `"startup"` | Once, right after every plugin has loaded, before the window is shown. | `{}` |
| `"dir-changed"` | The user navigates to a *different* directory (never on a same-directory filesystem-watcher refresh). | `{ dir = "/path/to/dir" }` |
| `"files-deleted"` | After a delete (to Trash or permanent) completes and the view has refreshed. | `{ paths = { "/a", "/b" } }` |
| `"files-pasted"` | After a copy/cut-paste completes and the view has refreshed. | `{ paths = { "/src/a" }, dest = "/dest/dir" }` |
| `"file-renamed"` | After a rename completes and the view has refreshed. | `{ from = "/old/path", to = "/new/path" }` |

All events fire only *after* the file-list view is already consistent with the change —
so `api.current_dir()`/`api.selected_paths()` called from inside a hook reflect the
post-change state.

Registering another hook, or calling `api.navigate`/`api.refresh` (which can themselves
cause more events), from inside a hook is safe — the app never invokes hooks
re-entrantly; every event is queued and dispatched from a clean point in the main loop.
A pair of hooks that keep re-triggering each other is capped at 64 events processed per
main-loop turn, so it can't freeze the UI.

### Context-menu actions — `api.add_menu_action(label, fn)`

Adds `label` to a "Plugins" section of the file view's right-click context menu. Must be
called from `setup()`. `fn(ctx)` runs when the user clicks it, with:

```lua
ctx = {
  selected = { "/path/one", "/path/two" }, -- currently-selected paths (strings)
  dir = "/current/directory",
}
```

### Dialogs

| Function | Description |
|---|---|
| `api.confirm(heading, body, fn)` | Shows a Yes/No dialog. `fn()` runs (no arguments) only if the user confirms. |
| `api.prompt(heading, initial_text, fn)` | Shows a single-line text-entry dialog pre-filled with `initial_text`. `fn(text)` runs with the entered text only if the user confirms. |

### Files

| Function | Description |
|---|---|
| `api.read_file(path) -> contents \| nil, err` | Synchronously reads a text file, capped at 1 MiB. Returns `contents` on success, or `nil, "error message"` on failure (missing file, over the size cap, etc.) — the idiomatic Lua multi-return, not a raised error, so you can check for failure without `pcall`. |
| `api.write_file(path, contents) -> true \| nil, err` | Synchronously writes `contents` to `path`, same `nil, err`-on-failure idiom. **Requires the `"fs.write"` permission** (see "Permissions" above) — without it, always returns `nil, "permission denied: ..."`. |

Both run on the GTK main thread (a deliberate v1 tradeoff) — fine for small
config/text files, but don't use them for anything large or on a hot path.

### Running external commands — `api.spawn(program, args, fn)`

```lua
api.spawn("git", { "status", "--short" }, function(code, stdout, stderr)
  api.log("git exited " .. code)
end)
```

Runs `program` with `args` (a plain array of strings) asynchronously — the UI stays
responsive while it runs. `fn(exit_code, stdout, stderr)` is called once the process
exits, with `stdout`/`stderr` captured as strings.

**Requires the `"process"` permission** (see "Permissions" above) — without it, `api.spawn`
raises a Lua error immediately instead of running anything.

### Custom columns — `api.add_column(title, fn)`

Adds a new, always-visible, display-only column titled `title` to the file view. Must be
called from `setup()`. `fn(path) -> string` is called with each file's path (as a
string) and must return the string to display in that row's cell.

```lua
api.add_column("Ext", function(path)
  return path:match("%.([%w]+)$") or ""
end)
```

**Performance note:** `fn` is called synchronously, on the GTK main thread, for every
row that's actually rendered. Results are cached per (column, file path) and reused on
every re-bind (e.g. scrolling a row back into view), so a *cache hit* is free — but a
*cache miss* (first time a given file is shown after a directory (re)load) runs your Lua
function right there in the render path. **Compute the value from the path string alone,
or precompute values ahead of time in an event hook** (e.g. on `"dir-changed"`, batch-scan
and cache your own data) — a provider that does per-file I/O (reading file contents,
spawning a process, etc.) will visibly stutter scrolling. An async column-provider
protocol (compute off the main thread, backfill the cell later) is out of scope for v1.

Plugin columns are purely for display: they have no sorter, are not selectable as a sort
column, and are unaffected by "group by date" — only the built-in Name/Size/Modified
columns participate in sorting/grouping.

## Full example

See [`examples/plugins/demo.lua`](../examples/plugins/demo.lua) for a complete plugin
exercising every capability above. Copy it into your plugins directory to try it:

```sh
cp examples/plugins/demo.lua ~/.config/Loom/plugins/demo.lua
```
