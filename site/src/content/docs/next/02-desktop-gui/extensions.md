---
title: "Third-Party Extensions"
description: "Install, enable, configure, and run third-party Actions and Asset Sources in AssetCraft on both Linked and Managed libraries."
section: "Desktop GUI"
order: 9
version: "next"
---

# Third-Party Extensions

AssetCraft supports **third-party extensions** so you can connect external asset marketplaces (such as Fab/Megascans or Poly Haven), export to DCC tools (such as Blender or Godot), convert/compress files, or run custom auto-tagging workflows — without bloating the core app.

## Installing & Enabling Extensions

1. Open the Library menu (`⋮`) and select **Extensions…**.
2. Click **Open folder** to open your extensions directory (`<data_dir>/AssetCraft/extensions/`).
3. Place any extension folder (containing a `manifest.json`) inside that directory and click **Reload**.
4. Review the extension's **declared permissions** (e.g., *Read selected assets*, *Update asset metadata & tags*, *Produce files for import*, *Network access*, *Launch external programs*) and toggle **Enabled** to opt in.
5. If the extension declares settings (such as an API token, tag prefix, or external tool path), click **Settings…** to configure them natively inside AssetCraft.

> All discovered extensions start **disabled by default** until you explicitly enable them.

## Running Extension Actions

Right-click one or more assets in your library and choose **Extensions → `<Extension> — <Action>`**. Only enabled actions matching the selected file types appear.

- **Enrich actions** (e.g., auto-tagging, metadata extraction) update the selected assets in place.
- **Export / Transform actions** (e.g., format conversion, reference cards, DCC export) can produce new files:
  - In a **Linked** library, produced files are saved **alongside the original file** (using collision-safe filenames so originals are never overwritten) and automatically linked into your catalog.
  - In a **Managed** library, produced files are imported directly into the `.assetcraft` package.

## Browsing Extension Sources

When you have at least one enabled **Source** extension:

1. Open the Library menu (`⋮`) and choose **Browse Extension Sources…**.
2. Pick a source, sign in if the source requires authentication, and run a search with optional filters.
3. Choose a variant and click **Download & Import**:
   - In a **Linked** library, AssetCraft asks you to choose a destination folder on disk (remembered per library and source), saves the downloaded files there, and links them into your catalog.
   - In a **Managed** library, downloaded files are imported directly into the `.assetcraft` package.

## Building Your Own Extension

AssetCraft's Extension API is versioned independently from the app (currently **Extension API `v1.0`**) and uses simple JSON-RPC 2.0 over `stdio` — you can write extensions in Python, Rust, Node.js, or Go.

- See the **[Extension API Developer Documentation](/dev-docs/v1.0/)** for the full manifest schema and protocol reference.
- See `examples/extensions/starter-kit/` in the repository for a zero-dependency Python 3 template.
