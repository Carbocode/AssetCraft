---
title: MCP Tools Reference (28 Tools)
description: Complete parameter and behavior reference for all 10 read-only and 18 opt-in non-destructive write tools in assetcraft-cli mcp.
section: MCP Server
order: 13
version: v0.4.0
---

# MCP Tools Reference (28 Tools)

All tools accept an optional `catalog` parameter (absolute path to a Linked `.sqlite` catalog or Managed `.assetcraft` folder). When the server is launched with `--catalog <path>`, `catalog` can be omitted on every call.

---

## Read-Only Tools (10 — Always Enabled, `Effect::ReadOnly`)

| Tool | Required args | Description & key optional parameters |
| --- | --- | --- |
| `library_info` | *(none)* | Returns summary counts, library kind (`linked` / `managed`), installed local OCR & semantic model status, and discovered `shared_model_folders`. |
| `list_categories` | *(none)* | Lists all categories with UUIDs, parent hierarchy, appearance (`icon`/`color`), and direct asset counts. |
| `list_tags` | *(none)* | Lists all tags with usage counts, hex colors, parent hierarchy, and aliases. |
| `list_smart_folders` | *(none)* | Lists all saved Smart Folders and their structured `SmartFolderRules`. |
| `search_assets` | *(none)* | Searches assets via `query` and `mode` (`keyword` \| `hybrid` \| `semantic`), `model` (`standard` \| `max`), `device` (`auto` \| `gpu` \| `cpu`). Supports `tag`, `category_id`, `smart_folder`, `color_hex`, `color_tolerance` (default `0.16`), `orientation` (`landscape` \| `portrait` \| `square`), `min_rating` (`1`–`5`), `favorite_only`, `untagged_only`, `has_alpha`, `is_animated`, `is_hdr`, `has_text`, `formats` (`string[]`), `limit` (default `50`, max `200`), and `offset`. Each result includes its `craft://assetcraft/...` moniker. |
| `find_similar` | *(either `asset_id` or `image_path`)* | Finds visually similar assets from an indexed `asset_id` or an external `image_path` (must reside inside `--automation-read-root`). Optional: `model`, `device`, `limit` (default `20`, max `100`). |
| `get_asset` | `asset_id` | Returns complete metadata, EXIF, dominant OkLab palette, tags, categories, notes, source URL, native/OCR text, point comments, and Craft Link `moniker`. |
| `export_palette` | `asset_id`, `format` | Formats the asset's extracted palette as `gpl`, `css`, `tailwind`, or `json`. |
| `find_duplicates` | *(none)* | Returns exact SHA-256 and perceptual 64-bit dHash duplicate groups. Optional: `max_hamming` (default `6`). |
| `suggest_tags` | `asset_id` | Suggests zero-shot tags using installed local semantic models. Optional: `model`, `device`, `library_only` (default `false`), `limit` (default `8`, max `32`). |

---

## Opt-In Non-Destructive Write Tools (18 — Requires `--allow-write`, `Effect::Edits`)

Bulk asset tools accept either a single `asset_id` or an `asset_ids` array (up to 500 UUIDs).

### Asset Metadata, Organization & Reversible Trash

| Tool | Required args | Description & optional parameters |
| --- | --- | --- |
| `set_asset_tags` | `asset_id` or `asset_ids` | Adds (`add_tags`) and/or removes (`remove_tags`) tags, auto-creating missing tags, refreshing FTS5, and invalidating only the semantic text stage. |
| `set_asset_metadata` | `asset_id` or `asset_ids` | Updates `notes`, `rating` (`0`–`5`), `favorite` (`bool`), and/or `source_url`. |
| `set_asset_categories` | `category_id` (+ `asset_id`/`asset_ids`) | Attaches (`linked: true`, default) or detaches (`linked: false`) assets from a category UUID. |
| `set_asset_trashed` | `trashed` (+ `asset_id`/`asset_ids`) | Moves assets to reversible library Trash (`true`) or restores them (`false`). Never deletes files on disk. |
| `merge_duplicates` | `keep_asset_id`, `duplicate_asset_ids` | Merges tags, categories, notes, source URL, favorite flag, highest rating, and point comments into `keep_asset_id`. Optional `trash_duplicates` (default `false`, strictly reversible). |

### Categories, Smart Folders & Tags

| Tool | Required args | Description & optional parameters |
| --- | --- | --- |
| `create_category` | `name` | Creates a category, optionally nested under `parent_id`, with `icon` and `color`. |
| `create_smart_folder` | `name`, `rules` | Creates a Smart Folder with a `SmartFolderRules` JSON object, optional `icon` (default `sparkles`) and `color`. |
| `update_smart_folder` | `smart_folder_id`, `name`, `rules` | Updates an existing Smart Folder's name, rules, `icon`, or `color`. |
| `delete_smart_folder` | `smart_folder_id` | Deletes a Smart Folder definition (assets are untouched). |
| `update_tag` | `name` | Renames (`new_name`) and/or sets `color`, `parent`, and complete `aliases` array on an existing tag. |

### Point Comments

| Tool | Required args | Description |
| --- | --- | --- |
| `add_point_comment` | `asset_id`, `x`, `y`, `body` | Adds a pinned point comment at normalized coordinates `x`, `y` in `[0.0, 1.0]`. |
| `edit_point_comment` | `asset_id`, `comment_id`, `body` | Updates the text of an existing point comment. |
| `move_point_comment` | `asset_id`, `comment_id`, `x`, `y` | Moves an existing point comment to new `[0.0, 1.0]` coordinates. |
| `delete_point_comment` | `asset_id`, `comment_id` | Deletes a point comment from an asset. |

### Sandboxed Import, Indexing, Offline OCR & Offline Embeddings

| Tool | Required args | Description & optional parameters |
| --- | --- | --- |
| `import_assets` | `paths` | Imports up to 200 local files residing inside `--automation-read-root` into a Linked or Managed library, with optional `category_id`. |
| `index_library` | *(none)* | Reconciles file changes and extracts EXIF, dimensions, OkLab palettes, dHash, and native SVG/PDF text. Optional `limit`. |
| `run_ocr` | *(none)* | Runs local CPU OCR on one `asset_id` or pending assets (`limit` default `20`, `max_pages` default `20`, `force` default `false`). Requires OCR models already installed; never downloads over the network. |
| `embed_library` | *(none)* | Computes and stores local multimodal semantic embeddings for one `asset_id` or pending assets (`limit` default `20`, max `200`, `model` `standard` \| `max`, `device` `auto` \| `gpu` \| `cpu`). Uses already-installed models only; never downloads over the network. |
