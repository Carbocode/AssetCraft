# AssetCraft Documentation

This directory holds AssetCraft's versioned user documentation. Every file is standard Markdown so it can be read directly on GitHub and is rendered with sidebar navigation, search, and version switching on the [AssetCraft website](https://carbocode.github.io/AssetCraft/docs/).

## Available Versions

- **[v0.4.0 (latest stable)](./v0.4.0/README.md)** — Frozen documentation for the `v0.4.0` release covering the Desktop GUI, CLI, and Craft-native MCP server.
- **[next (unreleased / `main`)](./next/README.md)** — Rolling documentation updated on every user-facing PR targeting `main`.

## Maintenance Policy

- During development on `main`, every user-facing change to the Desktop GUI, CLI, or MCP server **must update `site/src/content/docs/next/`** (never modify released `vX.Y.Z/` folders except for release-specific errata).
- When cutting a new release (`vX.Y.Z`), `bash scripts/generate-release-assets.sh vX.Y.Z` snapshots `next/` into `site/src/content/docs/vX.Y.Z/`, registers it as `latest` in `site/src/data/docs-versions.json`, and keeps all prior versions intact.
