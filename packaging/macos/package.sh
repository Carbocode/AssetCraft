#!/usr/bin/env bash
set -euo pipefail

version=${1:?version required}
archive=${2:?portable archive required}
output=${3:?output directory required}
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

app="$work/image/AssetCraft.app"
mkdir -p "$output" "$work/staging" "$app/Contents/"{MacOS,Resources} "$work/AssetCraft.iconset"
tar -xzf "$archive" -C "$work/staging"
architecture=$(lipo -archs "$work/staging/assetcraft-desktop")
case "$architecture" in
    x86_64) platform=macos-x86_64 ;;
    arm64) platform=macos-aarch64 ;;
    *) echo "Unsupported package architecture: $architecture" >&2; exit 1 ;;
esac
install -m755 "$work/staging/assetcraft-desktop" "$app/Contents/MacOS/assetcraft-desktop"
for notice in LICENSE NOTICE ATTRIBUTION.md; do
    install -m644 "$work/staging/$notice" "$app/Contents/Resources/$notice"
done
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$repo/assets/icon.png" --out "$work/AssetCraft.iconset/icon_${size}x${size}.png" >/dev/null
    if (( size < 512 )); then
        double=$((size * 2))
        sips -z "$double" "$double" "$repo/assets/icon.png" --out "$work/AssetCraft.iconset/icon_${size}x${size}@2x.png" >/dev/null
    fi
done
iconutil -c icns "$work/AssetCraft.iconset" -o "$app/Contents/Resources/AssetCraft.icns"
/usr/libexec/PlistBuddy -c 'Add :CFBundleName string AssetCraft' \
    -c 'Add :CFBundleExecutable string assetcraft-desktop' \
    -c 'Add :CFBundleIdentifier string com.carbocode.assetcraft' \
    -c 'Add :CFBundleIconFile string AssetCraft.icns' \
    -c 'Add :CFBundlePackageType string APPL' \
    -c "Add :CFBundleShortVersionString string $version" \
    -c "Add :CFBundleVersion string $version" "$app/Contents/Info.plist"
codesign --force --sign - "$app"
ln -s /Applications "$work/image/Applications"
hdiutil create -ov -format UDZO -volname AssetCraft -srcfolder "$work/image" \
    "$output/assetcraft-$platform.dmg"
