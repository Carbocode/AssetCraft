---
title: Local OCR & Multimodal Semantic AI
description: Configure 100% local pure-Rust OCR, SigLIP 2 and EmbeddingGemma 2 semantic search, Vulkan/Metal GPU acceleration, Find Similar, auto-tagging, and shared model folders.
section: Desktop GUI
order: 7
version: next
---

# Local OCR & Multimodal Semantic AI

All AI capabilities in AssetCraft are **100% local, offline after opt-in model installation, and stored directly inside the portable SQLite catalog**. No images, text, or queries ever leave your machine. You can opt in during the **First-Launch Onboarding** assistant or configure models, compute devices, and background profiles anytime in **Preferences (`Ctrl+,` / `Cmd+,`) → Local OCR** and **Semantic AI**.

## Turn Off All AI (Master Toggle)

Prefer a strictly non-AI desktop workspace? Enable **Disable all AI features** in **Preferences (`Ctrl+,` / `Cmd+,`) → General**:

- Hides all AI-related controls across the desktop app: the status-bar **AI** pill, **Local OCR** and **Semantic AI** Preferences pages, semantic search mode toggles, **Search by image…**, **Find visually similar**, zero-shot **Suggest tags (AI)** buttons/chips, Inspector OCR triggers, library menu OCR/Semantic actions, and the onboarding AI step.
- Stops any active/queued background OCR or semantic embedding jobs and unloads loaded models from RAM.
- Leaves core local browsing, **SQLite FTS5** keyword search, **OkLab** color search, structured filters, Smart Folders, duplicate detection, and external **MCP** (`assetcraft-cli mcp`) completely unaffected.
- **Non-destructive:** Toggling **Disable all AI features** back off restores your previous opt-in AI preferences and UI controls cleanly without losing any existing OCR text or semantic embeddings stored in your catalogs.

## Local Pure-Rust OCR (`ocrs` + `rten`)

- **What it reads:** Decodable raster images (screenshots, UI mockups, scans, photos), including RGB JPEG-LS with line- or sample-interleaved scans, and scanned/text-less PDFs (up to 20 pages in background jobs).
- **Models:** ~15 MB total (`text-detection.rten` + `text-recognition.rten`), downloaded only with explicit consent and verified by SHA-256.
- **Using OCR in the Inspector:** Select an asset and open the **Text** section to view or copy extracted native/OCR text, or click **Extract text (OCR)** / **Re-run OCR** on demand.
- **Skipped files:** Background OCR continues with readable assets when it encounters an unreadable file or an unsupported variant. Open **Jobs** to see how many assets were skipped and the first reason. Skipped files stay pending for a later retry.
- **Auto-OCR & Reconcile:** Once models are installed, background OCR runs gently for new or modified assets (can be toggled off in settings). Per-stage file-change reconciliation automatically refreshes stale assets on both Linked and Managed libraries.

## Multimodal Semantic Search (CPU + Vulkan/Metal GPU)

AssetCraft supports two Apache-2.0 local embedding profiles:

| Profile | Model | Best for |
| --- | --- | --- |
| **Standard** (default) | **SigLIP 2 Base INT8** | Fast, lightweight indexing (~150 MB), great multilingual image + text search |
| **Max** | **EmbeddingGemma 2 FP16** | High-accuracy multimodal embeddings across images, long chunked text, video keyframes, and optional **audio** (`audio_encoder_fp16.onnx`) |

### Pure-Rust GPU Acceleration (`burn` + `wgpu`)

- **Linux & Windows:** Vulkan compute backend.
- **macOS:** Metal compute backend.
- **Automatic fallback:** Open the **AI Setup** pill in the status bar to switch between **Auto (GPU)**, **Force GPU**, and **CPU only**. The live compute badge shows the active device, and any GPU failure falls back cleanly to CPU without interrupting indexing.

### Reverse Image Search & Zero-Shot Auto-Tagging

- **Find visually similar:** Right-click any asset (or click **Find visually similar** in the Inspector) to rank the library by visual similarity. An active `Similar to: <name>` banner appears above the grid.
- **Search by image…:** Click the image-search icon in the toolbar (or **Filters → Search by image…**) to match any external image file against your library without importing it.
- **Suggested tags:** The Inspector surfaces clickable zero-shot **Suggested tags** chips drawn from your existing library tags and a curated creative vocabulary (plus an opt-in batch action for untagged assets).
- **3D subjects:** Tag suggestions score up to three rendered views of a model against subject tags such as helmet, furniture, and vehicle types. Requesting suggestions refreshes older single-view embeddings. If a model cannot be rendered, the Inspector shows no suggestions for it.

Model installation, offline import, and cache removal results appear as notifications outside the model dialog. The dialog keeps the current model state and progress visible.

## Background Jobs & Performance Profiles

Library browsing remains available while the semantic model loads and indexes in the background. The AI status can show **Model in use** while the engine is busy.

Click **Jobs** beside **AI Setup** in the bottom status bar to pause, resume, cancel, or dismiss active indexing, OCR, and semantic embedding tasks. Select **Copy job report** beside a recent job to copy its title, status, and details to the system clipboard. You can paste the report into another application. A shared AI scheduler guarantees interactive searches always take priority over background work, with four profiles:

- **Off** — No automatic background semantic indexing.
- **Eco** — Minimal CPU/GPU footprint while working in other apps.
- **Balanced** *(default)* — Smooth background progress with automatic idle RAM unload.
- **Performance** — Maximum batch throughput for indexing large libraries quickly.

## Shared Craft Model Folders (Read-Only)

AssetCraft automatically discovers read-only model folders configured by Craft Launcher / ArtCraft (`ArtCraft/ai/connections.json` via `CRAFT_AI_DIR` and sibling `ArtCraft/models`, plus `PdfCraft`'s `ocrs` cache) so you never have to download duplicate model weights. AssetCraft never writes to or modifies external shared model folders.
