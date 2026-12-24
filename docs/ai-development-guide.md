# AssetCraft AI Development & Architecture Guide

This guide documents the architectural invariants, module boundaries, cross-platform pitfalls, and coding standards for AI agents and contributors working on AssetCraft.

---

## 1. Core Product Invariants

1. **Managed and Linked libraries are strictly equal first-class citizens.**
   - Every feature (import, browsing, preview, reveal in File Manager, external open, trash/restore, metadata, comments, jobs, error reporting) must work with the same reliability and polish on **both** `LibraryKind::Linked` and `LibraryKind::Managed`.
   - Never gate a File Manager action (such as revealing a managed compound preview) behind a catalog-job lock if the equivalent action works for Linked libraries.
   - Always test both library kinds in integration tests whenever changing catalog, trash, import, or preview behavior.

2. **Three first-class desktop platforms: Linux, macOS, Windows.**
   - Do not assume POSIX path separators, symlinks, or `canonicalize()` behavior work identically on Windows.
   - All `unsafe` code is restricted to Windows Shell COM calls in `crates/assetcraft-desktop/src/desktop_trash_windows.rs`, with an explicit `// SAFETY:` comment on every block.

3. **Zero silent data loss, zero permanent leaks.**
   - Never leave unreferenced blobs, temp directories (`TempDir::keep()` without a cleanup owner), or `.conversion-sha256` markers behind on error or normal usage.
   - Never let cleanup/rollback errors mask the primary error (`let _ = transaction.rollback().await;`).

4. **MCP coverage parity (`assetcraft-cli mcp`).**
   - Whenever a new non-destructive catalog or workflow capability can be exposed via MCP, expose it in `crates/assetcraft-cli/src/mcp/` within the same change.
   - Keep read-only tools under `Effect::ReadOnly`, opt-in mutations behind `--allow-write` (`Effect::Edits`), never expose permanent destructive deletes or unconsented network downloads via MCP, and enforce `--catalog` / `--automation-read-root` / `--automation-write-root` canonicalized path containment on every file or catalog argument.

---

## 2. Repository Architecture Map (Cargo Workspace)

The repository is organized as a standard Rust Cargo Workspace (`Cargo.toml` root):

### `crates/assetcraft-core` (lib crate `assetcraft`)
- `migrations/schema.sql` .. `schema_26.sql`: SQLite schema baseline (v6) and migrations.
- `src/lib.rs`: Public `Catalog` API, domain models, SQLx SQLite setup, declarative `apply_migrations` runner (`v6` → `v26`), CRUD, search, format detection orchestration (`inspect_file`).
- `src/phase1.rs`, `src/indexer.rs`, `src/palette.rs`, `src/phash.rs`, `src/search.rs`: EXIF/IPTC/XMP & SVG/PDF text extraction, OkLab palettes & export, 64-bit dHash duplicates, FTS5 & Smart Folders, tag hierarchy/aliases.
- `src/ocr.rs`, `src/semantic.rs`, `src/semantic_gpu.rs`, `src/phase3.rs`, `src/model_folders.rs`: Pure-Rust `ocrs`+`rten` OCR, `SigLIP 2` & `EmbeddingGemma 2` CPU/GPU (`burn`/`wgpu`) embeddings, 4-signal RRF hybrid search, shared read-only model folder discovery.
- `src/ipc.rs`: Craft Link IPC asset provider (`craft://assetcraft/<library-uuid>/<kind>/<asset-uuid>`).
- `src/formats.rs`: Format identification (`Format::detect` and sub-detectors). Keep `Format::detect()` and `inspect_file()` detection order identical.
- `src/local_file.rs`: Lossless native path encoding/decoding, `open_read` / `cap_read_options` (`O_NONBLOCK` / `FILE_SHARE_READ`), `join_slash_path` (safe for Windows `\\?\`), and `normalize_prefix`.
- `src/managed.rs`: Managed package root validation, legacy `originals/` staging/verification, Linked→Managed conversion (`convert_to_managed_tracking_originals`, `stage_managed_copy_tracking_originals`).
- `src/managed_content.rs`: Format 2 content-addressed store (`content/sha256/<shard>/<sha256>`), asset resource bindings (`managed_asset_file`), `materialize_managed_asset`/`materialize_managed_preview`, `compact_managed` (including GC of unreferenced blobs and `managed_content` rows).
- `src/managed_resources.rs` & `src/managed_resources/advanced.rs`: Recursive companion resource discovery (glTF, OBJ, FBX, USD/USDA, SVG/CSS, MaterialX, DXF/DWG, AEP/AEPX, Lottie).
- `src/relink.rs`: Folder relinking for Linked libraries, SHA-256 verification.
- `tests/it/`: Modular core integration tests (`main.rs`, `common.rs`, `catalog.rs`, `managed.rs`, `relink.rs`).

### `crates/assetcraft-cli` (bin `assetcraft-cli`)
- `src/main.rs`: Thin CLI binary sharing `assetcraft-core`. Always call `catalog.close().await?;` before exiting.
- `src/mcp/`: Craft-native MCP server (`craft::mcp_server`, 10 read-only + 16 opt-in `--allow-write` tools, path/symlink root containment).
- `tests/it/`: End-to-end CLI and MCP integration tests (`main.rs`, `phase4.rs`) exercising `CARGO_BIN_EXE_assetcraft-cli`.

### `crates/assetcraft-desktop` (bin `assetcraft-desktop`)
- `src/main.rs`: `Desktop` `ShellApp`, `Operation` / `Update` job orchestration, library workspace UI, dialogs.
  - Keep library state resets centralized in `Desktop::reset_library_state()`.
  - Keep modal shortcut suppression centralized in `Desktop::any_modal_open()` (delegating file-browser modals to `FileBrowser::modal_open()`).
  - Always guard `Desktop::submit()` against overwriting an active `self.work`, and hold `close_requested()` while `work`, `file_transfer`, `catalog_job`, `pending_notes`, or `saving_comment` are active.
- `src/desktop_file_browser.rs`, `src/desktop_files.rs`, `src/desktop_directory_watch.rs`, `src/desktop_trash*.rs`, `src/desktop_file_transfer_*.rs`: Native-path File Browser, watcher, Trash, and file transfers.
- `src/desktop_recents.rs`, `src/desktop_thumbnails.rs`, `src/desktop_comments.rs`: Desktop settings, thumbnail cache, and point comments overlay.
- `src/desktop_viewer.rs`, `src/desktop_audio*.rs`, `src/desktop_sound.rs`, `src/desktop_movie_audio.rs`, `src/desktop_video*.rs`, `src/desktop_player.rs`, `src/desktop_transport.rs`: Media playback, CPAL output, streaming decode, transport.
- `src/desktop_models.rs`, `src/desktop_scene_*.rs`, `src/desktop_font_*.rs`, `src/desktop_documents.rs`, `src/desktop_textures.rs`, `src/desktop_extra.rs`: 3D, font, document, texture, and extra format viewers.
- `tests/it/main.rs`: Desktop-specific integration tests.

---

## 3. Critical Technical Rules & Pitfalls

### SQLite & Migrations
- **Single migration runner**: All schema upgrades go through `apply_migrations()` in `crates/assetcraft-core/src/lib.rs`. Always run migrations with `PRAGMA foreign_keys = OFF` and restore `ON` afterward.
- **Restore `PRAGMA synchronous`**: Any function that raises `PRAGMA synchronous = EXTRA` must restore `PRAGMA synchronous = FULL` on both `Ok` and `Err` paths.
- **Close connections explicitly**: Always call `catalog.close().await` in async operations and CLI subcommands.
- **Defer destructive filesystem steps until post-commit**: Never delete staged `originals/` before `transaction.commit().await` succeeds. On rollback, clean up newly created `content/sha256/` blobs and `.conversion-sha256` markers.
- **Keep transactions short**: Release `BEGIN IMMEDIATE` snapshots as soon as serialization/reads finish (never hold a write lock across full-library copies).

### Cross-Platform Filesystem & Path Rules
- **Windows verbatim `\\?\` paths**:
  - `std::fs::canonicalize()` on Windows returns `\\?\C:\...`. Win32 disables `/`→`\` conversion on verbatim paths!
  - Never pass a slash-joined string like `"originals/ab/file.png"` directly to `root.join(relative)` — always use `local_file::join_slash_path(root, relative)`.
  - For UI display and sidebar equality (`Directory::read`, `places`, `volumes`), normalize paths consistently so `\\?\C:\...` matches `C:\...`.
  - When matching deleted/moved folders (e.g. `plan_relink`), use `local_file::normalize_prefix(source)` so the longest existing ancestor is canonicalized.
- **Windows COM (`crates/assetcraft-desktop/src/desktop_trash_windows.rs`)**:
  - `Apartment` must remain `!Send + !Sync` (`PhantomData<*const ()>`).
  - Never use flags that can spawn modal Shell UI on background worker threads (`FOF_NO_UI`).
  - Keep `BindToHandler` inside `windows::core::Result` so `E_NOINTERFACE` falls back to staged copy instead of short-circuiting.
- **Linux xattrs & Trash**:
  - Handle `ENOTSUP`, `EPERM`, `EACCES`, and `ERANGE` gracefully when copying xattrs/permissions to non-POSIX filesystems (FAT32/exFAT/NFS/tmpfs).
  - In `desktop_trash_linux::empty()`, never abort the entire Trash root on one failing entry; `chmod u+rwx` read-only directories before unlinking children; clean up `.assetcraft-empty-*` staging dirs.

### Real-Time Audio & Untrusted Media Safety
- **CPAL audio callback (`crates/assetcraft-desktop/src/desktop_audio_output.rs`)**:
  - Never allocate or deallocate (`Vec` drop) on the real-time audio thread; send spent buffers back to the worker over a bounded `SyncSender`.
  - Never use unbounded `mpsc::Sender::send()` from the audio callback; use bounded `SyncSender::try_send()`.
- **Untrusted file headers & decompression**:
  - Always use `checked_mul` / `checked_add` / `checked_next_multiple_of` on dimensions, strides, macroblock counts (H.264 SPS), PSD channel/depth sizes, and KTX2 cumulative level inflation.
  - Guard all floating-point divisions (`width > 0.0 && height > 0.0 && is_finite()`, `pixels_per_point > 0.0`).
  - Never clone large CPU meshes (e.g., 400k-vertex font specimens) on every egui repaint frame; cache an `Arc<Mesh>`.

### Semantic Models & Bundled Tag Vocabulary
- **Regenerate bundled tag vocabulary caches on vocabulary or model changes**: `crates/assetcraft-core/assets/vocab/*.bin` stores precomputed `f16` (`ACVB` v2) L2-normalized embeddings for `BUILTIN_TAG_VOCABULARY` keyed by exact `model_id`. Whenever you add/edit entries in `BUILTIN_TAG_VOCABULARY` **or** upgrade/change a semantic model (new `model_id`, weights, or tokenizer), regenerate the affected bundled cache(s) with:
  ```bash
  cargo run --release --locked -p assetcraft-core --example export_tag_vocab -- max crates/assetcraft-core/assets/vocab/embeddinggemma2-fp16.bin
  # and for CompactSiglip2 if bundled:
  cargo run --release --locked -p assetcraft-core --example export_tag_vocab -- compact crates/assetcraft-core/assets/vocab/siglip2-base-patch16-224.bin
  ```
- User-side disk caches (`tag_vocab_v1.bin` inside each model directory) store `model_id` in the header and are automatically discarded and rebuilt if `model_id` changes. `semantic::tests::bundled_eg2_tag_vocab_covers_every_builtin_tag` enforces parity in CI.

---

## 4. Verification Checklist Before Finishing Any Change

1. `cargo fmt --all -- --check`
2. `cargo clippy --locked --workspace --all-targets -- -D warnings` (or `-p assetcraft-core -p assetcraft-cli` if `alsa.pc` is unavailable locally; always disclose if `assetcraft-desktop` could not be compiled locally)
3. `cargo test --locked --workspace` (or `-p assetcraft-core -p assetcraft-cli` for core + CLI)
4. Verify no new `#[allow(...)]`, no unguarded `unwrap()`/`expect()` in runtime paths, and no `unsafe` outside `crates/assetcraft-desktop/src/desktop_trash_windows.rs`.
5. Add focused regression tests in the appropriate crate's `tests/it/` module, covering both **Managed** and **Linked** libraries where applicable.
