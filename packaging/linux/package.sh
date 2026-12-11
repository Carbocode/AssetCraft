#!/usr/bin/env bash
set -euo pipefail

version=${1:?version required}
archive=$(realpath "${2:?portable archive required}")
output=$(realpath -m "${3:?output directory required}")
architecture=$(uname -m)
case "$architecture" in
    x86_64) deb_architecture=amd64 ;;
    aarch64) deb_architecture=arm64 ;;
    *) echo "Unsupported package architecture: $architecture" >&2; exit 1 ;;
esac
source_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$source_dir/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

mkdir -p "$output" "$work/staging"
tar -xzf "$archive" -C "$work/staging"
payload="$work/payload"
install -Dm755 "$work/staging/assetcraft-cli" "$payload/usr/bin/assetcraft-cli"
install -Dm755 "$work/staging/assetcraft-desktop" "$payload/usr/bin/assetcraft-desktop"
install -Dm644 "$source_dir/assetcraft.desktop" "$payload/usr/share/applications/assetcraft.desktop"
install -Dm644 "$repo/assets/icon.png" "$payload/usr/share/icons/hicolor/512x512/apps/assetcraft.png"
for notice in LICENSE NOTICE ATTRIBUTION.md; do
    install -Dm644 "$work/staging/$notice" "$payload/usr/share/doc/assetcraft/$notice"
done

mkdir -p "$payload/DEBIAN"
cat > "$payload/DEBIAN/control" <<CONTROL
Package: assetcraft
Version: $version
Architecture: $deb_architecture
Maintainer: AssetCraft contributors <https://github.com/Carbocode/AssetCraft>
Depends: libc6 (>= 2.39), libgcc-s1, libasound2t64, libpipewire-0.3-0t64, libvulkan1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-6, libxcursor1, libxi6, libxrandr2, libglib2.0-bin, coreutils (>= 9.4)
Description: Organize and preview creative assets
 AssetCraft desktop app and command-line tools for managing creative assets.
CONTROL
cp "$payload/usr/share/doc/assetcraft/LICENSE" "$payload/usr/share/doc/assetcraft/copyright"
dpkg-deb --root-owner-group --build "$payload" "$output/assetcraft-linux-$architecture.deb"
rm -r "$payload/DEBIAN"
rm "$payload/usr/share/doc/assetcraft/copyright"

rpmbuild -bb "$source_dir/assetcraft.spec" --target "$architecture" \
    --define "_topdir $work/rpmbuild" \
    --define "assetcraft_version $version" \
    --define "assetcraft_payload $payload"
mv "$work/rpmbuild/RPMS/$architecture/assetcraft-$version-1.$architecture.rpm" "$output/assetcraft-linux-$architecture.rpm"
