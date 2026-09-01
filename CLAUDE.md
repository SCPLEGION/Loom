# Project conventions

Rust/GTK4/libadwaita native file manager. Read `PROJECT_OVERVIEW.md` and
`docs/comparison.md` for the full architecture and feature map before
making non-trivial changes. The rules below are the load-bearing
conventions that aren't obvious from reading a single file in isolation.

## Layering: `core/` stays GTK-free

Every module under `src/core/` **except `app_state.rs`** must not import
`gtk`/`gio`/`glib` widget types (`gio::content_type_guess` and similar
non-widget GIO utility calls are fine — the line is "no GTK widgets", not
"no `gio` at all"). `core/app_state.rs` is the *only* sanctioned place
where domain logic and GTK meet. If a new feature's logic doesn't need a
widget, it belongs in a new or existing `core/*.rs` module, called from
`app_state.rs` or `ui/*.rs` — not inlined into `ui/`.

## Async: one runtime, one bridging pattern

There is exactly one `tokio::Runtime` (`core::runtime::RUNTIME`), shared by
every feature. Never construct another one. The standard pattern for any
I/O that shouldn't block the GTK main thread:

```rust
let (sender, receiver) = async_channel::unbounded::<T>();
crate::core::runtime::RUNTIME.spawn(async move {
    let result = some_async_core_fn(...).await;
    let _ = sender.send(result).await;
});
glib::MainContext::default().spawn_local(async move {
    if let Ok(result) = receiver.recv().await {
        // touch GTK widgets / state here, safely on the main thread
    }
});
```

**Exception, never bridge these:** `FolderDb` and `IndexDb` (`rusqlite`)
are local-SQLite, sub-millisecond, and are called synchronously on the main
thread everywhere. Never move a `FolderDb`/`IndexDb`/`rusqlite::Connection`
into a `RUNTIME.spawn(...)` closure.

Note that "sub-millisecond" is the actual justification, not "it's
SQLite" — so a bulk write against `IndexDb` still has to be broken up
rather than done in one call. `AppState::replace_config_content` writes
the content index a few hundred rows per `glib::idle_add_local` turn for
exactly that reason; doing it in one transaction froze the UI for
seconds.

**Counter-exception, `core::path_index::PathIndexDb`:** the one database
that deliberately does *not* live on the main thread. It holds a
million-plus rows and its queries are scans, so it fails the
"sub-millisecond" test the rule above is built on. It is `Mutex`-wrapped
(making `Arc<PathIndexDb>` `Send + Sync`), every method is blocking, and
every call site goes through `RUNTIME.spawn` +
`tokio::task::spawn_blocking` + the `async_channel` bridge above. Follow
that shape for any future store of comparable size; do **not** generalize
it to `FolderDb`/`IndexDb`.

## Plugin registry reentrancy (`src/plugins/registry.rs`)

`PluginRegistry::emit()` must **never** invoke a hook/menu-action/column
callback synchronously or directly from a method that's reachable while a
`RefCell` borrow on `hooks`/`menu_actions`/`columns` is outstanding. The
existing pattern: `emit()` only enqueues and schedules an idle-deferred
drain (`glib::source::idle_add_local_once`); any dispatch loop clones the
relevant `Vec<Rc<_>>` *out of* the `RefCell` (dropping the borrow) before
invoking anything, so a callback that re-enters the registry (registers
another hook, calls `navigate`, etc.) can't cause a double-borrow panic.
Keep this shape for any new registry-dispatched capability. Respect the
existing caps (`MAX_EVENTS_PER_DRAIN`, `MAX_CONSECUTIVE_HOOK_ERRORS`) —
they exist to bound worst-case plugin misbehavior, not as arbitrary limits.

## Config/settings schema changes

Every field added to `Settings` or `Config` (`src/core/config.rs`) after
the initial release **must** have `#[serde(default)]` (or
`#[serde(default = "...")]`). Without it, every `config.json` written
before that field existed fails to parse, and `ConfigStore::load_or_default`
silently falls back to `Config::default()` — discarding the user's
bookmarks, category rules, custom actions, and starred files on their next
launch. This has bitten this codebase before; don't reintroduce it.

## Shell command construction

Any code that builds a shell command from user- or filesystem-controlled
strings (see `core::custom_actions::substitute`/`shell_quote`) must go
through the same POSIX single-quote escaping, not string concatenation. A
filename is attacker-controlled input from the shell's perspective.

## Before considering a change done

```bash
cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

All three must be clean — this matches CI (`.github/workflows/ci.yml`)
exactly. `cargo clippy` here is `-D warnings`, not advisory: a new lint is
a build failure, not a suggestion. Prefer fixing the lint (type alias for
`type_complexity`, doc-comment reflow for `doc_lazy_continuation`, etc.)
over `#[allow(...)]`; reach for `#[allow(...)]` only when the fix would be
an unrelated, larger refactor (e.g. a deprecated libadwaita/GTK API with no
drop-in replacement) — and say so in a comment next to the allow.

## Test conventions

- A test that touches real, shared system state (the actual XDG Trash, a
  real network mount, a full home-directory walk) is `#[ignore]`d with a
  doc comment explaining why and the exact opt-in `cargo test -- --ignored
  ...` command — see `file_ops.rs`, `network_locations.rs`, `indexer.rs`.
- A test that needs `gtk::init()` but doesn't fit the "touches real system
  state" bar above (e.g. reading the desktop's shared `RecentManager`)
  self-skips gracefully (`eprintln!` + early `return`, not a panic) when no
  display is available, rather than being `#[ignore]`d — see
  `ui/recent_dialog.rs`. CI runs the test job under `xvfb-run`, so these
  tests do run for real in CI, not just locally.
- Prefer scratch directories under `std::env::temp_dir()` for filesystem
  tests, cleaned up implicitly by the OS — matches the existing pattern
  across `file_ops.rs`, `undo.rs`, `archive.rs`, `bulk_rename_dialog.rs`.
