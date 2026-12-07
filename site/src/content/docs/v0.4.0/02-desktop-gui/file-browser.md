---
title: File Browser Workspace
description: Browse folders directly on disk, preview creative files in place, manage system Trash, and add selected files to any active library.
section: Desktop GUI
order: 3
version: v0.4.0
---

# File Browser Workspace

AssetCraft opens in the **File Browser** workspace at your home directory, letting you inspect, preview, and manage creative files directly on disk before deciding what belongs in a library.

## Navigation & Layout

- **Left sidebar:** **Places** (Home, Desktop, Documents, Downloads, Pictures, pinned folders) and **File system** (Root, Media, Mount points, **System Trash**).
- **Top bar:** Back/Forward/Up navigation, editable path bar, **Details / Thumbnails** layout switch, live folder filter box, and the **File actions** menu.
- **Details view:** Click any column header to sort, drag column headers to reorder columns, and drag column edges to resize them. The Thumbnails grid follows the same sort order.
- **Live thumbnails & previews:** Supported creative files render real thumbnails directly in the File Browser. Double-click any item (or use the Inspector preview button) to open the exact same native viewer used inside libraries.

## File Actions & Context Menus

Right-click any file, folder, or empty space — or open **File actions** in the top bar — to:

- **Add to active library:** Catalog selected files directly into the currently open Linked or Managed library.
- **Create folder / Rename:** Atomic rename is used on Linux and macOS; conflict-safe renaming never overwrites an existing sibling silently.
- **Copy, Cut & Paste:** Safe disk transfers with progress tracking and cross-filesystem rollback protection.
- **Open with default app / Reveal:** Launch unsupported or external formats with the OS default application (via `gio` on Linux, Launch Services on macOS, Shell on Windows).
- **Move to System Trash & Restore:** Native Trash integration on Linux (`gio` / FreeDesktop Trash), macOS (`NSFileManager`), and Windows (Shell COM). Open **System Trash** in the sidebar to inspect, restore, or empty trashed items.
- **Extract here (Linux):** Sandboxed archive extraction via Bubblewrap (`bwrap`) with `tar`, `unzip`, or `7z`.

## Directory Watching & Safety

The active directory is watched automatically for external filesystem changes. File mutations that overlap an active catalog job or an open Managed library package are guarded to prevent catalog corruption.
