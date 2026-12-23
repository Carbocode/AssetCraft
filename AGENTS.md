# AssetCraft repository guidance

## Upstream standards

Use the [Craft repository agent rules](https://github.com/storytold/craft-contrib/blob/e0bf5c9a60fc25b61fd7c1f4f4efb8cea33b3c8b/standards/app-agents.md) and their linked standards. AssetCraft is an independent project and the [master development brief](AssetCraft_MASTER_PROMPT.md) records its approval process.

## This repository

- Agree every technical or visual choice with the user before implementing it; never follow an unapproved idea. Prefer reuse of existing components and visual consistency.
- Read [docs/ai-development-guide.md](docs/ai-development-guide.md) before making architectural or cross-platform changes.
- Read [docs/desktop-ui-guide.md](docs/desktop-ui-guide.md) before changing Desktop GUI layout, controls, dialogs, or notifications.
- **Toast notifications are mandatory for operation results and errors.** Never render operation completion, failure, warning, or cancellation messages as inline `Notice` banners inside workspaces or dialogs; always route them through the Craft shell's toast notification layer (`toast::post` / `Desktop::set_status`), keeping job history in **Jobs** and announcing via accessibility.
- Read [docs/release-guide.md](docs/release-guide.md) before preparing, tagging, or troubleshooting a release or ArtCraft Launcher packaging.
- **Managed and Linked libraries are strictly equal first-class citizens.** Never degrade, skip, or special-case away functionality for one library kind compared to the other (import, preview, reveal/open, trash/restore, compaction, relink/diagnostics, background jobs).
- **MCP coverage is mandatory for every compatible feature.** Whenever a new non-destructive capability can be exposed via MCP (`assetcraft-cli mcp`), expose it in `crates/assetcraft-cli/src/mcp/` (respecting read-only vs `--allow-write`, `--automation-read-root`/`--automation-write-root` containment, and Linked + Managed tests) as part of the same feature.
- `crates/assetcraft-core` (lib `assetcraft`) owns catalog behavior shared by the CLI (`crates/assetcraft-cli`) and the desktop app (`crates/assetcraft-desktop`).
- Desktop `unsafe` is limited to Windows Shell COM calls in `crates/assetcraft-desktop/src/desktop_trash_windows.rs` and native Wayland drag-out FFI (`wl_display`/`wl_surface`) in `crates/assetcraft-desktop/src/desktop_drag_out_wayland.rs`. Document the safety conditions for every block.
- `crates/assetcraft-core/migrations/schema.sql` is the public version 6 catalog baseline. Keep original files in place and test future migrations with a copy of the prior public format.
- Run `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, and `cargo test --locked --workspace`. Keep integration tests modular under each crate's `tests/it/`.
- **User documentation parity & versioning is mandatory on every change and release.** During development on `main`, every user-facing change to the Desktop GUI, CLI, or MCP server MUST update the corresponding Markdown documentation under `site/src/content/docs/next/` (never mutate already-released `vX.Y.Z/` folders except for release-specific errata). When preparing a new release (`vX.Y.Z`), `bash scripts/generate-release-assets.sh vX.Y.Z` snapshots `site/src/content/docs/next/` into `site/src/content/docs/vX.Y.Z/` and registers it as `latest` in `site/src/data/docs-versions.json` while preserving prior versions intact.
- **Release asset & website parity is mandatory on every release.** Whenever preparing a new release (`vX.Y.Z`), bump `Cargo.toml` / `Cargo.lock` and run `bash scripts/generate-release-assets.sh vX.Y.Z` locally to regenerate `docs/screenshots/`, `site/public/assets/`, `site/src/data/release.json`, versioned `site/src/content/docs/vX.Y.Z/`, and `target/branding/assetcraft-social-preview.png` (and update `site/` content for major new features). Commit the updated screenshots, versioned docs, and Astro GitHub Pages site before tagging `vX.Y.Z`; do not rely on CI to generate gallery or branding assets.
- Use original or appropriately licensed fixtures. Record third-party licences and notices in `ATTRIBUTION.md` and `NOTICE`. Keep private catalogs, access logs, and local screenshots out of the repository.
