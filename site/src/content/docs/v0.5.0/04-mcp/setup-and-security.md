---
title: MCP Setup, Transports & Security Boundaries
description: Connect Claude Code, Cursor, LM Studio, or craft-ai-mcp to AssetCraft's Craft-native JSON-RPC 2.0 stdio MCP server with strict read-only defaults and path containment.
section: MCP Server
order: 12
version: v0.5.0
---

# MCP Setup, Transports & Security Boundaries

AssetCraft ships a native **Model Context Protocol (MCP)** server built directly on `craft::mcp_server` (`storytold/craft-libs`, `#![forbid(unsafe_code)]`) speaking **JSON-RPC 2.0 over `stdio`**.

It works out of the box with **Claude Code**, **Cursor**, **LM Studio**, **`craft-ai-mcp`**, and any standard stdio MCP client — across both **Linked** and **Managed** libraries.

## Command Syntax

```sh
assetcraft-cli mcp \
  [--catalog <path>] \
  [--allow-write] \
  [--automation-read-root <dir>]... \
  [--automation-write-root <dir>]...
```

## Security Model & Safety Guarantees

AssetCraft's MCP server is **safe by default**:

1. **Read-only by default:** Without `--allow-write`, only the 14 `Effect::ReadOnly` inspection/search tools are registered.
2. **Non-destructive opt-in writes:** With `--allow-write`, 24 `Effect::Edits` tools are enabled. **No permanent delete or purge tool is ever exposed via MCP** (trashing is strictly reversible via `set_asset_trashed`).
3. **Zero unconsented built-in network downloads:** `run_ocr` and `embed_library` only run if models are already installed locally; built-in MCP tools never initiate network downloads. `run_extension_action` rejects extensions that declare the `network` permission in their manifest, though OS-level network sandboxing is not enforced on enabled third-party extension subprocesses.
4. **Pinned catalog & root/symlink containment:**
   - `--catalog <path>` pins the default library (accepting either a `.sqlite` file or a Managed `.assetcraft` folder).
   - `--automation-read-root <dir>` (repeatable) constrains every catalog path, external `image_path` (for `find_similar`), and `paths` argument (for `import_assets`) using canonicalized, no-follow root pinning so `..` traversal and symlink escapes are rejected before SQLite or file reads.
   - `--automation-write-root <dir>` (repeatable) constrains writable catalog destinations when multiple catalogs are accessed with `--allow-write`.
5. **Safe schema preflight:** Write tools validate target asset existence via a read-only pinned open before opening a writable connection, so missing-asset lookups cannot trigger an unintended schema migration (other input validation checks may still run after opening).

## Example Client Configurations

### Read-Only Single Library (Recommended Starting Point)

```json
{
  "mcpServers": {
    "assetcraft": {
      "command": "/path/to/assetcraft-cli",
      "args": [
        "mcp",
        "--catalog",
        "/home/user/Libraries/Studio.assetcraft"
      ]
    }
  }
}
```

### Opt-In Non-Destructive Write Access with Sandboxed Roots

```json
{
  "mcpServers": {
    "assetcraft": {
      "command": "/path/to/assetcraft-cli",
      "args": [
        "mcp",
        "--catalog",
        "/home/user/Libraries/Studio.assetcraft",
        "--allow-write",
        "--automation-read-root",
        "/home/user/References",
        "--automation-write-root",
        "/home/user/Libraries"
      ]
    }
  }
}
```

## Operational Limits

- Maximum JSON-RPC line size: `4 MiB`
- `search_assets` limit: default `50`, max `200`
- `find_similar` limit: default `20`, max `100`
- `suggest_tags` limit: default `8`, max `32`
- Bulk asset mutation tools (`asset_ids`): up to `500` UUIDs per call
- `import_assets` (`paths`): up to `200` files per call
