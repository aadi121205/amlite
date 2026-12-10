#!/usr/bin/env bash
# Clean-room build in a throwaway podman container (Ubuntu 26.04 by default):
# builds the .deb and the binary tarball from a fresh copy of the tree, checks that
# the .deb installs with apt and the tarball's binary links, copies both to dist/,
# then removes the container and its build tree.
#   scripts/container-build.sh                 IMAGE=docker.io/library/ubuntu:26.04
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
IMAGE="${IMAGE:-docker.io/library/ubuntu:26.04}"
WORK=$(mktemp -d); NAME="amlite-build-$$"
cleanup() { podman rm -f "$NAME" >/dev/null 2>&1 || true; rm -rf "$WORK"; }
trap cleanup EXIT
git -C "$ROOT" archive --format=tar HEAD | tar -x -C "$WORK"   # committed files only
mkdir -p "$WORK/dist"
podman run --name "$NAME" -v "$WORK:/src:Z" -w /src "$IMAGE" bash -euxc '
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends cargo rustc libgtk-4-dev libadwaita-1-dev \
      blueprint-compiler libdbus-1-dev pkg-config dpkg-dev binutils ca-certificates file >/dev/null
  scripts/build-deb.sh
  scripts/build-tarball.sh
  # Install check: apt must resolve every runtime dependency in a clean system.
  apt-get install -y -qq ./dist/amlite_*.deb >/dev/null
  dpkg -s amlite | sed -n "/^Version/p;/^Depends/p"
  ldd /usr/bin/amlite | grep "not found" && exit 1 || true
  python3 -c "import PySide6.QtWebEngineCore, PySide6.QtWebEngineWidgets, PySide6.QtWebChannel; print(\"engine deps ok\")"
  # Tarball check: extracts, installs to a prefix, binary resolves all libs.
  mkdir /t && tar -C /t -xzf dist/amlite-*.tar.gz && PREFIX=/opt/amlite /t/amlite-*/install.sh
  ldd /opt/amlite/bin/amlite | grep "not found" && exit 1 || true
  test -f /opt/amlite/share/amlite/engine/engine.py
  echo CONTAINER-BUILD-OK
'
mkdir -p "$ROOT/dist"
cp -v "$WORK"/dist/* "$ROOT/dist/"
