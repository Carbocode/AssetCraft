---
title: Installation & First Launch
description: Download AssetCraft for Linux, macOS, or Windows, install test packages, or build from source.
section: Getting Started
order: 1
version: next
---

# Installation & First Launch

AssetCraft is distributed as portable unsigned archives for Linux, macOS, and Windows on x86-64 and ARM64. Each archive includes the desktop app, the CLI and MCP server, and the license notices.

## Downloading a Release Archive

Choose the archive for your operating system and processor on the [AssetCraft release page](https://github.com/Carbocode/AssetCraft/releases/latest).

| Operating system | x86-64 | ARM64 |
| --- | --- | --- |
| Linux | `assetcraft-linux-x86_64.tar.gz` | `assetcraft-linux-aarch64.tar.gz` |
| macOS | `assetcraft-macos-x86_64.tar.gz` (Intel) | `assetcraft-macos-aarch64.tar.gz` (Apple Silicon) |
| Windows | `assetcraft-windows-x86_64.zip` | `assetcraft-windows-aarch64.zip` |

You can verify your download against `SHA256SUMS` using `sha256sum -c SHA256SUMS --ignore-missing`. Then extract the archive and launch `assetcraft-desktop` (`assetcraft-desktop.exe` on Windows).

> Release builds are currently unsigned. On macOS, allow execution via **System Settings → Privacy & Security → Open Anyway** if Gatekeeper prompts on first launch; on Windows, select **More info → Run anyway** in SmartScreen.

## Linux AppImage

Portable AppImage bundles are published for both **x86-64** (`assetcraft-<version>-linux-x86_64.AppImage`) and **ARM64** (`assetcraft-<version>-linux-aarch64.AppImage`) on the [AssetCraft release page](https://github.com/Carbocode/AssetCraft/releases/latest), with checksums included in `SHA256SUMS` / `SHA256SUMS.txt`.

Make the downloaded AppImage executable and run it directly:

```sh
chmod +x ./assetcraft-<version>-linux-x86_64.AppImage
./assetcraft-<version>-linux-x86_64.AppImage
```

- **CLI access:** Pass `--cli` (or invoke via an `assetcraft-cli` symlink) to run the bundled `assetcraft-cli`, e.g. `./assetcraft-<version>-linux-x86_64.AppImage --cli --help`.
- **Systems without FUSE:** Pass `--appimage-extract-and-run` (or set `APPIMAGE_EXTRACT_AND_RUN=1`) to run without `libfuse`.

## Linux Packages (DEB, RPM, Arch, AppImage)

Release and maintainer test workflows build Debian, Fedora, and AppImage packages, macOS disk images, and Windows installers for x86-64 and ARM64. The Arch Linux package uses the official x86-64 Arch Linux container.

The following commands reinstall the same version on x86-64 Linux. For Debian, Fedora, or AppImage on ARM64, use the file with `aarch64` in its filename.

- **AppImage (`.AppImage`):** `chmod +x ./assetcraft-linux-x86_64.AppImage && ./assetcraft-linux-x86_64.AppImage`
- **Debian / Ubuntu (`.deb`):** `sudo apt install --reinstall ./assetcraft-linux-x86_64.deb`
- **Fedora / RHEL (`.rpm`):** `sudo dnf reinstall ./assetcraft-linux-x86_64.rpm`
- **Arch Linux (`.pkg.tar.zst`):** `sudo pacman -U ./assetcraft-<version>-1-x86_64.pkg.tar.zst`

## Building from Source

AssetCraft requires **Rust 1.95 or newer** and the platform C toolchain. On Debian/Ubuntu, install the native windowing and audio build headers first:

```sh
sudo apt-get install -y \
  libxkbcommon-dev libwayland-dev libx11-dev libxrandr-dev libxi-dev \
  libgl1-mesa-dev libgtk-3-dev libasound2-dev libpipewire-0.3-dev libclang-dev
```

Then build and run with the locked dependency graph:

```sh
cargo run --release --locked -p assetcraft-desktop
```

To build both desktop and CLI binaries:

```sh
cargo build --release --locked --workspace --bins
```

## Launching with a Path Argument

You can launch `assetcraft-desktop` directly on a folder, a Linked `.sqlite` catalog, or a Managed `.assetcraft` package:

```sh
assetcraft-desktop ~/Pictures/References
assetcraft-desktop ~/Libraries/studio.sqlite
assetcraft-desktop ~/Libraries/Studio.assetcraft
```

When launched without arguments, AssetCraft opens in the **File Browser** workspace at your home directory (or reopens your most recent library if configured in **Preferences → General**).

## First-Launch Onboarding & Global Preferences

On your first launch, AssetCraft presents an optional 3-step welcome assistant (skippable at any time):

1. **Appearance** — Pick your appearance mode (*Sync with system*, *Dark*, *Light*), light/dark themes, and interface density. Theme selections are shared live with other Craft Suite apps via `ArtCraft/themes/selection.json`.
2. **Local AI & OCR** — Opt in to download 100% offline, SHA-256 verified **Local OCR** (`ocrs`) and/or **Multimodal Semantic AI** (**SigLIP 2** or **EmbeddingGemma 2**) models, or skip them and install later on demand.
3. **Ready** — Start browsing files immediately, create a new library, or open an existing catalog.

You can adjust all global settings at any time from **Preferences** (click the gear icon in the top bar or press **`Ctrl+,`** on Linux/Windows, **`Cmd+,`** on macOS):

- **Appearance** — Craft Suite shared themes (with favorites), mode, size (*Compact / Comfortable*), UI font size, contrast, and motion.
- **General** — Startup behavior (*Open File Browser* vs. *Reopen last library*), thumbnail hover previews, and a shortcut to re-run the welcome setup.
- **Local OCR** — Automatic background OCR toggle, model status, download trigger, and discovered shared ArtCraft model folders.
- **Semantic AI** — Model profile (*Standard* / *Max*), background indexing profile (*Off / Eco / Balanced / Performance*), compute device (*Auto GPU / Force GPU / CPU only*), default search mode, and model management / RAM unload.
