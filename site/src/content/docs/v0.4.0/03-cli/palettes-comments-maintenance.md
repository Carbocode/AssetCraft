---
title: CLI Palettes, Point Comments & Maintenance
description: Export OkLab color palettes in 4 formats, manage pinned point comments from scripts, and compact Managed libraries.
section: CLI
order: 11
version: v0.4.0
---

# CLI Palettes, Point Comments & Maintenance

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

## Point Comments

Manage pinned image point comments with normalized coordinates `relative-x` and `relative-y` in `[0.0, 1.0]` starting from the top-left corner:

```sh
assetcraft-cli comment-add ./studio.sqlite <asset-uuid> 0.42 0.35 "Tighten kerning here"
assetcraft-cli comments ./studio.sqlite <asset-uuid>
assetcraft-cli comment-edit ./studio.sqlite <asset-uuid> <comment-id> "Kerning approved"
assetcraft-cli comment-move ./studio.sqlite <asset-uuid> <comment-id> 0.48 0.32
assetcraft-cli comment-delete ./studio.sqlite <asset-uuid> <comment-id>
```

Use the numeric `<comment-id>` returned by `comments` for `comment-edit`, `comment-move`, and `comment-delete`.

## Compacting Managed Libraries (`compact-managed`)

Migrate verified legacy copies to Format 2 content-addressed storage (`content/sha256/`) and garbage-collect unreferenced blobs inside a Managed `.assetcraft` package:

```sh
assetcraft-cli compact-managed ./Studio.assetcraft/catalog.sqlite
```

Outputs the count of removed duplicate copies and reclaimed bytes, reporting any modified or unverified files as warnings without deleting them.
