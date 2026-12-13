#!/usr/bin/env bash
# Build the distro-managed install alongside the portable formats.
set -euo pipefail
bin=$1 version=$2 out=$3
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || { echo 'Invalid release version' >&2; exit 2; }
# Debian's '~' sorts alpha/rc builds before a stable release of the same version.
deb_version=${version/-/\~}
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
install -d "$stage/DEBIAN" "$stage/usr/bin" "$stage/usr/share/applications" \
    "$stage/usr/share/icons/hicolor" "$stage/usr/share/doc/theta"
install -m755 "$bin" "$stage/usr/bin/theta"
install -m644 "$here/theta.desktop" "$stage/usr/share/applications/theta.desktop"
cp -r "$root/packaging/icons/hicolor/." "$stage/usr/share/icons/hicolor/"
install -m644 "$root/LICENSE" "$stage/usr/share/doc/theta/copyright"
install -m644 "$root/docs/THIRD_PARTY.md" "$root/crates/theta-ui/NOTICE" "$stage/usr/share/doc/theta/"
cat > "$stage/DEBIAN/control" <<CONTROL
Package: theta
Version: $deb_version
Section: devel
Priority: optional
Architecture: amd64
Maintainer: Jesse Williamson
Depends: libc6 (>= 2.35), libgcc-s1, libstdc++6, libfontconfig1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libxcb1, libvulkan1, libegl1
Recommends: mesa-vulkan-drivers, libegl-mesa0, libgl1-mesa-dri
Homepage: https://github.com/JesseWilliamson/Theta
Description: Keyboard-first database IDE with a SQL editor and map view
CONTROL
mkdir -p "$out"
dpkg-deb --root-owner-group --build "$stage" "$out/theta-$version-linux-amd64.deb"
