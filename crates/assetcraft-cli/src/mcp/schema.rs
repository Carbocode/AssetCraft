use craft::mcp_server::{Effect, object, string, tool};
use serde_json::{Value, json};

fn catalog_prop() -> Value {
    string(
        "Absolute path to an AssetCraft library (.assetcraft.sqlite or managed .assetcraft folder). Optional when the server was started with --catalog.",
    )
}

fn asset_ids_prop() -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": "Bulk list of asset UUIDs (up to 500). Can be used instead of or alongside asset_id."
    })
}

pub(super) fn read_only_tools() -> Vec<Value> {
    let cat = catalog_prop();
    vec![
        tool(
            "library_info",
            "Library Info",
            "Return summary counts, library kind (linked/managed), and installed local AI model status.",
            object(json!({ "catalog": cat.clone() }), &[]),
            Effect::ReadOnly,
        ),
        tool(
            "list_categories",
            "List Library Categories",
            "List all categories (folders) in the library ordered by sort_order with their UUIDs, parent hierarchy, appearance, sort_order, and recursive deduplicated asset counts.",
            object(json!({ "catalog": cat.clone() }), &[]),
            Effect::ReadOnly,
        ),
        tool(
            "list_tags",
            "List Library Tags",
            "List all tags in the library with counts, colors, parent hierarchy, and aliases.",
            object(json!({ "catalog": cat.clone() }), &[]),
            Effect::ReadOnly,
        ),
        tool(
            "list_smart_folders",
            "List Smart Folders",
            "List all saved Smart Folders and their structured filter rules.",
            object(json!({ "catalog": cat.clone() }), &[]),
            Effect::ReadOnly,
        ),
        tool(
            "search_assets",
            "Search Assets",
            "Search assets using keyword (FTS5), hybrid (FTS5 + semantic), or semantic mode with optional tag, category, color, smart folder, and property filters.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "query": string("Plain-text or natural-language search query."),
                    "mode": {
                        "type": "string",
                        "enum": ["keyword", "hybrid", "semantic"],
                        "description": "Search mode (default: keyword)."
                    },
                    "model": {
                        "type": "string",
                        "enum": ["standard", "max"],
                        "description": "Semantic model profile for hybrid/semantic search (default: standard)."
                    },
                    "device": {
                        "type": "string",
                        "enum": ["auto", "gpu", "cpu"],
                        "description": "Compute device preference for semantic search (default: auto)."
                    },
                    "tag": string("Filter by tag name (expands aliases and sub-tags)."),
                    "category_id": string("Filter by category UUID (from list_categories)."),
                    "smart_folder": string("Apply a Smart Folder's rules by name or UUID."),
                    "color_hex": string("Filter by perceptual OkLab color match (e.g. #3b82f6)."),
                    "color_tolerance": {
                        "type": "number",
                        "description": "OkLab color distance tolerance (default: 0.16)."
                    },
                    "orientation": {
                        "type": "string",
                        "enum": ["landscape", "portrait", "square"],
                        "description": "Filter by image/media orientation."
                    },
                    "min_rating": {
                        "type": "integer",
                        "description": "Minimum star rating (1 to 5)."
                    },
                    "favorite_only": { "type": "boolean", "description": "Only return favorited assets." },
                    "untagged_only": { "type": "boolean", "description": "Only return untagged assets." },
                    "has_alpha": { "type": "boolean", "description": "Filter by real alpha transparency." },
                    "is_animated": { "type": "boolean", "description": "Filter by animated images/media." },
                    "is_hdr": { "type": "boolean", "description": "Filter by HDR assets." },
                    "has_text": { "type": "boolean", "description": "Filter by assets with extracted native or OCR text." },
                    "has_c2pa": { "type": "boolean", "description": "Filter by assets containing C2PA Content Credentials." },
                    "is_ai_generated": { "type": "boolean", "description": "Filter by assets detected as AI-generated (via C2PA or embedded generator metadata)." },
                    "license": string("Filter by license ID (e.g. CC0-1.0, MIT, 'any', or 'none')."),
                    "formats": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Restrict to specific format identifiers (e.g. [\"png\", \"svg\"])."
                    },
                    "limit": { "type": "integer", "description": "Maximum results to return (default: 50, max: 200)." },
                    "offset": { "type": "integer", "description": "Pagination offset (default: 0)." }
                }),
                &[],
            ),
            Effect::ReadOnly,
        ),
        tool(
            "find_similar",
            "Find Visually Similar Assets",
            "Find assets visually similar to an existing asset_id or an external image_path (within --automation-read-root).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Reference asset UUID already indexed in the catalog."),
                    "image_path": string("Path to an external image file inside --automation-read-root."),
                    "model": {
                        "type": "string",
                        "enum": ["standard", "max"],
                        "description": "Semantic model profile (default: standard)."
                    },
                    "device": {
                        "type": "string",
                        "enum": ["auto", "gpu", "cpu"],
                        "description": "Compute device preference (default: auto)."
                    },
                    "limit": { "type": "integer", "description": "Maximum matches to return (default: 20, max: 100)." }
                }),
                &[],
            ),
            Effect::ReadOnly,
        ),
        tool(
            "get_asset",
            "Get Asset Details",
            "Return full metadata, EXIF, provenance (C2PA / AI generation), license/rights, dominant palette, tags, categories, notes, source URL, native/OCR text, and point comments for one asset.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Asset UUID.")
                }),
                &["asset_id"],
            ),
            Effect::ReadOnly,
        ),
        tool(
            "read_text_preview",
            "Read Text Preview",
            "Read a text asset as UTF-8. Returns the preview and a truncation flag for files over 128 KiB. The source must be inside an authorized --automation-read-root.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Text asset UUID.")
                }),
                &["asset_id"],
            ),
            Effect::ReadOnly,
        ),
        tool(
            "read_blender_preview",
            "Read Blender Preview",
            "Return the saved scene thumbnail from a Blender project as a PNG image. The source must be inside an authorized --automation-read-root.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Blender project asset UUID.")
                }),
                &["asset_id"],
            ),
            Effect::ReadOnly,
        ),
        tool(
            "export_palette",
            "Export Asset Palette",
            "Format an asset's extracted dominant color palette as GIMP Palette (.gpl), CSS variables, Tailwind @theme, or Craft Swatches JSON.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Asset UUID."),
                    "format": {
                        "type": "string",
                        "enum": ["gpl", "css", "tailwind", "json"],
                        "description": "Target export format."
                    }
                }),
                &["asset_id", "format"],
            ),
            Effect::ReadOnly,
        ),
        tool(
            "find_duplicates",
            "Find Duplicates",
            "Find exact SHA-256 and perceptual visual duplicate groups in the library.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "max_hamming": {
                        "type": "integer",
                        "description": "Maximum 64-bit dHash Hamming distance for visual duplicates (default: 6)."
                    }
                }),
                &[],
            ),
            Effect::ReadOnly,
        ),
        tool(
            "suggest_tags",
            "Suggest Semantic Tags",
            "Suggest zero-shot tags for an asset using installed local semantic models (requires semantic models installed).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Asset UUID."),
                    "model": {
                        "type": "string",
                        "enum": ["standard", "max"],
                        "description": "Semantic model profile (default: standard)."
                    },
                    "device": {
                        "type": "string",
                        "enum": ["auto", "gpu", "cpu"],
                        "description": "Compute device preference (default: auto)."
                    },
                    "library_only": {
                        "type": "boolean",
                        "description": "Restrict suggestions to existing library tags only (default: false)."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum tag suggestions to return (default: 8, max: 32)."
                    }
                }),
                &["asset_id"],
            ),
            Effect::ReadOnly,
        ),
        tool(
            "list_watch_folders",
            "List Watched Folders",
            "List all watched auto-import folders configured for this library (works on both Linked and Managed libraries).",
            object(json!({ "catalog": cat }), &[]),
            Effect::ReadOnly,
        ),
        tool(
            "list_extensions",
            "List Installed Extensions",
            "List installed third-party AssetCraft extensions, their enabled status, declared permissions, actions, sources, and any manifest load errors.",
            object(json!({}), &[]),
            Effect::ReadOnly,
        ),
    ]
}

pub(super) fn write_tools() -> Vec<Value> {
    let cat = catalog_prop();
    vec![
        tool(
            "set_asset_tags",
            "Update Asset Tags",
            "Add and/or remove tags on one or multiple assets (auto-creates missing library tags, updates FTS5, and invalidates semantic text stage).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Single asset UUID."),
                    "asset_ids": asset_ids_prop(),
                    "add_tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Tags to add."
                    },
                    "remove_tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Tags to remove."
                    }
                }),
                &[],
            ),
            Effect::Edits,
        ),
        tool(
            "set_asset_metadata",
            "Update Asset Metadata",
            "Update notes, rating (0-5), favorite state, or source URL on one or multiple assets (non-destructive).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Single asset UUID."),
                    "asset_ids": asset_ids_prop(),
                    "notes": string("Replacement notes text."),
                    "rating": { "type": "integer", "description": "Star rating from 0 to 5." },
                    "favorite": { "type": "boolean", "description": "Favorite flag." },
                    "source_url": string("Source URL.")
                }),
                &[],
            ),
            Effect::Edits,
        ),
        tool(
            "set_asset_license",
            "Update Asset License & Rights",
            "Update per-asset license ID, author/credit, license URL, commercial use flag, or rights notes on one or multiple assets (non-destructive).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Single asset UUID."),
                    "asset_ids": asset_ids_prop(),
                    "license_id": string("License identifier (e.g. CC0-1.0, CC-BY-4.0, MIT, Apache-2.0, Commercial, Proprietary, or empty/Unspecified to clear)."),
                    "license_url": string("URL to the license text or attribution source."),
                    "author_credit": string("Author or creator attribution string."),
                    "rights_notes": string("Additional licensing or rights notes."),
                    "commercial_use": {
                        "type": ["boolean", "null"],
                        "description": "true if commercial use is permitted, false if restricted, or null to clear."
                    }
                }),
                &[],
            ),
            Effect::Edits,
        ),
        tool(
            "set_asset_categories",
            "Assign or Remove Asset Category",
            "Attach or detach one or multiple assets to/from a category UUID.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Single asset UUID."),
                    "asset_ids": asset_ids_prop(),
                    "category_id": string("Target category UUID (from list_categories)."),
                    "linked": {
                        "type": "boolean",
                        "description": "true to add assets to the category, false to remove them (default: true)."
                    }
                }),
                &["category_id"],
            ),
            Effect::Edits,
        ),
        tool(
            "set_asset_trashed",
            "Trash or Restore Assets",
            "Move one or multiple assets to the library Trash or restore them (reversible; never deletes files on disk).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Single asset UUID."),
                    "asset_ids": asset_ids_prop(),
                    "trashed": {
                        "type": "boolean",
                        "description": "true to move to Trash, false to restore."
                    }
                }),
                &["trashed"],
            ),
            Effect::Edits,
        ),
        tool(
            "create_category",
            "Create Category",
            "Create a new category (folder) in the library, optionally nested under parent_id.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "name": string("Category name."),
                    "parent_id": string("Optional parent category UUID."),
                    "icon": string("Optional icon identifier (e.g. 'folder', 'palette', 'image')."),
                    "color": string("Optional accent color hex or token.")
                }),
                &["name"],
            ),
            Effect::Edits,
        ),
        tool(
            "move_category",
            "Move or Reorder Category",
            "Reorder a category among its siblings and/or reparent it under another category (or top-level root when parent_id is omitted or empty).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "category_id": string("UUID of the category to move (from list_categories)."),
                    "parent_id": string("Optional new parent category UUID; omit or pass empty string to move to top level."),
                    "position": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Optional 0-based target index among siblings under parent_id (appends to end if omitted)."
                    }
                }),
                &["category_id"],
            ),
            Effect::Edits,
        ),
        tool(
            "create_smart_folder",
            "Create Smart Folder",
            "Create a new saved Smart Folder with structured filter rules.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "name": string("Unique Smart Folder name."),
                    "rules": {
                        "type": "object",
                        "description": "SmartFolderRules object (query, include_tags, exclude_tags, formats, colors, min_rating, favorite_only, untagged_only, has_alpha, is_animated, is_hdr, has_text, orientation, min_width, min_height, source_url_contains)."
                    },
                    "icon": string("Optional icon identifier (default: 'sparkles')."),
                    "color": string("Optional accent color.")
                }),
                &["name", "rules"],
            ),
            Effect::Edits,
        ),
        tool(
            "update_smart_folder",
            "Update Smart Folder",
            "Update an existing Smart Folder's name, rules, or appearance.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "smart_folder_id": string("Smart Folder UUID."),
                    "name": string("Smart Folder name."),
                    "rules": {
                        "type": "object",
                        "description": "SmartFolderRules object."
                    },
                    "icon": string("Optional icon identifier."),
                    "color": string("Optional accent color.")
                }),
                &["smart_folder_id", "name", "rules"],
            ),
            Effect::Edits,
        ),
        tool(
            "delete_smart_folder",
            "Delete Smart Folder",
            "Delete a saved Smart Folder definition (assets are untouched).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "smart_folder_id": string("Smart Folder UUID.")
                }),
                &["smart_folder_id"],
            ),
            Effect::Edits,
        ),
        tool(
            "update_tag",
            "Update Tag Metadata",
            "Rename a tag and/or update its color, parent tag, and aliases.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "name": string("Existing tag name."),
                    "new_name": string("Optional new tag name (defaults to existing name)."),
                    "color": string("Optional hex color (e.g. '#3b82f6'); omit or empty to clear."),
                    "parent": string("Optional parent tag name; omit or empty to clear."),
                    "aliases": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Complete list of aliases for this tag."
                    }
                }),
                &["name"],
            ),
            Effect::Edits,
        ),
        tool(
            "add_point_comment",
            "Add Point or Timed Comment",
            "Add a pinned point comment at normalized coordinates [x, y] (0.0 to 1.0) on an image, or a timed comment at `timestamp_ms` on a video or audio asset.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Asset UUID."),
                    "x": { "type": "number", "description": "Horizontal coordinate in [0.0, 1.0]. Defaults to 0.5 when `timestamp_ms` is provided." },
                    "y": { "type": "number", "description": "Vertical coordinate in [0.0, 1.0]. Defaults to 0.5 when `timestamp_ms` is provided." },
                    "timestamp_ms": { "type": "integer", "minimum": 0, "description": "Optional playback timestamp in milliseconds for video/audio timed comments." },
                    "body": string("Comment text.")
                }),
                &["asset_id", "body"],
            ),
            Effect::Edits,
        ),
        tool(
            "edit_point_comment",
            "Edit Point Comment",
            "Update the text of an existing point comment on an asset.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Asset UUID."),
                    "comment_id": { "type": "integer", "description": "Point comment ID." },
                    "body": string("Updated comment text.")
                }),
                &["asset_id", "comment_id", "body"],
            ),
            Effect::Edits,
        ),
        tool(
            "move_point_comment",
            "Move Point Comment",
            "Move an existing point comment to new normalized coordinates [x, y] (0.0 to 1.0).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Asset UUID."),
                    "comment_id": { "type": "integer", "description": "Point comment ID." },
                    "x": { "type": "number", "description": "New horizontal coordinate in [0.0, 1.0]." },
                    "y": { "type": "number", "description": "New vertical coordinate in [0.0, 1.0]." }
                }),
                &["asset_id", "comment_id", "x", "y"],
            ),
            Effect::Edits,
        ),
        tool(
            "delete_point_comment",
            "Delete Point Comment",
            "Delete a point comment from an asset.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Asset UUID."),
                    "comment_id": { "type": "integer", "description": "Point comment ID." }
                }),
                &["asset_id", "comment_id"],
            ),
            Effect::Edits,
        ),
        tool(
            "import_assets",
            "Import Local Files",
            "Import local files (must reside inside --automation-read-root) into a Linked or Managed library, optionally assigning them to a category.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "File paths inside --automation-read-root to import (up to 200)."
                    },
                    "category_id": string("Optional category UUID to assign imported assets to.")
                }),
                &["paths"],
            ),
            Effect::Edits,
        ),
        tool(
            "import_eagle",
            "Import Eagle Library or Pack",
            "Non-destructively import an Eagle .library directory or .eaglepack archive (Eagle 1.x–4.x) from inside --automation-read-root into the catalog, preserving nested folders, tags, tag groups, ratings, notes, source URLs, point comments, Trash state, and compatible Smart Folders. Works on both Linked and Managed libraries.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "source": string("Path to an Eagle .library directory or .eaglepack file inside --automation-read-root."),
                    "extract_dir": string("Optional directory inside --automation-write-root where .eaglepack originals are extracted before linking (required when importing .eaglepack into a Linked library)."),
                    "skip_trashed": {
                        "type": "boolean",
                        "description": "Skip Eagle items marked as deleted/trashed instead of importing them into Trash (default: false)."
                    },
                    "no_smart_folders": {
                        "type": "boolean",
                        "description": "Skip importing Eagle smart folders (default: false)."
                    }
                }),
                &["source"],
            ),
            Effect::Edits,
        ),
        tool(
            "index_library",
            "Reconcile & Index Library Metadata",
            "Reconcile file changes and extract EXIF, dimensions, dominant color palettes, pHash, and native SVG/PDF text (100% local, zero network).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "limit": {
                        "type": "integer",
                        "description": "Maximum unindexed assets to process (default: all)."
                    }
                }),
                &[],
            ),
            Effect::Edits,
        ),
        tool(
            "run_ocr",
            "Run Local OCR",
            "Run local CPU OCR on one asset_id or pending assets (only when OCR models are already installed; never downloads models over the network).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Optional single asset UUID to OCR."),
                    "limit": {
                        "type": "integer",
                        "description": "Maximum pending assets to process when asset_id is omitted (default: 20)."
                    },
                    "max_pages": {
                        "type": "integer",
                        "description": "Maximum PDF pages per asset (default: 20)."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Force OCR even if OCR or PDF native text already exists (default: false)."
                    }
                }),
                &[],
            ),
            Effect::Edits,
        ),
        tool(
            "merge_duplicates",
            "Merge Duplicate Assets",
            "Merge tags, categories, notes, source URL, favorite status, highest rating, and point comments from duplicate assets into one kept asset, optionally moving duplicates to reversible Trash (never permanently purges).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "keep_asset_id": string("Asset UUID to keep and receive merged metadata."),
                    "duplicate_asset_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Duplicate asset UUIDs to merge into keep_asset_id."
                    },
                    "trash_duplicates": {
                        "type": "boolean",
                        "description": "Move merged duplicate assets to reversible Trash (default: false)."
                    }
                }),
                &["keep_asset_id", "duplicate_asset_ids"],
            ),
            Effect::Edits,
        ),
        tool(
            "embed_library",
            "Build Local Semantic Embeddings",
            "Compute and store local multimodal semantic embeddings for one asset_id or pending assets using already-installed models only (never downloads models over the network).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "asset_id": string("Optional single asset UUID to embed."),
                    "limit": {
                        "type": "integer",
                        "description": "Maximum pending assets to embed when asset_id is omitted (default: 20, max: 200)."
                    },
                    "model": string("Model profile: standard or max (default: standard)."),
                    "device": string("Compute device: auto, gpu, or cpu (default: auto).")
                }),
                &[],
            ),
            Effect::Edits,
        ),
        tool(
            "add_watch_folder",
            "Add Watched Folder",
            "Register a local directory (within --automation-read-root) as an auto-import watched folder for this library. Rejects watching inside a Managed library package.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "folder_path": string("Absolute path to an existing directory inside --automation-read-root."),
                    "category_id": string("Optional target category UUID to assign imported assets."),
                    "recursive": {
                        "type": "boolean",
                        "description": "Whether to recursively scan subdirectories (default: false)."
                    }
                }),
                &["folder_path"],
            ),
            Effect::Edits,
        ),
        tool(
            "remove_watch_folder",
            "Remove Watched Folder",
            "Remove a watched folder configuration by UUID (never deletes files on disk or cataloged assets).",
            object(
                json!({
                    "catalog": cat.clone(),
                    "watch_id": string("Watched folder UUID (from list_watch_folders).")
                }),
                &["watch_id"],
            ),
            Effect::Edits,
        ),
        tool(
            "scan_watch_folders",
            "Scan Watched Folders",
            "Scan enabled watched folders (or one specific watch_id) within --automation-read-root, importing newly discovered supported files and indexing them.",
            object(
                json!({
                    "catalog": cat.clone(),
                    "watch_id": string("Optional single watched folder UUID to scan; omit to scan all enabled watched folders.")
                }),
                &[],
            ),
            Effect::Edits,
        ),
        tool(
            "run_extension_action",
            "Run Extension Action",
            "Run an enabled local third-party extension action on selected assets (refuses extensions declaring network permission; Linked outputs must stay within --automation-write-root).",
            object(
                json!({
                    "catalog": cat,
                    "extension_id": string("Installed and enabled extension ID (from list_extensions)."),
                    "action_id": string("Action capability ID declared by the extension."),
                    "asset_id": string("Single asset UUID."),
                    "asset_ids": asset_ids_prop(),
                    "output_dir": string("Optional destination directory inside --automation-write-root for Linked library produced files."),
                    "options": {
                        "type": "object",
                        "description": "Optional key-value options matching the action's declared schema."
                    }
                }),
                &["extension_id", "action_id"],
            ),
            Effect::Edits,
        ),
    ]
}
