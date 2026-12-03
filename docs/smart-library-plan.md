# AssetCraft Smart Library & Intelligent Search Plan

This document records the approved 4-phase plan for AssetCraft's local-first library intelligence, search, OCR, and semantic discovery features. It serves as the handoff specification across development threads on branch `feat/smart-library-search`.

---

## Core Invariants (All Phases)

- **Managed and Linked libraries are strictly equal first-class citizens.** Every index, palette, metadata field, OCR result, embedding, Smart Folder, and background job must work identically on both `LibraryKind::Linked` and `LibraryKind::Managed`.
- **Single portable SQLite catalog.** All indexed metadata, palettes, FTS5 text, and quantized embeddings live inside the library's SQLite catalog (no external database servers).
- **100% local, CPU-first, lightweight binary.** The base app stays small; all AI models are optional, downloaded only with explicit user consent and SHA-256 verification, and cached locally (shareable with the Craft Launcher).
- **Permissive licenses & pure Rust.** MIT / Apache-2.0 only; `#![forbid(unsafe_code)]` in `assetcraft-core` and `assetcraft-cli`; no `unsafe` outside `crates/assetcraft-desktop/src/desktop_trash_windows.rs`.
- **Unified job orchestration.** All incremental, resumable per-library background tasks must plug into `BackgroundJobManager` (`crates/assetcraft-desktop/src/desktop_background_jobs.rs`) so they automatically get parallel multi-library execution, per-catalog lock exclusivity (no SQLite collisions/deadlocks), pause/resume, automatic resume on reopen, and unified end-of-row controls in the `Jobs` dialog.
- **No typed filter syntax required in Desktop UI.** Structured filters belong in the `Filters` menu (`filter_menu`), keeping the search bar focused on plain text / full-text search.

---

## Phase 1 — Zero-AI Foundations (`COMPLETED`)

**Status:** Implemented and verified on `feat/smart-library-search` (`538b9a1`..`99d1851`; 115/115 workspace tests passing, `fmt` and `clippy --locked --workspace --all-targets -- -D warnings` clean).

### Implemented
- **Schema v20** (`crates/assetcraft-core/migrations/schema_20.sql`):
  - `asset_meta` (dimensions, real alpha transparency, animation, HDR, EXIF/IPTC/XMP, font family/subfamily, `avg_luma`, `avg_cct`, 64-bit `phash`).
  - `asset_color` (dominant palette in OkLab + RGB hex + weight).
  - `asset_text` (`native_text`, `ocr_text`) + **SQLite FTS5** (`asset_fts`, `unicode61 remove_diacritics 2`).
  - `asset_details.source_url`, `library_tag.color`, `library_tag.parent`, `tag_alias`, and `smart_folder`.
- **Pure-Rust Zero-AI Extractors** (`crates/assetcraft-core/src/`):
  - `palette.rs`: Deterministic K-means++ in OkLab built directly on `craft::color_transform::oklab` (zero external dependencies), exact vector color extraction for SVG, and `.gpl` / CSS export helpers.
  - `phash.rs`: 64-bit `dHash` + Hamming distance.
  - `indexer.rs`: `craft::metadata::extract` (EXIF/IPTC/XMP), raster dimensions/alpha/animation/HDR, native text extraction from SVG and PDF (`craft::pdf`), font metadata (`skrifa`).
  - `search.rs` & `phase1.rs`: FTS5 + `SmartFolderRules` evaluation, OkLab perceptual color matching, tag hierarchy/alias expansion, exact & visual duplicate detection + `merge_duplicates`, and `set_asset_ocr_text` hook ready for Phase 2.
- **CLI** (`crates/assetcraft-cli/src/main.rs`): `index`, `colors`, `duplicates`, `smart-folders`, `rebuild-fts`, plus upgraded `find`.
- **Desktop UI** (`crates/assetcraft-desktop/src/`):
  - `desktop_background_jobs.rs`: Unified `BackgroundJobManager` + `IncrementalTask::IndexMetadata` (parallel across libraries up to 3 concurrent jobs, serialized per catalog, coordinated with `catalog_job`, resumable on reopen).
  - `desktop_dialogs.rs`: Full-width `Jobs` rows with right-aligned contextual icon buttons (Pause / Resume / Cancel / Dismiss `×`).
  - `main.rs`:
    - `Re-index library` in both the library context menu and the open library dropdown.
    - **Palette** directly below the asset name in the Inspector; clicking a swatch opens a native menu with `Copy ▸` (HEX, RGB, HSL, OKLCH, OKLab) and `Search by this color`.
    - Expanded **`Filters`** menu with `Color ▸` (12 standard OkLab swatches + `Custom color…` opening native `Popover` + `craft-color-ui::ColorPicker`), `Orientation ▸`, `Rating ▸`, and `Properties ▸` (Transparent, Animated, HDR).
    - Widened search bar (`rail * 8.0`).

### Phase 1 UI Follow-Ups (`COMPLETED`)
- Inspector fields for `Source URL` and read-only EXIF/dimensions summary.
- Sidebar **Smart Folders** section (create/edit/delete dynamic collections + *Save as smart folder…* from active filters).
- **Duplicates** review & metadata-merge dialog in Desktop (Exact SHA-256 and Visual perceptual modes, keep-selection, metadata merge, and optional Trash).
- **Tag manager** UI for tag colors, parent hierarchy, and aliases (with color swatches shown in the Tag Manager and Inspector tag chips).

---

## Phase 2 — Local OCR (`COMPLETED`)

**Status:** Implemented and verified (`117/117` workspace tests passing, `fmt` and `clippy --locked --workspace --all-targets -- -D warnings` clean).

**Goal:** Extract searchable, copyable text from images, screenshots, UI mockups, and scanned PDFs 100% locally on CPU, while introducing a unified per-stage asset reconciliation system so modified assets automatically re-trigger extraction across all phases.

### Approved Decisions
1. **Engine (`1A`):** **`ocrs` + `rten`** (100% pure Rust, MIT/Apache-2.0 — same stack as `PdfCraft`), abstracted behind an `OcrEngine` trait in `assetcraft-core` with engine/version tracking in SQLite.
   - Models: ~15 MB total (`text-detection.rten`, `text-recognition.rten`), fast CPU SIMD (AVX2 / AVX-512 / NEON), covering Latin scripts (IT/EN/FR/DE/ES).
   - **Future follow-up (`1C`):** Add optional lightweight multilingual pack (**PP-OCRv5/v6 Mobile** in pure Rust, ~20–35 MB) behind `OcrEngine` for CJK / Cyrillic / Arabic and rotated/complex graphic text.
2. **Model storage & consent (`2A`):** Standard Craft cache directory via `craft::settings::paths::cache_dir("craft")/models/ocrs` (checking `cache_dir("pdfcraft")` on read to reuse models already downloaded by `PdfCraft`), with explicit user consent before downloading, SHA-256 verification, and atomic writes.
3. **Execution & Reconcile (`3`):**
   - **Per-stage staleness & reconciliation (schema v21):** Track `(asset_id, stage)` with `(file_size, file_mtime_ms, engine_version, updated_at_unix_ms)` in `asset_stage_state` for `metadata`, `ocr` (and future `embeddings`, `caption`). A lightweight `stat()`-only reconcile pass runs on library open, after import/edits, on folder watcher events, and periodically in the background — invalidating modified assets identically on **Linked** and **Managed** libraries.
   - **Minimal-impact automatic background OCR:** Once models are present, `IncrementalTask::Ocr` runs automatically in `BackgroundJobManager` for new/stale/unindexed assets with low CPU footprint (1 background OCR job at a time, capped `rten` worker threads, gentle pacing between assets), while preserving Pause/Resume/Cancel in `Jobs`, manual `Run OCR on library`, on-demand Inspector OCR, and a user toggle to disable Auto-OCR.
4. **Supported formats (`4A`):** All decodable raster images + scanned/text-less PDFs (`native_text` empty or `< 20` chars), rendered via `craft::pdf` with a safe background cap (20 pages).
5. **UI & CLI (`5A + 5F`):**
   - Inspector `Text` section with selectable/copyable extracted text, `Copy` button, and `Extract text (OCR)` / `Re-run OCR` action (opening the model consent/download dialog if models are missing).
   - `Has text` filter under `Filters ▸ Properties` (native or OCR text) + `SmartFolderRules` support.
   - CLI `assetcraft ocr` subcommand and Linked + Managed integration tests.

---

## Phase 3 — Semantic Search, Reverse Image Search & Auto-Tagging

**Goal:** Natural-language concept search, visual similarity ("Find similar"), and zero-shot local auto-tagging on CPU.

### Chosen Stack
- **Primary model (multilingual, native Italian + English):** **SigLIP 2 Base (`siglip2-base-patch16-224`) INT8 ONNX** (~94 MB vision + ~283 MB text = ~375 MB total, Apache-2.0).
- **Ultra-light profile (older PCs / low RAM):** **MobileCLIP2-S0** (~72–105 MB, ~110 ms/image and ~10 ms/query on CPU), auto-recommended via `craft_ai::probe::MachineCaps`.
- **Inference runtime:** **`rten`** (`craft-ai-engine-rten`, pure Rust CPU SIMD; optional `candle` Metal acceleration on macOS).
- **Vector storage & hybrid search:**
  - Store `int8`-quantized embeddings (512–768 bytes/asset → ~50–75 MB for 100k assets) in a SQLite table (`asset_embedding`, schema v22).
  - Pure-Rust SIMD linear scan in memory (< 2–5 ms for 50k–100k assets, zero C extensions).
  - **Reciprocal Rank Fusion (RRF)** combining FTS5 (keywords + OCR + metadata) + semantic vectors + OkLab color + structured filters.
- **Pipeline:** Add `IncrementalTask::SemanticEmbeddings` to `BackgroundJobManager`; extend to video keyframes and rendered 3D thumbnails.

---

## Phase 4 — Advanced VLM-OCR, Captioning & Craft Suite Integration (Optional / On-Demand)

**Goal:** Deep structured document parsing (tables, formulas, Markdown), rich image descriptions, and suite-wide AI interoperability.

### Chosen Stack
- Full integration with **`storytold/craft-ai-integrations`** (`craft-ai-client`, `craft-ai-features`, `craft-ai-egui`).
- **Optional Advanced VLM-OCR** (via local `llama.cpp` / Ollama managed by `craft-ai-integrations`):
  - **GLM-OCR** (0.9B, MIT, ~600–900 MB GGUF)
  - **PaddleOCR-VL** (0.9B, Apache-2.0, ~600 MB–1 GB)
  - **DeepSeek-OCR-2** (3B MoE, Apache-2.0, for GPU / Apple Silicon)
- **Optional On-Demand Captioning:** **SmolVLM-256M/500M** or **Florence-2-base INT8** (CPU) / **Moondream2** or user-configured Ollama/BYO providers (GPU).
- **Suite Synergies:** Shared model directory with Craft Launcher, palette export (`.gpl` / CSS / Tailwind / Craft swatches), and hybrid search exposed via `assetcraft-cli` and MCP.
