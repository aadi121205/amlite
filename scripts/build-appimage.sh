#!/usr/bin/env bash
# Build a self-contained AppImage: dist/amlite-<version>-x86_64.AppImage
# It bundles GTK4, libadwaita, Python and PySide6 QtWebEngine from the build system; glibc,
# libstdc++, the GPU drivers and fonts come from the host. Widevine is not bundled.
# Run on Debian 13 (it has the oldest glibc with a new enough libadwaita), as root in a
# throwaway container: it installs nothing itself, see .github/workflows/release.yml for the
# packages it needs. appimagetool is downloaded unless APPIMAGETOOL points at one.
# Usage: scripts/build-appimage.sh            (builds the release binary first)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release
WORK=$(mktemp -d); trap 'rm -rf "$WORK"' EXIT
APP="$WORK/amlite.AppDir"
scripts/stage.sh "$APP"

# Everything these packages depend on, minus what must (or may as well) come from the host.
RUNTIME=(python3 python3-pyside6.qtcore python3-pyside6.qtgui python3-pyside6.qtwidgets
  python3-pyside6.qtwebchannel python3-pyside6.qtwebenginecore python3-pyside6.qtwebenginewidgets
  python3-cryptography qt6-wayland libgtk-4-1 libadwaita-1-0 libdbus-1-3 librsvg2-common
  adwaita-icon-theme hicolor-icon-theme gsettings-desktop-schemas dconf-gsettings-backend libnss3)
HOST='^(libc6|libc-bin|libgcc-s1|libstdc\+\+6|gcc-.*-base|zlib1g|libexpat1|libcom-err2|libgpg-error0)$'
HOST+='|^(libfontconfig1|fontconfig|fontconfig-config|fonts-.*|libfreetype6|libharfbuzz0b|libfribidi0|libthai0)$'
HOST+='|^(libx11-6|libx11-xcb1|libxcb1|libwayland-client0|libasound2.*|alsa-.*)$'
HOST+='|^(libgl1|libgl1-mesa-dri|libglx.*|libegl1|libegl-mesa0|libglvnd0|libglapi-mesa|mesa-.*|libgbm1|libdrm.*|libllvm.*|libclang.*)$'
HOST+='|^(debconf.*|dpkg|perl.*|coreutils|dash|bash|sed|grep|tar|systemd.*|libsystemd0|libudev1|udev|dbus.*|init-system-helpers)$'
declare -A seen=()
queue=("${RUNTIME[@]}")
while [ ${#queue[@]} -gt 0 ]; do
  p=${queue[0]}; queue=("${queue[@]:1}")
  [ -n "${seen[$p]:-}" ] && continue
  [[ $p =~ $HOST ]] && continue
  seen[$p]=1
  dpkg -s "$p" >/dev/null 2>&1 || continue      # virtual package or unused alternative
  while read -r d; do queue+=("$d"); done < <(
    dpkg-query -W -f='${Pre-Depends},${Depends}\n' "$p" | tr ',|' '\n\n' |
    sed 's/([^)]*)//g; s/:[a-z0-9]*//g; s/ //g; /^$/d')
done
for p in "${!seen[@]}"; do
  dpkg -L "$p" 2>/dev/null || true
done | grep -E '^(/usr)?/(bin|lib|share)/' |
  grep -vE '^/usr/share/(doc|man|info|lintian|locale|bug)/|\.(a|la|h|pyc)$' |
  sed 's|^/\(bin\|lib\)/|/usr/\1/|' | sort -u |
  while read -r f; do
    if [ -L "$f" ] || [ -f "$f" ]; then printf '%s\0' "${f#/}"; fi
  done | tar -C / --null -T - -cf - | tar -C "$APP" -xf -

# Absolute symlinks would point at the host: make them relative, following Debian's
# alternatives and copying any target that no package listed.
while IFS= read -r -d '' link; do
  target=$(readlink "$link")
  case $target in
    /etc/alternatives/*) target=$(readlink -f "$target") ;;
    /*) ;;
    *) continue ;;
  esac
  [ -e "$target" ] || continue
  [ -e "$APP$target" ] || { mkdir -p "$APP$(dirname "$target")"; cp -aL "$target" "$APP$target"; }
  ln -sfn "$(realpath -m --relative-to="$(dirname "$link")" "$APP$target")" "$link"
done < <(find "$APP" -type l -print0)

LIB="$APP/usr/lib/x86_64-linux-gnu"
glib-compile-schemas "$APP/usr/share/glib-2.0/schemas"
# Image loaders are listed by absolute path: AppRun fills in the mount point.
PIXBUF="$LIB/gdk-pixbuf-2.0/2.10.0"
"$(find /usr/lib -name gdk-pixbuf-query-loaders -type f | head -1)" "$PIXBUF"/loaders/*.so |
  sed "s|$APP|@APPDIR@|g" > "$PIXBUF/loaders.cache.in"

cp "$APP/usr/share/applications/amlite.desktop" "$APP/amlite.desktop"
cp "$APP/usr/share/icons/hicolor/scalable/apps/amlite.svg" "$APP/amlite.svg"
ln -s amlite.svg "$APP/.DirIcon"
cat > "$APP/AppRun" <<'RUN'
#!/bin/sh
APPDIR=${APPDIR:-$(dirname "$(readlink -f "$0")")}
L="$APPDIR/usr/lib/x86_64-linux-gnu"
export PATH="$APPDIR/usr/bin:$PATH"
export LD_LIBRARY_PATH="$L:$L/nss:$L/pulseaudio:$L/libproxy${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export XDG_DATA_DIRS="$APPDIR/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export GSETTINGS_SCHEMA_DIR="$APPDIR/usr/share/glib-2.0/schemas"
export GIO_MODULE_DIR="$L/gio/modules"
export QT_PLUGIN_PATH="$L/qt6/plugins"
export QTWEBENGINEPROCESS_PATH="$APPDIR/usr/lib/qt6/libexec/QtWebEngineProcess"
export QTWEBENGINE_RESOURCES_PATH="$APPDIR/usr/share/qt6/resources"
export QTWEBENGINE_LOCALES_PATH="$APPDIR/usr/share/qt6/translations/qtwebengine_locales"
cache="${XDG_RUNTIME_DIR:-/tmp}/amlite-pixbuf-$(id -u).cache"
sed "s|@APPDIR@|$APPDIR|g" "$L/gdk-pixbuf-2.0/2.10.0/loaders.cache.in" > "$cache" &&
  export GDK_PIXBUF_MODULE_FILE="$cache"
# Certificate bundle: distributions keep it in different places.
if [ -z "${SSL_CERT_FILE:-}" ]; then
  for c in /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt /etc/ssl/ca-bundle.pem; do
    [ -r "$c" ] && { export SSL_CERT_FILE="$c"; break; }
  done
fi
exec "$APPDIR/usr/bin/amlite" "$@"
RUN
chmod 755 "$APP/AppRun"

TOOL=${APPIMAGETOOL:-}
if [ -z "$TOOL" ]; then
  TOOL="$WORK/appimagetool"
  curl -fsSL -o "$TOOL" https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x "$TOOL"
fi
mkdir -p dist
OUT="dist/amlite-${VERSION}-x86_64.AppImage"
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$TOOL" --no-appstream "$APP" "$OUT"
echo "built $OUT ($(du -h "$OUT" | cut -f1))"
