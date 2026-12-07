---
title: Installation & First Launch
description: Download AssetCraft v0.4.0 for Linux, macOS, or Windows, install test packages, or build from source.
section: Getting Started
order: 1
version: v0.4.0
---

# Installation & First Launch

AssetCraft is distributed as portable unsigned release archives for **Linux x86_64**, **macOS Apple Silicon (ARM64)**, and **Windows x86_64**. Each archive contains both `assetcraft-desktop` (the native GUI) and `assetcraft-cli` (the shared CLI and MCP server), along with license and attribution notices.

## Downloading a Release Archive

1. Download the archive for your platform from the [AssetCraft v0.4.0 Releases page](https://github.com/Carbocode/AssetCraft/releases/tag/v0.4.0):
   - **Linux x86_64:** `assetcraft-linux-x86_64.tar.gz`
   - **macOS Apple Silicon:** `assetcraft-macos-aarch64.tar.gz`
   - **Windows x86_64:** `assetcraft-windows-x86_64.zip`
2. Optionally verify the checksum against `SHA256SUMS`:
   ```sh
   sha256sum -c SHA256SUMS --ignore-missing
   ```
3. Extract the archive and launch `assetcraft-desktop` (`assetcraft-desktop.exe` on Windows).

> Release builds are currently unsigned. On macOS, allow execution via **System Settings → Privacy & Security → Open Anyway** if Gatekeeper prompts on first launch; on Windows, select **More info → Run anyway** in SmartScreen.

## Linux Test Packages (DEB, RPM, Arch)

Maintainer test workflows also build native installers (`.deb`, `.rpm`, `.pkg.tar.zst`, `.dmg`, `.msi`). On Linux, to replace a same-version package cleanly:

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

When launched without arguments, AssetCraft opens directly in the **File Browser** workspace at your home directory.
