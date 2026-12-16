---
title: Color Palettes & Craft Link IPC
description: Extract and export deterministic OkLab color palettes and connect AssetCraft libraries to other Craft Suite apps via Craft Link IPC.
section: Desktop GUI
order: 8
version: v0.5.0
---

# Color Palettes & Craft Link IPC

## Dominant Color Palettes (OkLab)

Every indexed image and SVG receives a deterministic dominant-color palette computed in perceptual **OkLab** space (`craft::color_transform::oklab`).

### Inspecting & Searching by Swatch

Below the asset name in the **Inspector**, AssetCraft displays the extracted **Palette** swatch strip:

- Click any swatch to open a menu with:
  - **Copy ▸** — copy the color as `HEX`, `RGB`, `HSL`, `OKLCH`, or `OKLab`.
  - **Search by this color** — immediately filters the active library for assets containing perceptually similar colors.

### Exporting Palettes

Click the export menu button at the end of the Inspector palette row to **Copy palette as ▸** or **Export palette file… ▸** (with atomic file writes) in four design-ready formats:

- **GIMP Palette (`.gpl`)** — compatible with GIMP, Krita, Inkscape, and Blender.
- **CSS Custom Properties (`.css`)** — `--color-1: #...;` tokens inside `:root`.
- **Tailwind CSS v4 `@theme` (`.css`)** — ready to paste into Tailwind v4 stylesheets.
- **Craft Swatches JSON v1 (`.json`)** — structured RGB + OkLab + weight schema for Craft Suite apps and scripts.

## Craft Link IPC Asset Provider

AssetCraft Desktop runs a native **`craft::ipc`** local-socket asset hub (`0600` Unix sockets in a `0700` runtime directory on Linux/macOS; named pipes on Windows) with zero external daemons required.

Whenever you open a **Linked** or **Managed** library in AssetCraft Desktop, it is automatically published to peer Craft Suite apps:

- **Stable Asset Monikers:** Every asset has a portable URI of the form:
  ```text
  craft://assetcraft/<library-uuid>/<kind>/<asset-uuid>
  ```
- **Supported IPC Operations:**
  - `assetcraft.library` — reports the active library's UUID, name, kind (`linked` or `managed`), and catalog path.
  - `assetcraft.asset.describe` (and `asset.describe`) — returns asset metadata, format, dimensions, resolved file details, extracted C2PA/AI `provenance`, and per-asset `license` / rights metadata for a moniker.
  - `link.resolve` & `link.refresh` — resolves Linked originals directly or materializes pinned Managed asset bundles safely for peer Craft apps.

Closing a library clears its active IPC publication immediately, and shutting down AssetCraft cleans up its local socket and registration cleanly.
