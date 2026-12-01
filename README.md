# Loom

[![CI](https://github.com/SCPLEGION/Loom/actions/workflows/ci.yml/badge.svg)](https://github.com/SCPLEGION/Loom/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)

A native GTK4 / libadwaita file manager for Linux, Wayland-first. Built to
close the gap between **Thunar** (mature but not scriptable beyond shell
"Custom Actions") and **Nautilus** (scriptable via GNOME Shell extensions,
but no in-app plugin API and no built-in code preview) — with a real,
sandboxed **Lua plugin system**, a built-in syntax-highlighted preview pane,
full archive round-trip support (zip/tar/tar.gz/tar.bz2/7z/rar), and GVfs
network locations, all without spinning up an extra daemon like `tumblerd`.

See [`docs/comparison.md`](docs/comparison.md) for an honest, point-by-point
feature comparison against Thunar and Nautilus — including where this app
is genuinely ahead, where it's at parity, and where it still falls short
(that document is written to be accurate, not to sell the project).

A full, code-grounded technical writeup (architecture, module-by-module
breakdown, every registered action, the full plugin API) lives in
[`PROJECT_OVERVIEW.md`](PROJECT_OVERVIEW.md).

## Status

Early, actively developed, functionally complete for daily browsing/file
management use, but **not yet battle-tested as anyone's daily driver**.
69 automated tests pass; every feature has been smoke-tested against a real
running instance. See the "Gaps" section of
[`docs/comparison.md`](docs/comparison.md) and the "Stan projektu" section
of [`PROJECT_OVERVIEW.md`](PROJECT_OVERVIEW.md) for exactly what's still
missing.

## Features

- **Tabs**, back/forward/up history, address bar, Bookmarks.
- **List and grid/icon views**, reorderable columns, optional Type /
  Permissions / Owner / Group columns, remembered sort & grouping per
  folder.
- **Copy/cut/paste/rename/delete with full undo/redo**, including one
  undoable batch for bulk rename. Nothing is silently overwritten: a
  Skip / Keep Both / Replace dialog handles name conflicts (Replace trashes
  the old file, so undo restores it), with a cancellable progress strip.
- **Breadcrumb path bar** (`Ctrl+L` to type a path), collapsible sidebar
  (`F9`), and drag-and-drop onto folders and sidebar entries (Ctrl = copy).
- **Themes**: nine built-in presets plus Minimal and SCP Legion, System
  Accent, separate light/dark themes that follow the desktop, an in-app
  editor with live preview, JSON import/export, and hot-reloaded
  `~/.config/Loom/custom.css`.
- **Bulk rename** (find/replace or sequential numbering) with a live
  preview.
- **Archives**: extract `.zip`, `.tar`, `.tar.gz`/`.tgz`,
  `.tar.bz2`/`.tbz`/`.tbz2`, `.7z`, `.rar` (via system `unrar`); compress
  to `.zip`, `.tar.gz`, or `.7z` — with tested decompression-bomb guards.
- **Built-in syntax-highlighted preview pane** (`syntect`) for text/code,
  plus real in-process image thumbnails (no `tumblerd`).
- **Trash**: list, restore, permanently delete, empty.
- **Permissions editor** (owner/group/other × rwx), with recursive apply.
- **Custom Actions**: user-defined context-menu shell commands with
  `%f`/`%d` placeholders, safely shell-quoted.
- **Quick Open** (`Ctrl+K`): fuzzy path search plus full-text search across
  small config-like files, backed by a background-built index.
- **Category rules & "Organize now"**: classify files by extension/MIME and
  move them into rule-defined subfolders on demand.
- **Network locations** via GVfs (`smb://`, `sftp://`, `ftp://`, `dav://`)
  with native credential prompts and remembered recent addresses.
- **Recent files** (shared freedesktop.org `recently-used.xbel`) and
  per-file **Starred**, alongside folder-only Bookmarks.
- **A real Lua plugin system**: event hooks (`dir-changed`,
  `files-deleted`, `files-pasted`, `file-renamed`, `startup`), custom
  context-menu actions, custom list-view columns, and a file/process API
  (`read_file`/`write_file`/`spawn`/`confirm`/`prompt`) running in a
  restricted sandbox (time budget, 64 MiB memory cap, no `io`/`os`) — see
  [`docs/plugin-api.md`](docs/plugin-api.md) and the example plugin at
  [`examples/plugins/demo.lua`](examples/plugins/demo.lua).

## Installing

### Prebuilt release (Linux, x86_64 and aarch64)

Download the `loom-<version>-<arch>-linux.tar.gz` asset matching `uname -m` from the
[Releases](https://github.com/SCPLEGION/Loom/releases)
page, extract it, and run the bundled installer:

```bash
tar -xzf loom-*-"$(uname -m)"-linux.tar.gz
cd loom-*-"$(uname -m)"-linux
./install.sh          # installs to ~/.local; run with sudo for /usr/local
```

### Arch Linux (AUR)

```bash
git clone https://github.com/SCPLEGION/Loom.git
cd Loom
makepkg -si
```

(A `PKGBUILD` is included at the repo root; once this repo has AUR
packaging set up, `yay -S loom-git` or similar will work directly.)

### From source (any distro)

**Runtime/build dependencies:**
- Rust (edition 2024 toolchain)
- GTK 4.22+ and libadwaita 1.9+ development packages
  (`libgtk-4-dev`/`gtk4-devel`, `libadwaita-1-dev`/`libadwaita-devel`)
- Optionally, the `unrar` binary on `PATH` for `.rar` extraction (everything
  else needs no external tools — SQLite and Lua are vendored/statically
  linked)

```bash
cargo build --release
./target/release/loom            # opens at $HOME
./target/release/loom /some/dir  # opens at a specific directory
```

## Development

```bash
cargo build              # debug build
cargo fmt --all           # format
cargo clippy --all-targets --all-features -- -D warnings   # lint
cargo test                # 69 passed, 0 failed, 3 ignored
RUST_LOG=info cargo run   # run with logs
```

Three tests are deliberately `#[ignore]`d (they touch real system state —
the actual Trash, a real network mount, or benchmark a real large
directory) and are opt-in:

```bash
cargo test --bin loom -- --ignored --nocapture bench_build_index_against_home
cargo test --bin loom -- --ignored trash_round_trip
cargo test -- --ignored network_locations
```

CI (GitHub Actions, [`.github/workflows/ci.yml`](.github/workflows/ci.yml))
runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, and a
release build on every push and pull request.

## Keyboard shortcuts

Press **F1** (or `Ctrl+?`) in the app for the full list. The most useful:

| Shortcut | Action |
|---|---|
| `Ctrl+T` / `Ctrl+W` / `Ctrl+Shift+T` | New / close / reopen tab |
| `Alt+1`..`Alt+9` | Jump to tab |
| `Alt+Left` / `Alt+Right` / `Alt+Up` | Back / forward / up |
| `Ctrl+L` | Edit location |
| `Ctrl+K` | Quick open |
| `Ctrl+F` | Filter this folder |
| `Ctrl+H` | Show hidden files |
| `F2` / `Ctrl+F2` | Rename / bulk rename |
| `Ctrl+1` / `Ctrl+2` | List / grid view |
| `F9` | Toggle sidebar |
| `F3` | Toggle preview |
| `F4` | Open terminal here |
| `Ctrl+Shift+N` | New folder |

## Configuration

Settings, bookmarks, category rules, custom actions, and starred files live
in `~/.config/Loom/config.json` (created on first run). Plugins are
auto-loaded from `~/.config/Loom/plugins/*.lua`. Per-folder sort
order/grouping and the small-file content-search index live in two local
SQLite databases under `~/.local/share/Loom/`. Full field-by-field
detail is in [`PROJECT_OVERVIEW.md`](PROJECT_OVERVIEW.md) §7.

Notable options (Settings dialog, `Ctrl+,`): terminal command for "Open
Terminal Here" (auto-detected when empty), restore last session (reopens the
previous tabs at startup unless a folder is passed on the command line), and
show hidden files (`Ctrl+H`). Window size and maximized state are remembered
automatically.

## License

GPL-3.0-or-later — see [`LICENSE`](LICENSE).
