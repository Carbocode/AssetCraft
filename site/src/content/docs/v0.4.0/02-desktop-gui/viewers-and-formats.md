---
title: Viewers & Supported Formats
description: Complete overview of AssetCraft's pure-Rust native viewers for images, RAW, layered design files, video, audio, fonts, 3D, CAD, and textures.
section: Desktop GUI
order: 6
version: v0.4.0
---

# Viewers & Supported Formats

AssetCraft ships dedicated, pure-Rust viewers powered by `storytold/craft-libs` so Linux, macOS, and Windows share identical format coverage with zero external FFmpeg or WebView dependencies.

## Images, Animations & RAW

- **Formats:** PNG, JPEG, WebP, GIF, TIFF, BMP, ICO, TGA, QOI, AVIF, HEIF, JPEG XL, Cineon, JPEG-LS variants, and Camera RAW (depends on file/decoder preview payload).
- **Controls:** Smooth zoom and pan, fit-to-window vs actual size, and pinned **point comments**.
- **Animations:** GIF and animated WebP support play/pause, timeline seeking, looping, and frame-by-frame stepping.

## Vector, Print & Layered Design Files

- **Formats:** SVG (sharp vector rendering with system fonts), PDF (first-page preview + native text extraction), EPS (embedded previews & ImageMagick RGB payloads), XCF (approximate visible-layer composite), PSD, PSB, ORA, KRA, Sketch embedded previews, Lottie / dotLottie first-frame vector shapes, After Effects metadata, and native Craft formats (`.pcraft`, `.vcraft`, `.dcraft`).

## Audio

- **Formats:** WAV, AIFF, FLAC, MP3, M4A (AAC / ALAC), and Ogg (Opus / Vorbis).
- **Controls:** Themed waveform visualization, fixed playback bar, play/pause, scrubbing, looping, mute, and volume control via **CPAL** (PipeWire/ALSA on Linux, CoreAudio on macOS, WASAPI on Windows). Large PCM WAV files stream via range reads.

## Video

- **Containers:** MP4, QuickTime (`.mov`), WebM, Matroska (`.mkv`), AVI, MXF, and MPEG transport streams.
- **Codecs:** H.264, HEVC, AV1, VP8, VP9, ProRes, DNx, Motion JPEG, and MPEG-2 (pure Rust, zero external FFmpeg).
- **Controls:** Play/pause, seeking, looping, frame stepping, and synchronized native audio output via CPAL (packet range reads for MP4/QuickTime; Matroska/WebM audio playback up to 128 MiB).

## Fonts

- **Formats:** TTF, OTF, TTC, WOFF, and WOFF2.
- **Controls:** Live antialiased glyph outlines (`skrifa` + `harfrust`), switch between an **editable specimen** and **Glyphs** character map, adjust point size, pick collection faces, named styles, and drag **variable font axes** in real time.

## 3D, CAD, Textures & Materials

- **3D Meshes:** GLB, glTF, OBJ, STL, PLY, 3MF, FBX, COLLADA (`.dae`), Alembic (`.abc`), and local static USD meshes.
  - Interactive orbit, pan, and zoom; perspective vs orthographic projection; grid & wireframe toggles; adjustable key light; and **HDR/EXR IBL lighting & backdrop** using any 2:1 panorama from your library.
- **CAD:** Visible model-space linework for DXF and supported DWG files.
- **Textures & Materials:** DDS, KTX, KTX2, and Basis Universal previews with dimensions & mip-level inspection; GIMP palette swatches (`.gpl`); MaterialX (`.mtlx`) graph inspection.
