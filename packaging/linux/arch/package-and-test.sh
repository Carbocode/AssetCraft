#!/usr/bin/env bash
# Run as root inside a disposable Arch Linux base-devel container.
set -euo pipefail

version=${1:?version required}
archive=${2:?portable archive required}
output=${3:?output directory required}
source_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$source_dir/../../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

pacman -Syu --noconfirm --needed desktop-file-utils
useradd --no-create-home --home-dir "$work" package-builder
install -m644 "$source_dir/PKGBUILD" "$work/PKGBUILD"
install -m644 "$archive" "$work/assetcraft-linux-x86_64.tar.gz"
install -m644 "$source_dir/../assetcraft.desktop" "$work/assetcraft.desktop"
install -m644 "$repo/assets/icon.png" "$work/assetcraft.png"
chown -R package-builder "$work"
cd "$work"
runuser -u package-builder -- env ASSETCRAFT_VERSION="$version" makepkg --nodeps --noconfirm
package="$work/assetcraft-$version-1-x86_64.pkg.tar.zst"

# Resolve the local package's dependencies from the official repositories.
pacman -U --noconfirm "$package"
assetcraft-cli --help
test -x /usr/bin/assetcraft-desktop
desktop-file-validate /usr/share/applications/assetcraft.desktop
pacman -U --noconfirm "$package"
assetcraft-cli --help
pacman -R --noconfirm assetcraft
test ! -e /usr/bin/assetcraft-desktop
test ! -e /usr/bin/assetcraft-cli
test ! -e /usr/share/applications/assetcraft.desktop

install -Dm644 "$package" "$output/${package##*/}"
