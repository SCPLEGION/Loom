# Feature comparison: this file manager vs. Thunar and Nautilus

Honest, as of this writing. Where a competitor's exact current behavior isn't
something I can verify live, that's noted rather than asserted as fact.
Anything under "Gaps" is real and unresolved - this document is not meant to
sell the project, it's meant to say plainly where it stands.

## Ahead of both

| Feature | This app | Thunar | Nautilus (GNOME Files) |
|---|---|---|---|
| Built-in syntax-highlighted preview pane | Yes (`syntect`, any file up to 512 KB) | No - needs a separate preview plugin | No built-in code/text preview pane |
| Scriptable plugin system | Yes - Lua today, architected for JS/Python later (event hooks, custom columns, menu actions, file API) | Custom Actions only (external commands bound to context-menu entries, no scripting API) | GNOME Shell extensions can touch Nautilus, but there's no first-party in-app scripting API |
| Undo/redo with an inline "Undo" toast on delete | Yes | No undo/redo | Yes, Nautilus has had undo since GTK3-era GNOME Files (matches here, not an advantage) |
| Zip-bomb guard on archive extraction (declared-size + actual-bytes-written caps) | Yes, explicit and tested | Delegates to file-roller/xarchiver - whatever guards those have | Delegates to its own extraction backend - not something I can verify from outside |

## Roughly at parity

| Feature | This app | Thunar | Nautilus |
|---|---|---|---|
| Tabs | Yes (v1 limitation: new tab opens at Home, not the current tab's directory; see `src/ui/window.rs`) | Yes, mature | Yes, mature |
| Bulk rename | Yes (find/replace, sequential numbering, undoable as one batch) | Yes - this is Thunar's signature feature, more mature (regex support, more patterns) | Basic (select multiple, rename with a numbered pattern) - less capable than Thunar's or this app's |
| Real image thumbnails | Yes, built in (`gdk_pixbuf`, no daemon) | Yes, but requires `tumblerd` running separately | Yes, built in |
| Grid/icon view | Yes | Yes | Yes |
| Archive extract/compress | Yes, but **.zip only** (`.tar.gz`/`.7z` extraction declared as dependencies, not yet wired up - see `Cargo.toml`) | Yes, broader format support via file-roller/xarchiver (zip, tar.*, 7z, rar, ...) | Yes, broader format support (zip, tar.*, 7z, and more via libarchive) |
| Trash (list/restore/purge/empty) | Yes | Yes | Yes |
| Permissions editing | Yes (owner/group/other × read/write/execute checkboxes, plus a recursive "apply to enclosed files" option for directories) | Yes, similar checkbox grid with the same recursive option | Yes, similar |
| Drag-and-drop | Yes (drag out to other apps, drop-to-move onto folders/background) | Yes, mature | Yes, mature |
| Open With picker | Yes | Yes | Yes |

## Gaps - things Thunar and/or Nautilus have that this app doesn't

- **Network locations** (`smb://`, `sftp://`, `ftp://` via GVfs). The `url` crate is declared in `Cargo.toml` for this and has never been wired up. Neither browsing nor mounting network shares works here at all.
- **Archive format breadth** - `.tar.gz`/`.tar.bz2`/`.7z` extraction. The `tar` and `sevenz-rust2` crates are declared, unused.
- **Custom Actions / user-defined context-menu commands** without writing a plugin. Thunar's Custom Actions let a user bind an arbitrary shell command to a context-menu entry through a settings UI, no code required. This app's plugin system covers the same ground but requires writing Lua.
- **Column customization** in list view (Thunar and Nautilus both let you add/remove/reorder columns like Owner, Group, Permissions, Type). This app's list view has a fixed three columns (Name/Size/Modified) plus whatever a plugin adds.
- **Split-pane / dual-pane view** (present in some Thunar configurations and several Nautilus forks, not in stock Nautilus either - so this is a wash more than a gap, but noting it since it's a common file-manager capability).
- **Recent files / Starred-favorites** as a first-class sidebar location - this app has Bookmarks (user-managed) and auto-detected Drives, but no "Recent" or "Starred" view.
- **Type-ahead search polish**: GTK's ColumnView/GridView give free type-ahead-to-select within the current folder, same as both competitors get from their own list widgets - this is parity, not a gap, but it's inherited behavior, not something this app built.

## Things that are genuinely hard to compare honestly

- **Performance under real load.** This app's background indexer measures at ~685K paths/sec on a real 1.4M-file, 197 GB home directory on the machine it was developed on (see `src/core/indexer.rs`'s `bench_build_index_against_home`, run manually - not part of default `cargo test`). Thunar and Nautilus don't build a similar background fuzzy-search index by default, so there's no equivalent number to compare against directly; a fairer comparison would be startup time and directory-listing latency on the same hardware, which hasn't been measured here.
- **Stability under real, varied use.** This app has 32 automated tests covering the file-operation/undo/archive/permissions logic in isolation, and every feature was smoke-tested by launching the real app and checking logs/screenshots for crashes. It has not been used as a daily driver by anyone. Thunar and Nautilus have had years of exactly that. This is the honest state of things and isn't closeable by writing more code - only by using the app.
- **Accessibility beyond the audit already done.** Tooltips on icon-only buttons and Escape-to-close on every dialog were checked and fixed this session (see git log). A full screen-reader pass (actually running Orca against it) has not been done.
