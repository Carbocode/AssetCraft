# AssetCraft Documentation

This directory holds AssetCraft's versioned user documentation. Every file is standard Markdown so it can be read directly on GitHub and is rendered with sidebar navigation, search, and version switching on the [AssetCraft website](https://carbocode.github.io/AssetCraft/docs/).

## Available Versions

- **[v0.4.0 (latest)](./v0.4.0/README.md)** — First versioned documentation release covering the Desktop GUI, CLI, and Craft-native MCP server.

## Maintenance Policy

- Every user-facing change to the Desktop GUI, CLI, or MCP server must update the latest documentation folder (`site/src/content/docs/<latest>/`).
- Each new release (`vX.Y.Z`) snapshots the documentation into `site/src/content/docs/vX.Y.Z/` while preserving previous versions unchanged.
