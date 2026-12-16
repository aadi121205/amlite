#!/usr/bin/env bash
# Build a Fedora package: dist/amlite-<version>-1.fc<N>.x86_64.rpm  (run on Fedora >= 42)
# Usage: scripts/build-rpm.sh            (builds the release binary first)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
VERSION=${VERSION/-/\~}   # a pre-release sorts before the final
cargo build --release
TOP=$(mktemp -d); trap 'rm -rf "$TOP"' EXIT
# Library dependencies are found by rpmbuild from the binary; the Python engine's are listed.
cat > "$TOP/amlite.spec" <<SPEC
%global debug_package %{nil}
Name:     amlite
Version:  $VERSION
Release:  1%{?dist}
Summary:  Lightweight native Apple Music client (beta)
License:  GPL-3.0-or-later
URL:      https://github.com/aadi121205/amlite
Requires: python3, python3-pyside6, qt6-qtwebengine, qt6-qtwebchannel
Recommends: python3-cryptography

%description
A GTK4/libadwaita Apple Music client written in Rust. Playback runs in a small,
windowless QtWebEngine engine (MusicKit JS and the system Widevine CDM, for
example from Google Chrome).

%install
$ROOT/scripts/stage.sh %{buildroot}

%files
%license /usr/share/licenses/amlite/LICENSE
%doc /usr/share/doc/amlite
/usr/bin/amlite
/usr/share/amlite
/usr/share/applications/amlite.desktop
/usr/share/icons/hicolor/scalable/apps/amlite.svg
/usr/share/man/man1/amlite.1.gz
SPEC
rpmbuild -bb --define "_topdir $TOP" "$TOP/amlite.spec" >/dev/null
mkdir -p dist
cp -v "$TOP"/RPMS/x86_64/*.rpm dist/
