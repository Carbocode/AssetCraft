---
title: Libraries — Linked, Managed & File Browser
description: Understand AssetCraft's three first-class workflows, Linked vs Managed storage, schema upgrades, conversion, and compaction.
section: Getting Started
order: 2
version: v0.4.0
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

## Converting Linked → Managed

Open a Linked library's context menu and select **Convert to Managed…** to build a self-contained `.assetcraft` package from a consistent catalog snapshot:

1. AssetCraft copies and SHA-256 verifies every reachable asset and its compound dependencies before switching the sidebar entry to the new Managed library.
2. Missing originals or missing compound dependencies are reported explicitly, and affected source files are retained.
3. Optional cleanup of original files only proceeds where the platform Trash backend can verify file identity safely.

## Relinking Moved Folders (Linked Libraries)

If a folder referenced by a Linked library is moved to another path or drive, AssetCraft keeps the catalog entries searchable and flags offline originals. Use **Relink folder…** from the library menu to map the old prefix to the new directory with SHA-256 verification before committing.

## Compaction & Garbage Collection (Managed Libraries)

Over time, emptying Trash or migrating legacy Managed layouts can leave unreferenced content blobs. Run **Compact library** (or `assetcraft-cli compact-managed <catalog>`) to safely remove unreferenced `content/sha256` blobs and reclaim disk space without touching verified copies.

## Safe Schema Upgrades

AssetCraft v0.4.0 uses **SQLite schema version 26** (with automatic migrations from v6 through v25). When opening an older catalog in the Desktop app, AssetCraft always prompts with three explicit choices:

- **Upgrade a copy** — creates a separate upgraded copy next to the original so older AssetCraft releases can still open the original catalog.
- **Upgrade original** — upgrades the catalog in place inside a serialized transaction.
- **Cancel** — leaves the catalog untouched.
