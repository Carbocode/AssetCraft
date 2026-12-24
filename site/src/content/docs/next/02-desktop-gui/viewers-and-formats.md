---
title: Viewers & Supported Formats
description: Complete overview of AssetCraft's native viewers for images, design files, text documents, video, audio, fonts, 3D, CAD, and textures.
section: Desktop GUI
order: 6
version: next
---

# Viewers & Supported Formats

AssetCraft ships dedicated, pure-Rust viewers powered by `storytold/craft-libs` so Linux, macOS, and Windows share identical format coverage with zero external FFmpeg or WebView dependencies. A centered loading indicator appears in the preview area while an asset prepares.

## Images, Animations & RAW

- **Formats:** PNG, JPEG, WebP, GIF, TIFF, BMP, ICO, TGA, QOI, AVIF, HEIF, JPEG XL, Cineon, JPEG-LS variants, OpenEXR, Radiance HDR, and Camera RAW (depends on file/decoder preview payload). Single-frame AVIF (AV1) and HEIF/HEIC (HEVC) images automatically use native hardware video decoding when available with transparent pure-Rust fallback. OpenEXR and Radiance HDR images render on GPU (`wgpu` `Rgba16Float`) with real-time **Exposure EV** and **ACES / AgX / Reinhard / Linear** tonemapping controls (with automatic CPU fallback).
- **Controls:** Smooth zoom and pan, fit-to-window vs actual size, and pinned **point comments**.
- **Animations:** Animated GIF, WebP, and PNG (`.png` and `.apng`) use the shared player panel with a timeline, play and pause, restart, loop, and frame stepping. Zoom and pan are available in the image. Hover over animated tiles for a short preview in the Library and File Browser grids. Desktop streams frames as you play. The 128 MiB decoded memory limit applies to the canvases and nearby frames held at once, so long animations can play even when their frames together exceed that limit. Seeking backward can take a moment while Desktop rebuilds the frame. For 16-bit animated PNGs, Desktop shows the poster and a playback notice.

## Vector, Print & Layered Design Files

- **Formats:** SVG (sharp vector rendering with system fonts), PDF (interactive multi-page reader + native text extraction), EPS (embedded previews & ImageMagick RGB payloads), XCF (approximate visible-layer composite), PSD, PSB, ORA, KRA, Sketch embedded previews, After Effects metadata, and native Craft formats (`.pcraft`, `.vcraft`, `.dcraft`).
- **Lottie:** Open Lottie JSON or dotLottie packages (`.lottie` or `.dotlottie`) in the shared animation player. Packages open their chosen animation. Playback covers supported vector shapes, solid fills and strokes, nested compositions, and keyframed transforms and paths. Desktop renders frames on demand at up to 50 fps and 768 pixels on the longest side. The preview supports compositions up to one hour, including transparent opening frames.
- **PDF Reader:** Pure-Rust multi-page PDF reader with identical support across Linked libraries, Managed libraries, and the File Browser:
  - **Page navigation:** Previous/Next page buttons, `Page X / N` indicator, direct page jump input, and keyboard shortcuts (`PageUp`/`PageDown` and `Left`/`Right` arrows when not in a text input).
  - **Zoom & rotation:** Use the footer for **Fit width**, **Fit page**, and step zoom (`25%`–`400%`). The top toolbar rotates the page 90° clockwise or counter-clockwise.
  - **In-document text search:** Press `Ctrl+F` (`Cmd+F` on macOS) or click the search button to open the compact Find bar for case-insensitive search across all pages, with match counts and Previous/Next match navigation that jumps directly to matching pages.
  - **Copy page text:** Copy the extracted text of the current page to the clipboard with one click.
  - **Responsive background rendering:** Pages render off the UI thread with bounded pixel limits and an LRU page cache while preserving first-page PDF thumbnails in the grid.

## Text Files

- **Formats:** Plain text (`.txt`, `.text`), Markdown, logs, CSV and TSV, JSON, XML, YAML, TOML, common configuration and source files, and extensionless files named `README`, `LICENSE`, `COPYING`, `CHANGELOG`, `Makefile`, or `Dockerfile`.
- **Thumbnails:** The grid and Inspector show the first A4 page with margins, line wrapping, and syntax highlighting for recognized extensions.
- **Rendered view:** Markdown opens formatted with headings, lists, quotes, code, and tables. CSV and TSV open as scrollable tables, with the first record used for column headings. Use **Source** to open the original text.
- **Source view:** The read-only editor has line numbers and syntax highlighting for recognized extensions. Click or drag in the minimap to navigate the document. The Inspector can be toggled while reading. Select text and use `Ctrl+C` (`Cmd+C` on macOS), or use **Copy all** in the context menu.
- **Zoom:** Use the **Text zoom** slider in the footer to set the text size from `50%` to `300%`.
- **Encoding and length:** Supports UTF-8 and UTF-16 with a byte order mark. The viewer indicates when it shows only the first 128 KiB. Formats such as SVG and Lottie still open in their dedicated viewers.

## Audio

- **Formats:** WAV, AIFF, FLAC, MP3, M4A (AAC / ALAC), and Ogg (Opus / Vorbis).
- **Controls:** Themed waveform visualization, fixed playback bar, play/pause, scrubbing, looping, mute, volume control via **CPAL** (PipeWire/ALSA on Linux, CoreAudio on macOS, WASAPI on Windows), and **timed comments** with clickable timeline markers (`MM:SS` / `HH:MM:SS`). Large PCM WAV files stream via range reads.

## Video

- **Containers:** MP4, QuickTime (`.mov`), WebM, Matroska (`.mkv`), AVI, MXF, and MPEG transport streams.
- **Codecs:** H.264, HEVC, AV1, VP8, VP9, ProRes, DNx, Motion JPEG, and MPEG-2 (zero external FFmpeg).
- **Hardware Acceleration & Automatic Fallback:** For H.264, HEVC, VP9, and AV1 playback, AssetCraft automatically selects native OS hardware video decoding when supported by the system GPU and drivers (**NVDEC** on Linux NVIDIA, **VA-API** on Linux AMD/Intel via runtime `libva` loading, **V4L2 M2M** on Linux ARM64/SoC nodes, **VideoToolbox** on macOS, and **Media Foundation + Direct3D 11 DXVA** on Windows), with automatic transparent fallback to Craft's pure-Rust CPU decoders if hardware decoding is unavailable, declines the stream, or fails mid-playback. Native GPU surface export (`DMA-BUF` on Linux, DXGI shared handles on Windows, `IOSurface` on macOS) is supported alongside a hardware `wgpu` shader that runs 8-bit and 10-bit+ planar YCbCr-to-RGB color conversion, rotation, and bilinear preview scaling on the GPU with automatic CPU fallback. On compatible Linux NVIDIA systems, CUDA and Vulkan share video frames in GPU memory. The player waits for each GPU copy to finish before reusing its buffer. If all buffers are busy, playback can use system memory for individual frames and resume GPU sharing as buffers become available. At 60 fps, playback allows for rounding in millisecond timestamps. The player renders these frames at source resolution up to a 4096-pixel long edge. Pausing holds the displayed frame and keeps the next frames ready for resume. When GPU sharing is unavailable, the player can scale large clips before readback. Set `ASSETCRAFT_DISABLE_HWVIDEO=1` to force CPU decoding for diagnostics.
- **Controls:** Play/pause, seeking, looping, frame stepping, synchronized native audio output via CPAL (packet range reads for MP4/QuickTime; Matroska/WebM audio playback up to 128 MiB), **audio track selection** (choose between embedded audio tracks with language, title, and codec metadata during playback in MP4, QuickTime, Matroska/WebM, AVI, and MXF), **external subtitles** (`.srt` and `.vtt` sidecar auto-detection — including language-tagged files such as `clip.en.srt` or `clip.ja.vtt` — plus manual **Load subtitle…** selection, timed overlay rendering, quick on/off toggling, and global display preferences in **Preferences → General** and directly from the video player's **Subtitles** menu for auto-load, font size, top/bottom position, background style, and text color across Linked libraries, Managed libraries, and the File Browser), **timed comments** with clickable timeline markers (`MM:SS` / `HH:MM:SS`), and bounded **grid hover previews** (toggleable in the Library actions menu).
- Playback controls become available as soon as the video is indexed. The player shows the first keyframe when available. Fallback playback uses bounded preview sizes and parallel decoding for supported high-resolution videos. Pausing a reduced-resolution preview requests a higher-resolution still. Stepping and seeking still request individual frames.

## Fonts

- **Formats:** TTF, OTF, TTC, WOFF, and WOFF2.
- **Controls:** Live antialiased glyph outlines (`skrifa` + `harfrust`), switch between an **editable specimen** and **Glyphs** character map, adjust point size, pick collection faces, named styles, and drag **variable font axes** in real time.
- **Inspector:** Font family and style each appear once, using catalog metadata when available and preview metadata otherwise.

## 3D, CAD, Textures & Materials

- **Blender projects:** `.blend` and `.blender` files with a saved scene thumbnail show it in the grid, Inspector, and full image viewer. Save the project with a file preview in Blender to include the image.
- **3D Meshes:** GLB, glTF, OBJ/MTL, STL, PLY, 3MF, FBX, COLLADA (`.dae`), Alembic (`.abc`), and local static USD meshes.
  - **Full PBR Material Shading:** GGX/Cook-Torrance PBR rendering supporting diffuse/albedo textures (embedded or local companion files strictly contained inside the model folder), tangent-space normal maps, metallic/roughness and specular maps, ambient occlusion, emissive color & maps, and alpha transparency (`OPAQUE`, `MASK` cutoff, and depth-sorted `BLEND`). Grid thumbnails also render textured diffuse & emissive materials.
  - **Viewport:** The 3D canvas uses the available width and height while preserving the model’s proportions. AssetCraft uses GPU rendering (`wgpu`) for both the interactive 3D viewport and offscreen 3D grid thumbnails when a hardware graphics device is available, falling back automatically to CPU rendering otherwise. Select a filled axis marker in the upper-right orientation control to align the view, or select a hollow marker to view it from the opposite direction. The buttons below group the 3D controls.
  - **Controls:** Interactive orbit, pan, and zoom; **Shading** selector (`PBR` default, `Base Color`, `Normals`, `Wireframe`); perspective vs orthographic projection; floor grid toggle; adjustable key light; and **HDR/EXR IBL lighting & backdrop** (diffuse irradiance + roughness-aware specular reflections) using any 2:1 panorama from your library.
- **CAD:** GPU-accelerated instanced 2D linework (`wgpu`) with smoothstep anti-aliasing, interactive pan/zoom, fit, line-width control, and dark/light background toggle for DXF and supported DWG files (automatic CPU fallback).
- **Textures & Materials:** Native GPU-compressed preview (`wgpu` BC1–BC7, ETC2, ASTC) for DDS, KTX, KTX2, and Basis Universal with live **Mip-level** slider, **RGBA / RGB / R / G / B / A / Normal Map** channel inspection, and **BC6H HDR exposure** (automatic CPU fallback); GIMP palette swatches (`.gpl`); MaterialX (`.mtlx`) graph inspection.
