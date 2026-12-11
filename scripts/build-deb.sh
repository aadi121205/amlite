#!/usr/bin/env bash
# Build a Debian/Ubuntu package: dist/amlite_<version>_<arch>.deb
# Usage: scripts/build-deb.sh            (builds the release binary first)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(dpkg --print-architecture)
# Debian versions: a pre-release uses ~ so it sorts before the final (0.1.0~beta.1 < 0.1.0).
VERSION=${VERSION/-/\~}
cargo build --release
STAGE=$(mktemp -d); trap 'rm -rf "$STAGE"' EXIT
PKG="$STAGE/amlite"
install -Dm755 target/release/amlite                "$PKG/usr/bin/amlite"
strip --strip-unneeded "$PKG/usr/bin/amlite"
install -Dm644 engine/engine.py                     "$PKG/usr/share/amlite/engine/engine.py"
install -Dm644 data/amlite.desktop                  "$PKG/usr/share/applications/amlite.desktop"
install -Dm644 data/icons/amlite.svg                "$PKG/usr/share/icons/hicolor/scalable/apps/amlite.svg"
gzip -9n < data/amlite.1 > "$STAGE/amlite.1.gz"
install -Dm644 "$STAGE/amlite.1.gz"                 "$PKG/usr/share/man/man1/amlite.1.gz"
install -Dm644 README.md                            "$PKG/usr/share/doc/amlite/README.md"
install -Dm644 docs/ARCHITECTURE.md                 "$PKG/usr/share/doc/amlite/ARCHITECTURE.md"
install -Dm644 LICENSE                              "$PKG/usr/share/doc/amlite/copyright"

# Shared-library dependencies of the binary, computed by dpkg-shlibdeps.
mkdir -p "$STAGE/debian"
printf 'Source: amlite\n\nPackage: amlite\nArchitecture: any\n' > "$STAGE/debian/control"
SHLIBS=$(cd "$STAGE" && dpkg-shlibdeps -O "amlite/usr/bin/amlite" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
# The playback engine (QtWebEngine via PySide6) is Python, so list it explicitly.
PYDEPS="python3, python3-pyside6.qtcore, python3-pyside6.qtgui, python3-pyside6.qtwidgets, python3-pyside6.qtwebchannel, python3-pyside6.qtwebenginecore, python3-pyside6.qtwebenginewidgets"
SIZE=$(du -sk "$PKG" | cut -f1)
mkdir -p "$PKG/DEBIAN"
cat > "$PKG/DEBIAN/control" <<CTRL
Package: amlite
Version: $VERSION
Architecture: $ARCH
Maintainer: amlite developers <noreply@users.noreply.github.com>
Installed-Size: $SIZE
Depends: $SHLIBS, $PYDEPS
Recommends: python3-cryptography
Suggests: google-chrome-stable
Section: sound
Priority: optional
Homepage: https://github.com/aadi121205/amlite
Description: lightweight native Apple Music client (beta)
 amlite is a GTK4/libadwaita Apple Music client written in Rust. Playback runs
 in a small, windowless QtWebEngine engine (MusicKit JS + the system Widevine
 CDM, e.g. from Google Chrome), so there is no Electron and no visible browser.
 Features: library editing, playlists, artist pages, search, charts, radio,
 an editable queue, crossfade, synced and word-by-word lyrics, a full-screen
 Now Playing view, a mini player, MPRIS, Discord rich presence, Last.fm
 scrobbling and a local "Mix" autoplay recommender.
CTRL
cat > "$PKG/DEBIAN/postinst" <<'POST'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
  command -v update-desktop-database >/dev/null && update-desktop-database -q /usr/share/applications || true
  command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t /usr/share/icons/hicolor || true
fi
POST
cp "$PKG/DEBIAN/postinst" "$PKG/DEBIAN/postrm"; chmod 755 "$PKG/DEBIAN/postinst" "$PKG/DEBIAN/postrm"
mkdir -p dist
OUT="dist/amlite_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$PKG" "$OUT" >/dev/null
echo "built $OUT ($(du -h "$OUT" | cut -f1))"
