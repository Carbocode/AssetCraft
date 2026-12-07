---
title: Organization & Browsing
description: Organize assets with nested categories, hierarchical colored/aliased tags, ratings, favorites, notes, source URLs, point comments, and reversible Trash.
section: Desktop GUI
order: 4
version: next
---

# Organization & Browsing

Once a Linked or Managed library is open, the sidebar displays its standard views (**All assets**, **Random**, **Recently added**, **Favorites**, **Untagged**, **All Tags**, **Trash**), followed by **Smart Folders** and **Categories**.

## Importing Files

- Click **Add files** in the toolbar, drag and drop files directly from your OS file manager into the window, use **Add to active library** from the File Browser, or press **`Ctrl/Cmd + V`** to paste files or raw images directly from the OS clipboard (including screenshots or files copied from the File Browser).
- Use **Import from Eagle…** in the Library menu to non-destructively import an Eagle 1.x–4.x `.library` folder or `.eaglepack` archive.
- If a category is currently selected, newly imported assets are automatically assigned to that category.
- Every imported asset is immediately queued for background metadata, C2PA/AI provenance, OkLab color palette, dHash, and native SVG/PDF text extraction.

## Layouts & Category Trees

- Switch between **Justified**, **Grid**, and **List** layouts from the top bar.
- Use the bottom zoom slider (or smaller/larger grid buttons) to resize thumbnails smoothly, and toggle captions on or off.
- **Nested category sections:** Opening a parent category displays its direct assets followed by ordered collapsible sections for each descendant category. Click a section header to collapse/expand a branch, or toggle **Hide subcategories** in the toolbar to view only direct items.
- Selecting a category in the sidebar while inside an asset viewer closes the viewer and opens that category immediately.

## Tags: Colors, Hierarchy & Aliases

- Add or remove tags directly in the right-hand **Inspector** (multiple tags can be added in one action).
- Open **All Tags** (or the **Tag Manager**) to:
  - Assign custom **accent colors** (rendered as swatches in the Tag Manager and Inspector chips).
  - Organize tags into a **parent/child hierarchy** (filtering by a parent tag automatically includes child tags).
  - Define **aliases** (e.g., `ui` → `interface`) so searches and filters expand synonyms automatically.

## Inspector Metadata & Point Comments

The right-hand **Inspector** shows file properties (format, dimensions, file size, EXIF/camera summary when available) alongside editable catalog metadata:

- **Rating (1–5 stars)** and **Favorite** toggle.
- **Notes** (autosaved cleanly before closing the app or switching libraries).
- **Source URL** for tracking where a reference came from.
- **Provenance & License:**
  - **C2PA Content Credentials:** Automatically inspects embedded C2PA/JUMBF manifests (status badge, generator, signer, title, and assertions) in pure Rust.
  - **AI Generation Metadata:** Detects and displays embedded AI generation metadata from C2PA assertions as well as PNG/JPEG/WebP chunks (Stable Diffusion / AUTOMATIC1111, ComfyUI, NovelAI, Midjourney, Adobe Firefly, etc.), including generator, model, prompt, negative prompt, seed, steps, CFG scale, and sampler.
  - **License & Rights Tracking:** Assign a license preset (`CC0-1.0`, `CC-BY-4.0`, `CC-BY-SA-4.0`, `MIT`, `Apache-2.0`, `Commercial`, `Proprietary`, or custom ID), author/credit, license URL (with quick-open link), commercial-use status, and rights notes.
- **Point Comments (Image Viewer):** Switch on **Add point comment** in the image viewer toolbar, click any point on the image, and save your note. Numbered bubbles track creation order, can be clicked to edit/delete, and can be dragged to reposition. Coordinates are stored normalized (`0.0` to `1.0`) from the top-left corner.

## Unified Keyboard Shortcuts, Clipboard & Undo/Redo

AssetCraft provides a unified shortcut and clipboard workflow across both **Linked** and **Managed** libraries:

| Shortcut | Action |
| --- | --- |
| `Ctrl/Cmd + A` | Select all visible assets in the current view |
| `Ctrl/Cmd + C` | Copy selected assets to the OS clipboard (paste into File Browser or external OS apps; Managed assets materialize cleanly) |
| `Ctrl/Cmd + X` | Cut selected assets from the current category to move them into another category |
| `Ctrl/Cmd + V` | Paste files or raw images from the OS clipboard into the active library (or move cut assets into the selected category) |
| `Ctrl/Cmd + Z` | Undo the last catalog edit (favorite, rating, tags, categories, notes, source URL, or Trash/Restore) |
| `Ctrl/Cmd + Shift + Z` / `Ctrl + Y` | Redo the last undone catalog edit |
| `Delete` | Move selected assets to reversible Library Trash |

The Library Undo/Redo stack is independent from the File Browser Undo/Redo stack and automatically resets when switching libraries.

## Reversible Library Trash

Moving an asset to **Trash** hides it from normal views without permanently deleting your files. Open **Trash** in the sidebar to **Restore** individual items or **Empty Trash** explicitly when you are ready.
