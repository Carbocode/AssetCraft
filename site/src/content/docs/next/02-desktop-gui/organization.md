---
title: Organization & Browsing
description: Organize assets with nested categories, hierarchical colored/aliased tags, ratings, favorites, notes, source URLs, point comments, and reversible Trash.
section: Desktop GUI
order: 4
version: next
---

# Organization & Browsing

Once a Linked or Managed library is open, the sidebar displays its standard views (**All assets**, **Random**, **Recently added**, **Favorites**, **Untagged**, **All Tags**, **Trash**), followed by **Smart Folders** and **Categories**.

Use the **Navigation** and **Inspector** toggles at opposite ends of the top bar to show or hide each sidebar. A highlighted button indicates an open panel.

At startup, AssetCraft checks the catalog files of recent libraries. If any are missing, choose **Remove references** to remove those entries from the library list, or **Keep references** to leave them available for later, for example when a drive is disconnected.

## Importing Files & Watched Folders

- Click **Add files** in the toolbar, drag and drop files directly from your OS file manager into the window, use **Add to active library** from the File Browser, or press **`Ctrl/Cmd + V`** to paste files or raw images directly from the OS clipboard (including screenshots or files copied from the File Browser).
- Use **Import from Eagle…** in the Library menu to non-destructively import an Eagle 1.x–4.x `.library` folder or `.eaglepack` archive.
- Open **Watched Folders…** from the library menu to register local directories for automatic background import (with optional target category, recursive subfolder scanning, enable/disable toggle, and **Scan now**). While the library is open, AssetCraft monitors enabled watched folders in the background with debouncing and automatically imports and indexes newly completed supported files, including text files, without blocking the UI.
- If a category is currently selected during manual import, newly imported assets are automatically assigned to that category.
- Every imported asset is immediately queued for background metadata, C2PA/AI provenance, OkLab color palette, dHash, and native SVG/PDF text extraction.

## Drag-Out & Exporting Assets

- Drag selected items from the **Library grid** onto any **Category** to organize them, or onto any folder in the **Places** / **File system** sidebar to copy/export them to disk. Both Linked and Managed libraries are supported (Managed assets are safely materialized via a desktop-owned temporary staging directory that is automatically cleaned up on library switch and exit).
- Drag selected items from the **File Browser grid** onto folders to move/copy them, or onto the **Library** section in the sidebar to import them.
- **Platform capability note (external OS drag-out):** Native OS-level outbound drag-and-drop to external applications (Finder, Explorer, Nautilus, PhotoCraft, Blender) is not yet exposed by `craft::ui::runtime::drag` (`craft-libs` currently provides in-process/cross-viewport drag and inbound OS file drops only, and AssetCraft keeps zero `unsafe` UI platform bindings). Use drag-to-Places/File system, **Reveal in File Manager**, or **Open** for external app handoff until `craft-libs` exposes a safe outbound OS drag API.

## Layouts, Sorting & Category Trees

- Switch between **Justified**, **Grid**, and **List** layouts from the **View** dropdown in the top bar. **Justified** view preserves each asset's aspect ratio (using catalog metadata immediately and decoded thumbnail dimensions when ready) while clamping extreme ratios so wide panoramas and tall strips never overflow or distort.
- Open the **Sort** menu in the top bar to sort by **Default order**, **Name A–Z**, **Name Z–A**, **Newest added**, **Oldest added**, or **Random / Shuffle** (with a **Reshuffle** action and shortcut to generate a fresh shuffle order in any view).
- Use the bottom zoom slider (or smaller/larger grid buttons) to resize thumbnails smoothly, and toggle captions on or off.
- **Animated Grid Hover Preview:** Hovering an animated GIF, WebP, PNG, Lottie, dotLottie, or video tile in a Linked library, Managed library, or File Browser grid plays a lightweight, memory- and frame-rate-bounded preview directly inside the tile and stops immediately when the pointer leaves. For animated images, Desktop samples up to 24 frames across the full animation, with a maximum edge of 256 pixels and an 8 MiB preview budget. Toggle **Animated hover previews** in **Preferences → General** (`Ctrl/Cmd + ,`) or the Library actions menu to disable or re-enable this behavior (enabled by default).
- **Drag-and-drop category reordering & reparenting:** Drag any category in the sidebar between rows to reorder it (or drag past the bottom to move it to the top level), or drop it directly onto another category to nest it as a subcategory. Category moves persist in the catalog and support **Undo / Redo** (`Ctrl/Cmd + Z` / `Ctrl/Cmd + Shift + Z`) in both Linked and Managed libraries. You can also right-click a nested category and choose **Move to top level**.
- **Recursive category item counts:** Parent categories display the total count of unique non-trashed assets across themselves and all nested descendant subcategories (assets assigned to both a parent and a child are counted once).
- **Nested category sections:** Opening a parent category displays its direct assets followed by ordered collapsible sections for each descendant category. Click a section header to collapse/expand a branch, or toggle **Hide subcategories** in the bottom status bar (next to the thumbnail details toggle) to view only direct items.
- Selecting a category in the sidebar while inside an asset viewer closes the viewer and opens that category immediately.

## Tags: Colors, Hierarchy & Aliases

- Add or remove tags directly in the right-hand **Inspector** (multiple tags can be added in one action). Click **Add tag** and check tags to select them. The **Selected** pills stay visible as you filter. Click a pill’s × to remove it from the selection. Press **Enter** on an exact match to apply it with your selection. For a new name, press **Enter** or click **Create & add** to create and apply it with your selection.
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
- **Timed Comments (Video & Audio Viewers):** Click **Add timed comment** in the video or audio viewer toolbar (or **Add** in the Inspector's **Timed comments** section) to capture the current playback timestamp (`MM:SS` / `HH:MM:SS`). Numbered markers appear directly along the scrub bar and in the Inspector list; clicking any marker or timestamp seeks immediately to that moment and opens the comment popup to read, edit, or delete.

## Unified Keyboard Shortcuts, Quick Preview, Clipboard & Undo/Redo

AssetCraft provides a unified, customizable shortcut and clipboard workflow across both **Linked** and **Managed** libraries (and the File Browser). Customize or reset any binding in **Preferences → Keyboard Shortcuts** (`Ctrl/Cmd + ,`):

| Default Shortcut | Action |
| --- | --- |
| `Space` | **Quick Preview** — open the selected asset or file in the viewer. Configurable in **Preferences → Keyboard Shortcuts → Quick Preview behavior** between **Hybrid** (default: quick tap stays open until pressed again / `Esc`, holding closes on release), **Toggle** (press to open/close), and **Hold** (closes immediately on key release). When kept open on video/audio, `Space` continues to toggle playback and `Esc` closes the viewer |
| `Ctrl/Cmd + A` | Select all visible assets in the current view |
| `Ctrl/Cmd + C` | Copy selected assets to the OS clipboard (paste into File Browser or external OS apps; Managed assets materialize cleanly) |
| `Ctrl/Cmd + X` | Cut selected assets from the current category to move them into another category |
| `Ctrl/Cmd + V` | Paste files or raw images from the OS clipboard into the active library (or move cut assets into the selected category) |
| `Ctrl/Cmd + Z` | Undo the last catalog edit (favorite, rating, tags, categories, category moves, notes, source URL, or Trash/Restore) |
| `Ctrl/Cmd + Shift + Z` / `Ctrl + Y` | Redo the last undone catalog edit |
| `Delete` | Move selected assets to reversible Library Trash |
| `Ctrl/Cmd + F` | Focus the search bar |
| `Ctrl/Cmd + B` | Toggle the Navigation sidebar |
| `Ctrl/Cmd + I` | Toggle the Inspector sidebar |
| `Ctrl/Cmd + Shift + R` | Switch to **Random / Shuffle** sort and reshuffle |

The Library Undo/Redo stack is independent from the File Browser Undo/Redo stack and automatically resets when switching libraries.

## Reversible Library Trash

Moving an asset to **Trash** hides it from normal views without permanently deleting your files. Open **Trash** in the sidebar to **Restore** individual items or **Empty Trash** explicitly when you are ready.
