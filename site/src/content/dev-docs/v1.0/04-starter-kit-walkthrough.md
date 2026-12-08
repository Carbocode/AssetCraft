---
title: "Starter Kit Walkthrough & Testing"
description: "Build, install, and test your first AssetCraft extension using the zero-dependency Starter Kit example."
section: "Guides"
order: 4
version: "v1.0"
---

# Starter Kit Walkthrough & Testing

The repository includes a complete, zero-dependency Python 3 reference extension at `examples/extensions/starter-kit/`:

- `manifest.json` — declares Extension API `1.0`, two Actions (`auto_tag_format` and `create_svg_card`), and one Source (`starter_svgs`).
- `extension.py` — implements the JSON-RPC 2.0 `stdio` loop using only Python's standard library.

## Testing Locally with `ASSETCRAFT_EXTENSIONS_DIR`

You can test any extension in complete isolation without touching your personal AssetCraft settings by setting `ASSETCRAFT_EXTENSIONS_DIR`:

```bash
export ASSETCRAFT_EXTENSIONS_DIR=/tmp/my-ext-sandbox
mkdir -p "$ASSETCRAFT_EXTENSIONS_DIR"
cp -r examples/extensions/starter-kit "$ASSETCRAFT_EXTENSIONS_DIR/"

# 1. Discover and inspect the extension
assetcraft-cli ext-list

# 2. Enable it (opt-in)
assetcraft-cli ext-enable com.assetcraft.starter-kit

# 3. Run an enrich action on an asset
assetcraft-cli ext-run /path/to/library.assetcraft.sqlite \
  com.assetcraft.starter-kit:auto_tag_format \
  --asset <asset-uuid> \
  --option extra_tag=reviewed

# 4. Run a file-producing action (saved alongside original in Linked, or imported in Managed)
assetcraft-cli ext-run /path/to/library.assetcraft.sqlite \
  com.assetcraft.starter-kit:create_svg_card \
  --asset <asset-uuid> \
  --option accent=#10b981

# 5. Search and import from a Source
assetcraft-cli ext-search com.assetcraft.starter-kit:starter_svgs grid
assetcraft-cli ext-import /path/to/library.assetcraft.sqlite \
  com.assetcraft.starter-kit:starter_svgs grid-4x4 \
  --variant dark \
  --dest /tmp/downloaded-assets
```

## Wrapping Existing CLI Tools (e.g. Fab/Megascans, Blender, Godot)

Because extensions communicate over `stdio` JSON-RPC 2.0, you can wrap any existing Rust, Python, or Go CLI tool in ~100 lines:

- **External Asset Stores (Fab / Megascans, Poly Haven, AmbientCG):** declare a `source` capability with `"auth": "oauth_code"` (or `"none"`), implement `source/search` and `source/download` into `staging_dir`, and let AssetCraft handle importing into Linked or Managed libraries.
- **DCC Exporters (Blender, Godot, Unreal) & Format Converters:** declare an `action` capability with `"category": "export"` or `"transform"`, read the resolved/materialized file paths from `assets[]`, and write any derived outputs into `output_dir`.
