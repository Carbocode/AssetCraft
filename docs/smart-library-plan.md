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
  - `palette.rs`: Deterministic K-means++ in OkLab built directly on `craft::color_transform::oklab` (zero external dependencies), text-based SVG paint color scanning (supports `#rrggbb`, `#rgb`, and `rgb(r,g,b)` inside paint attributes and CSS declarations; named CSS colors and computed gradients are not resolved), and `.gpl` / CSS / Tailwind / JSON export helpers.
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
   - CLI `assetcraft-cli ocr` subcommand and Linked + Managed integration tests.

---

## Phase 3 — Semantic Search, Reverse Image Search & Auto-Tagging (`COMPLETED`)

**Status:** Implemented and verified across Steps 3.0–3.4 (`c5512ae`..`4b93850`; `124/124` workspace tests passing, `fmt` and `clippy --locked --workspace --all-targets -- -D warnings` clean).

**Goal:** Local-first, privacy-first multimodal semantic indexing, hybrid search, visual similarity ("Find similar"), and non-invasive zero-shot auto-tagging — keeping AssetCraft lightweight, 100% pure Rust (MIT / Apache-2.0), offline after explicit model installation, and strictly equal across **Linked** and **Managed** libraries.

### Step 3.0 PoC Measurements (`rten 0.28.0` + `tokenizers 0.21.4 fancy-regex`, 100% pure Rust CPU, Ryzen 5 7600X)
- **`SigLIP 2 Base INT8` (`onnx-community/siglip2-base-patch16-224-ONNX`, Apache-2.0):** 394 MB download, 85 ms load, **~495 MB peak RSS** (~278 MB vision-only), **45.8 ms/img** (full CPU) / **91.1 ms/img** (2 threads), **16–39 ms/query**, 7/10 Top-1 on IT+EN screenshot benchmark (0% loss from `int8`).
- **`EmbeddingGemma 2 FP16` (`onnx-community/embeddinggemma-2-ONNX`, Apache-2.0):** 868 MB download, 657 ms load, **~1.91–1.99 GB peak RSS** (`rten` expands FP16→F32; `GatherBlockQuantized` in INT8/Q4 is not yet in `rten 0.28`), **830 ms/img** (full CPU, 140 soft tokens) / **1936 ms/img** (2 threads), **22–40 ms/query**, **10/10 (100%) Top-1** on IT+EN screenshot benchmark with 0% loss from `int8`, plus 8K long-text context and future video/audio support.
- **Tokenizer finding:** `rten-text 0.28.0` rejects Gemma 4 BPE `byte_fallback` (`MissingVocabEntry`), whereas `tokenizers = "=0.21.4"` with `default-features = false, features = ["fancy-regex"]` is 100% pure Rust (Apache-2.0, zero C `onig`) and loads both models natively.

### Approved Decisions
1. **Model Strategy (2 Apache-2.0 Profiles, Zero Non-Commercial Models):**
   - **Standard / Compact (default for broad hardware compatibility):** **`SigLIP 2 Base INT8`** (`siglip2-base-p16-224-int8`, Apache-2.0, ~394 MB download, ~495 MB peak RAM, 768-dim `int8`, 45–91 ms/img on CPU).
   - **Max / High Quality (for ≥ 8–16 GB RAM & full multimodal quality):** **`EmbeddingGemma 2`** (`embeddinggemma2-fp16`, Apache-2.0, ~868 MB download, ~1.9 GB peak RAM with automatic idle unload, full **768-dim `int8`** with zero MRL loss, `140` soft tokens on Eco/Balanced and `280` soft tokens on Performance, 8K text context, 100+ languages, future video & optional audio).
   - **Optional future profile (behind the same `SemanticEngine` trait):** **`Clipstral 1B`** (`mistralai/Mistral-Multimodal-Embed-1B`, Apache-2.0, 1024-dim) once GPU acceleration (`burn/wgpu`) is wired in Step 3.3.
   - *Explicitly excluded due to non-commercial licenses:* `MobileCLIP2-S0` (`apple-amlr`), `Jina-CLIP-v2` (`CC-BY-NC-4.0`), `MetaCLIP 2` (`CC-BY-NC-4.0`).
2. **Runtime, GPU Acceleration & Lifecycle (100% Pure Rust):**
   - Trait `SemanticEngine` in `assetcraft-core` (mirroring `OcrEngine`).
   - **CPU universal path:** `rten = "=0.28.0"` (`onnx_format`, `rten_format`, `contrib`) + `rten-tensor = "=0.28.0"` + `tokenizers = "=0.21.4"` (`fancy-regex`, pure Rust).
   - **GPU cross-platform path (dedicated & fast integrated GPUs) + CPU fallback:** `burn = "=0.22.1"` with `wgpu` (`vulkan` SPIR-V on Linux/Windows, `metal` MSL on macOS, `fusion`, `autotune`) reading weights directly from the already-downloaded ONNX files via `rten-onnx = "=0.28.0"` + `half = "=2.7.1"` (zero duplicate downloads), F16-mixed precision (F16 matmuls + F32 norms/GELU/softmax when `SHADER_F16` is supported), smart hardware probing (Discrete GPU, Apple Silicon Metal, fast APUs; excludes software rasterizers and slow 2-CU display iGPUs in `Auto`), and `catch_unwind` automatic fallback to `RtenSemanticEngine` (CPU).
   - **Explicit engine lifecycle:** `Unloaded → Loading → Ready → Processing → Idle → Unloading` (+ `Paused` / `Failed` / `Disabled`); lazy modular loading (never at app startup), automatic RAM/VRAM unload after idle timeout, and immediate release on library close/switch.
   - **Model Manager:** shared Craft cache `craft::settings::paths::cache_dir("craft")/models/semantic/<model_id>/` (override `ASSETCRAFT_SEMANTIC_MODEL_DIR`), explicit consent, progress reporting, SHA-256 verification, atomic writes, cache deletion, and manual offline import.
3. **Vector Storage (`schema_22.sql`), Granular Reconcile & In-Memory Search:**
   - Table `asset_embedding(asset_id, modality, segment_index, segment_ref, model_id, dim, vector BLOB int8, scale REAL, content_sha256 BLOB, PRIMARY KEY (asset_id, modality, segment_index, model_id))` with `ON DELETE CASCADE`.
   - Separate per-stage reconciliation in `asset_stage_state` (`semantic_visual`, `semantic_text`, optional `semantic_audio`): updating OCR, notes, or tags invalidates **only `semantic_text`**, never `semantic_visual`. File changes on Linked or Managed libraries automatically invalidate affected stages via `reconcile_library()`.
   - Pure-Rust auto-vectorized in-memory linear scan (`i8` dot product, < 1–2 ms for 50k–100k assets; no C `sqlite-vec` extension).
4. **Adaptive Scheduler & Performance Profiles (above `BackgroundJobManager`):**
   - Extend `desktop_background_jobs.rs` with `IncrementalTask::SemanticEmbeddings`, shared AI budget (max 1 active AI job across `Ocr` and `SemanticEmbeddings`), and strict priority for interactive search / *Find similar* queries.
   - Four user-facing profiles in `DesktopSettings`: `Off`, `Eco`, `Balanced` (default), `Performance`, plus model profile (`Standard` / `Max`) and GPU mode (`Auto` / `CPU only`).
5. **Hybrid Search, Reverse Image Search, Auto-Tagging & CLI:**
   - **Hybrid search (RRF, `k = 60`):** combines FTS5 + visual embeddings + text embeddings alongside all existing `Filters` and `SmartFolderRules`, with `Hybrid / Keyword / Semantic` mode selector in `Filters`.
   - **Reverse Image Search:** `Find visually similar` (context menu + Inspector, with active `Similar to: <name>` banner) + `Search by image…` in `Filters`.
   - **Non-invasive Zero-Shot Auto-Tagging:** library tags + curated built-in vocabulary pre-embedded per model, surfaced as clickable `Suggested tags` chips in the Inspector + explicit opt-in batch action for untagged assets.
   - **CLI:** `assetcraft-cli embed`, `assetcraft-cli find --mode`, `assetcraft-cli similar`, `assetcraft-cli suggest-tags`.

### Execution Steps
- **Step 3.0 — PoC & Benchmark (`COMPLETED`):** Verified `SigLIP 2 Base INT8` and `EmbeddingGemma 2 FP16` in 100% pure Rust on `rten 0.28.0` + `tokenizers 0.21.4`.
- **Step 3.1 — Core, Schema v22, Model Manager & CLI (`COMPLETED`):** `schema_22.sql`, `semantic.rs`, `phase3.rs`, `semantic_visual` / `semantic_text` reconcile, in-memory vector search, RRF hybrid search, CLI commands, Linked + Managed integration tests (`119/119` workspace tests passing, `fmt` and `clippy --locked --workspace --all-targets -- -D warnings` clean).
- **Step 3.2 — Desktop UI, Adaptive Scheduler & Auto-Tagging (`COMPLETED`):** `desktop_semantic.rs`, `BackgroundJobManager` shared AI budget + `Off/Eco/Balanced/Performance` profiles + interactive query yield + idle RAM auto-unload, `SemanticModelDialog` (`Standard` / `Max`, offline import, cache delete), `Hybrid / Keyword / Semantic` search mode in `Filters`, *Find visually similar* (context menu + Inspector + banner) & *Search by image…*, and Inspector `Suggested tags` chips (`119/119` workspace tests passing, `fmt` and `clippy --locked --workspace --all-targets -- -D warnings` clean).
- **Step 3.3 — Multimodal Extension & Hardening (`COMPLETED`):** `VisualFrameProvider` / `AudioPcmProvider` abstractions in `assetcraft-core`, `DesktopMediaProvider` reusing native preview decoders for SVG/3D/PSD/XCF/RAW/CAD/Lottie + up to 3 spaced video keyframes (`t=MM:SS`) + bounded 16 kHz mono audio decoding, overlapping UTF-8-safe long-document text chunking with stale tail pruning, optional lazy `EmbeddingGemma 2` audio encoder add-on (`audio_encoder_fp16.onnx`, pure-Rust 512-pt FFT + 128-bin HTK log-mel spectrogram, SHA-256 verified download/offline-import/remove UI), 4-signal RRF fusion (`FTS5 + visual + text + audio`), and `STAGE_SEMANTIC_AUDIO` file-change reconciliation across Linked & Managed libraries.
- **Step 3.4 — Pure-Rust GPU Backend (`COMPLETED`):** `semantic_gpu.rs` (`BurnSemanticEngine` + `LocalSemanticEngine` on `burn 0.22.1` + `wgpu` + Vulkan SPIR-V / Metal MSL + `fusion` + `autotune`), zero-duplicate-download ONNX weight loading via `rten-onnx`, GPU batching (batch-8 SigLIP 2, batch-4 patch-grid-bucketed EmbeddingGemma 2) with within-batch SHA-256 deduplication and per-frame error fallback, `catch_unwind` CPU fallback, Desktop Compute selector (`Auto (GPU)` / `Force GPU` / `CPU only`) + live active device indicator, CLI `--device auto|gpu|cpu`, Linked + Managed tests, and `ATTRIBUTION.md` / `NOTICE` updates. Verified on NVIDIA RTX 2080 (Vulkan, F16-mixed): **SigLIP 2** `3.33–3.48 ms/img` (`287–301 img/s`, **10.6×–11.1× vs CPU**), **EmbeddingGemma 2** `28.7–30.9 ms/img` (`32.4–34.8 img/s`, **12.4×–13.4× vs CPU**, `0.999980` image / `1.000000` query cosine parity, ~1.06 GiB peak VRAM). (`124/124` workspace tests passing, `fmt` and `clippy --locked --workspace --all-targets -- -D warnings` clean.)

---

## Phase 4 — Craft Suite Integration & Developer/Design Ergonomics (`COMPLETED`)

**Status:** Implemented and verified (`153/153` workspace tests passing, `fmt` and `clippy --locked --workspace --all-targets -- -D warnings` clean).

**Goal:** Deliver immediate, zero-setup value for all AssetCraft users and the wider ArtCraft ecosystem — 100% local, zero external runtimes, strictly equal across **Linked** and **Managed** libraries.

### Approved Decisions
1. **Palette Export (Core + CLI + Desktop Inspector):**
   - Extend `crates/assetcraft-core/src/palette.rs` with `PaletteExportFormat` (`Gpl`, `Css`, `Tailwind`, `Json`), adding Tailwind v4 `@theme` and structured Craft Swatches JSON v1 alongside existing `.gpl` and CSS custom properties.
   - Extend CLI `assetcraft-cli colors <catalog> <asset-id> [--format table|gpl|css|tailwind|json] [--output <file>]` (backward-compatible `table` default, atomic file writes).
   - Add a compact native `Menu` action at the end of the Inspector palette swatch row for `Copy palette as ▸` (CSS, Tailwind, GPL, Craft Swatches JSON) and `Export palette file… ▸` (native `FileService` save dialog with atomic write).
2. **Complete Craft-Native MCP Server (`assetcraft-cli mcp`) & Mandatory MCP Rule:**
   - Built on `craft::mcp_server` (`storytold/craft-libs`, `#![forbid(unsafe_code)]`, JSON-RPC 2.0 over stdio — directly compatible with `craft-ai-mcp`, Claude Code, Cursor, and LM Studio) in modular `crates/assetcraft-cli/src/mcp/`.
   - **10 Read-only tools (default, `Effect::ReadOnly`):** `library_info` (includes `shared_model_folders`), `list_categories`, `list_tags`, `list_smart_folders`, `search_assets` (hybrid/keyword/semantic + category/tag/color/smart-folder/property filters + `moniker`), `find_similar`, `get_asset` (includes `moniker`), `export_palette`, `find_duplicates`, `suggest_tags`.
   - **16 Opt-in non-destructive write tools (`--allow-write`, `Effect::Edits`):** bulk `set_asset_tags`, bulk `set_asset_metadata`, bulk `set_asset_categories`, bulk reversible `set_asset_trashed`, `create_category`, `create_smart_folder`, `update_smart_folder`, `delete_smart_folder`, `update_tag`, `add_point_comment`, `edit_point_comment`, `move_point_comment`, `delete_point_comment`, sandboxed `import_assets`, `index_library`, offline `run_ocr` (no destructive delete/purge tools, no unconsented network downloads).
   - **Strict path containment:** `--catalog <path>` pins to a single library; `--automation-read-root` / `--automation-write-root` guard all catalog, external image, and import paths against traversal and symlink escapes.
   - **Permanent project rule (`AGENTS.md` + `docs/ai-development-guide.md`):** every future compatible non-destructive feature must ship with MCP coverage and Linked + Managed tests.
3. **Read-Only Shared Model Folders (`crates/assetcraft-core/src/model_folders.rs`):**
   - Read-only discovery of Craft Launcher's `ArtCraft/ai/connections.json` (`CRAFT_AI_DIR` override) `model_folders` map and sibling `ArtCraft/models` folder, rejecting relative roots and `..` traversal.
   - Wired into `ocr.rs` and `semantic.rs` (CPU `rten` + GPU `burn/wgpu`) without ever mutating user folders; downloads stay scoped to AssetCraft's own cache directory.
4. **Craft Link IPC Asset Provider (`crates/assetcraft-core/src/ipc.rs` + Desktop integration):**
   - Built on `craft::ipc` (`storytold/craft-libs`, zero `unsafe`, target-gated native-only) exposing stable `craft://assetcraft/<library-uuid>/<kind>/<asset-uuid>` monikers and `asset.describe`, `link.resolve`, `link.refresh`, and `assetcraft.library` over authenticated local sockets (`0600` in `0700` dir on Unix, named pipes on Windows).
   - Wired into `assetcraft-desktop` lifecycle (publishes active Linked or Managed library on open, clears on close, cleans up sockets/records on shutdown) and verified end-to-end against `craft::ipc::client::Client`.

---

## Planned for Future (Post-Phase 4)

Deferred explicitly after evaluating user impact and runtime trade-offs (no external VLM server required for Phase 4):

- **Advanced VLM-OCR (Structured Markdown / Tables / Formulas) & On-Demand Image Captioning:**
  - Open-weight permissive candidates benchmarked for future adoption: **GLM-OCR** (0.9B, MIT) and **PaddleOCR-VL** (0.9B, Apache-2.0, 109 languages) for document parsing; **Qwen3.5-0.8B / 2B** (Apache-2.0) for multilingual Italian/English captioning (or **Gemma 4 E2B**, Apache-2.0, if audio/video captioning is desired).
  - Planned behind a `VisionLanguageEngine` trait with Schema v23 (`ocr_markdown`, `ai_caption`, model provenance) and `craft-ai-core` / `craft-ai-native` shared connection/keychain/consent integration once `craft-ai-openai` adds vision support or a dedicated local vision adapter is approved.
