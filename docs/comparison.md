# Feature comparison: this file manager vs. Thunar and Nautilus

Honest, as of this writing. Where a competitor's exact current behavior isn't
something I can verify live, that's noted rather than asserted as fact.
Anything under "Gaps" is real and unresolved - this document is not meant to
sell the project, it's meant to say plainly where it stands.

## Ahead of both

| Feature | This app | Thunar | Nautilus (GNOME Files) |
|---|---|---|---|
| Built-in syntax-highlighted preview pane | Yes (`syntect`, any file up to 512 KB) | No - needs a separate preview plugin | No built-in code/text preview pane |
| Scriptable plugin system | Yes - Lua today, architected for JS/Python later (event hooks, custom columns, menu actions, file API), with a deny-by-default permission model gating file-write and process-spawn capabilities per plugin (see `docs/plugin-api.md`'s "Permissions" section), and a resource-limited sandbox: restricted stdlib (no `io`/`os`/`package`/`load`/`require`), a per-call time budget a plugin can't swallow with `pcall`, a 64 MiB memory cap, capped `read_file`/`spawn`, and auto-disable of hooks, menu actions and columns that keep erroring | Custom Actions only (external commands bound to context-menu entries, no scripting API) | GNOME Shell extensions can touch Nautilus, but there's no first-party in-app scripting API |
| Undo/redo with an inline "Undo" toast on delete | Yes | No undo/redo | Yes, Nautilus has had undo since GTK3-era GNOME Files (matches here, not an advantage) |
| Decompression-bomb guard on archive extraction (declared-size + actual-bytes-written caps, zip/tar/tar.gz/7z alike) | Yes, explicit and tested | Delegates to file-roller/xarchiver - whatever guards those have | Delegates to its own extraction backend - not something I can verify from outside |

## Roughly at parity

| Feature | This app | Thunar | Nautilus |
|---|---|---|---|
| Tabs | Yes (new tab opens at the currently-selected tab's directory) | Yes, mature | Yes, mature |
| Bulk rename | Yes (find/replace with optional regex and `$1` captures, sequential numbering with start/padding, case transform, prefix/suffix, live preview, undoable as one batch) | Yes - this is Thunar's signature feature, more mature (regex support, more patterns) | Basic (select multiple, rename with a numbered pattern) - less capable than Thunar's or this app's |
| Real image thumbnails | Yes, built in (`gdk_pixbuf`, no daemon) | Yes, but requires `tumblerd` running separately | Yes, built in |
| Grid/icon view | Yes | Yes | Yes |
| Archive extract | Yes - `.zip`, `.tar`, `.tar.gz`/`.tgz`, `.tar.bz2`/`.tbz`/`.tbz2`, `.7z`, `.rar` (via the system's `unrar` tool - RAR is proprietary, so unlike the other five formats this one shells out rather than using a Rust decoder, and has no decompression-bomb guard of its own since `unrar` controls its own extraction) | Yes, via file-roller/xarchiver | Yes, via libarchive |
| Archive compress | Yes - **.zip, .tar.gz, or .7z**, format choice at compress time | Yes, format choice at compress time | Yes, format choice at compress time |
| Trash (list/restore/purge/empty) | Yes | Yes | Yes |
| Permissions editing | Yes (owner/group/other × read/write/execute checkboxes, plus a recursive "apply to enclosed files" option for directories) | Yes, similar checkbox grid with the same recursive option | Yes, similar |
| Drag-and-drop | Yes (drag out to other apps, drop onto folders/background and onto sidebar Places, Drives and Bookmarks; moves by default, Ctrl copies; hovered target is highlighted) | Yes, mature | Yes, mature |
| Copy/move conflict handling | Never overwrites: Skip / Keep Both / Replace dialog (one answer per batch). Replace sends the old file to the Trash inside the same undo step, so undo brings it back. Cancellable progress strip, partial-failure undo, folder-into-itself guard, symlinks copied as symlinks, copy fallback only for cross-device moves | Yes (conflict dialog; details not re-verified here) | Yes (conflict dialog; details not re-verified here) |
| Location bar | Breadcrumb path bar, `Ctrl+L` swaps it for an editable entry with Tab completion | Yes (path bar / entry) | Yes (breadcrumbs, `Ctrl+L`) |
| Collapsible sidebar | Yes - `F9`, auto-collapses to an overlay under 600sp window width | Yes (toggle; shortcut not re-verified here) | Yes (toggle; adaptive behavior not re-verified here) |
| Themes | Built-in presets (Minimal, SCP Legion, Paper, Nord, Gruvbox Dark, Catppuccin Mocha/Latte, Dracula, Solarized Dark/Light, High Contrast Dark), System Accent mode, separate light/dark themes that follow the desktop, per-theme Auto/Light/Dark scheme, in-app editor with live preview, duplicate, JSON import/export, hot-reloaded `custom.css` | Uses the system GTK theme; no in-app theme editor | Uses the system GTK/libadwaita theme; no in-app theme editor |
| Open With picker | Yes | Yes | Yes |
| Custom Actions (shell command bound to a context-menu entry, no code) | Yes (`%f`/`%d` placeholders, shell-quoted safely - see `src/core/custom_actions.rs`) | Yes - the original; more configuration surface (per-file-type visibility conditions, custom icons) | No native equivalent |
| Column customization in list view | Yes - optional Type/Permissions/Owner/Group columns (View > Columns), native drag-to-reorder on every column header | Yes | Yes |
| Network locations (`smb://`, `sftp://`, `ftp://`, `dav://` via GVfs) | Yes - "Connect to Server" (hamburger menu or the sidebar's Network section), authentication handled by GTK's own native `GtkMountOperation` password dialog. Mounted shares appear in the sidebar and browse/copy/move/delete exactly like a local folder, since GVfs exposes every mount as a real path via `gvfsd-fuse` (`src/core/network_locations.rs`) - no separate URI-based code path needed anywhere else in the app. Also remembers the last 8 addresses connected to (`Settings.network_history`), one click to reconnect | Yes, the reference implementation | Yes, mature |
| Recent files | Yes - a "Recent" sidebar row opens a dialog backed by `gtk::RecentManager`, the same freedesktop.org `recently-used.xbel` tracker every GTK/Qt app on the system shares (not a separate list this app maintains itself); click to open, per-item "Remove from Recent", "Clear All" | Yes | Yes |
| Starred/favorite individual files | Yes - "Toggle Starred" in the file context menu, persisted to `Config.starred`, own sidebar section (right-click a starred row to remove); works on files as well as folders, unlike Bookmarks which is folders-only | No native "Starred" equivalent - Thunar's own Bookmarks/Shortcuts are folders-only too | Yes, Nautilus' own "Starred" feature (tags files via GVfs metadata rather than an app-local list) |

## Gaps - things Thunar and/or Nautilus have that this app doesn't

- **Compress to .rar** - RAR compression requires a non-free encoder (see the Archive extract row above), so unlike `.zip`/`.tar.gz`/`.7z` this one is unlikely to ever be added.
- **Split-pane / dual-pane view** (present in some Thunar configurations and several Nautilus forks, not in stock Nautilus either - so this is a wash more than a gap, but noting it since it's a common file-manager capability).
- **"Organize now" has no conflict dialog** - a file whose target already exists is skipped (never overwritten) and a toast reports how many; the Skip / Keep Both / Replace dialog covers paste, Copy/Move To and drag-and-drop only.
- **Type-ahead search polish**: GTK's ColumnView/GridView give free type-ahead-to-select within the current folder, same as both competitors get from their own list widgets - this is parity, not a gap, but it's inherited behavior, not something this app built.

## Measured: startup latency, same machine, same moment

Time from process launch to the window becoming visible to the compositor
(niri, via `niri msg windows` polling - a non-invasive signal, no synthetic
input), 3 runs each, release build of this app vs. the distro-packaged
Thunar and Nautilus binaries already installed on this machine:

| | Run 1 | Run 2 | Run 3 | Average |
|---|---|---|---|---|
| This app (release) | 318ms | 396ms | 416ms | ~377ms |
| Thunar | 339ms | 232ms | 248ms | ~273ms |
| Nautilus | 362ms | 264ms | 249ms | ~292ms |

**Honestly: this app is slower to first window, by roughly 30-40% on
average.** Worth understanding *why* rather than leaving that number
sitting there unexplained. A one-off internal trace (`Instant`-based
timestamps through `main()`'s `connect_activate` handler and
`window::build_tab`, added temporarily, run once, removed - not left in
the codebase) showed this app's *own* code - building the menu, both file
view factories, the sidebar (including the `lsblk` call), `AppState`,
loading the plugin system, wiring every popover/gesture - completes in
**~17ms**, and the whole `connect_activate` handler (config/db load
through `window.present()` returning) finishes in **~84ms**. The
remaining ~230-330ms between "the code finished calling `.present()`" and
"niri reports a new window" happens *outside* this app's Rust code
entirely: dynamic-linker/process startup and Wayland surface-mapping
negotiation, both largely a function of what a GTK4 + libadwaita process
costs to start on this system, not of anything implemented here. That's
not a dodge - it's a real, if unglamorous, part of the answer: the
measured gap versus Thunar/Nautilus is not (as far as this trace shows)
this app's application logic being slow.

What this doesn't establish: whether libadwaita's extra weight versus
Thunar's toolkit, or cold-vs-warm page cache (Thunar/Nautilus are
launched far more often on any real desktop and stay hot in disk cache;
this app's release binary had just been built), explains the remainder.
Distinguishing those would need repeated runs across a cold boot, which
wasn't done here.

## Things that are genuinely hard to compare honestly

- **Directory-listing latency at scale** (opening a folder with 100K+ entries) - not measured for any of the three apps here, on this machine or elsewhere.
- **Background indexer throughput** has a real number for this app - ~685K paths/sec on a real 1.4M-file, 197 GB home directory (see `src/core/indexer.rs`'s `bench_build_index_against_home`, run manually - not part of default `cargo test`) - but Thunar and Nautilus don't build an equivalent background fuzzy-search index by default, so there's no apples-to-apples number to set beside it.
- **Stability under real, varied use.** This app has 34 automated tests covering the file-operation/undo/archive/permissions/indexer logic in isolation, and every feature was smoke-tested by launching the real app and checking logs/screenshots for crashes. It has not been used as a daily driver by anyone. Thunar and Nautilus have had years of exactly that. This is the honest state of things and isn't closeable by writing more code - only by using the app.
- **Accessibility beyond the audit already done.** Tooltips and accessible labels on icon-only buttons (toolbar, main menu, sidebar toggle, View Options, path bar) and Escape-to-close on every dialog were checked and fixed (see git log). A full screen-reader pass (actually running Orca against it) has not been done.
