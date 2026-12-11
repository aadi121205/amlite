#!/usr/bin/env bash
# Build a portable binary release: dist/amlite-<version>-<arch>-linux.tar.gz
# Layout: bin/amlite, share/man/man1/amlite.1, share/amlite/engine/engine.py, desktop file, icon, install.sh.
# The binary finds the engine at ../share/amlite/engine/engine.py, so the tree can be
# installed under any prefix (default ~/.local) or run in place.
# Usage: scripts/build-tarball.sh   (builds the release binary first)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(uname -m)
NAME="amlite-${VERSION}-${ARCH}-linux"
cargo build --release
STAGE=$(mktemp -d); trap 'rm -rf "$STAGE"' EXIT
D="$STAGE/$NAME"
install -Dm755 target/release/amlite        "$D/bin/amlite"
strip --strip-unneeded "$D/bin/amlite"
install -Dm644 engine/engine.py             "$D/share/amlite/engine/engine.py"
install -Dm644 data/amlite.desktop          "$D/share/applications/amlite.desktop"
install -Dm644 data/icons/amlite.svg        "$D/share/icons/hicolor/scalable/apps/amlite.svg"
install -Dm644 data/amlite.1             "$D/share/man/man1/amlite.1"
install -Dm644 README.md LICENSE            -t "$D/"
cat > "$D/install.sh" <<'INST'
#!/usr/bin/env bash
# Install amlite into PREFIX (default ~/.local; use PREFIX=/usr/local with sudo for
# a system-wide install).   ./install.sh            install
#                           ./install.sh --uninstall remove
# Runtime needs: GTK4 >= 4.18, libadwaita >= 1.7, python3 with PySide6 QtWebEngine
# (Debian/Ubuntu: python3-pyside6.qtwebenginewidgets python3-pyside6.qtwebchannel),
# and a Widevine CDM (e.g. Google Chrome).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
FILES=(bin/amlite share/amlite/engine/engine.py share/applications/amlite.desktop
       share/icons/hicolor/scalable/apps/amlite.svg share/man/man1/amlite.1)
if [ "${1:-}" = --uninstall ]; then
  for f in "${FILES[@]}"; do rm -f "$PREFIX/$f"; done
  rmdir "$PREFIX/share/amlite/engine" "$PREFIX/share/amlite" 2>/dev/null || true
  echo "amlite removed from $PREFIX"; exit 0
fi
for f in "${FILES[@]}"; do install -Dm"$([ "$f" = bin/amlite ] && echo 755 || echo 644)" "$HERE/$f" "$PREFIX/$f"; done
sed -i "s|^Exec=amlite|Exec=$PREFIX/bin/amlite|" "$PREFIX/share/applications/amlite.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database -q "$PREFIX/share/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$PREFIX/share/icons/hicolor" || true
echo "amlite installed to $PREFIX (binary: $PREFIX/bin/amlite)"
INST
chmod 755 "$D/install.sh"
mkdir -p dist
OUT="dist/$NAME.tar.gz"
tar -C "$STAGE" --owner=0 --group=0 -czf "$OUT" "$NAME"
echo "built $OUT ($(du -h "$OUT" | cut -f1))"
