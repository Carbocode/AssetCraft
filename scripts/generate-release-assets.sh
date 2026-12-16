#!/usr/bin/env bash
set -euo pipefail

# Generate all local release branding, gallery screenshots, and GitHub Pages assets
# for the current Cargo.toml version (or an explicit vMAJOR.MINOR.PATCH tag).
#
# Usage:
#   bash scripts/generate-release-assets.sh [vX.Y.Z] [--bin-dir <dir>] [--skip-capture]

repo_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
workspace_version=$(awk -F '"' '/^version = / { print $2; exit }' "$repo_dir/Cargo.toml")

tag=""
bin_dir=""
skip_capture=false

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin-dir)
      bin_dir=${2:?Missing directory after --bin-dir}
      shift 2
      ;;
    --skip-capture)
      skip_capture=true
      shift
      ;;
    -h|--help)
      sed -n '3,9p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    v*)
      tag=$1
      shift
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

if [[ -z "$tag" ]]; then
  tag="v$workspace_version"
fi

if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Expected a release tag in the form vMAJOR.MINOR.PATCH, got: $tag" >&2
  exit 1
fi

version="${tag#v}"
if [[ "$version" != "$workspace_version" ]]; then
  echo "Warning: tag $tag does not match Cargo.toml version $workspace_version" >&2
fi

mkdir -p "$repo_dir/target/branding" "$repo_dir/docs/screenshots" "$repo_dir/site/public/assets" "$repo_dir/site/src/data"

# 1. Branding (icon + 1280x640 GitHub social preview)
if command -v magick >/dev/null || command -v convert >/dev/null; then
  bash "$repo_dir/.github/scripts/render-branding.sh" "$tag" "$repo_dir/target/branding"
  cp "$repo_dir/target/branding/assetcraft-social-preview.png" "$repo_dir/site/public/assets/assetcraft-social-preview.png"
else
  echo "Warning: ImageMagick (magick/convert) not found; skipping social preview render." >&2
fi

cp "$repo_dir/assets/icon.png" "$repo_dir/site/public/assets/icon.png"

# 2. Gallery screenshots (docs/screenshots + site/public/assets)
gallery_files=(
  assetcraft-promo.png
  assetcraft-library.png
  assetcraft-3d.png
  assetcraft-media-and-fonts.png
)

if [[ "$skip_capture" == false ]]; then
  if [[ -z "$bin_dir" ]]; then
    echo "Building release binaries (assetcraft-cli, assetcraft-desktop)..."
    cargo build --release --locked --workspace --bins --manifest-path "$repo_dir/Cargo.toml"
    bin_dir="$repo_dir/target/release"
  fi
  if [[ ! -x "$bin_dir/assetcraft-cli" || ! -x "$bin_dir/assetcraft-desktop" ]]; then
    echo "Expected executable assetcraft-cli and assetcraft-desktop in $bin_dir" >&2
    exit 1
  fi
  tmp_gallery=$(mktemp -d)
  trap 'rm -rf -- "$tmp_gallery"' EXIT
  bash "$repo_dir/.github/scripts/gallery/session.sh" "$bin_dir" "$tag" "$tmp_gallery"
  for file in "${gallery_files[@]}"; do
    cp "$tmp_gallery/$file" "$repo_dir/docs/screenshots/$file"
    cp "$tmp_gallery/$file" "$repo_dir/site/public/assets/$file"
  done
else
  for file in "${gallery_files[@]}"; do
    if [[ -f "$repo_dir/docs/screenshots/$file" ]]; then
      cp "$repo_dir/docs/screenshots/$file" "$repo_dir/site/public/assets/$file"
    fi
  done
fi

# 3. Snapshot versioned docs if needed and stamp version references
python3 - "$repo_dir" "$version" "$tag" <<'PY'
import json
import re
import shutil
import sys
from pathlib import Path

repo = Path(sys.argv[1])
version = sys.argv[2]
tag = sys.argv[3]
base = f"https://github.com/Carbocode/AssetCraft/releases/download/{tag}"
docs_root = repo / "site" / "src" / "content" / "docs"
release_file = repo / "site" / "src" / "data" / "release.json"
previous_release = json.loads(release_file.read_text(encoding="utf-8")) if release_file.exists() else {}

release_data = {
    "version": version,
    "tag": tag,
    "releaseUrl": f"https://github.com/Carbocode/AssetCraft/releases/tag/{tag}",
    "downloads": {
        "linux": f"{base}/assetcraft-linux-x86_64.tar.gz",
        "macos": f"{base}/assetcraft-macos-aarch64.tar.gz",
        "windows": f"{base}/assetcraft-windows-x86_64.zip",
        "checksums": f"{base}/SHA256SUMS",
    },
}
# Earlier release snapshots keep the downloads they originally shipped.
existing_downloads = previous_release.get("downloads", {}) if previous_release.get("tag") == tag else {}
if not (docs_root / tag).exists() or "linuxArm64" in existing_downloads:
    release_data["downloads"].update({
        "linuxArm64": f"{base}/assetcraft-linux-aarch64.tar.gz",
        "macosX86_64": f"{base}/assetcraft-macos-x86_64.tar.gz",
        "windowsArm64": f"{base}/assetcraft-windows-aarch64.zip",
    })
release_file.write_text(json.dumps(release_data, indent=2) + "\n", encoding="utf-8")

versions_file = repo / "site" / "src" / "data" / "docs-versions.json"
if versions_file.is_file():
    versions_data = json.loads(versions_file.read_text(encoding="utf-8"))
    prev_latest = versions_data.get("latest", "")
    versions_list = list(versions_data.get("versions", []))
    target_dir = docs_root / tag
    source_dir = docs_root / "next" if (docs_root / "next").is_dir() else (docs_root / prev_latest if prev_latest else None)
    if not target_dir.exists() and source_dir is not None and source_dir.is_dir():
        shutil.copytree(source_dir, target_dir)
        for md in target_dir.rglob("*.md"):
            content = md.read_text(encoding="utf-8")
            content = re.sub(
                r'^version:\s*["\']?(?:next|v[0-9]+\.[0-9]+\.[0-9]+)["\']?$',
                f"version: {tag}",
                content,
                flags=re.M,
            )
            if source_dir.name == "next":
                content = content.replace("AssetCraft Next (Unreleased / main) Documentation", f"AssetCraft {tag} Documentation")
                content = content.replace("**AssetCraft (`main` / unreleased)**", f"**AssetCraft {tag}**")
                content = content.replace("/docs/next/", f"/docs/{tag}/")
                content = content.replace("https://github.com/Carbocode/AssetCraft/releases/latest", release_data["releaseUrl"])
            elif prev_latest:
                content = content.replace(prev_latest, tag)
            md.write_text(content, encoding="utf-8")
    if tag not in versions_list:
        if "next" in versions_list:
            versions_list.insert(versions_list.index("next") + 1, tag)
        else:
            versions_list.insert(0, tag)
    versions_data["latest"] = tag
    versions_data["versions"] = versions_list
    versions_file.write_text(json.dumps(versions_data, indent=2) + "\n", encoding="utf-8")

def replace_in_file(path: Path, patterns):
    if not path.is_file():
        return
    text = path.read_text(encoding="utf-8")
    updated = text
    for pattern, repl in patterns:
        updated = re.sub(pattern, repl, updated)
    if updated != text:
        path.write_text(updated, encoding="utf-8")

replace_in_file(
    repo / "README.md",
    [
        (r"These captures show AssetCraft v[0-9]+\.[0-9]+\.[0-9]+ on Linux",
         f"These captures show AssetCraft {tag} on Linux"),
        (r"such as `v[0-9]+\.[0-9]+\.[0-9]+`",
         f"such as `{tag}`"),
        (r"scripts/generate-release-assets\.sh v[0-9]+\.[0-9]+\.[0-9]+",
         f"scripts/generate-release-assets.sh {tag}"),
        (r"AssetCraft/docs/v[0-9]+\.[0-9]+\.[0-9]+/",
         f"AssetCraft/docs/{tag}/"),
        (r"Current Documentation \(`v[0-9]+\.[0-9]+\.[0-9]+`\)",
         f"Current Documentation (`{tag}`)"),
        (r"site/src/content/docs/v[0-9]+\.[0-9]+\.[0-9]+/",
         f"site/src/content/docs/{tag}/"),
    ],
)

replace_in_file(
    repo / "ATTRIBUTION.md",
    [
        (r"The README copies of the v[0-9]+\.[0-9]+\.[0-9]+ gallery",
         f"The README copies of the {tag} gallery"),
    ],
)
PY

echo "Release assets updated for $tag:"
echo "  - docs/screenshots/assetcraft-{promo,library,3d,media-and-fonts}.png"
echo "  - site/public/assets/ & site/src/data/release.json"
if [[ -f "$repo_dir/target/branding/assetcraft-social-preview.png" ]]; then
  echo "  - target/branding/assetcraft-social-preview.png (upload under GitHub Settings -> Social preview)"
fi
