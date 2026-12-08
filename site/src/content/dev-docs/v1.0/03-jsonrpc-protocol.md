---
title: "JSON-RPC 2.0 Protocol Reference"
description: "Wire protocol reference for AssetCraft Extension API v1.0 over stdio: initialize, progress notifications, actions, metadata updates, and sources."
section: "Extension API"
order: 3
version: "v1.0"
---

# JSON-RPC 2.0 Protocol Reference

AssetCraft communicates with extensions using **newline-delimited JSON-RPC 2.0** over `stdin` (requests from AssetCraft) and `stdout` (responses and notifications from the extension). Each JSON message must be serialized on a single line terminated by `\n` (maximum 8 MiB per line). Write diagnostic logs to `stderr`, never `stdout`.

## 1. `initialize`

Always sent first when AssetCraft spawns the extension process.

**Request params:**
```json
{
  "api_version": "1.0.0",
  "api_major": 1,
  "api_minor": 0,
  "app_version": "0.4.0",
  "settings": { "tag_prefix": "starter-" }
}
```

**Response result:**
```json
{ "api_version": "1.0.0" }
```

## 2. Progress Notifications (`notifications/progress`)

While handling any long-running request (`action/run` or `source/download`), the extension may emit JSON-RPC notifications (no `id` field):

```json
{
  "jsonrpc": "2.0",
  "method": "notifications/progress",
  "params": { "current": 2, "total": 10, "message": "Converting texture…" }
}
```

## 3. Actions (`action/run`)

**Request params:**
```json
{
  "action_id": "create_svg_card",
  "assets": [
    {
      "id": "550e8400-e29b-41d4-a716-446655440000",
      "name": "sample.png",
      "path": "/path/to/sample.png",
      "kind": "image",
      "format": "png",
      "tags": ["reference"],
      "categories": ["Textures"],
      "license": "CC0-1.0",
      "source_url": "https://example.com",
      "notes": ""
    }
  ],
  "options": { "accent": "#3b82f6" },
  "output_dir": "/tmp/assetcraft-ext-out-xxxx"
}
```

**Response result:**
```json
{
  "message": "Created 1 SVG card(s)",
  "produced_files": [
    {
      "path": "/tmp/assetcraft-ext-out-xxxx/sample-card.svg",
      "source_asset_id": "550e8400-e29b-41d4-a716-446655440000",
      "name": "sample-card.svg",
      "tags": ["reference-card"],
      "license": "CC0-1.0",
      "source_url": null,
      "notes": "Generated card"
    }
  ],
  "metadata_updates": [
    {
      "asset_id": "550e8400-e29b-41d4-a716-446655440000",
      "add_tags": ["starter-png"],
      "remove_tags": [],
      "notes": "Enriched by extension",
      "source_url": null,
      "license": null,
      "rating": null
    }
  ]
}
```

- Every file in `produced_files` **must** be written inside `output_dir` (requires `produce_files` permission).
- Every `asset_id` in `metadata_updates` **must** be one of the selected assets passed in `assets` (requires `write_metadata` permission).

## 4. Sources (`source/*`)

### `source/auth_status`, `source/auth_start`, `source/auth_complete`
Required only when `source.auth` is `"token"` or `"oauth_code"`.

- `source/auth_status` (`{ "source_id": "..." }`) → `{ "authenticated": true, "account": "user@example.com", "message": null }`
- `source/auth_start` (`{ "source_id": "..." }`) → `{ "auth_url": "https://...", "instructions": "Sign in and paste the code below." }`
- `source/auth_complete` (`{ "source_id": "...", "code": "..." }`) → `SourceAuthStatus`

### `source/search`
**Request params:**
```json
{
  "source_id": "starter_svgs",
  "query": "grid",
  "filters": { "category": "all" },
  "page": null,
  "limit": 30
}
```

**Response result:**
```json
{
  "items": [
    {
      "id": "grid-4x4",
      "title": "4x4 Perspective Grid",
      "summary": "Clean 4x4 drafting grid SVG.",
      "thumbnail_url": null,
      "thumbnail_path": null,
      "tags": ["grid", "template"],
      "license": "CC0-1.0",
      "source_url": "https://github.com/Carbocode/AssetCraft",
      "variants": [
        { "id": "light", "label": "Light SVG", "size_bytes": null, "format": "svg" }
      ]
    }
  ],
  "next_page": null,
  "total": 1
}
```

### `source/download`
**Request params:**
```json
{
  "source_id": "starter_svgs",
  "item_id": "grid-4x4",
  "variant_id": "dark",
  "staging_dir": "/tmp/assetcraft-ext-src-xxxx"
}
```

**Response result:**
```json
{
  "message": "Downloaded 4x4 Perspective Grid (dark)",
  "files": [
    {
      "path": "/tmp/assetcraft-ext-src-xxxx/grid-4x4-dark.svg",
      "name": "grid-4x4-dark.svg",
      "tags": ["grid", "template"],
      "license": "CC0-1.0",
      "source_url": "https://github.com/Carbocode/AssetCraft",
      "notes": "Clean 4x4 drafting grid SVG."
    }
  ]
}
```
