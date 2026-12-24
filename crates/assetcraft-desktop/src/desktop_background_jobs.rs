use super::Tone;
use super::desktop_ocr::SharedOcrEngine;
use super::desktop_semantic::{DesktopMediaProvider, SemanticPerfProfile, SharedSemanticEngine};
use assetcraft::{
    Catalog, ComputeDevicePreference, DEFAULT_BACKGROUND_PDF_MAX_PAGES, OcrBatchReport,
    SemanticEngine, SemanticModelProfile, ocrs_model_status, semantic_audio_addon_status,
    semantic_model_status,
};
use craft::egui::Context;
use futures_executor::block_on;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone, Copy)]
struct SemanticJobConfig {
    profile: SemanticModelProfile,
    perf: SemanticPerfProfile,
    compute: ComputeDevicePreference,
}

#[derive(Clone, Copy)]
struct LiveSemanticRuntime {
    perf: SemanticPerfProfile,
    compute: ComputeDevicePreference,
}

enum BatchProgress {
    Assets(usize),
    Ocr(OcrBatchReport),
}

/// Unified enum of resumable, incremental per-library background tasks.
/// Future phases (semantic embeddings, VLM captioning) simply add a variant here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IncrementalTask {
    Reconcile,
    IndexMetadata,
    Ocr,
    SemanticEmbeddings,
    TagVocabulary,
}

impl IncrementalTask {
    pub(super) fn title(self, library_name: &str) -> String {
        match self {
            Self::Reconcile => format!("Checking changes in {library_name}"),
            Self::IndexMetadata => format!("Indexing {library_name}"),
            Self::Ocr => format!("OCR {library_name}"),
            Self::SemanticEmbeddings => format!("Semantic AI {library_name}"),
            Self::TagVocabulary => format!("Tag vocabulary {library_name}"),
        }
    }

    pub(super) fn report_title(self, library_name: &str) -> String {
        match self {
            Self::Reconcile => format!("Check {library_name}"),
            Self::IndexMetadata => format!("Index {library_name}"),
            Self::Ocr => format!("OCR {library_name}"),
            Self::SemanticEmbeddings => format!("Semantic AI {library_name}"),
            Self::TagVocabulary => format!("Tag vocabulary {library_name}"),
        }
    }

    fn unit_label(self) -> &'static str {
        match self {
            Self::TagVocabulary => "tags",
            _ => "assets",
        }
    }

    fn is_ai_task(self) -> bool {
        matches!(
            self,
            Self::Ocr | Self::SemanticEmbeddings | Self::TagVocabulary
        )
    }

    fn is_semantic_task(self) -> bool {
        matches!(self, Self::SemanticEmbeddings | Self::TagVocabulary)
    }

    fn batch_size(self) -> usize {
        match self {
            Self::Reconcile => 1,
            Self::IndexMetadata => 8,
            // Process 1 asset per batch with gentle pacing so background AI stays responsive.
            Self::Ocr | Self::SemanticEmbeddings => 1,
            Self::TagVocabulary => 16,
        }
    }

    fn inter_batch_pause(self, semantic_perf: SemanticPerfProfile) -> Duration {
        match self {
            Self::Reconcile => Duration::ZERO,
            Self::IndexMetadata => Duration::from_millis(20),
            Self::Ocr => Duration::from_millis(250),
            Self::SemanticEmbeddings | Self::TagVocabulary => semantic_perf.inter_batch_pause(),
        }
    }

    async fn reset(
        self,
        catalog: &mut Catalog,
        semantic_profile: SemanticModelProfile,
    ) -> Result<(), assetcraft::Error> {
        match self {
            Self::Reconcile | Self::TagVocabulary => Ok(()),
            Self::IndexMetadata => catalog.reset_index().await,
            Self::Ocr => catalog.reset_ocr().await,
            Self::SemanticEmbeddings => {
                catalog
                    .reset_semantic(Some(semantic_profile.model_id()))
                    .await
            }
        }
    }

    async fn pending_count(
        self,
        catalog: &mut Catalog,
        semantic_profile: SemanticModelProfile,
    ) -> Result<u64, assetcraft::Error> {
        match self {
            Self::Reconcile | Self::TagVocabulary => Ok(0),
            Self::IndexMetadata => catalog.unindexed_count().await,
            Self::Ocr => catalog.ocr_pending_count().await,
            Self::SemanticEmbeddings => {
                let audio_enabled = semantic_profile == SemanticModelProfile::MaxEmbeddingGemma2
                    && semantic_audio_addon_status().installed;
                catalog
                    .semantic_pending_count_with_capabilities(
                        semantic_profile.model_id(),
                        true,
                        audio_enabled,
                    )
                    .await
            }
        }
    }

    async fn run_batch(
        self,
        catalog: &mut Catalog,
        limit: usize,
        ocr_engine: &SharedOcrEngine,
        semantic_engine: &SharedSemanticEngine,
        semantic: SemanticJobConfig,
        skip_ids: &mut HashSet<Uuid>,
    ) -> Result<BatchProgress, assetcraft::Error> {
        match self {
            Self::Reconcile | Self::TagVocabulary => Ok(BatchProgress::Assets(0)),
            Self::IndexMetadata => catalog
                .index_unindexed_skipping(limit, skip_ids)
                .await
                .map(BatchProgress::Assets),
            Self::Ocr => {
                let engine = ocr_engine
                    .get_or_load()
                    .map_err(|msg| assetcraft::Error::Io(std::io::Error::other(msg)))?;
                catalog
                    .ocr_unindexed_report(
                        engine.as_ref(),
                        limit,
                        DEFAULT_BACKGROUND_PDF_MAX_PAGES,
                        skip_ids,
                    )
                    .await
                    .map(BatchProgress::Ocr)
            }
            Self::SemanticEmbeddings => {
                let engine = semantic_engine
                    .get_or_load(
                        semantic.profile,
                        semantic.perf.eg2_soft_tokens(),
                        semantic.compute,
                    )
                    .map_err(|msg| assetcraft::Error::Io(std::io::Error::other(msg)))?;
                let effective_limit = limit.max(engine.preferred_visual_batch_size());
                let processed = catalog
                    .embed_unindexed_with_providers_skipping(
                        engine.as_ref(),
                        &DesktopMediaProvider,
                        &DesktopMediaProvider,
                        effective_limit,
                        skip_ids,
                    )
                    .await?;
                semantic_engine.touch();
                Ok(BatchProgress::Assets(processed))
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct QueuedBackgroundJob {
    pub(super) id: u64,
    pub(super) path: PathBuf,
    pub(super) library_name: String,
    pub(super) task: IncrementalTask,
    pub(super) force_reset: bool,
    pub(super) semantic_profile: Option<SemanticModelProfile>,
}

#[derive(Clone)]
pub(super) struct PausedBackgroundJob {
    pub(super) id: u64,
    pub(super) path: PathBuf,
    pub(super) library_name: String,
    pub(super) task: IncrementalTask,
    pub(super) processed: u64,
    pub(super) remaining: u64,
}

impl PausedBackgroundJob {
    pub(super) fn title(&self) -> String {
        self.task.report_title(&self.library_name)
    }

    pub(super) fn status_label(&self) -> String {
        format!(
            "Paused after {} {} ({} remaining)",
            self.processed,
            self.task.unit_label(),
            self.remaining
        )
    }
}

pub(super) struct RunningBackgroundJob {
    pub(super) id: u64,
    pub(super) path: PathBuf,
    pub(super) library_name: String,
    pub(super) task: IncrementalTask,
    semantic_profile: Option<SemanticModelProfile>,
    suppressed: bool,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    total: Arc<AtomicU64>,
    processed: Arc<AtomicU64>,
    remaining: Arc<AtomicU64>,
    reconcile_found_stale: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    ocr_skips: Arc<Mutex<OcrBatchReport>>,
}

impl RunningBackgroundJob {
    fn start(
        job: QueuedBackgroundJob,
        ocr_engine: SharedOcrEngine,
        semantic_engine: SharedSemanticEngine,
        semantic_profile: SemanticModelProfile,
        live_runtime: Arc<Mutex<LiveSemanticRuntime>>,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let total = Arc::new(AtomicU64::new(0));
        let processed = Arc::new(AtomicU64::new(0));
        let remaining = Arc::new(AtomicU64::new(0));
        let reconcile_found_stale = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        let ocr_skips = Arc::new(Mutex::new(OcrBatchReport::default()));

        let w_cancel = cancel.clone();
        let w_done = done.clone();
        let w_total = total.clone();
        let w_processed = processed.clone();
        let w_remaining = remaining.clone();
        let w_stale = reconcile_found_stale.clone();
        let w_error = error.clone();
        let w_ocr_skips = Arc::clone(&ocr_skips);
        let path = job.path.clone();
        let task = job.task;
        let force_reset = job.force_reset;
        let effective_profile = job.semantic_profile.unwrap_or(semantic_profile);

        if let Err(err) = std::thread::Builder::new()
            .name("assetcraft-bg-job".to_owned())
            .spawn(move || {
                struct WorkerDoneGuard {
                    done: Arc<AtomicBool>,
                    error: Arc<Mutex<Option<String>>>,
                    completed: bool,
                }
                impl Drop for WorkerDoneGuard {
                    fn drop(&mut self) {
                        if !self.completed
                            && let Ok(mut guard) = self.error.lock()
                            && guard.is_none()
                        {
                            *guard = Some("Background worker terminated unexpectedly".to_owned());
                        }
                        self.done.store(true, Ordering::Release);
                    }
                }
                let mut finish_guard = WorkerDoneGuard {
                    done: w_done,
                    error: Arc::clone(&w_error),
                    completed: false,
                };
                let read_runtime = || {
                    live_runtime
                        .lock()
                        .map(|g| *g)
                        .unwrap_or(LiveSemanticRuntime {
                            perf: SemanticPerfProfile::Balanced,
                            compute: ComputeDevicePreference::Auto,
                        })
                };
                block_on(async move {
                    if task == IncrementalTask::Ocr && !ocrs_model_status().installed {
                        return;
                    }
                    let initial_runtime = read_runtime();
                    if task.is_semantic_task()
                        && (initial_runtime.perf == SemanticPerfProfile::Off
                            || !semantic_model_status(effective_profile).installed)
                    {
                        return;
                    }
                    let mut catalog = match Catalog::open(&path).await {
                        Ok(catalog) => catalog,
                        Err(err) => {
                            if let Ok(mut guard) = w_error.lock() {
                                *guard = Some(err.to_string());
                            }
                            return;
                        }
                    };
                    if task == IncrementalTask::TagVocabulary {
                        let library_tags = match catalog.library_tag_names().await {
                            Ok(tags) => tags,
                            Err(err) => {
                                if let Ok(mut guard) = w_error.lock() {
                                    *guard = Some(err.to_string());
                                }
                                let _ = catalog.close().await;
                                return;
                            }
                        };
                        let _ = catalog.close().await;
                        let missing =
                            semantic_engine.missing_vocab_tags(effective_profile, &library_tags);
                        let initial = missing.len() as u64;
                        w_total.store(initial, Ordering::Relaxed);
                        w_remaining.store(initial, Ordering::Relaxed);
                        if initial == 0 {
                            return;
                        }
                        let batch = task.batch_size();
                        for chunk in missing.chunks(batch) {
                            while semantic_engine.is_interactive_active()
                                && !w_cancel.load(Ordering::Relaxed)
                            {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            if w_cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            let runtime = read_runtime();
                            if runtime.perf == SemanticPerfProfile::Off {
                                break;
                            }
                            match semantic_engine.embed_vocab_batch(
                                effective_profile,
                                runtime.perf.eg2_soft_tokens(),
                                runtime.compute,
                                chunk,
                            ) {
                                Ok(done) => {
                                    let done = done as u64;
                                    let prev_done =
                                        w_processed.fetch_add(done, Ordering::Relaxed) + done;
                                    w_remaining.store(
                                        initial.saturating_sub(prev_done),
                                        Ordering::Relaxed,
                                    );
                                }
                                Err(err) => {
                                    if let Ok(mut guard) = w_error.lock() {
                                        *guard = Some(err);
                                    }
                                    break;
                                }
                            }
                            let pause = task.inter_batch_pause(runtime.perf);
                            if !pause.is_zero() && !w_cancel.load(Ordering::Relaxed) {
                                std::thread::sleep(pause);
                            }
                        }
                        return;
                    }
                    if task == IncrementalTask::Reconcile {
                        match catalog.reconcile_library().await {
                            Ok(report) => {
                                if report.stale_metadata > 0
                                    || report.stale_ocr > 0
                                    || report.stale_semantic > 0
                                {
                                    w_stale.store(true, Ordering::Relaxed);
                                }
                            }
                            Err(err) => {
                                if let Ok(mut guard) = w_error.lock() {
                                    *guard = Some(err.to_string());
                                }
                            }
                        }
                        let _ = catalog.close().await;
                        return;
                    }
                    if force_reset
                        && let Err(err) = task.reset(&mut catalog, effective_profile).await
                    {
                        if let Ok(mut guard) = w_error.lock() {
                            *guard = Some(err.to_string());
                        }
                        let _ = catalog.close().await;
                        return;
                    }
                    let initial = match task.pending_count(&mut catalog, effective_profile).await {
                        Ok(count) => count,
                        Err(err) => {
                            if let Ok(mut guard) = w_error.lock() {
                                *guard = Some(err.to_string());
                            }
                            let _ = catalog.close().await;
                            return;
                        }
                    };
                    w_total.store(initial, Ordering::Relaxed);
                    w_remaining.store(initial, Ordering::Relaxed);
                    if initial > 0 {
                        let batch = task.batch_size();
                        let mut skip_ids: HashSet<Uuid> = HashSet::new();
                        while !w_cancel.load(Ordering::Relaxed) {
                            // Yield immediately whenever an interactive user query is running.
                            while task.is_ai_task()
                                && semantic_engine.is_interactive_active()
                                && !w_cancel.load(Ordering::Relaxed)
                            {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            if w_cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            let runtime = read_runtime();
                            if task == IncrementalTask::SemanticEmbeddings
                                && runtime.perf == SemanticPerfProfile::Off
                            {
                                break;
                            }
                            let pause = task.inter_batch_pause(runtime.perf);
                            let count = match task
                                .run_batch(
                                    &mut catalog,
                                    batch,
                                    &ocr_engine,
                                    &semantic_engine,
                                    SemanticJobConfig {
                                        profile: effective_profile,
                                        perf: runtime.perf,
                                        compute: runtime.compute,
                                    },
                                    &mut skip_ids,
                                )
                                .await
                            {
                                Ok(BatchProgress::Assets(count)) => count,
                                Ok(BatchProgress::Ocr(batch)) => {
                                    if batch.skipped != 0
                                        && let Ok(mut skips) = w_ocr_skips.lock()
                                    {
                                        skips.skipped += batch.skipped;
                                        if skips.first_skip.is_none() {
                                            skips.first_skip = batch.first_skip;
                                        }
                                    }
                                    batch.processed
                                }
                                Err(err) => {
                                    if let Ok(mut guard) = w_error.lock() {
                                        *guard = Some(err.to_string());
                                    }
                                    break;
                                }
                            };
                            if count == 0 {
                                break;
                            }
                            w_processed.fetch_add(count as u64, Ordering::Relaxed);
                            let left =
                                match task.pending_count(&mut catalog, effective_profile).await {
                                    Ok(left) => left,
                                    Err(err) => {
                                        if let Ok(mut guard) = w_error.lock() {
                                            *guard = Some(err.to_string());
                                        }
                                        break;
                                    }
                                };
                            w_remaining.store(left, Ordering::Relaxed);
                            if left == 0 {
                                break;
                            }
                            if !pause.is_zero() {
                                std::thread::sleep(pause);
                            }
                        }
                    }
                    let _ = catalog.close().await;
                });
                finish_guard.completed = true;
            })
        {
            if let Ok(mut guard) = error.lock() {
                *guard = Some(format!("Could not start background worker: {err}"));
            }
            done.store(true, Ordering::Release);
        }

        Self {
            id: job.id,
            path: job.path,
            library_name: job.library_name,
            task: job.task,
            semantic_profile: job.task.is_semantic_task().then_some(effective_profile),
            suppressed: false,
            cancel,
            done,
            total,
            processed,
            remaining,
            reconcile_found_stale,
            error,
            ocr_skips,
        }
    }

    pub(super) fn pause(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub(super) fn is_pausing(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(super) fn is_visible(&self) -> bool {
        !self.suppressed
            && !self.done.load(Ordering::Acquire)
            && self.total.load(Ordering::Relaxed) > 0
    }

    pub(super) fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub(super) fn title(&self) -> String {
        self.task.title(&self.library_name)
    }

    pub(super) fn progress_label(&self) -> String {
        let processed = self.processed.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let remaining = self.remaining.load(Ordering::Relaxed);
        if self.is_pausing() {
            format!("Pausing… ({processed} / {total})")
        } else {
            format!(
                "{processed} / {total} {} ({remaining} remaining)",
                self.task.unit_label()
            )
        }
    }
}

pub(super) struct BackgroundJobCompletion {
    pub(super) title: String,
    pub(super) tone: Tone,
    pub(super) summary: String,
    pub(super) details: Vec<String>,
}

const MAX_PARALLEL_JOBS: usize = 3;
const MAX_PARALLEL_AI_JOBS: usize = 1;

/// Central orchestrator for all incremental, resumable per-library background jobs.
/// Runs jobs for different libraries in parallel (up to `MAX_PARALLEL_JOBS`, with a shared
/// AI budget of `MAX_PARALLEL_AI_JOBS` across OCR and SemanticEmbeddings so CPU/RAM stay
/// bounded) while strictly serializing jobs targeting the same SQLite catalog.
pub(super) struct BackgroundJobManager {
    next_id: u64,
    active: Vec<RunningBackgroundJob>,
    queued: VecDeque<QueuedBackgroundJob>,
    paused: Vec<PausedBackgroundJob>,
    ocr_engine: SharedOcrEngine,
    semantic_engine: SharedSemanticEngine,
    semantic_profile: SemanticModelProfile,
    semantic_perf: SemanticPerfProfile,
    semantic_compute: ComputeDevicePreference,
    ai_disabled: bool,
    live_semantic_runtime: Arc<Mutex<LiveSemanticRuntime>>,
}

impl Default for BackgroundJobManager {
    fn default() -> Self {
        Self {
            next_id: 0,
            active: Vec::new(),
            queued: VecDeque::new(),
            paused: Vec::new(),
            ocr_engine: SharedOcrEngine::default(),
            semantic_engine: SharedSemanticEngine::default(),
            semantic_profile: SemanticModelProfile::CompactSiglip2,
            semantic_perf: SemanticPerfProfile::Balanced,
            semantic_compute: ComputeDevicePreference::Auto,
            ai_disabled: false,
            live_semantic_runtime: Arc::new(Mutex::new(LiveSemanticRuntime {
                perf: SemanticPerfProfile::Balanced,
                compute: ComputeDevicePreference::Auto,
            })),
        }
    }
}

impl BackgroundJobManager {
    pub(super) fn shared_ocr_engine(&self) -> SharedOcrEngine {
        self.ocr_engine.clone()
    }

    pub(super) fn shared_semantic_engine(&self) -> SharedSemanticEngine {
        self.semantic_engine.clone()
    }

    pub(super) fn set_ai_disabled(&mut self, disabled: bool) {
        self.ai_disabled = disabled;
        if disabled {
            for job in &mut self.active {
                if job.task.is_ai_task() {
                    job.suppressed = true;
                    job.pause();
                }
            }
            self.queued.retain(|job| !job.task.is_ai_task());
            self.paused.retain(|job| !job.task.is_ai_task());
            self.semantic_engine.unload();
            self.ocr_engine.clear();
        }
    }

    pub(super) fn set_semantic_config(
        &mut self,
        profile: SemanticModelProfile,
        perf: SemanticPerfProfile,
        compute: ComputeDevicePreference,
    ) {
        let changed = self.semantic_profile != profile
            || self.semantic_perf != perf
            || self.semantic_compute != compute;
        self.semantic_profile = profile;
        self.semantic_perf = perf;
        self.semantic_compute = compute;
        if let Ok(mut guard) = self.live_semantic_runtime.lock() {
            guard.perf = perf;
            guard.compute = compute;
        }
        if perf == SemanticPerfProfile::Off {
            for job in &self.active {
                if job.task.is_semantic_task() {
                    job.pause();
                }
            }
            self.queued.retain(|job| !job.task.is_semantic_task());
            self.semantic_engine.unload();
        } else if changed {
            self.semantic_engine.unload();
        }
    }

    fn ai_busy(&self) -> bool {
        self.active
            .iter()
            .filter(|job| job.task.is_ai_task() && !job.is_done())
            .count()
            >= MAX_PARALLEL_AI_JOBS
    }

    fn semantic_running(&self) -> bool {
        self.active
            .iter()
            .any(|job| job.task.is_semantic_task() && !job.is_done())
    }

    fn can_start(
        &self,
        job: &QueuedBackgroundJob,
        external_busy: Option<&std::path::Path>,
    ) -> bool {
        if self.active.len() >= MAX_PARALLEL_JOBS || self.catalog_busy(&job.path, external_busy) {
            return false;
        }
        if job.task.is_ai_task() && self.ai_busy() {
            return false;
        }
        true
    }
    fn catalog_busy(
        &self,
        path: &std::path::Path,
        external_busy: Option<&std::path::Path>,
    ) -> bool {
        external_busy == Some(path)
            || self
                .active
                .iter()
                .any(|job| job.path == path && !job.is_done())
    }

    pub(super) fn enqueue(
        &mut self,
        path: PathBuf,
        library_name: String,
        task: IncrementalTask,
        force_reset: bool,
    ) {
        let pinned_profile = task.is_semantic_task().then_some(self.semantic_profile);
        self.enqueue_with_profile(path, library_name, task, force_reset, pinned_profile);
    }

    pub(super) fn enqueue_tag_vocabulary(&mut self, path: PathBuf, library_name: String) {
        if !self.ai_disabled
            && self.semantic_perf != SemanticPerfProfile::Off
            && semantic_model_status(self.semantic_profile).installed
        {
            self.enqueue_auto(path, library_name, IncrementalTask::TagVocabulary);
        }
    }

    fn enqueue_auto(&mut self, path: PathBuf, library_name: String, task: IncrementalTask) {
        // Automatic semantic jobs leave `semantic_profile` unpinned (`None`) so they start
        // against whichever profile is active when they actually reach the head of the queue.
        self.enqueue_with_profile(path, library_name, task, false, None);
    }

    fn enqueue_with_profile(
        &mut self,
        path: PathBuf,
        library_name: String,
        task: IncrementalTask,
        force_reset: bool,
        pinned_profile: Option<SemanticModelProfile>,
    ) {
        if self.ai_disabled && task.is_ai_task() {
            return;
        }
        let effective_profile = if task.is_semantic_task() {
            Some(pinned_profile.unwrap_or(self.semantic_profile))
        } else {
            None
        };

        // Remove any stale paused entry for the same (library, task).
        self.paused
            .retain(|job| !(job.path == path && job.task == task));

        // Skip if already active or queued for the same (library, task, effective_profile) unless force_reset.
        if !force_reset
            && (self.active.iter().any(|job| {
                job.path == path
                    && job.task == task
                    && !job.suppressed
                    && !job.is_done()
                    && job.semantic_profile == effective_profile
            }) || self.queued.iter().any(|job| {
                let queued_profile = if job.task.is_semantic_task() {
                    Some(job.semantic_profile.unwrap_or(self.semantic_profile))
                } else {
                    None
                };
                job.path == path && job.task == task && queued_profile == effective_profile
            }))
        {
            return;
        }
        if force_reset {
            for job in &self.active {
                if job.path == path && job.task == task {
                    job.pause();
                }
            }
            self.queued
                .retain(|job| !(job.path == path && job.task == task));
        } else if task.is_semantic_task() {
            // A request for a different semantic profile supersedes any in-flight/queued job
            // for the previous profile on the same library.
            for job in &mut self.active {
                if job.path == path && job.task == task && job.semantic_profile != effective_profile
                {
                    job.suppressed = true;
                    job.pause();
                }
            }
            self.queued.retain(|job| {
                let queued_profile = job.semantic_profile.unwrap_or(self.semantic_profile);
                !(job.path == path && job.task == task && Some(queued_profile) != effective_profile)
            });
        }

        self.next_id = self.next_id.wrapping_add(1);
        let job = QueuedBackgroundJob {
            id: self.next_id,
            path,
            library_name,
            task,
            force_reset,
            semantic_profile: pinned_profile,
        };
        // Always queue and let `poll()` start eligible jobs through the single
        // `external_busy_catalog` check.
        self.queued.push_back(job);
    }

    pub(super) fn enqueue_library_defaults(
        &mut self,
        path: PathBuf,
        library_name: String,
        auto_ocr: bool,
    ) {
        self.enqueue_auto(
            path.clone(),
            library_name.clone(),
            IncrementalTask::Reconcile,
        );
        self.enqueue_auto(
            path.clone(),
            library_name.clone(),
            IncrementalTask::IndexMetadata,
        );
        if !self.ai_disabled && auto_ocr && ocrs_model_status().installed {
            self.enqueue_auto(path.clone(), library_name.clone(), IncrementalTask::Ocr);
        }
        if !self.ai_disabled
            && self.semantic_perf != SemanticPerfProfile::Off
            && semantic_model_status(self.semantic_profile).installed
        {
            self.enqueue_auto(
                path.clone(),
                library_name.clone(),
                IncrementalTask::SemanticEmbeddings,
            );
            self.enqueue_auto(path, library_name, IncrementalTask::TagVocabulary);
        }
    }

    pub(super) fn active_jobs(&self) -> Vec<&RunningBackgroundJob> {
        self.active.iter().filter(|job| job.is_visible()).collect()
    }

    pub(super) fn active_count(&self) -> usize {
        self.active.iter().filter(|job| job.is_visible()).count()
    }

    pub(super) fn is_active(&self) -> bool {
        self.active_count() > 0
    }

    pub(super) fn active_semantic_progress(&self) -> Option<(u64, u64)> {
        self.active.iter().find_map(|job| {
            if job.task == IncrementalTask::SemanticEmbeddings && job.is_visible() {
                Some((
                    job.processed.load(Ordering::Relaxed),
                    job.total.load(Ordering::Relaxed),
                ))
            } else {
                None
            }
        })
    }

    pub(super) fn queued(&self) -> &VecDeque<QueuedBackgroundJob> {
        &self.queued
    }

    pub(super) fn paused(&self) -> &[PausedBackgroundJob] {
        &self.paused
    }

    pub(super) fn pause_job(&mut self, id: u64) {
        if let Some(job) = self.active.iter().find(|job| job.id == id) {
            job.pause();
        }
    }

    pub(super) fn cancel_queued(&mut self, id: u64) {
        self.queued.retain(|job| job.id != id);
    }

    pub(super) fn resume_paused(&mut self, id: u64) {
        if let Some(pos) = self.paused.iter().position(|job| job.id == id) {
            let job = self.paused.remove(pos);
            self.enqueue(job.path, job.library_name, job.task, false);
        }
    }

    pub(super) fn dismiss_paused(&mut self, id: u64) {
        self.paused.retain(|job| job.id != id);
    }

    pub(super) fn stop_all(&mut self) {
        // Keep stopping workers tracked in `self.active` until they finish and close their
        // SQLite handles so a newly opened library cannot overlap catalog or AI slots.
        for active in &mut self.active {
            active.suppressed = true;
            active.pause();
        }
        self.queued.clear();
        self.paused.clear();
        self.semantic_engine.unload();
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        external_busy_catalog: Option<&std::path::Path>,
        auto_ocr: bool,
    ) -> Vec<BackgroundJobCompletion> {
        let mut completions = Vec::new();
        let mut followups: Vec<(PathBuf, String)> = Vec::new();
        let mut still_running = Vec::with_capacity(self.active.len());
        for job in self.active.drain(..) {
            if job.is_done() {
                if job.suppressed {
                    continue;
                }
                let total = job.total.load(Ordering::Relaxed);
                let processed = job.processed.load(Ordering::Relaxed);
                let remaining = job.remaining.load(Ordering::Relaxed);
                let err = job.error.lock().ok().and_then(|mut g| g.take());
                if job.task == IncrementalTask::Reconcile
                    && err.is_none()
                    && job.reconcile_found_stale.load(Ordering::Relaxed)
                {
                    followups.push((job.path, job.library_name));
                } else if let Some(err) = err {
                    completions.push(BackgroundJobCompletion {
                        title: job.task.report_title(&job.library_name),
                        tone: Tone::Bad,
                        summary: format!("Failed after {processed} {}", job.task.unit_label()),
                        details: vec![err],
                    });
                } else if total > 0 {
                    let skips = job
                        .ocr_skips
                        .lock()
                        .map(|mut report| std::mem::take(&mut *report))
                        .unwrap_or_default();
                    if skips.skipped > 0 && !job.is_pausing() {
                        completions.push(BackgroundJobCompletion {
                            title: job.task.report_title(&job.library_name),
                            tone: Tone::Warn,
                            summary: format!(
                                "OCR finished: {processed} processed, {} skipped",
                                skips.skipped
                            ),
                            details: skips
                                .first_skip
                                .map(|detail| format!("First skipped asset: {detail}"))
                                .into_iter()
                                .collect(),
                        });
                    } else if remaining == 0 {
                        completions.push(BackgroundJobCompletion {
                            title: job.task.report_title(&job.library_name),
                            tone: Tone::Good,
                            summary: format!("Completed ({processed} {})", job.task.unit_label()),
                            details: Vec::new(),
                        });
                    } else {
                        self.paused.push(PausedBackgroundJob {
                            id: job.id,
                            path: job.path,
                            library_name: job.library_name,
                            task: job.task,
                            processed,
                            remaining,
                        });
                    }
                }
            } else {
                still_running.push(job);
            }
        }
        self.active = still_running;

        for (path, library_name) in followups {
            self.enqueue_auto(
                path.clone(),
                library_name.clone(),
                IncrementalTask::IndexMetadata,
            );
            if !self.ai_disabled && auto_ocr && ocrs_model_status().installed {
                self.enqueue_auto(path.clone(), library_name.clone(), IncrementalTask::Ocr);
            }
            if !self.ai_disabled
                && self.semantic_perf != SemanticPerfProfile::Off
                && semantic_model_status(self.semantic_profile).installed
            {
                self.enqueue_auto(path, library_name, IncrementalTask::SemanticEmbeddings);
            }
        }

        // Start queued jobs in parallel for any non-busy catalog up to MAX_PARALLEL_JOBS.
        let mut idx = 0;
        while self.active.len() < MAX_PARALLEL_JOBS && idx < self.queued.len() {
            if self.can_start(&self.queued[idx], external_busy_catalog) {
                if let Some(next) = self.queued.remove(idx) {
                    self.active.push(RunningBackgroundJob::start(
                        next,
                        self.ocr_engine.clone(),
                        self.semantic_engine.clone(),
                        self.semantic_profile,
                        Arc::clone(&self.live_semantic_runtime),
                    ));
                }
            } else {
                idx += 1;
            }
        }

        // Release semantic AI weights from RAM automatically once idle past timeout.
        if !self.semantic_running() && !self.semantic_engine.is_interactive_active() {
            self.semantic_engine
                .maybe_unload_idle(self.semantic_perf.idle_unload_timeout());
        }

        if !self.active.is_empty() || !self.queued.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        completions
    }
}
