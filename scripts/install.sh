#!/usr/bin/env bash
# Installs Loom from an extracted release tarball (this script is packaged
# alongside the binary/.desktop/.svg by .github/workflows/release.yml - see
# that workflow's "Package release tarball" step for the exact layout this
# expects). Run as root (or with sudo) for a system-wide install under
# /usr/local; run as a normal user for a per-user install under
# ~/.local instead - same "root vs. user prefix" split PKGBUILD's `package()`
# doesn't need to make (makepkg always builds into $pkgdir as a system
# package), but a plain tarball install does.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bin_src="$script_dir/loom"
desktop_src="$script_dir/io.github.scplegion.Loom.desktop"
icon_src="$script_dir/io.github.scplegion.Loom.svg"

for f in "$bin_src" "$desktop_src" "$icon_src"; do
    if [ ! -f "$f" ]; then
        echo "error: expected $f next to this script - run install.sh from inside the extracted release tarball, not on its own" >&2
        exit 1
    fi
done

if [ "$(id -u)" -eq 0 ]; then
    prefix="/usr/local"
else
    prefix="$HOME/.local"
fi

bin_dir="$prefix/bin"
desktop_dir="$prefix/share/applications"
icon_dir="$prefix/share/icons/hicolor/scalable/apps"

install -Dm755 "$bin_src" "$bin_dir/loom"
install -Dm644 "$desktop_src" "$desktop_dir/io.github.scplegion.Loom.desktop"
install -Dm644 "$icon_src" "$icon_dir/io.github.scplegion.Loom.svg"

# Best-effort: refreshes the desktop launcher/icon caches so Loom shows up
# immediately in an app grid without a logout. Neither tool is guaranteed to
# be installed (e.g. a minimal/headless system), so a missing one is not an
# install failure - only the binary/desktop-file/icon placement is.
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$desktop_dir" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$prefix/share/icons/hicolor" 2>/dev/null || true

echo "Installed loom to $bin_dir/loom"
case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "note: $bin_dir is not on your PATH - add it (e.g. in ~/.bashrc/~/.zshrc) or invoke $bin_dir/loom directly" ;;
esac
