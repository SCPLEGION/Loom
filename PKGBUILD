# Maintainer: SCPLEGION <jacek.adamiec002.op.pl@gmail.com>
#
# VCS package: no tagged release exists yet, so this tracks git HEAD.
# Once a real release is tagged, split this into a non-git `ultimate-file-manager`
# PKGBUILD (source=("$pkgname-$pkgver.tar.gz::$url/archive/v$pkgver.tar.gz")).
#
# Only tested on x86_64 - drop the arch= restriction once verified elsewhere.

pkgname=ultimate-file-manager-git
pkgver=r19.0000000
pkgrel=1
pkgdesc="Native GTK4/libadwaita file manager with a Lua plugin system, syntax-highlighted preview, and full archive support"
arch=('x86_64')
url="https://github.com/SCPLEGION/thunar-ultimate-plugin"
license=('GPL-3.0-or-later')
depends=('gtk4' 'libadwaita' 'glib2' 'gcc-libs' 'glibc' 'hicolor-icon-theme')
optdepends=('unrar: extract .rar archives (no other feature needs it)')
makedepends=('rust' 'cargo' 'git')
provides=('filemanager')
conflicts=('filemanager')
source=("$pkgname::git+$url.git")
sha256sums=('SKIP')

pkgver() {
    cd "$srcdir/$pkgname"
    printf "r%s.%s" "$(git rev-list --count HEAD)" "$(git rev-parse --short HEAD)"
}

prepare() {
    cd "$srcdir/$pkgname"
    export RUSTUP_TOOLCHAIN=stable
    cargo fetch --locked --target "$(rustc -vV | sed -n 's/host: //p')"
}

build() {
    cd "$srcdir/$pkgname"
    export RUSTUP_TOOLCHAIN=stable
    export CARGO_TARGET_DIR=target
    cargo build --frozen --release
}

check() {
    cd "$srcdir/$pkgname"
    export RUSTUP_TOOLCHAIN=stable
    # A couple of tests call gtk::init(); they self-skip gracefully (not
    # #[ignore]d, just an early return) when no display is available, as is
    # the case in a clean makepkg chroot - see src/ui/recent_dialog.rs.
    cargo test --frozen --release
}

package() {
    cd "$srcdir/$pkgname"
    install -Dm755 target/release/filemanager "$pkgdir/usr/bin/filemanager"
    install -Dm644 data/io.github.scplegion.FileManager.desktop \
        "$pkgdir/usr/share/applications/io.github.scplegion.FileManager.desktop"
    install -Dm644 data/icons/io.github.scplegion.FileManager.svg \
        "$pkgdir/usr/share/icons/hicolor/scalable/apps/io.github.scplegion.FileManager.svg"
    install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
}
