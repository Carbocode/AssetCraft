---
title: File Browser Workspace
description: Browse folders directly on disk, preview creative files in place, manage system Trash, and add selected files to any active library.
section: Desktop GUI
order: 3
version: next
---

# File Browser Workspace

AssetCraft opens in the **File Browser** workspace at your home directory, letting you inspect, preview, and manage creative files directly on disk before deciding what belongs in a library.

## Navigation & Layout

- **Left sidebar:** **Places** (Home, Desktop, Documents, Downloads, Pictures, pinned folders) and **File system** (Root, Media, Mount points, **System Trash**).
- **Sidebar toggles:** Use the buttons at either end of the top bar to show or hide Navigation and the Inspector. Each button is highlighted while its panel is open.
- **Top bar:** Back/Forward navigation, an interactive click-to-edit breadcrumb path bar (click the current folder or trailing space, or press `Ctrl/Cmd + L`, to edit; click the inline search button or press `Ctrl/Cmd + F` to filter the current folder) with attached **Parent folder** and **Refresh** buttons, **View** and **Sort** dropdown menus, and the **File actions** menu.
- **Details view:** Click any column header to sort, drag column headers to reorder columns, and drag column edges to resize them. The Thumbnails grid follows the same sort order.
- **Live thumbnails & previews:** Supported creative files render real thumbnails directly in the File Browser. Double-click any item (or use the Inspector preview button) to open the exact same native viewer used inside libraries.
- For files without thumbnails, the File Browser and libraries show the installed icon of the default application. A file-type icon appears when the system association or its icon is unavailable.

## File Actions & Context Menus

Right-click any file, folder, or empty space — or open **File actions** in the top bar — to:

- **Add to active library:** Catalog selected files directly into the currently open Linked or Managed library.
- **Create folder / Rename:** Atomic rename is used on Linux and macOS; conflict-safe renaming never overwrites an existing sibling silently.
- **Copy, Cut & Paste (Cross-Workspace & OS Clipboard):** Copy or cut files and folders to the native OS clipboard so you can paste them into another folder, into your OS file manager, or directly into an open AssetCraft **Linked** or **Managed** library. You can also paste files or images copied from external apps (or copied from an AssetCraft Library) into the current folder. Safe disk transfers include progress tracking and cross-filesystem rollback protection.
- **Drag-and-Drop to External Apps:** Drag selected assets from any **Linked** or **Managed** library (or files from the File Browser) outside the AssetCraft window to drop them into external applications (Finder, Explorer, Nautilus, Blender, GIMP, browsers, etc.). Managed assets are materialized automatically into a temporary staging folder that is cleaned up on library switch or exit. On Linux, external drag-out uses XDND v5 (`text/uri-list` and `x-special/gnome-copied-files`) on X11 and XWayland; on native Wayland sessions where the window runtime does not yet expose outbound `wl_data_device.start_drag`, use `Ctrl+C` / `Ctrl+V` or launch with `WINIT_UNIX_BACKEND=x11` to enable XWayland drag-out.
- **Undo & Redo (`Ctrl/Cmd+Z`, `Ctrl/Cmd+Shift+Z` / `Ctrl+Y`):** The File Browser maintains a dedicated Undo/Redo stack covering **Rename**, **Move**, **Create folder** (only removes empty folders), and **Move to System Trash** (restores from Trash on Linux and Windows).
- **Open with default app / Reveal:** Launch unsupported or external formats with the OS default application (via `gio` on Linux, Launch Services on macOS, Shell on Windows).
- **Move to System Trash & Restore:** Native Trash integration on Linux (`gio` / FreeDesktop Trash), macOS (`NSFileManager`), and Windows (Shell COM). Open **System Trash** in the sidebar to inspect, restore, or empty trashed items.
- **Extract here (Linux):** Sandboxed archive extraction via Bubblewrap (`bwrap`) with `tar`, `unzip`, or `7z`.

## Unified Keyboard Shortcuts

When no modal or text input is focused, the File Browser shares unified shortcuts with the Library workspace:

| Shortcut | Action |
| --- | --- |
| `Ctrl/Cmd + F` | Toggle inline folder search in the top bar |
| `Ctrl/Cmd + L` | Focus and edit the current folder path |
| `Ctrl/Cmd + A` | Select all visible items in the current folder |
| `Ctrl/Cmd + C` | Copy selected files/folders to the OS clipboard |
| `Ctrl/Cmd + X` | Cut selected files/folders for moving |
| `Ctrl/Cmd + V` | Paste files or clipboard images into the current folder |
| `Ctrl/Cmd + Z` | Undo the last File Browser action |
| `Ctrl/Cmd + Shift + Z` / `Ctrl + Y` | Redo the last undone File Browser action |
| `Delete` | Move selected items to System Trash |

## Directory Watching & Safety

The active directory is watched automatically for external filesystem changes. File mutations that overlap an active catalog job or an open Managed library package are guarded to prevent catalog corruption.
