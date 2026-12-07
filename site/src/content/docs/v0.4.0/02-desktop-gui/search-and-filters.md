---
title: Search, Filters, Smart Folders & Duplicates
description: Find assets fast with SQLite FTS5, visual OkLab color filtering, structured Filters, dynamic Smart Folders, and exact/perceptual duplicate merging.
section: Desktop GUI
order: 5
version: v0.4.0
---

# Search, Filters, Smart Folders & Duplicates

AssetCraft keeps the top search bar focused on plain-text or natural-language queries while placing structured criteria in the **Filters** menu and **Smart Folders** — no cryptic query syntax required in the UI.

## Full-Text & Hybrid Search

- **Keyword mode (SQLite FTS5):** Searches across filenames, tags (expanding aliases and child tags), notes, source URLs, EXIF metadata, native SVG/PDF text, and extracted OCR text using `unicode61 remove_diacritics 2`.
- **Hybrid & Semantic modes:** When local semantic models are installed, switch the search mode in **Filters** between **Hybrid** (Reciprocal Rank Fusion combining FTS5 + visual + text + audio embeddings), **Keyword**, and **Semantic**.

## The Filters Menu

Open **Filters** in the top bar to combine any of the following criteria (active filters appear as removable chips):

- **Search Mode:** `Hybrid`, `Keyword`, or `Semantic`.
- **Color ▸:** Pick from 12 curated perceptual **OkLab** swatches or open **Custom color…** for a full native Craft color picker. Matching uses perceptual OkLab distance against each asset's extracted dominant palette.
- **Format / Availability:** Filter by asset type (Images, Video, Audio, Fonts, 3D, CAD, Documents, etc.) or offline/available status.
- **Orientation ▸:** `Landscape`, `Portrait`, or `Square`.
- **Rating ▸:** Minimum star rating (`1★+` through `5★`).
- **Properties ▸:** `Transparent` (real alpha channel), `Animated`, `HDR`, and `Has text` (native or OCR text).

## Smart Folders

**Smart Folders** are dynamic collections backed by saved `SmartFolderRules` that update automatically as your library changes:

- Click **+** next to **Smart Folders** in the sidebar to build a rule set from scratch, or choose **Save as smart folder…** directly from your currently active **Filters** and search query.
- Right-click any Smart Folder to edit its name, icon, color, or rules, or delete the Smart Folder definition (assets are never deleted).

## Exact & Visual Duplicate Detection

Open **Find duplicates** from the library menu to review duplicate groups in two modes:

- **Exact (SHA-256):** Byte-identical files across the library.
- **Visual (64-bit dHash):** Perceptually similar images within a configurable Hamming distance threshold (even across different resolutions or encodings).

For each duplicate group, select which asset to **Keep** and click **Merge**: AssetCraft merges tags, categories, notes, source URLs, favorite status, highest rating, and point comments from duplicates into the kept asset, with an optional toggle to move the merged duplicates into reversible **Trash**.
