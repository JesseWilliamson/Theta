#!/usr/bin/env bash
# Builds a drag-to-Applications DMG and portable ZIP (macOS only).
#   packaging/macos/bundle.sh <theta-binary> <version> <arch> <out-dir>
set -euo pipefail
bin=$1 version=$2 arch=$3 out=$4
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/image"
app="$stage/image/Theta.app"

mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/theta"
chmod +x "$app/Contents/MacOS/theta"
# CFBundleShortVersionString / CFBundleVersion must be numeric (1-3 dot-separated integers):
# 0.1.0-alpha.1 -> 0.1.0. The full string stays in the zip name and in the plist's
# ThetaVersion key.
numeric=${version%%-*}
sed -e "s/@VERSION@/$numeric/g" -e "s/@FULL_VERSION@/$version/g" "$here/Info.plist.in" > "$app/Contents/Info.plist"

# .icns from the 1024px master (itself rendered from icons/theta.svg by icons/build.sh).
set_dir="$stage/Theta.iconset"
mkdir -p "$set_dir"
src="$root/packaging/icons/theta-macos-1024.png"
for s in 16 32 128 256 512; do
  sips -z $s $s "$src" --out "$set_dir/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) "$src" --out "$set_dir/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o "$app/Contents/Resources/Theta.icns"

cp "$root/README.md" "$app/Contents/Resources/README.md"

for doc in LICENSE; do cp "$root/$doc" "$app/Contents/Resources/"; done
cp "$root/docs/THIRD_PARTY.md" "$root/crates/theta-ui/NOTICE" "$app/Contents/Resources/"

# A release maintainer can provide a Developer ID identity already installed in their keychain.
# No secret is needed for development builds; those retain an ad-hoc signature.
if [ -n "${THETA_MACOS_SIGN_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --sign "$THETA_MACOS_SIGN_IDENTITY" "$app"
else
  codesign --force --sign - "$app"
fi
codesign --verify --deep --strict "$app"

ln -s /Applications "$stage/image/Applications"
dmg="$out/Theta-$version-macos-$arch.dmg"
hdiutil create -ov -volname Theta -srcfolder "$stage/image" -format UDZO "$dmg"
if [ -n "${THETA_MACOS_SIGN_IDENTITY:-}" ]; then
  codesign --force --timestamp --sign "$THETA_MACOS_SIGN_IDENTITY" "$dmg"
fi
if [ -n "${THETA_MACOS_NOTARY_PROFILE:-}" ]; then
  : "${THETA_MACOS_SIGN_IDENTITY:?Notarization requires a Developer ID identity}"
  xcrun notarytool submit "$dmg" --keychain-profile "$THETA_MACOS_NOTARY_PROFILE" --wait
  xcrun stapler staple "$dmg"
  xcrun stapler validate "$dmg"
  # Notarize the app separately so the portable ZIP isn't dependent on the DMG's ticket.
  notary_zip="$stage/Theta-notary.zip"
  ditto -c -k --sequesterRsrc --keepParent "$app" "$notary_zip"
  xcrun notarytool submit "$notary_zip" --keychain-profile "$THETA_MACOS_NOTARY_PROFILE" --wait
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
fi
hdiutil verify "$dmg"

zip="$out/Theta-$version-macos-$arch.zip"
rm -f "$zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"
echo "$dmg"
echo "$zip"
