#!/usr/bin/env bash
# Clean-room build in throwaway podman containers: builds every package from a fresh copy of
# the committed tree, checks that each installs with its package manager and that the engine
# starts (mock mode), copies the results to dist/ and removes the containers.
#   scripts/container-build.sh                  all: deb (+ tarball), rpm, arch
#   scripts/container-build.sh rpm arch         only these
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGETS=("$@"); [ ${#TARGETS[@]} -gt 0 ] || TARGETS=(deb rpm arch)
WORK=$(mktemp -d); NAME="amlite-build-$$"
cleanup() { podman rm -f "$NAME" >/dev/null 2>&1 || true; podman unshare rm -rf "$WORK" 2>/dev/null || rm -rf "$WORK"; }
trap cleanup EXIT

# Run in the container after installing the package: libraries resolve, the engine's Python
# modules import and the installed engine answers.
CHECK='
  amlite --version
  if ldd /usr/bin/amlite | grep "not found"; then exit 1; fi
  python3 -c "import PySide6.QtWebEngineCore, PySide6.QtWebEngineWidgets, PySide6.QtWebChannel; print(\"engine deps ok\")"
  (sleep 3; echo) | timeout 30 python3 -I /usr/share/amlite/engine/engine.py --mock | grep -m1 "\"ready\""
'
mkdir -p "$ROOT/dist"
for t in "${TARGETS[@]}"; do
  rm -rf "$WORK/src"; mkdir -p "$WORK/src/dist"
  git -C "$ROOT" archive --format=tar HEAD | tar -x -C "$WORK/src"   # committed files only
  case $t in
    deb) image=${DEB_IMAGE:-docker.io/library/ubuntu:26.04}; script='
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq
      apt-get install -y -qq --no-install-recommends cargo rustc libgtk-4-dev libadwaita-1-dev \
          blueprint-compiler libdbus-1-dev pkg-config dpkg-dev binutils ca-certificates file >/dev/null
      scripts/build-deb.sh
      scripts/build-tarball.sh
      apt-get install -y -qq ./dist/amlite_*.deb >/dev/null
      dpkg -s amlite | sed -n "/^Version/p;/^Depends/p"
      mkdir /t && tar -C /t -xzf dist/amlite-*.tar.gz && PREFIX=/opt/amlite /t/amlite-*/install.sh
      if ldd /opt/amlite/bin/amlite | grep "not found"; then exit 1; fi
      test -f /opt/amlite/share/amlite/engine/engine.py' ;;
    rpm) image=${RPM_IMAGE:-registry.fedoraproject.org/fedora:latest}; script='
      dnf -y -q install cargo rust gtk4-devel libadwaita-devel blueprint-compiler dbus-devel \
          pkgconf-pkg-config rpm-build binutils gzip >/dev/null
      scripts/build-rpm.sh
      dnf -y -q install ./dist/amlite-*.rpm >/dev/null
      rpm -q amlite; rpm -qR amlite | grep -E "gtk|adwaita|python|qt6"' ;;
    arch) image=${ARCH_IMAGE:-docker.io/library/archlinux:latest}; script='
      pacman -Syu --noconfirm --needed base-devel rust gtk4 libadwaita blueprint-compiler dbus >/dev/null
      useradd -m build && chown -R build /src
      su build -c "cd /src && scripts/build-arch.sh"
      pacman -U --noconfirm dist/amlite-*.pkg.tar.zst >/dev/null
      pacman -Q amlite
      chown -R root /src' ;;
    *) echo "unknown target $t (deb, rpm, arch)" >&2; exit 2 ;;
  esac
  podman run --name "$NAME" -v "$WORK/src:/src:Z" -w /src "$image" bash -euc "$script
$CHECK
echo CONTAINER-BUILD-OK $t"
  podman rm -f "$NAME" >/dev/null
  cp -v "$WORK"/src/dist/* "$ROOT/dist/"
done
