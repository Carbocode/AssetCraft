#!/usr/bin/env bash
set -euo pipefail

tag=${1:?Supply the release tag}
output_dir=${2:?Supply the output directory}
if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Expected a release tag in the form vMAJOR.MINOR.PATCH" >&2
  exit 1
fi

repo_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
if command -v magick >/dev/null; then
  image_tool=magick
else
  image_tool=convert
fi

font=$(fc-match --format '%{file}' 'Open Sans:style=Bold')
if [[ ! -f "$font" || "$(fc-match --format '%{family}' 'Open Sans:style=Bold')" != 'Open Sans' ]]; then
  echo "Install Open Sans before rendering the release branding" >&2
  exit 1
fi

mkdir -p "$output_dir"
icon="$output_dir/assetcraft-icon.png"
preview="$output_dir/assetcraft-social-preview.png"
"$image_tool" "$repo_dir/assets/icon.png" -strip "PNG32:$icon"
"$image_tool" -size 1280x640 'canvas:#101b2a' \
  \( "$icon" -resize 344x344 \) -gravity west -geometry +114+0 -composite \
  -gravity northwest -font "$font" -fill '#f9fafb' -pointsize 90 -annotate +488+202 'AssetCraft' \
  -fill '#8fdbff' -pointsize 46 -annotate +493+322 "$tag" \
  -strip "PNG24:$preview"

if [[ $(wc -c < "$preview") -ge 1000000 ]]; then
  echo "GitHub social previews must be smaller than 1 MB" >&2
  exit 1
fi
