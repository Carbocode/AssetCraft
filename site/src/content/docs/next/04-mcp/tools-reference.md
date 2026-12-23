---
title: MCP Tools Reference (39 Tools)
description: Complete parameter and behavior reference for all 14 read-only and 25 opt-in non-destructive write tools in assetcraft-cli mcp.
section: MCP Server
order: 13
version: next
---

# MCP Tools Reference (39 Tools)

All tools accept an optional `catalog` parameter (absolute path to a Linked `.sqlite` catalog or Managed `.assetcraft` folder). When the server is launched with `--catalog <path>`, `catalog` can be omitted on every call.

---

## Read-Only Tools (14 — Always Enabled, `Effect::ReadOnly`)

| Tool | Required args | Description & key optional parameters |
| --- | --- | --- |
| `library_info` | *(none)* | Returns summary counts, library kind (`linked` / `managed`), installed local OCR & semantic model status, and discovered `shared_model_folders`. |
| `list_categories` | *(none)* | Lists all categories ordered by `sort_order` with UUIDs, parent hierarchy, appearance (`icon`/`color`), `sort_order`, and recursive deduplicated asset counts. |
| `list_tags` | *(none)* | Lists all tags with usage counts, hex colors, parent hierarchy, and aliases. |
| `list_smart_folders` | *(none)* | Lists all saved Smart Folders and their structured `SmartFolderRules`. |
| `search_assets` | *(none)* | Searches assets via `query` and `mode` (`keyword` \| `hybrid` \| `semantic`), `model` (`standard` \| `max`), `device` (`auto` \| `gpu` \| `cpu`). Supports `tag`, `category_id`, `smart_folder`, `color_hex`, `color_tolerance` (default `0.16`), `orientation` (`landscape` \| `portrait` \| `square`), `min_rating` (`1`–`5`), `favorite_only`, `untagged_only`, `has_alpha`, `is_animated`, `is_hdr`, `has_text`, `has_c2pa`, `is_ai_generated`, `license` (`<id>`, `any`, or `none`), `formats` (`string[]`), `limit` (default `50`, max `200`), and `offset`. Each result includes its `craft://assetcraft/...` moniker plus `provenance` and `license` summaries when present. |
| `find_similar` | *(either `asset_id` or `image_path`)* | Finds visually similar assets from an indexed `asset_id` or an external `image_path` (must reside inside `--automation-read-root`). Optional: `model`, `device`, `limit` (default `20`, max `100`). |
| `get_asset` | `asset_id` | Returns complete metadata, EXIF, extracted C2PA/AI `provenance`, per-asset `license`, dominant OkLab palette, tags, categories, notes, source URL, native/OCR text, point & timed comments (including `timestamp_ms` and formatted `timestamp`), and Craft Link `moniker`. |
| `read_text_preview` | `asset_id` | Reads the first 128 KiB of a text asset from a Linked or Managed library and returns `text` and `truncated`. Authorize the directory that holds the source with `--automation-read-root`, including when the catalog is pinned with `--catalog`. |
| `read_blender_preview` | `asset_id` | Returns the saved thumbnail of a Blender project as PNG image content. Works with Linked and Managed libraries. Authorize the directory that holds the source with `--automation-read-root`. |
| `export_palette` | `asset_id`, `format` | Formats the asset's extracted palette as `gpl`, `css`, `tailwind`, or `json`. |
| `find_duplicates` | *(none)* | Returns exact SHA-256 and perceptual 64-bit dHash duplicate groups. Optional: `max_hamming` (default `6`). |
| `suggest_tags` | `asset_id` | Suggests zero-shot tags using installed local semantic models. For 3D assets it uses the stored visual views produced by Desktop with the same model. Optional: `model`, `device`, `library_only` (default `false`), `limit` (default `8`, max `32`). |
| `list_watch_folders` | *(none)* | Lists all configured watched auto-import folders (`id`, `folder_path`, `category_id`, `recursive`, `enabled`, `created_at_unix_ms`, `last_scan_unix_ms`). |
| `list_extensions` | *(none)* | Lists installed third-party extensions, host `extension_api_version`, enabled state, declared permissions, actions, sources, and any manifest load errors. |

---

## Opt-In Non-Destructive Write Tools (25 — Requires `--allow-write`, `Effect::Edits`)

Bulk asset tools accept either a single `asset_id` or an `asset_ids` array (up to 500 UUIDs).

### Asset Metadata, Organization & Reversible Trash

| Tool | Required args | Description & optional parameters |
| --- | --- | --- |
| `set_asset_tags` | `asset_id` or `asset_ids` | Adds (`add_tags`) and/or removes (`remove_tags`) tags, auto-creating missing tags, refreshing FTS5, and invalidating only the semantic text stage. |
| `set_asset_metadata` | `asset_id` or `asset_ids` | Updates `notes`, `rating` (`0`–`5`), `favorite` (`bool`), and/or `source_url`. |
| `set_asset_license` | `asset_id` or `asset_ids` | Updates per-asset `license_id` (e.g., `CC0-1.0`, `CC-BY-4.0`, `MIT`, `Commercial`, or empty/`Unspecified` to clear), `license_url`, `author_credit`, `rights_notes`, and/or `commercial_use` (`bool` \| `null`). |
| `set_asset_categories` | `category_id` (+ `asset_id`/`asset_ids`) | Attaches (`linked: true`, default) or detaches (`linked: false`) assets from a category UUID. |
| `set_asset_trashed` | `trashed` (+ `asset_id`/`asset_ids`) | Moves assets to reversible library Trash (`true`) or restores them (`false`). Never deletes files on disk. |
| `merge_duplicates` | `keep_asset_id`, `duplicate_asset_ids` | Merges tags, categories, notes, source URL, favorite flag, highest rating, and point comments into `keep_asset_id`. Optional `trash_duplicates` (default `false`, strictly reversible). |

### Categories, Smart Folders & Tags

| Tool | Required args | Description & optional parameters |
| --- | --- | --- |
| `create_category` | `name` | Creates a category, optionally nested under `parent_id`, with `icon` and `color`. |
| `move_category` | `category_id` | Reorders a category among its siblings (`position`, 0-based) and/or reparents it under `parent_id` (omit or pass empty string for top-level root). Rejects cycles and duplicate sibling names. |
| `create_smart_folder` | `name`, `rules` | Creates a Smart Folder with a `SmartFolderRules` JSON object, optional `icon` (default `sparkles`) and `color`. |
| `update_smart_folder` | `smart_folder_id`, `name`, `rules` | Updates an existing Smart Folder's name, rules, `icon`, or `color`. |
| `delete_smart_folder` | `smart_folder_id` | Deletes a Smart Folder definition (assets are untouched). |
| `update_tag` | `name` | Renames (`new_name`) and/or sets `color`, `parent`, and complete `aliases` array on an existing tag. |

### Point & Timed Comments

| Tool | Required args | Description |
| --- | --- | --- |
| `add_point_comment` | `asset_id`, `body` (+ `x`, `y` or `timestamp_ms`) | Adds a pinned point comment at normalized coordinates `x`, `y` in `[0.0, 1.0]`, or a timed video/audio comment at `timestamp_ms` (integer ms `>= 0`; `x`/`y` default to `0.5` when omitted). |
| `edit_point_comment` | `asset_id`, `comment_id`, `body` | Updates the text of an existing point or timed comment (preserving `timestamp_ms`). |
| `move_point_comment` | `asset_id`, `comment_id`, `x`, `y` | Moves an existing point comment to new `[0.0, 1.0]` coordinates. |
| `delete_point_comment` | `asset_id`, `comment_id` | Deletes a point or timed comment from an asset. |

### Sandboxed Import, Indexing, Offline OCR & Offline Embeddings

| Tool | Required args | Description & optional parameters |
| --- | --- | --- |
| `import_assets` | `paths` | Imports up to 200 local files residing inside `--automation-read-root` into a Linked or Managed library, with optional `category_id`. |
| `import_eagle` | `source` | Non-destructively imports an Eagle 1.x–4.x `.library` folder or `.eaglepack` archive residing inside `--automation-read-root` into a Linked or Managed library, preserving folders, tags, tag groups, ratings, notes, source URLs, point comments, Trash state, and compatible Smart Folders. Optional: `extract_dir` (inside `--automation-write-root`, required for `.eaglepack` into a Linked library), `skip_trashed` (default `false`), `no_smart_folders` (default `false`). |
| `index_library` | *(none)* | Reconciles file changes and extracts EXIF, dimensions, OkLab palettes, dHash, and native SVG/PDF text. Optional `limit`. |
| `run_ocr` | *(none)* | Runs local CPU OCR on one `asset_id` or pending assets (`limit` default `20`, `max_pages` default `20`, `force` default `false`). Reads raster images, including RGB JPEG-LS with interleaved scans, and scanned PDFs. Requires OCR models already installed and runs offline. A successful batch with unreadable inputs also returns `skipped` and `first_skipped_asset`. Skipped assets remain pending. A batch that skips every attempted asset returns the first error. |
| `embed_library` | *(none)* | Computes and stores local multimodal semantic embeddings for one `asset_id` or pending assets (`limit` default `20`, max `200`, `model` `standard` \| `max`, `device` `auto` \| `gpu` \| `cpu`). Uses already-installed models only; never downloads over the network. |

### Watched Folders (Auto-Import)

| Tool | Required args | Description & optional parameters |
| --- | --- | --- |
| `add_watch_folder` | `folder_path` | Registers an existing directory inside `--automation-read-root` (canonicalized & symlink-checked) as a watched folder. Optional `category_id` and `recursive` (`bool`, default `false`). Rejects watching inside a Managed library package. |
| `remove_watch_folder` | `watch_id` | Removes a watched folder configuration by UUID without deleting any files or cataloged assets. |
| `scan_watch_folders` | *(none)* | Scans all enabled watched folders (or one specific `watch_id`) within `--automation-read-root`, importing newly discovered supported files and running metadata indexing. |
| `run_extension_action` | `extension_id`, `action_id` | Runs an enabled local third-party extension action on selected `asset_id` / `asset_ids` with optional `options` and `output_dir`. Refuses extensions declaring `network` permission and enforces `--automation-write-root` on Linked produced files. |
