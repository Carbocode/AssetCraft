---
title: CLI Search, OCR & Semantic AI
description: Run local pure-Rust OCR, build CPU/GPU semantic embeddings, find visually similar assets, suggest tags, detect duplicates, and inspect Smart Folders from the CLI.
section: CLI
order: 10
version: v0.5.0
---

# CLI Search, OCR & Semantic AI

All AI CLI subcommands run 100% locally and never download model weights unless you explicitly pass `--download-models`.

## Local OCR (`ocr`)

Extract searchable text from raster images, including RGB JPEG-LS with interleaved scans, and scanned PDFs using pure-Rust `ocrs` + `rten`:

```sh
assetcraft-cli ocr ./studio.sqlite --download-models
assetcraft-cli ocr ./studio.sqlite --asset <asset-uuid> --force
assetcraft-cli ocr ./studio.sqlite --limit 50 --max-pages 20
```

**Flags:**
- `--download-models` — explicitly consent to download SHA-256 verified `ocrs` models into the shared Craft cache if missing.
- `--force` — re-run OCR even if OCR or native PDF text already exists.
- `--asset <uuid>` — target a single asset.
- `--limit <n>` — maximum number of pending assets to process.
- `--max-pages <n>` — maximum PDF pages rendered per scanned document (default: `20`).

When a batch processes readable assets and skips others, it prints the skipped count and the first skipped asset with its reason to standard error. Skipped files remain pending. A batch that skips every attempted asset exits with an error.

## Multimodal Semantic Embeddings (`embed`)

Compute and store quantized embeddings inside the SQLite catalog using `rten` CPU or `burn`/`wgpu` GPU (Vulkan/Metal):

```sh
assetcraft-cli embed ./studio.sqlite --model standard --device auto --download-models
assetcraft-cli embed ./studio.sqlite --model max --device gpu --import-models /path/to/local/models
assetcraft-cli embed ./studio.sqlite --asset <asset-uuid> --reset
```

**Flags:**
- `--model standard|max` — `SigLIP 2 Base INT8` (`standard`) or `EmbeddingGemma 2 FP16` (`max`).
- `--device auto|gpu|cpu` — select Vulkan/Metal GPU or CPU execution.
- `--download-models` — explicitly download SHA-256 verified weights if not already installed or discovered in shared ArtCraft model folders.
- `--import-models <dir>` — import model files offline from a local directory.
- `--reset` — clear existing embeddings for the selected model before recomputing.
- `--asset <uuid>` / `--limit <n>` — scope execution to one asset or a bounded batch.
- `--max-tokens <70|140|280>` — soft token budget for `EmbeddingGemma 2`.

## Reverse Image & Similarity Search (`similar`)

Find assets visually similar to an existing catalog asset UUID **or** an external image file:

```sh
assetcraft-cli similar ./studio.sqlite <asset-uuid> --limit 15
assetcraft-cli similar ./studio.sqlite ./reference.png --model standard --device auto --limit 20
```

## Zero-Shot Tag Suggestions (`suggest-tags`)

Rank candidate tags for an asset using installed semantic models:

```sh
assetcraft-cli suggest-tags ./studio.sqlite <asset-uuid> --limit 8
assetcraft-cli suggest-tags ./studio.sqlite <asset-uuid> --library-only --model max
```

Pass `--library-only` to restrict suggestions strictly to tags already present in the library.

For 3D assets, the CLI ranks tags against visual embeddings for the selected semantic model. Generate those embeddings in AssetCraft Desktop before requesting suggestions at the command line.

## Duplicates, Smart Folders & FTS Rebuild

```sh
assetcraft-cli duplicates ./studio.sqlite        # exact SHA-256 + visual dHash (default Hamming <= 6)
assetcraft-cli duplicates ./studio.sqlite 8      # custom max Hamming distance
assetcraft-cli smart-folders ./studio.sqlite     # list saved Smart Folders and rules
assetcraft-cli rebuild-fts ./studio.sqlite       # rebuild SQLite FTS5 index
```
