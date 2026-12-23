#!/usr/bin/env bash
set -euo pipefail

version=${1:?version required}
archive=$(realpath "${2:?portable archive required}")
output=$(realpath -m "${3:?output directory required}")
architecture=$(uname -m)
case "$architecture" in
    x86_64)
        appimagetool_sha256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
        ;;
    aarch64)
        appimagetool_sha256="f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158"
        ;;
    *)
        echo "Unsupported AppImage architecture: $architecture" >&2
        exit 1
        ;;
esac

appimagetool_version="1.9.1"
source_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$source_dir/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

mkdir -p "$output" "$work/staging"
tar -xzf "$archive" -C "$work/staging"

appdir="$work/AssetCraft.AppDir"
mkdir -p "$appdir"

install -Dm755 "$work/staging/assetcraft-cli" "$appdir/usr/bin/assetcraft-cli"
install -Dm755 "$work/staging/assetcraft-desktop" "$appdir/usr/bin/assetcraft-desktop"
install -Dm644 "$source_dir/assetcraft.desktop" "$appdir/usr/share/applications/com.carbocode.assetcraft.desktop"
ln -s usr/share/applications/com.carbocode.assetcraft.desktop "$appdir/com.carbocode.assetcraft.desktop"

install -Dm644 "$repo/assets/icon.png" "$appdir/usr/share/icons/hicolor/512x512/apps/assetcraft.png"
ln -s usr/share/icons/hicolor/512x512/apps/assetcraft.png "$appdir/assetcraft.png"
ln -s assetcraft.png "$appdir/.DirIcon"

release_date=$(date -u +%Y-%m-%d)
metainfo_dest="$appdir/usr/share/metainfo/com.carbocode.assetcraft.metainfo.xml"
mkdir -p "$(dirname "$metainfo_dest")"
sed "s|<!-- RELEASE_PLACEHOLDER -->|<releases><release version=\"$version\" date=\"$release_date\" /></releases>|" \
    "$source_dir/com.carbocode.assetcraft.metainfo.xml" > "$metainfo_dest"

for notice in LICENSE NOTICE ATTRIBUTION.md; do
    install -Dm644 "$work/staging/$notice" "$appdir/usr/share/doc/assetcraft/$notice"
done

cat > "$appdir/AppRun" <<'APPRUN'
#!/bin/sh
set -eu
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="$HERE/usr/bin${PATH:+:$PATH}"
export XDG_DATA_DIRS="$HERE/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
case "$(basename "${ARGV0:-$0}")" in
    assetcraft-cli*)
        exec "$HERE/usr/bin/assetcraft-cli" "$@"
        ;;
esac
if [ "${1:-}" = "--cli" ]; then
    shift
    exec "$HERE/usr/bin/assetcraft-cli" "$@"
fi
exec "$HERE/usr/bin/assetcraft-desktop" "$@"
APPRUN
chmod 755 "$appdir/AppRun"

if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$appdir/com.carbocode.assetcraft.desktop"
fi
if command -v appstreamcli >/dev/null 2>&1; then
    appstreamcli validate --no-net "$metainfo_dest"
fi

if [[ -n "${APPIMAGETOOL:-}" ]]; then
    appimagetool_bin="$APPIMAGETOOL"
elif command -v appimagetool >/dev/null 2>&1; then
    appimagetool_bin=$(command -v appimagetool)
else
    appimagetool_bin="$work/appimagetool-$architecture.AppImage"
    appimagetool_url="https://github.com/AppImage/appimagetool/releases/download/${appimagetool_version}/appimagetool-${architecture}.AppImage"
    curl -fsSL "$appimagetool_url" -o "$appimagetool_bin"
    printf '%s  %s\n' "$appimagetool_sha256" "$appimagetool_bin" | sha256sum -c -
    chmod +x "$appimagetool_bin"
fi

appimage_path="$output/assetcraft-linux-$architecture.AppImage"
ARCH="$architecture" APPIMAGE_EXTRACT_AND_RUN=1 "$appimagetool_bin" --no-appstream "$appdir" "$appimage_path"
chmod +x "$appimage_path"
