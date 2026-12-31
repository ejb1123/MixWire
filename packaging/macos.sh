#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
contents="$work/disk/MixWire.app/Contents"
icons="$work/MixWire.iconset"
mkdir -p "$contents/MacOS" "$contents/Resources" "$icons" target/dist
lipo -create target/{aarch64,x86_64}-apple-darwin/release/mixwire -output "$contents/MacOS/mixwire"
lipo "$contents/MacOS/mixwire" -verify_arch arm64 x86_64
for n in 16 32 128 256 512; do
  for scale in 1 2; do
    px=$((n*scale))
    suffix=""
    if [[ $scale == 2 ]]; then suffix="@2x"; fi
    png="packaging/icons/$px.png"
    if [[ ! -f "$png" ]]; then png=packaging/icons/256.png; fi
    sips -z "$px" "$px" "$png" --out "$icons/icon_${n}x${n}$suffix.png" >/dev/null
  done
done
iconutil -c icns "$icons" -o "$contents/Resources/MixWire.icns"
version=$(awk -F'"' '/^version = /{print $2;exit}' Cargo.toml)
sed "s/@VERSION@/$version/g" packaging/Info.plist >"$contents/Info.plist"
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$work/disk/MixWire.app"
codesign --verify --strict "$work/disk/MixWire.app"
ln -s /Applications "$work/disk/Applications"
hdiutil create -ov -volname MixWire -srcfolder "$work/disk" -format UDZO target/dist/MixWire-macos-universal.dmg
hdiutil verify target/dist/MixWire-macos-universal.dmg
