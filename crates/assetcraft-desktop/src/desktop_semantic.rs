use crate::{desktop_audio, desktop_thumbnails, desktop_video};
use assetcraft::{
    AudioPcmProvider, AudioSegment, Catalog, ComputeDeviceInfo, ComputeDevicePreference,
    CoreVisualFrameProvider, DEFAULT_EG2_SOFT_TOKENS, Format, GEMMA4_AUDIO_MAX_SAMPLES,
    LocalSemanticEngine, MAX_EG2_SOFT_TOKENS, PrecomputedTagVector, SemanticDownloadProgress,
    SemanticEngine, SemanticError, SemanticModelProfile, SemanticStats, TagSuggestion, VisualFrame,
    VisualFrameProvider, delete_semantic_audio_addon, delete_semantic_models,
    download_semantic_audio_addon, download_semantic_models, import_semantic_audio_addon_from_dir,
    import_semantic_models_from_dir, is_rich_visual_format, is_visual_embedding_eligible,
    local_file, rgba_to_rgb8_white_bg, select_compute_device, semantic_audio_addon_status,
    semantic_model_status,
};
use craft::egui::Context;
use craft::host::queue::Cancel;
use futures_executor::block_on;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const DESKTOP_SEMANTIC_PREVIEW_EDGE: u32 = 512;
const VIDEO_KEYFRAMES_PER_ASSET: usize = 3;

/// Rich desktop multimodal provider reusing AssetCraft's native preview renderers for
/// SVG, video keyframes (up to 3 spaced keyframes), 3D models, PSD/XCF/RAW, CAD, Lottie,
/// and 16 kHz mono audio decoding.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct DesktopMediaProvider;

impl VisualFrameProvider for DesktopMediaProvider {
    fn supports_format(&self, format: Format) -> bool {
        is_rich_visual_format(format)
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
        match desktop_thumbnails::decode_preview(path, format, &cancel) {
            Ok(preview) => {
                let w = preview.image.width();
                let h = preview.image.height();
                if w == 0 || h == 0 {
                    return Ok(Vec::new());
                }
                let rgba = preview.image.to_rgba8();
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

struct CachedTagVocab {
    catalog_path: PathBuf,
    model_id: String,
    vectors: Vec<PrecomputedTagVector>,
}

/// Shared, lazily loaded `LocalSemanticEngine` (GPU via Burn/wgpu with automatic CPU fallback)
/// reused across background indexing, interactive hybrid search, Find Similar, and zero-shot
/// tag suggestions. Supports automatic RAM/VRAM release after an idle timeout and yields
/// background work whenever an interactive user query is running.
#[derive(Clone, Default)]
pub(super) struct SharedSemanticEngine {
    slot: Arc<Mutex<Option<LoadedSemanticSlot>>>,
    vocab_cache: Arc<Mutex<Option<CachedTagVocab>>>,
    interactive_active: Arc<AtomicBool>,
}

impl SharedSemanticEngine {
    pub(super) fn get_or_load(
        &self,
        profile: SemanticModelProfile,
        eg2_soft_tokens: usize,
        compute: ComputeDevicePreference,
    ) -> Result<Arc<LocalSemanticEngine>, String> {
        if let Ok(mut guard) = self.slot.lock()
            && let Some(slot) = guard.as_mut()
            && slot.profile == profile
            && slot.eg2_soft_tokens == eg2_soft_tokens
            && slot.compute == compute
        {
            slot.last_used = Instant::now();
            return Ok(Arc::clone(&slot.engine));
        }

        let loaded = Arc::new(
            LocalSemanticEngine::open_default(profile, compute)
                .map_err(|err| err.to_string())?
                .with_eg2_max_soft_tokens(eg2_soft_tokens),
        );
        if let Ok(mut guard) = self.slot.lock() {
            if let Some(prev) = guard.take() {
                prev.engine.unload();
            }
            *guard = Some(LoadedSemanticSlot {
                profile,
                eg2_soft_tokens,
                compute,
                engine: Arc::clone(&loaded),
                last_used: Instant::now(),
            });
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

    pub(super) fn is_loaded(&self) -> bool {
        self.slot
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.engine.is_loaded()))
            .unwrap_or(false)
    }

    pub(super) fn unload(&self) {
        if let Ok(mut guard) = self.slot.lock()
            && let Some(slot) = guard.take()
        {
            slot.engine.unload();
        }
        if let Ok(mut guard) = self.vocab_cache.lock() {
            *guard = None;
        }
    }

    pub(super) fn invalidate_vocab_cache(&self) {
        if let Ok(mut guard) = self.vocab_cache.lock() {
            *guard = None;
        }
    }

    pub(super) fn maybe_unload_idle(&self, timeout: Duration) {
        if let Ok(mut guard) = self.slot.lock()
            && let Some(slot) = guard.as_ref()
            && slot.last_used.elapsed() >= timeout
            && let Some(removed) = guard.take()
        {
            removed.engine.unload();
        }
    }

    pub(super) fn set_interactive_active(&self, active: bool) {
        self.interactive_active.store(active, Ordering::Relaxed);
    }

    pub(super) fn is_interactive_active(&self) -> bool {
        self.interactive_active.load(Ordering::Relaxed)
    }

    pub(super) async fn get_or_build_vocab(
        &self,
        catalog_path: &PathBuf,
        catalog: &mut Catalog,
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
        let vectors = catalog
            .precompute_tag_vocabulary(engine, true)
            .await
            .map_err(|err| err.to_string())?;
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
    pub(super) pending_action: Option<PendingSemanticAction>,
    pub(super) library: Option<(PathBuf, String)>,
    stats: Arc<Mutex<DialogLibraryStats>>,
    stats_loading: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<SemanticDownloadSnapshot>>,
    started: bool,
    audio_addon_download: bool,
    pub(super) status_note: Option<String>,
}

impl SemanticModelDialog {
    pub(super) fn new(
        selected_profile: SemanticModelProfile,
        pending_action: Option<PendingSemanticAction>,
        library: Option<(PathBuf, String)>,
    ) -> Self {
        let dialog = Self {
            selected_profile,
            pending_action,
            library,
            stats: Arc::new(Mutex::new(None)),
            stats_loading: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            state: Arc::new(Mutex::new(SemanticDownloadSnapshot::default())),
            started: false,
            audio_addon_download: false,
            status_note: None,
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
        self.stats_loading.store(true, Ordering::Relaxed);
        let stats_slot = Arc::clone(&self.stats);
        let loading = Arc::clone(&self.stats_loading);
        let _ = std::thread::Builder::new()
            .name("assetcraft-semantic-stats".to_owned())
            .spawn(move || {
                let res = block_on(async move {
                    let mut catalog = Catalog::open(&path).await.map_err(|e| e.to_string())?;
                    let s = catalog
                        .semantic_stats_with_capabilities(profile.model_id(), true, audio_enabled)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = catalog.close().await;
                    s
                });
                if let Ok(mut guard) = stats_slot.lock() {
                    *guard = Some((profile, res));
                }
                loading.store(false, Ordering::Relaxed);
            });
    }

    pub(super) fn library_stats_for_selected(
        &self,
        ctx: &Context,
    ) -> Option<Result<SemanticStats, String>> {
        if self.stats_loading.load(Ordering::Relaxed) {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        self.stats
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .filter(|(p, _)| *p == self.selected_profile)
            .map(|(_, res)| res)
    }

    pub(super) fn is_downloading(&self) -> bool {
        self.started && !self.snapshot().done
    }

    pub(super) fn is_audio_addon_download(&self) -> bool {
        self.audio_addon_download
    }

    pub(super) fn finish_audio_addon_download(&mut self, note: Option<String>) {
        self.started = false;
        self.audio_addon_download = false;
        if let Ok(mut guard) = self.state.lock() {
            *guard = SemanticDownloadSnapshot::default();
        }
        if let Some(msg) = note {
            self.status_note = Some(msg);
        }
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
        self.status_note = None;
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
        let _ = std::thread::Builder::new()
            .name("assetcraft-semantic-download".to_owned())
            .spawn(move || {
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
            });
    }

    pub(super) fn start_audio_addon_download(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.audio_addon_download = true;
        self.status_note = None;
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
        let _ = std::thread::Builder::new()
            .name("assetcraft-semantic-audio-download".to_owned())
            .spawn(move || {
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
            });
    }

    pub(super) fn import_offline_dir(&mut self, dir: &std::path::Path) -> Result<(), String> {
        import_semantic_models_from_dir(self.selected_profile, dir)
            .map_err(|err| err.to_string())?;
        let mut note = format!(
            "Imported {} models from {}",
            self.selected_profile.display_name(),
            dir.display()
        );
        if self.selected_profile == SemanticModelProfile::MaxEmbeddingGemma2
            && dir.join("audio_encoder_fp16.onnx").is_file()
            && import_semantic_audio_addon_from_dir(dir).is_ok()
        {
            note.push_str(" (including audio encoder add-on)");
        }
        self.status_note = Some(note);
        Ok(())
    }

    pub(super) fn delete_selected_cache(
        &mut self,
        shared_engine: &SharedSemanticEngine,
    ) -> Result<(), String> {
        shared_engine.unload();
        delete_semantic_models(self.selected_profile)
            .map(|_| {
                self.status_note = Some(format!(
                    "Removed cached {} models",
                    self.selected_profile.display_name()
                ));
            })
            .map_err(|err| err.to_string())
    }

    pub(super) fn delete_audio_addon(
        &mut self,
        shared_engine: &SharedSemanticEngine,
    ) -> Result<(), String> {
        shared_engine.unload();
        delete_semantic_audio_addon()
            .map(|_| {
                self.status_note = Some("Removed EmbeddingGemma 2 audio encoder add-on".to_owned());
            })
            .map_err(|err| err.to_string())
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
    pub(super) asset_ids: Vec<Uuid>,
    pub(super) suggestions: TagSuggestOutcome,
}

pub(super) struct OnDemandTagSuggestJob {
    pub(super) asset_ids: Vec<Uuid>,
    done: Arc<AtomicBool>,
    result: Arc<Mutex<Option<TagSuggestOutcome>>>,
}

const MAX_BATCH_SUGGEST_ASSETS: usize = 24;

impl OnDemandTagSuggestJob {
    pub(super) fn start(
        path: PathBuf,
        asset_ids: Vec<Uuid>,
        profile: SemanticModelProfile,
        eg2_soft_tokens: usize,
        compute: ComputeDevicePreference,
        shared_engine: SharedSemanticEngine,
    ) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let w_done = Arc::clone(&done);
        let w_result = Arc::clone(&result);
        let targets = asset_ids.clone();

        let _ = std::thread::Builder::new()
            .name("assetcraft-suggest-tags".to_owned())
            .spawn(move || {
                shared_engine.set_interactive_active(true);
                let engine_for_task = shared_engine.clone();
                let outcome = match shared_engine.get_or_load(profile, eg2_soft_tokens, compute) {
                    Ok(engine) => block_on(async move {
                        let mut catalog = Catalog::open(&path).await.map_err(|e| e.to_string())?;
                        let vocab = engine_for_task
                            .get_or_build_vocab(&path, &mut catalog, engine.as_ref())
                            .await?;
                        let sample: Vec<Uuid> = targets
                            .iter()
                            .copied()
                            .take(MAX_BATCH_SUGGEST_ASSETS)
                            .collect();
                        let res = if sample.len() == 1 {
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
                            for id in &sample {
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
                };
                shared_engine.set_interactive_active(false);
                if let Ok(mut guard) = w_result.lock() {
                    *guard = Some(outcome);
                }
                w_done.store(true, Ordering::Relaxed);
            });

        Self {
            asset_ids,
            done,
            result,
        }
    }

    pub(super) fn poll(&self, ctx: &Context) -> Option<TagSuggestionResult> {
        if !self.done.load(Ordering::Relaxed) {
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
            asset_ids: self.asset_ids.clone(),
            suggestions,
        })
    }
}
