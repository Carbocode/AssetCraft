---
title: "Manifest Schema (manifest.json)"
description: "Complete schema reference for manifest.json in AssetCraft Extension API v1.0, including permissions, entrypoints, declarative fields, actions, and sources."
section: "Extension API"
order: 2
version: "next"
---

# Manifest Schema (`manifest.json`)

Every extension lives in its own folder inside the AssetCraft extensions directory (`<data_dir>/AssetCraft/extensions/<extension-folder>/`, or `$ASSETCRAFT_EXTENSIONS_DIR`) and must contain a `manifest.json` file (max 1 MiB).

## Top-Level Fields

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `api_version` | `string` | Yes | Target Extension API version (`"1.0"` or `"1.0.0"`). |
| `id` | `string` | Yes | Unique reverse-DNS identifier (`[A-Za-z0-9._-]`, max 128 chars, no `..`). |
| `name` | `string` | Yes | Human-readable display name. |
| `version` | `string` | Yes | Extension version string (e.g. `"1.0.0"`). |
| `description` | `string` | No | Short description shown in the Extensions manager. |
| `author` | `string` | No | Author or organization name. |
| `homepage` | `string` | No | Project or repository URL. |
| `license` | `string` | No | SPDX license identifier (e.g. `"Apache-2.0"`). |
| `entrypoint` | `object` | Yes | Command and arguments to launch the extension process. |
| `permissions` | `string[]` | No | Declared permissions (see below). |
| `settings` | `FieldSchema[]` | No | Persistent per-extension settings rendered natively by AssetCraft. |
| `actions` | `ActionCapability[]` | No | Actions shown on selected assets. |
| `sources` | `SourceCapability[]` | No | Browsable/importable asset sources. |

At least one `action` or `source` must be declared.

## `entrypoint`

```json
{
  "command": "python3",
  "args": ["${ext_dir}/extension.py"],
  "windows": {
    "command": "python",
    "args": ["${ext_dir}/extension.py"]
  }
}
```

- `command` must be either a bare executable on `PATH` (e.g. `python3`, `node`) or a relative path inside the extension folder (e.g. `./bin/my-ext`). Absolute paths and `..` segments are rejected.
- `${ext_dir}` in `args` is replaced with the absolute path to the extension's directory.
- Optional OS override objects: `linux`, `macos`, `windows`.

## `permissions`

| Permission | Meaning |
| --- | --- |
| `read_assets` | Required for `action/run` when selected assets are passed. |
| `write_metadata` | Required to return `metadata_updates` (tags, notes, rating, license, source URL). |
| `produce_files` | Required to return `produced_files` from `action/run` or `files` from `source/download`. |
| `network` | Declares network access (disallowed in MCP `run_extension_action`). |
| `subprocess` | Declares launching external applications (e.g. Blender, Godot, `ffmpeg`). |

## Declarative `FieldSchema`

Used in `settings`, `action.options`, and `source.filters`:

```json
{
  "key": "accent",
  "label": "Accent color",
  "description": "Color used for generated cards.",
  "kind": "select",
  "default": "#3b82f6",
  "required": false,
  "options": [
    { "value": "#3b82f6", "label": "Blue" },
    { "value": "#10b981", "label": "Emerald" }
  ]
}
```

Supported `kind` values: `string`, `secret` (masked input), `bool`, `number`, `select`, `path`, `dir`.

## `actions`

```json
{
  "id": "create_svg_card",
  "label": "Create SVG Reference Card",
  "description": "Generates a reference card SVG for each selected asset.",
  "category": "export",
  "accepts": {
    "kinds": ["*"],
    "extensions": [],
    "multi": true
  },
  "options": [],
  "produces_files": true,
  "updates_metadata": false
}
```

- `category`: `"general"` (default), `"export"`, `"enrich"`, or `"transform"`.
- `accepts.kinds`: `["*"]` or any subset of `image`, `mesh`, `video`, `audio`, `font`, `cad`, `document`, `material`, `project`.

## `sources`

```json
{
  "id": "starter_svgs",
  "label": "Starter SVG Templates",
  "description": "Offline reference SVG templates.",
  "auth": "none",
  "filters": []
}
```

- `auth`: `"none"` (default), `"token"`, or `"oauth_code"` (opens a sign-in URL and lets the user paste back an authorization code or JSON payload).
