---
title: Libraries — Linked, Managed & File Browser
description: Understand AssetCraft's three first-class workflows, Linked vs Managed storage, schema upgrades, conversion, and compaction.
section: Getting Started
order: 2
version: v0.5.0
---

# Libraries: Linked, Managed & File Browser

AssetCraft supports **three first-class workflows** with full feature parity across Linux, macOS, and Windows:

| Workflow | Where files live | Best for |
| --- | --- | --- |
| **File Browser** | Directly on your filesystem (no catalog required) | Quick inspection, previewing creative files before cataloging, everyday file operations |
| **Linked Library** | Originals stay in place at their existing paths; catalog stores references + metadata in SQLite | Large existing studio folders, external drives, Git/sync repos, zero disk duplication |
| **Managed Library** | Self-contained `.assetcraft` folder with deduplicated, SHA-256 verified copies in `content/sha256/` | Portable reference collections, external drives, easy single-folder backups |

> **Core Invariant:** Linked and Managed libraries are strictly equal first-class citizens. Indexing, palettes, OCR, semantic search, Smart Folders, duplicates, point comments, Craft Link IPC, CLI commands, and MCP tools all work identically on both.

## Creating or Importing a Library

Use the **Library** menu in the left sidebar to:

- **Create Linked library…** — choose a destination `.sqlite` catalog file. Originals stay untouched wherever they live on disk.
- **Create Managed library…** — choose a destination folder for a `.assetcraft` package (Library Format 2). Imported files are hashed and stored once in `content/sha256/<shard>/<sha256>` along with any compound dependencies (e.g., glTF buffers, OBJ/MTL textures, USD/SVG/MaterialX references).
- **Import existing library…** — register an existing `.sqlite` catalog or `.assetcraft` package in the sidebar's recent-libraries list.
- **Import from Eagle…** — non-destructively import an Eagle `.library` folder or `.eaglepack` archive (Eagle 1.x–4.x) into the currently open **Linked** or **Managed** library.

## Importing from Eagle (1.x–4.x `.library` & `.eaglepack`)

AssetCraft includes a pure-Rust, non-destructive importer for **Eagle 1.x through 4.x** libraries and `.eaglepack` archives that works identically on **Linked** and **Managed** libraries:

- **What is preserved:** Original media files, nested folder hierarchies (mapped to Categories), tags and tag groups, star ratings, annotations/notes, source URLs, point comments, Trash state, and compatible Smart Folders.
- **Linked libraries:** Importing an Eagle `.library` references the original files in place without copying them. Importing a `.eaglepack` archive prompts for an extraction folder where originals are unpacked safely before being linked.
- **Managed libraries:** Originals from either `.library` or `.eaglepack` are hashed and copied directly into the Managed package's content-addressed `content/sha256/` store.
- **Non-destructive:** Your source `.library` folder or `.eaglepack` archive is never modified or deleted. You can also run imports from the CLI (`assetcraft-cli import-eagle`) or MCP (`import_eagle`).

## Converting Linked → Managed

Open a Linked library's context menu and select **Convert to Managed…** to build a self-contained `.assetcraft` package from a consistent catalog snapshot:

1. AssetCraft copies and SHA-256 verifies every reachable asset and its compound dependencies before switching the sidebar entry to the new Managed library.
2. Missing originals or missing compound dependencies are reported explicitly, and affected source files are retained.
3. Optional cleanup of original files only proceeds where the platform Trash backend can verify file identity safely.

## Relinking Moved Folders (Linked Libraries)

If a folder referenced by a Linked library is moved to another path or drive, AssetCraft keeps the catalog entries searchable and flags offline originals. Use **Relink folder…** from the library menu to map the old prefix to the new directory with SHA-256 verification before committing.

## Compaction & Garbage Collection (Managed Libraries)

Over time, emptying Trash or migrating legacy Managed layouts can leave unreferenced content blobs. Run **Compact library** (or `assetcraft-cli compact-managed <catalog>`) to safely remove unreferenced `content/sha256` blobs and reclaim disk space without touching verified copies.

## Watched Folders (Auto-Import)

Both **Linked** and **Managed** libraries can watch one or more local directories for newly created creative files:

- Configure watched folders from the library menu (**Watched Folders…**), the CLI (`watch-add`, `watch-list`, `watch-scan`, `watch-remove`), or MCP (`list_watch_folders`, `add_watch_folder`, `remove_watch_folder`, `scan_watch_folders`).
- Each watched folder supports an optional **target category**, an optional **recursive** flag, and an **enabled/disabled** toggle.
- Scans are non-destructive and idempotent: already-cataloged files and exact SHA-256 duplicates are skipped, and newly imported assets are automatically indexed.
- To prevent self-watching loops, AssetCraft rejects watching any directory inside a Managed `.assetcraft` package itself and skips the package root during recursive scans.

## Safe Schema Upgrades

AssetCraft (`next` / `main`) uses **SQLite schema version 29** (with automatic migrations from v6 through v28). When opening an older catalog in the Desktop app, AssetCraft always prompts with three explicit choices:

- **Upgrade a copy** — creates a separate upgraded copy next to the original so older AssetCraft releases can still open the original catalog.
- **Upgrade original** — upgrades the catalog in place inside a serialized transaction.
- **Cancel** — leaves the catalog untouched.
