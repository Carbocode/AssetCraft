---
title: Organization & Browsing
description: Organize assets with nested categories, hierarchical colored/aliased tags, ratings, favorites, notes, source URLs, point comments, and reversible Trash.
section: Desktop GUI
order: 4
version: v0.4.0
---

# Organization & Browsing

Once a Linked or Managed library is open, the sidebar displays its standard views (**All assets**, **Random**, **Recently added**, **Favorites**, **Untagged**, **All Tags**, **Trash**), followed by **Smart Folders** and **Categories**.

## Importing Files

- Click **Add files** in the toolbar, drag and drop files directly from your OS file manager into the window, or use **Add to active library** from the File Browser.
- If a category is currently selected, newly imported assets are automatically assigned to that category.
- Every imported asset is immediately queued for background metadata, OkLab color palette, dHash, and native SVG/PDF text extraction.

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
- **Point Comments (Image Viewer):** Switch on **Add point comment** in the image viewer toolbar, click any point on the image, and save your note. Numbered bubbles track creation order, can be clicked to edit/delete, and can be dragged to reposition. Coordinates are stored normalized (`0.0` to `1.0`) from the top-left corner.

## Reversible Library Trash

Moving an asset to **Trash** hides it from normal views without permanently deleting your files. Open **Trash** in the sidebar to **Restore** individual items or **Empty Trash** explicitly when you are ready.
