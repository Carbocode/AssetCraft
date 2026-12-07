---
title: CLI Overview & Catalog Management
description: Use assetcraft-cli to create libraries, import assets, reconcile changes, index metadata, and search catalogs from the terminal or scripts.
section: CLI
order: 9
version: v0.4.0
---

# CLI Overview & Catalog Management

`assetcraft-cli` shares the exact same `assetcraft-core` library (`#![forbid(unsafe_code)]`) and SQLite catalog format as `assetcraft-desktop`. Every command works identically on both **Linked** (`.sqlite` file) and **Managed** (`.assetcraft` package or its `catalog.sqlite`) libraries.

Run `assetcraft-cli --help` at any time to print the complete usage summary.

## Read-Only vs Write Behavior

- Read-only commands (`find`, `comments`, `colors`, `duplicates`, `smart-folders`, `similar`, `suggest-tags`) never mutate your catalog on disk; for older schema versions, they migrate a temporary in-memory snapshot.
- Write commands open the catalog with serialized SQLite locking and close connections cleanly before exiting.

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
- Reports each file individually as `added`, `existing`, or rejected on `stderr` while retaining all successful imports.
- Exits with a non-zero code if any file in the batch was rejected.

## Indexing Metadata (`index`)

Extract EXIF/IPTC/XMP metadata, image dimensions, alpha/HDR/animation flags, 64-bit dHash, OkLab dominant color palettes, and native SVG/PDF text:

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
