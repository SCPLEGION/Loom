#!/usr/bin/env bash
# Builds Loom from this checkout and installs it for the current user under
# ~/.local - the fast "test my changes now" path. `install.sh` next to this
# script is the release-tarball installer; this one builds from source.
#
#   scripts/dev-install.sh            build (release) + install
#   scripts/dev-install.sh --run      ...and start it afterwards
#   scripts/dev-install.sh --debug    use a debug build (faster to compile)
#   scripts/dev-install.sh --uninstall
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
prefix="$HOME/.local"
bin_dir="$prefix/bin"
desktop_dir="$prefix/share/applications"
icon_dir="$prefix/share/icons/hicolor/scalable/apps"
app_id="io.github.scplegion.Loom"

profile="release"
run_after=false
for arg in "$@"; do
    case "$arg" in
        --run) run_after=true ;;
        --debug) profile="debug" ;;
        --uninstall)
            rm -f "$bin_dir/loom" "$desktop_dir/$app_id.desktop" "$icon_dir/$app_id.svg"
            echo "Removed Loom from $prefix"
            exit 0
            ;;
        -h | --help)
            sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "error: unknown option $arg (see --help)" >&2
            exit 1
            ;;
    esac
done

cd "$repo"
if [ "$profile" = "release" ]; then
    cargo build --release --locked
else
    cargo build --locked
fi

install -Dm755 "target/$profile/loom" "$bin_dir/loom"
install -Dm644 "data/$app_id.desktop" "$desktop_dir/$app_id.desktop"
install -Dm644 "data/icons/$app_id.svg" "$icon_dir/$app_id.svg"

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$desktop_dir" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$prefix/share/icons/hicolor" 2>/dev/null || true

echo "Installed loom ($profile, $(git -C "$repo" rev-parse --short HEAD)) to $bin_dir/loom"
case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "note: $bin_dir is not on your PATH - run $bin_dir/loom directly" ;;
esac

if "$run_after"; then
    # A running instance would just get a new window from the old binary
    # (GApplication single-instance), so stop it first.
    pkill -x loom 2>/dev/null || true
    nohup "$bin_dir/loom" >/dev/null 2>&1 &
    disown
    echo "Started loom"
fi
