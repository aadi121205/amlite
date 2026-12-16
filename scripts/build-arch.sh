#!/usr/bin/env bash
# Build an Arch Linux package: dist/amlite-<version>-1-x86_64.pkg.tar.zst  (run on Arch,
# as a normal user: makepkg refuses root).   Usage: scripts/build-arch.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
VERSION=${VERSION//-/_}
cargo build --release
WORK=$(mktemp -d); trap 'rm -rf "$WORK"' EXIT
cat > "$WORK/PKGBUILD" <<PKG
pkgname=amlite
pkgver=$VERSION
pkgrel=1
pkgdesc='Lightweight native Apple Music client (beta)'
arch=('x86_64')
url='https://github.com/aadi121205/amlite'
license=('GPL-3.0-or-later')
depends=('gtk4' 'libadwaita' 'dbus' 'hicolor-icon-theme' 'python' 'pyside6' 'qt6-webengine' 'qt6-webchannel')
optdepends=('python-cryptography: import a sign-in from another client'
            'google-chrome: Widevine CDM for playback (AUR)')
options=('!debug')
package() { "$ROOT/scripts/stage.sh" "\$pkgdir"; }
PKG
(cd "$WORK" && PKGDEST="$WORK/out" makepkg --nodeps --force >/dev/null)
mkdir -p dist
cp -v "$WORK"/out/amlite-*.pkg.tar.zst dist/
