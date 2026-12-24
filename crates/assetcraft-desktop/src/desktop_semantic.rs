use crate::{
    desktop_audio,
    desktop_scene_render::{Orbit, Quality, Scene},
    desktop_thumbnails, desktop_video,
};
use assetcraft::{
    AudioPcmProvider, AudioSegment, Catalog, ComputeDeviceInfo, ComputeDevicePreference,
    CoreVisualFrameProvider, DEFAULT_EG2_SOFT_TOKENS, Format, GEMMA4_AUDIO_MAX_SAMPLES,
    LocalSemanticEngine, MAX_EG2_SOFT_TOKENS, PrecomputedTagVector, SemanticDownloadProgress,
    SemanticEngine, SemanticError, SemanticModelProfile, SemanticStats, TagSuggestion, VisualFrame,
    VisualFrameProvider, delete_semantic_audio_addon, download_semantic_audio_addon,
    download_semantic_models, import_semantic_audio_addon_from_dir,
    import_semantic_models_from_dir, is_rich_visual_format, is_visual_embedding_eligible,
    local_file, rgba_to_rgb8_white_bg, select_compute_device, semantic_audio_addon_status,
    semantic_model_status,
};
use craft::browse::thumbs::ThumbError;
use craft::egui::Context;
use craft::host::queue::Cancel;
use futures_executor::block_on;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const DESKTOP_SEMANTIC_PREVIEW_EDGE: u32 = 512;
const VIDEO_KEYFRAMES_PER_ASSET: usize = 3;
const MODEL_VIEW_PREFIX: &str = "model-view-v1/";

/// Rich desktop multimodal provider reusing AssetCraft's native preview renderers for
/// SVG, video keyframes (up to 3 spaced keyframes), 3D models, PSD/XCF/RAW, CAD, Lottie,
/// and 16 kHz mono audio decoding.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct DesktopMediaProvider;

impl VisualFrameProvider for DesktopMediaProvider {
    fn supports_format(&self, format: Format) -> bool {
        is_rich_visual_format(format)
    }

    fn rendition_prefix(&self, format: Format) -> Option<&'static str> {
        format.is_model().then_some(MODEL_VIEW_PREFIX)
    }

    fn extract_frames(
        &self,
        path: &Path,
        format: Format,
    ) -> Result<Vec<VisualFrame>, SemanticError> {
        if is_visual_embedding_eligible(format) {
            return CoreVisualFrameProvider.extract_frames(path, format);
        }
        let cancel = Cancel::new();
        if format.is_model() {
            let scene = Scene::open(path, format, &cancel).map_err(|error| match error {
                ThumbError::Failed(message) => SemanticError::Engine(message),
                ThumbError::Missing => std::io::Error::from(std::io::ErrorKind::NotFound).into(),
                other => SemanticError::Engine(format!("{other:?}")),
            })?;
            let mut frames = Vec::with_capacity(3);
            for (index, (azimuth, elevation)) in [(30.0, 15.0), (150.0, 29.0), (270.0, 19.0)]
                .into_iter()
                .enumerate()
            {
                let view = Orbit {
                    azimuth,
                    elevation,
                    grid: false,
                    ..Orbit::default()
                };
                if let Ok(image) = scene.render(view, None, [320; 2], Quality::Interactive, &cancel)
                {
                    let (rgb, width, height) = rgba_to_rgb8_white_bg(
                        &image.to_rgba8(),
                        image.width(),
                        image.height(),
                        DESKTOP_SEMANTIC_PREVIEW_EDGE,
                    );
                    frames.push(VisualFrame {
                        rgb,
                        width,
                        height,
                        segment_ref: format!("{MODEL_VIEW_PREFIX}{}", index + 1),
                    });
                }
            }
            return Ok(frames);
        }
        if format.is_video() {
            let file = local_file::open_read(path)?;
            let keyframes = desktop_video::sample_keyframes(
                file,
                format,
                DESKTOP_SEMANTIC_PREVIEW_EDGE,
                VIDEO_KEYFRAMES_PER_ASSET,
                &cancel,
            );
            let mut frames = Vec::with_capacity(keyframes.len());
            for (segment_ref, img) in keyframes {
                let w = img.width();
                let h = img.height();
                if w == 0 || h == 0 {
                    continue;
                }
                let rgba = img.to_rgba8();
                let (rgb, out_w, out_h) =
                    rgba_to_rgb8_white_bg(&rgba, w, h, DESKTOP_SEMANTIC_PREVIEW_EDGE);
                frames.push(VisualFrame {
                    rgb,
                    width: out_w,
                    height: out_h,
                    segment_ref,
                });
            }
            return Ok(frames);
        }
        match desktop_thumbnails::decode_poster(path, format, &cancel) {
            Ok(preview) => {
                let w = preview.width();
                let h = preview.height();
                if w == 0 || h == 0 {
                    return Ok(Vec::new());
                }
                let rgba = preview.to_rgba8();
                let (rgb, out_w, out_h) =
                    rgba_to_rgb8_white_bg(&rgba, w, h, DESKTOP_SEMANTIC_PREVIEW_EDGE);
                Ok(vec![VisualFrame {
                    rgb,
                    width: out_w,
                    height: out_h,
                    segment_ref: String::new(),
                }])
            }
            Err(_) => Ok(Vec::new()),
        }
    }
}

impl AudioPcmProvider for DesktopMediaProvider {
    fn supports_format(&self, format: Format) -> bool {
        format.is_audio()
    }

    fn extract_audio(
        &self,
        path: &Path,
        format: Format,
    ) -> Result<Vec<AudioSegment>, SemanticError> {
        if !format.is_audio() {
            return Ok(Vec::new());
        }
        let file = local_file::open_read(path)?;
        let pcm = desktop_audio::decode_pcm_16k_mono(file, format, GEMMA4_AUDIO_MAX_SAMPLES)
            .map_err(SemanticError::Engine)?;
        if pcm.is_empty() {
            return Ok(Vec::new());
        }
        let secs = (pcm.len() as f32) / (assetcraft::GEMMA4_AUDIO_SAMPLE_RATE as f32);
        Ok(vec![AudioSegment {
            pcm_16k_mono: pcm,
            segment_ref: format!("0:00-{secs:.1}s"),
        }])
    }
}

/// User-facing adaptive performance profile controlling semantic background indexing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum SemanticPerfProfile {
    Off,
    Eco,
    #[default]
    Balanced,
    Performance,
}

impl SemanticPerfProfile {
    pub(super) const ALL: [Self; 4] = [Self::Off, Self::Eco, Self::Balanced, Self::Performance];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Off => "Off (disabled)",
            Self::Eco => "Eco (low power)",
            Self::Balanced => "Balanced (default)",
            Self::Performance => "Performance",
        }
    }

    pub(super) fn inter_batch_pause(self) -> Duration {
        match self {
            Self::Off => Duration::from_secs(1),
            Self::Eco => Duration::from_millis(600),
            Self::Balanced => Duration::from_millis(220),
            Self::Performance => Duration::from_millis(40),
        }
    }

    pub(super) fn eg2_soft_tokens(self) -> usize {
        match self {
            Self::Off | Self::Eco | Self::Balanced => DEFAULT_EG2_SOFT_TOKENS,
            Self::Performance => MAX_EG2_SOFT_TOKENS,
        }
    }

    pub(super) fn idle_unload_timeout(self) -> Duration {
        match self {
            Self::Off => Duration::ZERO,
            Self::Eco => Duration::from_secs(60),
            Self::Balanced => Duration::from_secs(150),
            Self::Performance => Duration::from_secs(300),
        }
    }
}

struct LoadedSemanticSlot {
    profile: SemanticModelProfile,
    eg2_soft_tokens: usize,
    compute: ComputeDevicePreference,
    engine: Arc<LocalSemanticEngine>,
    last_used: Instant,
}

impl LoadedSemanticSlot {
    fn reuse(
        &mut self,
        profile: SemanticModelProfile,
        eg2_soft_tokens: usize,
        compute: ComputeDevicePreference,
    ) -> Option<Arc<LocalSemanticEngine>> {
        if self.profile != profile
            || self.eg2_soft_tokens != eg2_soft_tokens
            || self.compute != compute
        {
            return None;
        }
        self.last_used = Instant::now();
        Some(Arc::clone(&self.engine))
    }
}

struct CachedTagVocab {
    catalog_path: PathBuf,
    model_id: String,
    vectors: Vec<PrecomputedTagVector>,
}

struct CachedTagVectors {
    model_id: String,
    by_lower: std::collections::HashMap<String, Vec<f32>>,
    disk_loaded: bool,
}

const TAG_VOCAB_CACHE_MAGIC: &[u8; 4] = b"ACVB";
const TAG_VOCAB_CACHE_VERSION: u32 = 1;
const TAG_VOCAB_CACHE_FILE: &str = "tag_vocab_v1.bin";

fn tag_vocab_cache_path(profile: SemanticModelProfile) -> Option<PathBuf> {
    assetcraft::primary_semantic_model_dir(profile).map(|dir| dir.join(TAG_VOCAB_CACHE_FILE))
}

fn encode_tag_vocab_cache(
    model_id: &str,
    entries: &std::collections::HashMap<String, Vec<f32>>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(TAG_VOCAB_CACHE_MAGIC);
    out.extend_from_slice(&TAG_VOCAB_CACHE_VERSION.to_le_bytes());
    let model_bytes = model_id.as_bytes();
    out.extend_from_slice(&(model_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(model_bytes);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (tag, vec) in entries {
        let tag_bytes = tag.as_bytes();
        out.extend_from_slice(&(tag_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(tag_bytes);
        out.extend_from_slice(&(vec.len() as u32).to_le_bytes());
        for &val in vec {
            out.extend_from_slice(&val.to_le_bytes());
        }
    }
    out
}

fn decode_tag_vocab_cache(
    bytes: &[u8],
    expected_model_id: &str,
) -> Option<std::collections::HashMap<String, Vec<f32>>> {
    let mut cursor = 0usize;
    let read_exact = |cursor: &mut usize, len: usize| -> Option<&[u8]> {
        let end = cursor.checked_add(len)?;
        let slice = bytes.get(*cursor..end)?;
        *cursor = end;
        Some(slice)
    };
    let read_u32 = |cursor: &mut usize| -> Option<u32> {
        let raw: [u8; 4] = read_exact(cursor, 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(raw))
    };

    if read_exact(&mut cursor, 4)? != TAG_VOCAB_CACHE_MAGIC {
        return None;
    }
    if read_u32(&mut cursor)? != TAG_VOCAB_CACHE_VERSION {
        return None;
    }
    let model_len = read_u32(&mut cursor)? as usize;
    let model_id = std::str::from_utf8(read_exact(&mut cursor, model_len)?).ok()?;
    if model_id != expected_model_id {
        return None;
    }
    let count = read_u32(&mut cursor)? as usize;
    if count > 10_000 {
        return None;
    }
    let mut map = std::collections::HashMap::with_capacity(count);
    for _ in 0..count {
        let tag_len = read_u32(&mut cursor)? as usize;
        let tag = std::str::from_utf8(read_exact(&mut cursor, tag_len)?).ok()?;
        let dim = read_u32(&mut cursor)? as usize;
        if dim == 0 || dim > 16_384 {
            return None;
        }
        let mut vec = Vec::with_capacity(dim);
        for _ in 0..dim {
            let raw: [u8; 4] = read_exact(&mut cursor, 4)?.try_into().ok()?;
            let val = f32::from_le_bytes(raw);
            if !val.is_finite() {
                return None;
            }
            vec.push(val);
        }
        map.insert(tag.to_owned(), vec);
    }
    Some(map)
}

fn load_tag_vocab_disk_cache(
    profile: SemanticModelProfile,
    expected_model_id: &str,
) -> std::collections::HashMap<String, Vec<f32>> {
    let Some(path) = tag_vocab_cache_path(profile) else {
        return std::collections::HashMap::new();
    };
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| decode_tag_vocab_cache(&bytes, expected_model_id))
        .unwrap_or_default()
}

fn save_tag_vocab_disk_cache(
    profile: SemanticModelProfile,
    model_id: &str,
    entries: &std::collections::HashMap<String, Vec<f32>>,
) {
    let Some(path) = tag_vocab_cache_path(profile) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("bin.tmp");
    let encoded = encode_tag_vocab_cache(model_id, entries);
    if std::fs::write(&tmp, encoded).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// RAII guard holding one interactive semantic operation claim so background AI yields
/// until every active interactive search or tag suggestion exits (including on error/panic).
pub(super) struct InteractiveGuard {
    count: Arc<AtomicUsize>,
}

impl Drop for InteractiveGuard {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Shared, lazily loaded `LocalSemanticEngine` (GPU via Burn/wgpu with automatic CPU fallback)
/// reused across background indexing, interactive hybrid search, Find Similar, and zero-shot
/// tag suggestions. Supports automatic RAM/VRAM release after an idle timeout and yields
/// background work whenever an interactive user query is running.
#[derive(Clone, Default)]
pub(super) struct SharedSemanticEngine {
    slot: Arc<Mutex<Option<LoadedSemanticSlot>>>,
    vocab_cache: Arc<Mutex<Option<CachedTagVocab>>>,
    tag_vector_cache: Arc<Mutex<Option<CachedTagVectors>>>,
    interactive_count: Arc<AtomicUsize>,
}

impl SharedSemanticEngine {
    pub(super) fn get_or_load(
        &self,
        profile: SemanticModelProfile,
        eg2_soft_tokens: usize,
        compute: ComputeDevicePreference,
    ) -> Result<Arc<LocalSemanticEngine>, String> {
        if let Ok(mut guard) = self.slot.lock()
            && let Some(engine) = guard
                .as_mut()
                .and_then(|slot| slot.reuse(profile, eg2_soft_tokens, compute))
        {
            return Ok(engine);
        }

        let loaded = Arc::new(
            LocalSemanticEngine::open_default(profile, compute)
                .map_err(|err| err.to_string())?
                .with_eg2_max_soft_tokens(eg2_soft_tokens),
        );
        if let Ok(mut guard) = self.slot.lock() {
            if let Some(engine) = guard
                .as_mut()
                .and_then(|slot| slot.reuse(profile, eg2_soft_tokens, compute))
            {
                return Ok(engine);
            }
            let previous = guard.replace(LoadedSemanticSlot {
                profile,
                eg2_soft_tokens,
                compute,
                engine: Arc::clone(&loaded),
                last_used: Instant::now(),
            });
            drop(guard);
            // An in-flight operation keeps its copy alive until it finishes.
            drop(previous);
        }
        Ok(loaded)
    }

    pub(super) fn active_device_info(
        &self,
        preference: ComputeDevicePreference,
    ) -> ComputeDeviceInfo {
        if let Ok(guard) = self.slot.lock()
            && let Some(slot) = guard.as_ref()
            && slot.compute == preference
        {
            return slot.engine.active_device();
        }
        select_compute_device(preference)
    }

    pub(super) fn touch(&self) {
        if let Ok(mut guard) = self.slot.lock()
            && let Some(slot) = guard.as_mut()
        {
            slot.last_used = Instant::now();
        }
    }

    pub(super) fn memory_state(&self) -> Option<bool> {
        match self.slot.try_lock().ok()?.as_ref() {
            Some(slot) => slot.engine.try_is_loaded(),
            None => Some(false),
        }
    }

    pub(super) fn unload(&self) {
        let retired = self.slot.lock().ok().and_then(|mut slot| slot.take());
        if let Ok(mut guard) = self.vocab_cache.lock() {
            *guard = None;
        }
        // Active workers own their engine, so clearing the cache never waits for inference.
        drop(retired);
    }

    pub(super) fn invalidate_vocab_cache(&self) {
        if let Ok(mut guard) = self.vocab_cache.lock() {
            *guard = None;
        }
    }

    pub(super) fn maybe_unload_idle(&self, timeout: Duration) {
        if let Ok(mut guard) = self.slot.try_lock()
            && let Some(slot) = guard.as_ref()
            && slot.last_used.elapsed() >= timeout
            && Arc::strong_count(&slot.engine) == 1
        {
            let retired = guard.take();
            drop(guard);
            drop(retired);
        }
    }

    pub(super) fn acquire_interactive(&self) -> InteractiveGuard {
        self.interactive_count.fetch_add(1, Ordering::AcqRel);
        InteractiveGuard {
            count: Arc::clone(&self.interactive_count),
        }
    }

    pub(super) fn is_interactive_active(&self) -> bool {
        self.interactive_count.load(Ordering::Acquire) > 0
    }

    fn load_cached_tag_vectors(
        &self,
        profile: SemanticModelProfile,
        model_id: &str,
    ) -> Result<std::collections::HashMap<String, Vec<f32>>, String> {
        let mut guard = self
            .tag_vector_cache
            .lock()
            .map_err(|_| "Tag vector cache lock poisoned".to_owned())?;
        let needs_disk = guard
            .as_ref()
            .is_none_or(|c| c.model_id != model_id || !c.disk_loaded);
        if needs_disk {
            let mut by_lower = load_tag_vocab_disk_cache(profile, model_id);
            if let Some(prev) = guard.as_ref().filter(|c| c.model_id == model_id) {
                for (k, v) in &prev.by_lower {
                    by_lower.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            *guard = Some(CachedTagVectors {
                model_id: model_id.to_owned(),
                by_lower: by_lower.clone(),
                disk_loaded: true,
            });
            Ok(by_lower)
        } else {
            Ok(guard
                .as_ref()
                .map(|c| c.by_lower.clone())
                .unwrap_or_default())
        }
    }

    /// Return deduplicated tag names (library tags + built-in creative vocabulary) not yet in
    /// the RAM/disk cache for `profile`. Never loads the semantic model.
    pub(super) fn missing_vocab_tags(
        &self,
        profile: SemanticModelProfile,
        library_tags: &[String],
    ) -> Vec<String> {
        let model_id = profile.model_id();
        let cached = self
            .load_cached_tag_vectors(profile, model_id)
            .unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        let mut missing = Vec::new();
        for tag in library_tags
            .iter()
            .map(String::as_str)
            .chain(assetcraft::BUILTIN_TAG_VOCABULARY.iter().copied())
        {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if seen.insert(lower.clone()) && !cached.contains_key(&lower) {
                missing.push(trimmed.to_owned());
            }
        }
        missing
    }

    /// Embed a batch of uncached tag names, merge them into the RAM and disk caches for
    /// `profile`, and return how many tags were embedded.
    pub(super) fn embed_vocab_batch(
        &self,
        profile: SemanticModelProfile,
        eg2_soft_tokens: usize,
        compute: ComputeDevicePreference,
        tags: &[String],
    ) -> Result<usize, String> {
        if tags.is_empty() {
            return Ok(0);
        }
        let engine = self.get_or_load(profile, eg2_soft_tokens, compute)?;
        let model_id = engine.model_id();
        let mut newly_embedded = Vec::with_capacity(tags.len());
        for tag in tags {
            let mut v = engine
                .embed_text_query(tag)
                .map_err(|err| err.to_string())?;
            let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 1e-12 {
                for x in &mut v {
                    *x /= norm;
                }
            }
            newly_embedded.push((tag.to_ascii_lowercase(), v));
        }
        let count = newly_embedded.len();
        let mut snapshot = self.load_cached_tag_vectors(profile, model_id)?;
        for (lower, vec) in newly_embedded {
            snapshot.insert(lower, vec);
        }
        save_tag_vocab_disk_cache(profile, model_id, &snapshot);
        if let Ok(mut guard) = self.tag_vector_cache.lock() {
            *guard = Some(CachedTagVectors {
                model_id: model_id.to_owned(),
                by_lower: snapshot,
                disk_loaded: true,
            });
        }
        self.invalidate_vocab_cache();
        self.touch();
        Ok(count)
    }

    pub(super) async fn get_or_build_vocab(
        &self,
        catalog_path: &PathBuf,
        catalog: &mut Catalog,
        profile: SemanticModelProfile,
        engine: &dyn SemanticEngine,
    ) -> Result<Vec<PrecomputedTagVector>, String> {
        let model_id = engine.model_id();
        if let Ok(guard) = self.vocab_cache.lock()
            && let Some(cached) = guard.as_ref()
            && cached.catalog_path == *catalog_path
            && cached.model_id == model_id
        {
            return Ok(cached.vectors.clone());
        }

        // Load reusable per-tag vectors (from RAM, seeded once per model from disk cache) so
        // built-in tags and unchanged library tags are never re-embedded across restarts or edits.
        let mut seed_vectors = self.load_cached_tag_vectors(profile, model_id)?;
        let prev_count = seed_vectors.len();
        let vectors = catalog
            .precompute_tag_vocabulary_cached(engine, true, &seed_vectors)
            .await
            .map_err(|err| err.to_string())?;

        // Persist all newly computed tag embeddings (both built-in and custom library tags) to
        // disk so future sessions and tag edits reuse them in < 1 ms.
        let mut changed = false;
        for item in &vectors {
            let lower = item.tag.to_ascii_lowercase();
            if seed_vectors
                .insert(lower, item.vector_unit.clone())
                .is_none()
            {
                changed = true;
            }
        }
        if changed || prev_count == 0 {
            save_tag_vocab_disk_cache(profile, model_id, &seed_vectors);
        }
        if let Ok(mut guard) = self.tag_vector_cache.lock() {
            *guard = Some(CachedTagVectors {
                model_id: model_id.to_owned(),
                by_lower: seed_vectors,
                disk_loaded: true,
            });
        }
        if let Ok(mut guard) = self.vocab_cache.lock() {
            *guard = Some(CachedTagVocab {
                catalog_path: catalog_path.clone(),
                model_id: model_id.to_owned(),
                vectors: vectors.clone(),
            });
        }
        Ok(vectors)
    }
}

/// Action to run automatically right after semantic models finish downloading/importing.
#[derive(Clone)]
pub(super) enum PendingSemanticAction {
    RunLibrary {
        path: PathBuf,
        library_name: String,
        force_reset: bool,
    },
    FindSimilarAsset {
        path: PathBuf,
        asset_id: Uuid,
        label: String,
    },
    SearchByImage {
        path: PathBuf,
        image_path: PathBuf,
    },
    SuggestTags {
        path: PathBuf,
        asset_ids: Vec<Uuid>,
    },
}

#[derive(Clone, Default)]
pub(super) struct SemanticDownloadSnapshot {
    pub(super) file_name: String,
    pub(super) downloaded_bytes: u64,
    pub(super) total_bytes: u64,
    pub(super) done: bool,
    pub(super) cancelled: bool,
    pub(super) error: Option<String>,
}

type DialogLibraryStats = Option<(SemanticModelProfile, Result<SemanticStats, String>)>;

pub(super) struct SemanticModelDialog {
    pub(super) selected_profile: SemanticModelProfile,
    active_profile: SemanticModelProfile,
    pub(super) pending_action: Option<PendingSemanticAction>,
    pub(super) library: Option<(PathBuf, String)>,
    stats: Arc<Mutex<DialogLibraryStats>>,
    stats_loading: Arc<AtomicBool>,
    stats_generation: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<SemanticDownloadSnapshot>>,
    import_note: Arc<Mutex<Option<String>>>,
    started: bool,
    audio_addon_download: bool,
    offline_import: bool,
}

impl SemanticModelDialog {
    pub(super) fn new(
        selected_profile: SemanticModelProfile,
        pending_action: Option<PendingSemanticAction>,
        library: Option<(PathBuf, String)>,
    ) -> Self {
        let dialog = Self {
            selected_profile,
            active_profile: selected_profile,
            pending_action,
            library,
            stats: Arc::new(Mutex::new(None)),
            stats_loading: Arc::new(AtomicBool::new(false)),
            stats_generation: Arc::new(AtomicU64::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            state: Arc::new(Mutex::new(SemanticDownloadSnapshot::default())),
            import_note: Arc::new(Mutex::new(None)),
            started: false,
            audio_addon_download: false,
            offline_import: false,
        };
        dialog.refresh_library_stats();
        dialog
    }

    pub(super) fn refresh_library_stats(&self) {
        let Some((path, _)) = self.library.clone() else {
            return;
        };
        let profile = self.selected_profile;
        let audio_enabled = profile == SemanticModelProfile::MaxEmbeddingGemma2
            && semantic_audio_addon_status().installed;
        let generation = self.stats_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.stats_loading.store(true, Ordering::Release);
        let stats_slot = Arc::clone(&self.stats);
        let loading = Arc::clone(&self.stats_loading);
        let gen_counter = Arc::clone(&self.stats_generation);
        if let Err(err) = std::thread::Builder::new()
            .name("assetcraft-semantic-stats".to_owned())
            .spawn(move || {
                struct StatsGuard {
                    loading: Arc<AtomicBool>,
                    gen_counter: Arc<AtomicU64>,
                    generation: u64,
                }
                impl Drop for StatsGuard {
                    fn drop(&mut self) {
                        if self.gen_counter.load(Ordering::Acquire) == self.generation {
                            self.loading.store(false, Ordering::Release);
                        }
                    }
                }
                let _guard = StatsGuard {
                    loading: Arc::clone(&loading),
                    gen_counter: Arc::clone(&gen_counter),
                    generation,
                };
                let res = block_on(async move {
                    let mut catalog = Catalog::open_read_only(&path)
                        .await
                        .map_err(|e| e.to_string())?;
                    let s = catalog
                        .semantic_stats_with_capabilities(profile.model_id(), true, audio_enabled)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = catalog.close().await;
                    s
                });
                if gen_counter.load(Ordering::Acquire) == generation
                    && let Ok(mut guard) = stats_slot.lock()
                {
                    *guard = Some((profile, res));
                }
            })
            && self.stats_generation.load(Ordering::Acquire) == generation
        {
            if let Ok(mut guard) = self.stats.lock() {
                *guard = Some((profile, Err(format!("Could not start stats worker: {err}"))));
            }
            self.stats_loading.store(false, Ordering::Release);
        }
    }

    pub(super) fn is_downloading(&self) -> bool {
        self.started && !self.snapshot().done
    }

    pub(super) fn is_audio_addon_download(&self) -> bool {
        self.audio_addon_download
    }

    pub(super) fn is_offline_import(&self) -> bool {
        self.offline_import
    }

    pub(super) fn active_profile(&self) -> SemanticModelProfile {
        self.active_profile
    }

    pub(super) fn finish_audio_addon_download(&mut self) {
        self.started = false;
        self.audio_addon_download = false;
        self.offline_import = false;
        if let Ok(mut guard) = self.state.lock() {
            *guard = SemanticDownloadSnapshot::default();
        }
    }

    pub(super) fn finish_offline_import(&mut self) -> Option<String> {
        self.started = false;
        self.audio_addon_download = false;
        self.offline_import = false;
        if let Ok(mut guard) = self.state.lock() {
            *guard = SemanticDownloadSnapshot::default();
        }
        self.import_note.lock().ok().and_then(|mut g| g.take())
    }

    pub(super) fn snapshot(&self) -> SemanticDownloadSnapshot {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub(super) fn start_download(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.audio_addon_download = false;
        self.offline_import = false;
        self.active_profile = self.selected_profile;
        self.cancel.store(false, Ordering::Relaxed);
        let profile = self.selected_profile;
        let approx = semantic_model_status(profile).total_download_bytes;
        if let Ok(mut guard) = self.state.lock() {
            *guard = SemanticDownloadSnapshot {
                total_bytes: approx,
                ..Default::default()
            };
        }
        let cancel = Arc::clone(&self.cancel);
        let state = Arc::clone(&self.state);
        if let Err(err) = std::thread::Builder::new()
            .name("assetcraft-semantic-download".to_owned())
            .spawn(move || {
                struct FinishGuard(Arc<Mutex<SemanticDownloadSnapshot>>);
                impl Drop for FinishGuard {
                    fn drop(&mut self) {
                        if let Ok(mut guard) = self.0.lock()
                            && !guard.done
                        {
                            if guard.error.is_none() && !guard.cancelled {
                                guard.error =
                                    Some("Model download terminated unexpectedly".to_owned());
                            }
                            guard.done = true;
                        }
                    }
                }
                let _guard = FinishGuard(Arc::clone(&state));
                let result =
                    download_semantic_models(profile, |progress: SemanticDownloadProgress| {
                        if let Ok(mut guard) = state.lock() {
                            guard.file_name = progress.file_name;
                            guard.downloaded_bytes = progress.downloaded_bytes;
                            guard.total_bytes = progress.total_bytes;
                        }
                        !cancel.load(Ordering::Relaxed)
                    });
                if let Ok(mut guard) = state.lock() {
                    match result {
                        Ok(_) => {
                            guard.downloaded_bytes = guard.total_bytes;
                            guard.done = true;
                        }
                        Err(SemanticError::Cancelled) => {
                            guard.cancelled = true;
                            guard.done = true;
                        }
                        Err(err) => {
                            guard.error = Some(err.to_string());
                            guard.done = true;
                        }
                    }
                }
            })
            && let Ok(mut guard) = self.state.lock()
        {
            guard.error = Some(format!("Could not start download worker: {err}"));
            guard.done = true;
        }
    }

    pub(super) fn start_audio_addon_download(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.audio_addon_download = true;
        self.offline_import = false;
        self.active_profile = self.selected_profile;
        self.cancel.store(false, Ordering::Relaxed);
        let approx = semantic_audio_addon_status().total_download_bytes;
        if let Ok(mut guard) = self.state.lock() {
            *guard = SemanticDownloadSnapshot {
                total_bytes: approx,
                ..Default::default()
            };
        }
        let cancel = Arc::clone(&self.cancel);
        let state = Arc::clone(&self.state);
        if let Err(err) = std::thread::Builder::new()
            .name("assetcraft-semantic-audio-download".to_owned())
            .spawn(move || {
                struct FinishGuard(Arc<Mutex<SemanticDownloadSnapshot>>);
                impl Drop for FinishGuard {
                    fn drop(&mut self) {
                        if let Ok(mut guard) = self.0.lock()
                            && !guard.done
                        {
                            if guard.error.is_none() && !guard.cancelled {
                                guard.error = Some(
                                    "Audio add-on download terminated unexpectedly".to_owned(),
                                );
                            }
                            guard.done = true;
                        }
                    }
                }
                let _guard = FinishGuard(Arc::clone(&state));
                let result = download_semantic_audio_addon(|progress: SemanticDownloadProgress| {
                    if let Ok(mut guard) = state.lock() {
                        guard.file_name = progress.file_name;
                        guard.downloaded_bytes = progress.downloaded_bytes;
                        guard.total_bytes = progress.total_bytes;
                    }
                    !cancel.load(Ordering::Relaxed)
                });
                if let Ok(mut guard) = state.lock() {
                    match result {
                        Ok(_) => {
                            guard.downloaded_bytes = guard.total_bytes;
                            guard.done = true;
                        }
                        Err(SemanticError::Cancelled) => {
                            guard.cancelled = true;
                            guard.done = true;
                        }
                        Err(err) => {
                            guard.error = Some(err.to_string());
                            guard.done = true;
                        }
                    }
                }
            })
            && let Ok(mut guard) = self.state.lock()
        {
            guard.error = Some(format!("Could not start audio download worker: {err}"));
            guard.done = true;
        }
    }

    pub(super) fn start_offline_import(&mut self, dir: PathBuf) {
        if self.started {
            return;
        }
        self.started = true;
        self.audio_addon_download = false;
        self.offline_import = true;
        self.active_profile = self.selected_profile;
        self.cancel.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = self.import_note.lock() {
            *guard = None;
        }
        let profile = self.selected_profile;
        if let Ok(mut guard) = self.state.lock() {
            *guard = SemanticDownloadSnapshot {
                file_name: format!("Importing {} models…", profile.display_name()),
                ..Default::default()
            };
        }
        let state = Arc::clone(&self.state);
        let import_note = Arc::clone(&self.import_note);
        if let Err(err) = std::thread::Builder::new()
            .name("assetcraft-semantic-import".to_owned())
            .spawn(move || {
                struct FinishGuard(Arc<Mutex<SemanticDownloadSnapshot>>);
                impl Drop for FinishGuard {
                    fn drop(&mut self) {
                        if let Ok(mut guard) = self.0.lock()
                            && !guard.done
                        {
                            if guard.error.is_none() && !guard.cancelled {
                                guard.error =
                                    Some("Offline model import terminated unexpectedly".to_owned());
                            }
                            guard.done = true;
                        }
                    }
                }
                let _guard = FinishGuard(Arc::clone(&state));
                let result = import_semantic_models_from_dir(profile, &dir)
                    .map_err(|err| err.to_string())
                    .map(|_| {
                        let mut note = format!(
                            "Imported {} models from {}",
                            profile.display_name(),
                            dir.display()
                        );
                        if profile == SemanticModelProfile::MaxEmbeddingGemma2
                            && dir.join("audio_encoder_fp16.onnx").is_file()
                            && import_semantic_audio_addon_from_dir(&dir).is_ok()
                        {
                            note.push_str(" (including audio encoder add-on)");
                        }
                        note
                    });
                match result {
                    Ok(note) => {
                        if let Ok(mut guard) = import_note.lock() {
                            *guard = Some(note);
                        }
                        if let Ok(mut guard) = state.lock() {
                            guard.done = true;
                        }
                    }
                    Err(err) => {
                        if let Ok(mut guard) = state.lock() {
                            guard.error = Some(err);
                            guard.done = true;
                        }
                    }
                }
            })
            && let Ok(mut guard) = self.state.lock()
        {
            guard.error = Some(format!("Could not start offline import worker: {err}"));
            guard.done = true;
        }
    }

    pub(super) fn delete_audio_addon(
        &mut self,
        shared_engine: &SharedSemanticEngine,
    ) -> Result<(), String> {
        shared_engine.unload();
        delete_semantic_audio_addon().map_err(|err| err.to_string())
    }

    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub(super) fn poll(&self, ctx: &Context) -> Option<Result<(), String>> {
        if !self.started {
            return None;
        }
        let snap = self.snapshot();
        if !snap.done {
            ctx.request_repaint_after(Duration::from_millis(100));
            return None;
        }
        if snap.cancelled {
            return Some(Err("Download cancelled".to_owned()));
        }
        if let Some(err) = snap.error {
            return Some(Err(err));
        }
        Some(Ok(()))
    }
}

type TagSuggestOutcome = Result<Vec<TagSuggestion>, String>;

pub(super) struct TagSuggestionResult {
    pub(super) catalog_path: PathBuf,
    pub(super) asset_ids: Vec<Uuid>,
    pub(super) suggestions: TagSuggestOutcome,
    pub(super) cancelled: bool,
}

pub(super) struct OnDemandTagSuggestJob {
    pub(super) catalog_path: PathBuf,
    pub(super) asset_ids: Vec<Uuid>,
    stage: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    result: Arc<Mutex<Option<TagSuggestOutcome>>>,
}

const MAX_BATCH_SUGGEST_ASSETS: usize = 24;

impl OnDemandTagSuggestJob {
    pub(super) fn title(&self) -> String {
        if self.asset_ids.len() <= 1 {
            "Suggest tags (AI)".to_owned()
        } else {
            format!("Suggest tags ({} assets)", self.asset_ids.len())
        }
    }

    pub(super) fn status_label(&self) -> String {
        if self.cancel.load(Ordering::Acquire) {
            "Cancelling…".to_owned()
        } else {
            self.stage
                .lock()
                .ok()
                .map(|s| s.clone())
                .unwrap_or_else(|| "Running".to_owned())
        }
    }

    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub(super) fn is_cancelling(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub(super) fn start(
        path: PathBuf,
        asset_ids: Vec<Uuid>,
        profile: SemanticModelProfile,
        eg2_soft_tokens: usize,
        compute: ComputeDevicePreference,
        shared_engine: SharedSemanticEngine,
    ) -> Self {
        let stage = Arc::new(Mutex::new("Loading semantic model…".to_owned()));
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let w_stage = Arc::clone(&stage);
        let w_cancel = Arc::clone(&cancel);
        let w_done = Arc::clone(&done);
        let result_ref = Arc::clone(&result);
        let targets = asset_ids.clone();
        let catalog_path = path.clone();

        let set_stage = move |stage: &Arc<Mutex<String>>, text: String| {
            if let Ok(mut guard) = stage.lock() {
                *guard = text;
            }
        };

        if let Err(err) = std::thread::Builder::new()
            .name("assetcraft-suggest-tags".to_owned())
            .spawn(move || {
                struct FinishGuard(Arc<AtomicBool>);
                impl Drop for FinishGuard {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::Release);
                    }
                }
                let _finish_guard = FinishGuard(w_done);
                let _interactive_guard = shared_engine.acquire_interactive();
                let engine_for_task = shared_engine.clone();
                let outcome = if w_cancel.load(Ordering::Acquire) {
                    Ok(Vec::new())
                } else {
                    match shared_engine.get_or_load(profile, eg2_soft_tokens, compute) {
                        Ok(engine) => block_on(async move {
                            if w_cancel.load(Ordering::Acquire) {
                                return Ok(Vec::new());
                            }
                            set_stage(&w_stage, "Building tag vocabulary…".to_owned());
                            let mut catalog =
                                Catalog::open(&path).await.map_err(|e| e.to_string())?;
                            let vocab = engine_for_task
                                .get_or_build_vocab(&path, &mut catalog, profile, engine.as_ref())
                                .await?;
                            if w_cancel.load(Ordering::Acquire) {
                                let _ = catalog.close().await;
                                return Ok(Vec::new());
                            }
                            let sample: Vec<Uuid> = targets
                                .iter()
                                .copied()
                                .take(MAX_BATCH_SUGGEST_ASSETS)
                                .collect();
                            let res = if sample.len() == 1 {
                                set_stage(&w_stage, "Analyzing asset & matching tags…".to_owned());
                                let id = sample[0];
                                let _ = catalog
                                    .embed_asset_with_providers(
                                        id,
                                        engine.as_ref(),
                                        &DesktopMediaProvider,
                                        &DesktopMediaProvider,
                                    )
                                    .await
                                    .map_err(|e| e.to_string())?;
                                catalog
                                    .suggest_tags_with_vocab(
                                        id,
                                        engine.model_id(),
                                        &vocab,
                                        engine.min_similarity_threshold(),
                                        8,
                                    )
                                    .await
                                    .map_err(|e| e.to_string())
                            } else {
                                use std::collections::HashMap;
                                let mut accum: HashMap<String, (String, f32, usize, bool)> =
                                    HashMap::new();
                                let threshold = engine.min_similarity_threshold();
                                let total = sample.len();
                                for (idx, id) in sample.iter().enumerate() {
                                    if w_cancel.load(Ordering::Acquire) {
                                        break;
                                    }
                                    set_stage(
                                        &w_stage,
                                        format!("Analyzing asset {}/{total}…", idx + 1),
                                    );
                                    let _ = catalog
                                        .embed_asset_with_providers(
                                            *id,
                                            engine.as_ref(),
                                            &DesktopMediaProvider,
                                            &DesktopMediaProvider,
                                        )
                                        .await;
                                    if let Ok(list) = catalog
                                        .suggest_tags_with_vocab(
                                            *id,
                                            engine.model_id(),
                                            &vocab,
                                            threshold,
                                            12,
                                        )
                                        .await
                                    {
                                        for item in list {
                                            let key = item.tag.to_ascii_lowercase();
                                            accum
                                                .entry(key)
                                                .and_modify(|e| {
                                                    e.1 += item.score;
                                                    e.2 += 1;
                                                    e.3 |= item.is_library_tag;
                                                })
                                                .or_insert((
                                                    item.tag,
                                                    item.score,
                                                    1,
                                                    item.is_library_tag,
                                                ));
                                        }
                                    }
                                }
                                let denom = sample.len().max(1) as f32;
                                let mut merged: Vec<TagSuggestion> = accum
                                    .into_values()
                                    .map(|(tag, sum, count, is_library_tag)| {
                                        // Weight both average confidence and coverage across selection.
                                        let avg = sum / (count as f32);
                                        let coverage = (count as f32) / denom;
                                        TagSuggestion {
                                            tag,
                                            score: avg * (0.65 + 0.35 * coverage),
                                            is_library_tag,
                                        }
                                    })
                                    .collect();
                                merged.sort_by(|a, b| {
                                    b.score
                                        .total_cmp(&a.score)
                                        .then_with(|| b.is_library_tag.cmp(&a.is_library_tag))
                                        .then_with(|| a.tag.cmp(&b.tag))
                                });
                                merged.truncate(8);
                                Ok(merged)
                            };
                            let _ = catalog.close().await;
                            engine_for_task.touch();
                            res
                        }),
                        Err(err) => Err(err),
                    }
                };
                if let Ok(mut guard) = result_ref.lock() {
                    *guard = Some(outcome);
                }
            })
        {
            if let Ok(mut guard) = result.lock() {
                *guard = Some(Err(format!("Could not start tag suggestion worker: {err}")));
            }
            done.store(true, Ordering::Release);
        }

        Self {
            catalog_path,
            asset_ids,
            stage,
            cancel,
            done,
            result,
        }
    }

    pub(super) fn poll(&self, ctx: &Context) -> Option<TagSuggestionResult> {
        if !self.done.load(Ordering::Acquire) {
            ctx.request_repaint_after(Duration::from_millis(100));
            return None;
        }
        let suggestions = self
            .result
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .unwrap_or_else(|| Err("Tag suggestion task terminated unexpectedly".to_owned()));
        Some(TagSuggestionResult {
            catalog_path: self.catalog_path.clone(),
            asset_ids: self.asset_ids.clone(),
            suggestions,
            cancelled: self.cancel.load(Ordering::Acquire),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_vocab_disk_cache_round_trips_and_rejects_mismatched_or_corrupt_data() {
        let mut entries = std::collections::HashMap::new();
        entries.insert("portrait".to_owned(), vec![0.6, 0.8]);
        entries.insert("landscape".to_owned(), vec![1.0, 0.0]);

        let encoded = encode_tag_vocab_cache("siglip2-base", &entries);
        let decoded = decode_tag_vocab_cache(&encoded, "siglip2-base").expect("valid cache");
        assert_eq!(decoded, entries);

        // Wrong model ID must be rejected.
        assert!(decode_tag_vocab_cache(&encoded, "other-model").is_none());

        // Truncated or bad magic must be rejected.
        assert!(decode_tag_vocab_cache(&encoded[..8], "siglip2-base").is_none());
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert!(decode_tag_vocab_cache(&bad_magic, "siglip2-base").is_none());
    }
}
