use assetcraft::{
    Catalog, DEFAULT_EG2_SOFT_TOKENS, MAX_EG2_SOFT_TOKENS, PrecomputedTagVector,
    RtenSemanticEngine, SemanticDownloadProgress, SemanticEngine, SemanticError,
    SemanticModelProfile, TagSuggestion, delete_semantic_models, download_semantic_models,
    import_semantic_models_from_dir, semantic_model_status,
};
use craft::egui::Context;
use futures_executor::block_on;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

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
    engine: Arc<RtenSemanticEngine>,
    last_used: Instant,
}

struct CachedTagVocab {
    catalog_path: PathBuf,
    model_id: String,
    vectors: Vec<PrecomputedTagVector>,
}

/// Shared, lazily loaded `RtenSemanticEngine` reused across background indexing,
/// interactive hybrid search, Find Similar, and zero-shot tag suggestions.
/// Supports automatic RAM release after an idle timeout and yields background work
/// whenever an interactive user query is running.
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
    ) -> Result<Arc<RtenSemanticEngine>, String> {
        if let Ok(mut guard) = self.slot.lock()
            && let Some(slot) = guard.as_mut()
            && slot.profile == profile
            && slot.eg2_soft_tokens == eg2_soft_tokens
        {
            slot.last_used = Instant::now();
            return Ok(Arc::clone(&slot.engine));
        }

        let loaded = Arc::new(
            RtenSemanticEngine::open_default(profile)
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
                engine: Arc::clone(&loaded),
                last_used: Instant::now(),
            });
        }
        Ok(loaded)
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

    pub(super) fn get_or_build_vocab(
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
        let vectors = block_on(catalog.precompute_tag_vocabulary(engine, true))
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
        asset_id: Uuid,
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

pub(super) struct SemanticModelDialog {
    pub(super) selected_profile: SemanticModelProfile,
    pub(super) pending_action: Option<PendingSemanticAction>,
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<SemanticDownloadSnapshot>>,
    started: bool,
    pub(super) status_note: Option<String>,
}

impl SemanticModelDialog {
    pub(super) fn new(
        selected_profile: SemanticModelProfile,
        pending_action: Option<PendingSemanticAction>,
    ) -> Self {
        Self {
            selected_profile,
            pending_action,
            cancel: Arc::new(AtomicBool::new(false)),
            state: Arc::new(Mutex::new(SemanticDownloadSnapshot::default())),
            started: false,
            status_note: None,
        }
    }

    pub(super) fn is_downloading(&self) -> bool {
        self.started && !self.snapshot().done
    }

    pub(super) fn snapshot(&self) -> SemanticDownloadSnapshot {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub(super) fn start_download(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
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

    pub(super) fn import_offline_dir(&mut self, dir: &std::path::Path) -> Result<(), String> {
        import_semantic_models_from_dir(self.selected_profile, dir)
            .map(|_| {
                self.status_note = Some(format!(
                    "Imported {} models from {}",
                    self.selected_profile.display_name(),
                    dir.display()
                ));
            })
            .map_err(|err| err.to_string())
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
    pub(super) asset_id: Uuid,
    pub(super) suggestions: TagSuggestOutcome,
}

pub(super) struct OnDemandTagSuggestJob {
    pub(super) asset_id: Uuid,
    done: Arc<AtomicBool>,
    result: Arc<Mutex<Option<TagSuggestOutcome>>>,
}

impl OnDemandTagSuggestJob {
    pub(super) fn start(
        path: PathBuf,
        asset_id: Uuid,
        profile: SemanticModelProfile,
        eg2_soft_tokens: usize,
        shared_engine: SharedSemanticEngine,
    ) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let w_done = Arc::clone(&done);
        let w_result = Arc::clone(&result);

        let _ = std::thread::Builder::new()
            .name("assetcraft-suggest-tags".to_owned())
            .spawn(move || {
                shared_engine.set_interactive_active(true);
                let engine_for_task = shared_engine.clone();
                let outcome = match shared_engine.get_or_load(profile, eg2_soft_tokens) {
                    Ok(engine) => block_on(async move {
                        let mut catalog = Catalog::open(&path).await.map_err(|e| e.to_string())?;
                        let _ = catalog
                            .embed_asset(asset_id, engine.as_ref())
                            .await
                            .map_err(|e| e.to_string())?;
                        let vocab = engine_for_task.get_or_build_vocab(
                            &path,
                            &mut catalog,
                            engine.as_ref(),
                        )?;
                        let res = catalog
                            .suggest_tags_with_vocab(
                                asset_id,
                                engine.model_id(),
                                &vocab,
                                engine.min_similarity_threshold(),
                                8,
                            )
                            .await
                            .map_err(|e| e.to_string());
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
            asset_id,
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
            asset_id: self.asset_id,
            suggestions,
        })
    }
}
