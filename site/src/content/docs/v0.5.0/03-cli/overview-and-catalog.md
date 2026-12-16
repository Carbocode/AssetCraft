---
title: CLI Overview & Catalog Management
description: Use assetcraft-cli to create libraries, import assets, reconcile changes, index metadata, and search catalogs from the terminal or scripts.
section: CLI
order: 9
version: v0.5.0
---

# CLI Overview & Catalog Management

`assetcraft-cli` shares the exact same `assetcraft-core` library (`#![forbid(unsafe_code)]`) and SQLite catalog format as `assetcraft-desktop`. Every command works identically on both **Linked** (`.sqlite` file) and **Managed** (`.assetcraft` package or its `catalog.sqlite`) libraries.

Run `assetcraft-cli --help` at any time to print the complete usage summary.

## Read-Only vs Write Behavior

- Read-only commands (`find`, `comments`, `colors`, `provenance`, `duplicates`, `smart-folders`, `watch-list`) never mutate your catalog on disk; for older schema versions, they migrate a temporary in-memory snapshot.
- Semantic query commands (`similar`, `suggest-tags`) and write commands open the catalog with serialized SQLite locking (committing any pending schema migration if opening an older catalog) and close connections cleanly before exiting.

## Creating a Library (`create`)

Create a new catalog at an unused destination path:

```sh
assetcraft-cli create ./studio.sqlite "Studio References"
```

Outputs a tab-separated line with the new library UUID and name:

```text
created	<library-uuid>	"Studio References"
```

## Importing Files (`add`)

Add one or more files to an existing catalog:

```sh
assetcraft-cli add ./studio.sqlite ./logo.png ./hero.jpg ./model.glb
```

- Uses the same content-sniffing format identification as the desktop app.
- Accepts UTF-8 text files and UTF-16 text files with a byte order mark under supported text filenames. The catalog format ID for plain-text assets is `text`.
- Reports each file individually as `added`, `existing`, or rejected on `stderr` while retaining all successful imports.
- Exits with a non-zero code if any file in the batch was rejected.

## Importing from Eagle (`import-eagle`)

Non-destructively import an Eagle 1.x–4.x `.library` folder or `.eaglepack` archive into a Linked or Managed catalog, preserving nested folders, tags, tag groups, ratings, notes, source URLs, point comments, Trash state, and compatible Smart Folders:

```sh
assetcraft-cli import-eagle ./studio.sqlite /path/to/MyAssets.library
assetcraft-cli import-eagle ./studio.sqlite /path/to/Pack.eaglepack --extract-dir ./extracted-pack
assetcraft-cli import-eagle ./Studio.assetcraft/catalog.sqlite /path/to/Pack.eaglepack --skip-trashed --no-smart-folders
```

**Options:**
- `--extract-dir <dir>` — destination folder where `.eaglepack` originals are unpacked before linking (required when importing `.eaglepack` into a **Linked** library; Managed libraries ingest directly into `content/sha256/`).
- `--skip-trashed` — skip Eagle items marked as deleted/trashed instead of importing them into AssetCraft's reversible Trash.
- `--no-smart-folders` — skip importing Eagle smart folders.

## Indexing Metadata (`index`)

Extract EXIF/IPTC/XMP metadata, C2PA Content Credentials & AI generation provenance, image dimensions, alpha/HDR/animation flags, 64-bit dHash, OkLab dominant color palettes, and native SVG/PDF text:

```sh
assetcraft-cli index ./studio.sqlite
assetcraft-cli index ./studio.sqlite 100   # optional limit
```

## Reconciling File Changes (`reconcile`)

Run a fast `stat()`-based reconciliation pass across all assets to detect modified originals and invalidate stale metadata, OCR, and semantic stages cleanly on Linked or Managed libraries:

```sh
assetcraft-cli reconcile ./studio.sqlite
```

## Searching Assets (`find`)

Search using SQLite FTS5 (`keyword`), multimodal embeddings (`semantic`), or 4-signal Reciprocal Rank Fusion (`hybrid`):

```sh
assetcraft-cli find ./studio.sqlite "sunset architecture"
assetcraft-cli find ./studio.sqlite "sunset architecture" --mode hybrid --model standard --device auto
assetcraft-cli find ./studio.sqlite "blue neon sign" --mode semantic --model max --device gpu
```

**Options:**
- `--mode hybrid|keyword|semantic` — search strategy (default: `keyword` unless semantic models are selected).
- `--model standard|max` — `SigLIP 2 Base INT8` (`standard`) or `EmbeddingGemma 2 FP16` (`max`).
- `--device auto|gpu|cpu` — compute backend preference (Vulkan on Linux/Windows, Metal on macOS, or CPU).

## Watched Folders (`watch-list`, `watch-add`, `watch-remove`, `watch-scan`)

Manage auto-import watched folders on both Linked and Managed libraries from the terminal:

```sh
assetcraft-cli watch-add ./studio.sqlite ~/Downloads/refs --recursive
assetcraft-cli watch-add ./studio.sqlite ~/Downloads/icons --category <category-uuid>
assetcraft-cli watch-list ./studio.sqlite
assetcraft-cli watch-scan ./studio.sqlite
assetcraft-cli watch-remove ./studio.sqlite <watch-id>
```

- `watch-add` rejects watching inside a Managed `.assetcraft` library package to prevent self-watching loops.
- `watch-scan` non-destructively scans all enabled watched folders, skips already-cataloged files and SHA-256 duplicates, imports new supported files into each folder's configured category, and indexes them.
