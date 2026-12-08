---
title: "Extension API Overview & Versioning"
description: "Architecture, independent API versioning, security boundaries, and Linked/Managed library parity for AssetCraft Extension API v1.0."
section: "Extension API"
order: 1
version: "v1.0"
---

# Extension API Overview & Versioning

AssetCraft's Extension API lets third-party developers (and users building custom scripts) extend AssetCraft with **Asset Sources** (external marketplaces, asset libraries, or third-party catalog importers) and **Actions** (exporters, DCC bridges, format converters, and metadata/tag enrichers) without compiling against AssetCraft or touching its SQLite catalog directly.

## Independent API Versioning

The Extension API is versioned **independently** from the AssetCraft application version:

- **Current Extension API version:** `1.0.0` (Major `1`, Minor `0`)
- Every extension declares `"api_version": "1.0"` in its `manifest.json`.
- **Compatibility rule:**
  - **Major version (`1.x` → `2.0`)**: breaking protocol or manifest changes. A `1.x` host rejects `2.0` manifests with a clear error.
  - **Minor version (`1.0` → `1.1`)**: strictly additive, backward-compatible changes. A host supporting `1.0` rejects an extension that explicitly requires `1.1`, while a `1.1` host continues to run `1.0` extensions unmodified.
- During the `initialize` JSON-RPC handshake, AssetCraft reports `api_version`, `api_major`, `api_minor`, and `app_version`.

## Out-of-Process Architecture

Extensions run as **out-of-process executables or scripts** communicating with AssetCraft over **JSON-RPC 2.0 on `stdin`/`stdout`** (newline-delimited JSON, one object per line; `stderr` is captured for diagnostics):

- **Language-agnostic:** write extensions in Rust, Python, Go, Node.js, or shell scripts.
- **Crash-isolated:** an extension crash never terminates AssetCraft.
- **AssetCraft owns the UI and Catalog:** extensions declare their settings, action options, and search filters declaratively in `manifest.json`; AssetCraft renders them natively and handles all SQLite catalog writes.

## Linked & Managed Library Parity

Extensions never need to know whether the active library is **Linked** or **Managed**:

- **Reading inputs (`action/run`):**
  - On **Linked** libraries, AssetCraft passes the live file paths.
  - On **Managed** libraries, AssetCraft materializes selected assets into a temporary staging directory and cleans it up automatically when the run finishes.
- **Produced files (`action/run`):**
  - On **Linked** libraries, AssetCraft copies produced files **alongside the original asset** (using collision-safe unique filenames, or into an explicit output directory if provided) and links them in the catalog.
  - On **Managed** libraries, AssetCraft imports produced files directly into the `.assetcraft` package.
- **Source downloads (`source/download`):**
  - On **Linked** libraries, AssetCraft asks the user for a destination folder (remembered per library and source), copies downloaded files there, and links them in the catalog.
  - On **Managed** libraries, AssetCraft imports downloaded files directly into the `.assetcraft` package.

## Security & Trust Model

1. **Opt-in by default:** discovered extensions start **disabled** until explicitly enabled by the user.
2. **Declared permissions:** `manifest.json` must declare every capability used (`read_assets`, `write_metadata`, `produce_files`, `network`, `subprocess`).
3. **Strict containment:**
   - Entrypoint commands cannot escape the extension folder (`..` and absolute paths are rejected).
   - Every file returned in `produced_files` or `source/download` is canonicalized and verified to reside inside the assigned staging directory.
   - `metadata_updates` may only modify asset UUIDs that were explicitly selected for that run.
4. **MCP safety:** `run_extension_action` via `assetcraft-cli mcp` refuses any extension declaring `network` permission and enforces `--automation-write-root` boundaries on Linked outputs.
