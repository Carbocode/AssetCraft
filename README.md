<p align="center">
  <img src="assets/icon.png" width="112" height="112" alt="AssetCraft icon">
</p>

<h1 align="center">AssetCraft</h1>

<p align="center">
  <strong>A local library for creative references.</strong><br>
  Browse, organize, and preview creative files where they already live.<br>
  An independent open-source app built with Rust and the Craft Framework.
</p>

<p align="center">
  <a href="https://github.com/Carbocode/AssetCraft/actions/workflows/ci.yml"><img src="https://github.com/Carbocode/AssetCraft/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-3a3a3a?style=flat-square" alt="Apache-2.0"></a>
  <a href="https://github.com/Carbocode/AssetCraft/releases/latest"><img src="https://img.shields.io/github/v/release/Carbocode/AssetCraft?style=flat-square" alt="Latest release"></a>
</p>

<p align="center">
  <a href="#features">Features</a> ·
  <a href="#documentation">Documentation</a> ·
  <a href="#screenshots">Screenshots</a> ·
  <a href="#get-started">Get started</a> ·
  <a href="#cli--mcp">CLI &amp; MCP</a> ·
  <a href="#under-the-hood">Under the hood</a> ·
  <a href="#contributing">Contributing</a>
</p>

<p align="center">
  <a href="#screenshots"><img src="docs/screenshots/assetcraft-promo.png" width="880" alt="AssetCraft with a grid of creative assets and the interactive 3D viewer"></a>
</p>

## Features

### Library and browsing

- **Linked, Managed, and File Browser workflows.** Browse files directly on disk without importing them, create a **Linked** library to keep originals in place, or create a **Managed** library to store deduplicated, SHA-256 verified copies inside a portable `.assetcraft` package. Both library kinds are strictly equal first-class citizens.
- **Organize references.** Assign an asset to multiple nested categories, manage hierarchical, colored, and aliased tags, create dynamic **Smart Folders** from saved rules, and record ratings, favorites, source URLs, point comments, and notes. Move catalog entries to Trash and restore them when needed.
- **Browse category trees in one view.** Open a parent category to see its files and its descendants in ordered sections. Click a section to collapse or expand its branch, or hide all subcategories from the toolbar. Select a category in the sidebar to leave the asset viewer and open that category.
- **Find, compare, and deduplicate assets.** Search with SQLite FTS5, filter by file type, availability, orientation, rating, visual OkLab color swatch or custom color picker, and properties (Transparent, Animated, HDR, Has text). Switch between Justified, Grid, and List layouts, detect exact (SHA-256) and visual (64-bit dHash) duplicates with metadata merge, and export extracted palettes as GIMP (`.gpl`), CSS variables, Tailwind v4 `@theme`, or Craft Swatches JSON.

### Local OCR, Semantic Search & Craft Suite integration

- **100% local OCR.** Extract searchable, copyable text from raster images, screenshots, and scanned PDFs on CPU with pure-Rust `ocrs` + `rten`. Per-stage file-change reconciliation automatically refreshes stale entries when source files change.
- **Multimodal semantic search (CPU + Vulkan/Metal GPU).** Index images, video keyframes, long document text chunks, and optional audio with Apache-2.0 **SigLIP 2 Base INT8** (Standard) or **EmbeddingGemma 2 FP16** (Max), accelerated in pure Rust via `burn` + `wgpu` (Vulkan on Linux/Windows, Metal on macOS) with automatic CPU fallback. Supports 4-signal RRF hybrid search, **Find visually similar**, **Search by image…**, and non-invasive zero-shot tag suggestions. All AI models are optional, consent-gated, SHA-256 verified, and can reuse read-only shared ArtCraft/Craft Launcher model folders.
- **Craft Link IPC & MCP Server.** Exposes active Linked and Managed libraries to other Craft apps over authenticated local sockets (`craft://assetcraft/<library-uuid>/<kind>/<asset-uuid>`) via `craft::ipc`, and ships a Craft-native MCP server (`assetcraft-cli mcp`) with **26 tools** (10 read-only by default + 16 opt-in non-destructive `--allow-write` tools with strict path/symlink containment).

### Asset previews

| Assets | What you can preview |
| --- | --- |
| Raster and RAW | PNG, JPEG, WebP, GIF, TIFF, BMP, ICO, TGA, QOI, AVIF, HEIF, JPEG XL, and specialist rasters including supported Cineon and JPEG-LS variants. Camera RAW preview depends on what the file or decoder provides. |
| Images and animations | Zoom and pan images and add point comments. GIF and animated WebP have playback, seeking, looping, and frame stepping. |
| Vector, print, and layered files | SVG and the first PDF page. EPS supports embedded previews and supported ImageMagick RGB payloads. XCF can show an approximate composite of visible layers. PSD, PSB, ORA, KRA, and native Craft formats use composite or saved previews where available. |
| Audio | WAV, AIFF, FLAC, MP3, M4A, and Ogg/Opus with a themed waveform and a fixed playback bar. Play, pause, scrub, loop, mute, and adjust volume through CPAL on Linux, macOS and Windows. Large PCM WAV files use range reads. |
| Video | Supported MP4, QuickTime, WebM, Matroska, AVI, MXF, and MPEG transport streams with playback, seeking, looping, and frame stepping. Craft decodes supported H.264, HEVC, AV1, VP8, VP9, ProRes, DNx, Motion JPEG, and MPEG-2 variants. Supported audio tracks use native audio output through CPAL. MP4 and QuickTime audio use packet range reads. Matroska and WebM audio playback is available for files up to 128 MiB. |
| Fonts | Live antialiased outlines from TTF, OTF, TTC, WOFF, and WOFF2. Switch between the editable specimen and a character sample, adjust size, and choose collection faces, named styles, and variable axes where available. |
| 3D and CAD | Orbit, pan, and zoom supported GLB, glTF, OBJ, STL, PLY, 3MF, FBX, COLLADA, Alembic, and USD meshes. Switch between perspective and orthographic projection, toggle the grid or wireframe, and adjust the key light. Studio colors follow the theme. A 2:1 HDR or EXR panorama from the library can light the model and serve as its backdrop. Model previews use base colors and have transparent thumbnails. USD support covers complete local static meshes and basic transforms. CAD previews show visible model-space linework from DXF and supported DWG files. |
| Textures and materials | DDS, KTX, KTX2, and Basis Universal previews for supported encodings. Inspect texture dimensions and mip levels, view GIMP palette swatches, and inspect MaterialX graphs with a base-color swatch when a constant color is available. |
| Animation and design projects | First-frame previews of supported Lottie and dotLottie vector shapes, embedded Sketch previews, and metadata for After Effects projects. |

Preview support depends on the encoding, linked resources, and content inside each file. The current preview covers a subset of Lottie shapes, EPS payloads, and USD geometry. After Effects composition playback and full MaterialX shader rendering are outside the current preview coverage.

## Documentation

Full versioned user documentation (Desktop GUI, CLI, and MCP Server) is maintained in Markdown under [`site/src/content/docs/`](site/src/content/docs/README.md) so it is readable both directly on GitHub and rendered with search and version switching on the **[AssetCraft Documentation Website](https://carbocode.github.io/AssetCraft/docs/v0.4.0/)** (unreleased `main` docs live under [`next`](site/src/content/docs/next/README.md)).

### Current Documentation (`v0.4.0`)

- **Getting Started:**
  - [Installation & First Launch](site/src/content/docs/v0.4.0/01-getting-started/installation.md)
  - [Libraries: Linked, Managed & File Browser](site/src/content/docs/v0.4.0/01-getting-started/libraries.md)
- **Desktop GUI:**
  - [File Browser Workspace](site/src/content/docs/v0.4.0/02-desktop-gui/file-browser.md)
  - [Organization & Browsing](site/src/content/docs/v0.4.0/02-desktop-gui/organization.md)
  - [Search, Filters, Smart Folders & Duplicates](site/src/content/docs/v0.4.0/02-desktop-gui/search-and-filters.md)
  - [Viewers & Supported Formats](site/src/content/docs/v0.4.0/02-desktop-gui/viewers-and-formats.md)
  - [Local OCR & Multimodal Semantic AI](site/src/content/docs/v0.4.0/02-desktop-gui/ocr-and-semantic-ai.md)
  - [Color Palettes & Craft Link IPC](site/src/content/docs/v0.4.0/02-desktop-gui/palettes-and-ipc.md)
- **CLI (`assetcraft-cli`):**
  - [CLI Overview & Catalog Management](site/src/content/docs/v0.4.0/03-cli/overview-and-catalog.md)
  - [CLI Search, OCR & Semantic AI](site/src/content/docs/v0.4.0/03-cli/search-and-ai.md)
  - [CLI Palettes, Point Comments & Maintenance](site/src/content/docs/v0.4.0/03-cli/palettes-comments-maintenance.md)
- **MCP Server (`assetcraft-cli mcp`):**
  - [MCP Setup, Transports & Security Boundaries](site/src/content/docs/v0.4.0/04-mcp/setup-and-security.md)
  - [MCP Tools Reference (28 Tools)](site/src/content/docs/v0.4.0/04-mcp/tools-reference.md)

## Screenshots

These captures show AssetCraft v0.4.0 on Linux with the public demo library. Open an image for a larger view.

| Creative library | Interactive 3D | Media and fonts |
| --- | --- | --- |
| [![A grid of creative assets in the demo library](docs/screenshots/assetcraft-library.png)](docs/screenshots/assetcraft-library.png) | [![A model in the shaded viewport and wireframe view](docs/screenshots/assetcraft-3d.png)](docs/screenshots/assetcraft-3d.png) | [![The video player, audio waveform, and editable font specimen](docs/screenshots/assetcraft-media-and-fonts.png)](docs/screenshots/assetcraft-media-and-fonts.png) |

[v0.2.0 gallery](docs/screenshots/README.md) · [Sample credits](ATTRIBUTION.md#release-gallery)

## Get started

Release archives are available for Linux x64, macOS Apple Silicon and Windows x64 on the [Releases page](https://github.com/Carbocode/AssetCraft/releases). Extract the archive and run `assetcraft-desktop` from the extracted directory (`assetcraft-desktop.exe` on Windows). The archives contain unsigned builds.

For testing, download the `assetcraft-test-installers-*` artifact from a maintainer-run [Release workflow on main](https://github.com/Carbocode/AssetCraft/actions/workflows/release-preview.yml?query=branch%3Amain+event%3Aworkflow_dispatch). The workflow builds Windows MSI, macOS DMG, and Linux DEB, RPM, and Arch `.pkg.tar.zst` packages. The `assetcraft-ci-installers-*` artifacts are for CI validation. Windows test installers are unsigned and the macOS disk image is not notarized.

Linux test builds can share the same package version. To replace a same-version build, run the command for your package from the download directory:

- DEB: `sudo apt install --reinstall ./assetcraft-linux-x86_64.deb`
- RPM: `sudo dnf reinstall ./assetcraft-linux-x86_64.rpm`
- Arch: `sudo pacman -U ./assetcraft-<version>-1-x86_64.pkg.tar.zst` (use the downloaded filename and confirm reinstallation).

To build from source, install Rust 1.95 or newer and the platform C toolchain. On Linux, also install the native windowing, ALSA and PipeWire build dependencies listed in the [Linux CI workflow](.github/workflows/ci.yml).

```sh
cargo run --locked -p assetcraft-desktop
```

AssetCraft opens the workspace at your home folder. The top bar holds the folder navigation, the path, the details/thumbnails switch, the folder filter and **File actions**. The center shows the file listing or the same viewer AssetCraft uses in libraries. Details rows and tiles show the file preview, falling back to an icon for the file type when no preview is available; folders keep the folder icon. In details view, click a column header to sort, drag a header to reorder the columns, and drag its edge to resize it; the grid follows the same order. Select an item to see its information and preview on the right. For formats without a preview, use **File actions → Open with default app** or the button in the viewer (via `gio` on Linux).

Use **File actions**, or right-click a file, folder or empty space, to create a folder, rename, open externally, or act on the selection. With a library active, use **Add to active library** to catalog the selected file. Move to system trash is available on Linux, macOS and Windows. On Linux, trash uses `gio` and copy, cut and paste use GNU coreutils with `mv --update=none-fail` support. Atomic rename is available on Linux and macOS. **Extract here** requires Linux, Bubblewrap and the corresponding decoder (`tar`, `unzip` or `7z`).

The sidebar keeps places and the filesystem at the top. Below them, the library dropdown imports or creates libraries, and registered libraries stay visible as a list; an imported library adds its views and categories under the filesystem. In a library, use the top bar to switch between **Justified**, **Grid** and **List**; the list shows name, format, size and modified date. Create a **Linked** library to reference files in place or a **Managed** library to store verified copies inside its `.assetcraft` folder. Use **Add files** or drop files into the workspace. Select a category first to add imported assets to that category. Double-click an asset to open its preview or use the inspector’s preview button. Use the sidebar to switch categories while a preview is open.

## CLI & MCP

The desktop and CLI share the same SQLite catalog and pure-Rust indexing, OCR, and semantic engines.

```sh
cargo build --locked
target/debug/assetcraft-cli create ./catalog.sqlite "My library"
target/debug/assetcraft-cli add ./catalog.sqlite /path/to/logo.png /path/to/photo.jpg
target/debug/assetcraft-cli index ./catalog.sqlite
target/debug/assetcraft-cli find ./catalog.sqlite "logo" --mode hybrid
target/debug/assetcraft-cli ocr ./catalog.sqlite --download-models
target/debug/assetcraft-cli embed ./catalog.sqlite --model standard --device auto --download-models
target/debug/assetcraft-cli similar ./catalog.sqlite /path/to/reference.png
target/debug/assetcraft-cli colors ./catalog.sqlite <asset-id> --format tailwind --output palette.css
target/debug/assetcraft-cli mcp --catalog ./catalog.sqlite
```

Create a catalog at an unused destination. The CLI uses the same format identification as the desktop. A batch reports rejected files individually and retains successful entries. `find` supports `--mode hybrid|keyword|semantic`, and `assetcraft-cli mcp` starts a read-only JSON-RPC 2.0 stdio MCP server by default (pass `--allow-write` and `--automation-read-root` / `--automation-write-root` to enable sandboxed non-destructive writes). Run `assetcraft-cli --help` for the full list of subcommands (`reconcile`, `suggest-tags`, `duplicates`, `smart-folders`, `rebuild-fts`, `compact-managed`, and point comments).

## Under the hood

The Rust CLI and desktop share the SQLx catalog in `crates/assetcraft-core`. Both `assetcraft-core` and `assetcraft-cli` enforce `#![forbid(unsafe_code)]`; across the entire workspace, `unsafe` is restricted to Windows Shell COM calls in `crates/assetcraft-desktop/src/desktop_trash_windows.rs`. The current SQLite schema is **version 26**, with automatic migrations from versions 6 through 25. Indexed metadata, OkLab palettes, FTS5 text, OCR text, and quantized semantic embeddings all live inside the portable SQLite catalog. The CLI commands `find` and `comments` open the catalog read-only and migrate a temporary in-memory snapshot for older schemas. Before upgrading an old schema or Managed layout, the desktop offers **Upgrade a copy**, **Upgrade original**, and **Cancel**. The copy is a separate package next to the original and keeps Linked references to external files. Opening the original with an older release remains possible when you upgrade a copy. Conversion from Linked to Managed reads a snapshot and upgrades the destination. Catalogs from before version 14 open as Linked. The Library Format version describes the layout on disk independently of the SQLite schema.

Linked libraries use Library Format 1 and reference files in place. New Managed libraries use Format 2 and store each verified file once in `content/sha256`. AssetCraft reconstructs dependency folders in temporary storage for previews, exports and external opening. After you choose an upgrade, the desktop migrates the verified files in the selected library. The CLI equivalent is `assetcraft-cli compact-managed <catalog>`. Modified or unverified copies are kept and reported.

Use **Convert to Managed…** from a Linked library's menu to create a separate `.assetcraft` package in the default libraries folder or a folder you choose. AssetCraft verifies the copied files before switching the recent-library entry to the new catalog. Optional original cleanup requires a Trash backend that can bind the operation to the verified file. Linux checks the held file identity before publication. Windows and macOS retain the original and report its path because their current Trash integrations accept only a pathname. Missing dependencies are reported and AssetCraft retains the affected originals.

In the image viewer, switch on **Add point comment** in the toolbar, click a point on the image, and write and save your comment in the popup. The tool stays active so you can annotate more points. Numbered bubbles follow the creation order on each image. Click a bubble to read, edit, or delete the comment, or drag it to move the anchor. The numbers close up after a deletion. From the CLI, `comment-add <catalog> <asset-id> <relative-x> <relative-y> <text>` adds a point comment, and `comments <catalog> <asset-id>` lists the saved comments. Use the ID returned by that list with `comment-edit`, `comment-move`, and `comment-delete`. Coordinates run from 0 to 1, starting from the top-left of the image.

[Desktop architecture decisions](docs/decisions/adr/desktop-file-management-and-jobs.md) · [File Management platform parity](docs/file-management-platform-parity.md)

## Contributing

Read the [repository guidance](AGENTS.md) for project conventions and [security policy](SECURITY.md) for reporting vulnerabilities. The CodeRabbit GitHub App reviews pull requests automatically, including drafts.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

### Releases

Before tagging a new release (`vX.Y.Z`), bump `Cargo.toml` and run the local release-asset script to regenerate the gallery captures, branding preview, and Astro GitHub Pages website (`site/`):

```sh
bash scripts/generate-release-assets.sh v0.4.0
```

Commit the updated `docs/screenshots/`, `site/public/assets/`, and `site/src/data/release.json` to `main` (pushing `site/` automatically deploys GitHub Pages via `.github/workflows/pages.yml`). To display the social preview on repository links, upload `target/branding/assetcraft-social-preview.png` under **Settings → Social preview** on GitHub.

Run **Release** from GitHub Actions to build archives for all three platforms without publishing. Pushing a version tag that matches `Cargo.toml`, such as `v0.4.0`, runs the same platform builds and publishes a stable GitHub release with the three archives and `SHA256SUMS` after all builds pass.

## License

AssetCraft is licensed under [Apache-2.0](LICENSE). See [third-party attribution](ATTRIBUTION.md).
