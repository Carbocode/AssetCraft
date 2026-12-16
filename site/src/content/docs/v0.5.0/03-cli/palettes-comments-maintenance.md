---
title: CLI Palettes, Provenance, Comments & Maintenance
description: Export OkLab color palettes, inspect C2PA/AI provenance, manage per-asset licenses and point comments from scripts, and compact Managed libraries.
section: CLI
order: 11
version: v0.5.0
---

# CLI Palettes, Provenance, Comments & Maintenance

## Palette Inspection & Export (`colors`)

Print or export an asset's extracted OkLab dominant color palette:

```sh
assetcraft-cli colors ./studio.sqlite <asset-uuid>
assetcraft-cli colors ./studio.sqlite <asset-uuid> --format gpl --output palette.gpl
assetcraft-cli colors ./studio.sqlite <asset-uuid> --format css --output colors.css
assetcraft-cli colors ./studio.sqlite <asset-uuid> --format tailwind --output theme.css
assetcraft-cli colors ./studio.sqlite <asset-uuid> --format json --output swatches.json
```

**Supported `--format` values:**
- `table` *(default)* — human-readable table printed to stdout.
- `gpl` — GIMP Palette (`.gpl`).
- `css` — CSS custom properties (`:root { --color-1: ... }`).
- `tailwind` — Tailwind CSS v4 `@theme` block.
- `json` — Craft Swatches JSON v1.

When `--output <file>` is supplied, AssetCraft writes the output atomically.

## Provenance & Per-Asset Licensing (`provenance`, `set-license`)

Inspect extracted C2PA Content Credentials, AI generation metadata (generator, model, prompt, seed, steps, CFG, sampler), and stored license/rights fields for an asset (strictly read-only):

```sh
assetcraft-cli provenance ./studio.sqlite <asset-uuid>
```

Update per-asset license and rights metadata on Linked or Managed libraries:

```sh
assetcraft-cli set-license ./studio.sqlite <asset-uuid> \
  --license "CC-BY-4.0" \
  --author "Jane Doe" \
  --url "https://creativecommons.org/licenses/by/4.0/" \
  --notes "Attribution required in credits" \
  --commercial true
```

**Options for `set-license`:**
- `--license <id>` — license identifier (e.g., `CC0-1.0`, `CC-BY-4.0`, `MIT`, `Apache-2.0`, `Commercial`, `Proprietary`, or empty to clear).
- `--author <text>` — author or creator attribution string.
- `--url <url>` — URL to the license text or attribution source.
- `--notes <text>` — usage restrictions or rights notes.
- `--commercial true|false|clear` — set or clear the commercial-use flag.

## Point & Timed Comments

Manage pinned image point comments with normalized coordinates `relative-x` and `relative-y` in `[0.0, 1.0]` starting from the top-left corner, or timestamped video/audio comments with `--at <seconds>`:

```sh
assetcraft-cli comment-add ./studio.sqlite <asset-uuid> 0.42 0.35 "Tighten kerning here"
assetcraft-cli comment-add ./studio.sqlite <video-uuid> --at 14.5 "Tighten this cut"
assetcraft-cli comment-add ./studio.sqlite <video-uuid> 0.5 0.5 "Check lighting" --at 72.0
assetcraft-cli comments ./studio.sqlite <asset-uuid>
assetcraft-cli comment-edit ./studio.sqlite <asset-uuid> <comment-id> "Kerning approved"
assetcraft-cli comment-move ./studio.sqlite <asset-uuid> <comment-id> 0.48 0.32
assetcraft-cli comment-delete ./studio.sqlite <asset-uuid> <comment-id>
```

When a comment has a timestamp, `comments` lists timed comments ordered chronologically (`MM:SS` or `HH:MM:SS`) ahead of untimed comments. Use the numeric `<comment-id>` returned by `comments` for `comment-edit`, `comment-move`, and `comment-delete`.

## Compacting Managed Libraries (`compact-managed`)

Migrate verified legacy copies to Format 2 content-addressed storage (`content/sha256/`) and garbage-collect unreferenced blobs inside a Managed `.assetcraft` package:

```sh
assetcraft-cli compact-managed ./Studio.assetcraft/catalog.sqlite
```

Outputs the count of removed duplicate copies and reclaimed bytes, reporting any modified or unverified files as warnings without deleting them.

## Third-Party Extensions (`ext-*`)

Discover, enable/disable, and run third-party extensions (both **Actions** and **Sources**) from the command line. Set `ASSETCRAFT_EXTENSIONS_DIR` to override the default extensions directory:

```sh
assetcraft-cli ext-list
assetcraft-cli ext-enable com.assetcraft.starter-kit
assetcraft-cli ext-disable com.assetcraft.starter-kit

# Run an extension Action on selected assets (Linked saves produced files alongside originals unless --output-dir is set; Managed imports directly)
assetcraft-cli ext-run ./studio.sqlite com.assetcraft.starter-kit:auto_tag_format --asset <asset-uuid> --option extra_tag=reviewed
assetcraft-cli ext-run ./studio.sqlite com.assetcraft.starter-kit:create_svg_card --asset <asset-uuid> --option accent=#10b981

# Search and import from an extension Source (--dest is required for Linked libraries; optional for Managed)
assetcraft-cli ext-search com.assetcraft.starter-kit:starter_svgs grid --limit 10
assetcraft-cli ext-import ./studio.sqlite com.assetcraft.starter-kit:starter_svgs grid-4x4 --variant dark --dest ./downloads
```
