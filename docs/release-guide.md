# AssetCraft Release & Deploy Guide

This guide documents the end-to-end release process, packaging conventions, ArtCraft Launcher compatibility requirements, and CI troubleshooting rules for future agents and maintainers.

## 1. Pre-Release Documentation & Version Bump

Before cutting a `vX.Y.Z` release:

1. **Verify documentation parity under `site/src/content/docs/next/`:**
   - Never mutate already-released `site/src/content/docs/vX.Y.Z/` folders (except release-specific errata).
   - Update `README.md`, `site/src/pages/index.astro`, and `site/src/content/docs/next/` for all user-facing Desktop GUI, CLI, and MCP changes.
   - Cross-check the documented MCP tool count against `crates/assetcraft-cli/src/mcp/schema.rs` (`Effect::ReadOnly` + `Effect::Edits`) and the SQLite schema version against `crates/assetcraft-core/migrations/`.
   - Keep `version: next` unquoted in Markdown frontmatter under `site/src/content/docs/next/`.
2. **Bump the workspace version:**
   - Update `[workspace.package].version` in `Cargo.toml` to `X.Y.Z`.
   - Run `cargo check --workspace` to update `Cargo.lock`.

## 2. Local Release Assets & Gallery Capture

Gallery screenshots and branding assets are generated **locally** and committed before tagging — do not rely on CI to generate them.

### Prerequisites (Linux)
- `magick` and `import` (ImageMagick)
- `python3` with `pyatspi` and `PIL` (Pillow)
- `xvfb-run` (`xorg-x11-server-Xvfb` on Fedora; `xvfb` on Debian/Ubuntu)
- `xdotool`

### Capture & Generation
```sh
bash scripts/generate-release-assets.sh vX.Y.Z
```

If release binaries are already compiled in `target/release/`, pass `--bin-dir target/release` to skip recompiling:

```sh
bash scripts/generate-release-assets.sh vX.Y.Z --bin-dir target/release
```

What this script regenerates:
- `docs/screenshots/assetcraft-{promo,library,3d,media-and-fonts}.png`
- `site/public/assets/` (gallery screenshots, icon, social preview)
- `site/src/data/release.json` and `site/src/data/docs-versions.json`
- Versioned docs snapshot `site/src/content/docs/vX.Y.Z/`
- `target/branding/assetcraft-social-preview.png` (untracked; upload manually to GitHub)
- Version references in `README.md` and `ATTRIBUTION.md`

### Screenshot Rules
- **Non-compact density is mandatory:** Gallery captures must run in **Comfortable** (non-compact) mode. `.github/scripts/gallery/session.sh` isolates `XDG_CONFIG_HOME`, so `assetcraft-desktop` automatically uses `SuiteThemeState`'s default `Size::Comfortable`.
- **Keep `.github/scripts/gallery/capture.py` in sync:** Whenever accessible names or widget roles change in the Desktop UI (e.g., first-launch onboarding dismissal, `Inspector` toggle, `View` layout dropdown, 3D `Shading` → `Wireframe` menu), update `capture.py` before running the capture.

## 3. Mandatory Verification Before Merging

Run all of the following locally before committing and opening the release-prep PR:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
(cd site && npm ci && npm run build)
```

Verify the Astro build completes with **0 warnings** (route conflicts usually mean a frontmatter `version:` field was not rewritten during snapshotting).

## 4. Tagging & Automated GitHub Actions Release

1. Merge the release-prep PR into `main`. Merging to `main` automatically runs `.github/workflows/pages.yml` (`Deploy GitHub Pages`) to publish the updated website and `vX.Y.Z` documentation.
2. Create and push an annotated tag on `origin/main`:
   ```sh
   git fetch origin main
   git tag -a vX.Y.Z origin/main -m "Release vX.Y.Z"
   git push origin vX.Y.Z
   ```
3. `.github/workflows/release-preview.yml` automatically executes:
   - **`preview-build` + `preview-build-macos-x86_64`** (6 targets in parallel):
     - `ubuntu-24.04` (`linux-x86_64`)
     - `ubuntu-24.04-arm` (`linux-aarch64`)
     - `macos-15` (`macos-aarch64`, native)
     - `macos-15` (`macos-x86_64`, cross-compiled in a **separate parallel job** on Apple Silicon and verified with `lipo -archs`)
     - `windows-2025` (`windows-x86_64`, static CRT `+crt-static`)
     - `windows-11-arm` (`windows-aarch64`, static CRT `+crt-static`)
   - **`build-installers`** (all 6 targets): builds and verifies `.deb`, `.rpm`, `.AppImage`, `.pkg.tar.zst` (Arch), `.dmg`, and `.msi` installers.
   - **`publish-release`**: creates the GitHub Release `vX.Y.Z` with both legacy unversioned archives and ArtCraft Launcher–compatible versioned archives/installers, plus `SHA256SUMS.txt` and `SHA256SUMS`.

### Critical Workflow Constraints (Do Not Break)
- **Never move `macos-x86_64` back to `macos-15-intel`:** The 3-vCPU Intel runner exceeds the 60-minute `gate.yml` timeout on full release builds.
- **Never run both macOS targets sequentially in one `macos-15` job:** `aarch64-apple-darwin` alone takes ~34 minutes, so building both sequentially exceeds the 60-minute `gate.yml` timeout. Keep `preview-build-macos-x86_64` as a separate parallel job on `macos-15`.
- **Keep `windows-2025` and `windows-11-arm` parallel:** Both take ~40–47 minutes; combining them sequentially would exceed the 60-minute timeout.

## 5. ArtCraft Launcher Compatibility & Onboarding

ArtCraft Launcher (`storytold/craft-launcher`) discovers AssetCraft releases directly from `https://github.com/Carbocode/AssetCraft/releases`.

### Required Release Asset Conventions
`publish-release` in `.github/workflows/release-preview.yml` enforces these automatically:
- **Checksum file must be named `SHA256SUMS.txt`** (`craft-launcher` looks specifically for `SHA256SUMS.txt`, while `SHA256SUMS` is also published for `site/src/data/release.json`).
- **Asset filename format:** `<app>-<version>-<token>[-portable].<ext>`
  - Linux x86_64: `assetcraft-X.Y.Z-linux-x86_64.{tar.gz,deb,rpm,AppImage,pkg.tar.zst}`
  - Linux ARM64: `assetcraft-X.Y.Z-linux-aarch64.{tar.gz,deb,rpm,AppImage}`
  - Windows x64: `assetcraft-X.Y.Z-windows-x64.msi`, `assetcraft-X.Y.Z-windows-x64-portable.zip` (token is `windows-x64`, not `windows-x86_64`)
  - Windows ARM64: `assetcraft-X.Y.Z-windows-arm64.msi`, `assetcraft-X.Y.Z-windows-arm64-portable.zip` (token is `windows-arm64`, not `windows-aarch64`)
  - macOS: `assetcraft-X.Y.Z-macos-{aarch64,x86_64}.dmg`
- **macOS signing note:** Without an Apple Developer ID `mac_team`, ArtCraft Launcher treats AssetCraft as open-only on macOS (it opens an already-installed copy but does not auto-install unsigned `.dmg` images).

### Updating ArtCraft Launcher Catalog Metadata (Only When Needed)
Normal `vX.Y.Z` releases require **zero changes** on `storytold/*` repositories — the launcher automatically detects new GitHub releases.

Only open PRs against `storytold` when changing AssetCraft's tagline, icon, bundle IDs, or adding a macOS Developer ID `mac_team`:
1. **`storytold/craft-launcher`** *(must merge first if `tagline` changes)*: update `crates/ui-egui/src/i18n/*.tsv` (14 languages), `README.md`, and `docs/install-sources.md`.
2. **`storytold/craft-launcher-assets`**: update `catalog.toml`, `app-icons/ATTRIBUTION.md`, and any content-addressed PNG icon `app-icons/assetcraft-<sha256>.png` (must be PNG, ≤ 256 KiB, ≤ 512×512).

## 6. Known CI Flakes & Recovery

- **ARM Linux runner shutdown (`exit code 143`):** `linux / gate (ubuntu-24.04-arm)` occasionally fails with `The runner has received a shutdown signal. Process completed with exit code 143.` Inspect the tail of the log to confirm it is not a compilation/test failure, then re-run only that job.
- **macOS arm64 runner capacity outages:** If `macos-15` fails with `The job was not acquired by Runner of type hosted even after multiple attempts`, wait for GitHub Actions capacity to recover and run `gh run rerun <run-id> --failed`.
- **Publishing partial builds when one platform runner is down:** If all other targets succeed and only one hosted runner pool has an outage, you can download the completed artifacts from the workflow run (`gh run download <run-id>`), generate `SHA256SUMS.txt` and `SHA256SUMS`, create the release (`gh release create vX.Y.Z --repo Carbocode/AssetCraft --verify-tag`), and later upload the remaining platform archives + updated checksums via `gh release upload vX.Y.Z --clobber`.

## 7. Post-Release Manual Step

- Upload `target/branding/assetcraft-social-preview.png` under GitHub **Settings → Social preview**.
