use super::Tone;
use assetcraft::Catalog;
use craft::egui::Context;
use futures_executor::block_on;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Unified enum of resumable, incremental per-library background tasks.
/// Future phases (OCR, semantic embeddings, VLM captioning) simply add a variant here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IncrementalTask {
    IndexMetadata,
}

impl IncrementalTask {
    pub(super) fn title(self, library_name: &str) -> String {
        match self {
            Self::IndexMetadata => format!("Indexing {library_name}"),
        }
    }

    pub(super) fn report_title(self, library_name: &str) -> String {
        match self {
            Self::IndexMetadata => format!("Index {library_name}"),
        }
    }

    fn batch_size(self) -> usize {
        match self {
            Self::IndexMetadata => 8,
        }
    }

    async fn reset(self, catalog: &mut Catalog) -> Result<(), assetcraft::Error> {
        match self {
            Self::IndexMetadata => catalog.reset_index().await,
        }
    }

    async fn pending_count(self, catalog: &mut Catalog) -> Result<u64, assetcraft::Error> {
        match self {
            Self::IndexMetadata => catalog.unindexed_count().await,
        }
    }

    async fn run_batch(
        self,
        catalog: &mut Catalog,
        limit: usize,
    ) -> Result<usize, assetcraft::Error> {
        match self {
            Self::IndexMetadata => catalog.index_unindexed(limit).await,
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
            "Paused after {} assets ({} remaining)",
            self.processed, self.remaining
        )
    }
}

pub(super) struct RunningBackgroundJob {
    pub(super) id: u64,
    pub(super) path: PathBuf,
    pub(super) library_name: String,
    pub(super) task: IncrementalTask,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    total: Arc<AtomicU64>,
    processed: Arc<AtomicU64>,
    remaining: Arc<AtomicU64>,
    error: Arc<Mutex<Option<String>>>,
}

impl RunningBackgroundJob {
    fn start(job: QueuedBackgroundJob) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let total = Arc::new(AtomicU64::new(0));
        let processed = Arc::new(AtomicU64::new(0));
        let remaining = Arc::new(AtomicU64::new(0));
        let error = Arc::new(Mutex::new(None));

        let w_cancel = cancel.clone();
        let w_done = done.clone();
        let w_total = total.clone();
        let w_processed = processed.clone();
        let w_remaining = remaining.clone();
        let w_error = error.clone();
        let path = job.path.clone();
        let task = job.task;
        let force_reset = job.force_reset;

        let _ = std::thread::Builder::new()
            .name("assetcraft-bg-job".to_owned())
            .spawn(move || {
                block_on(async move {
                    let mut catalog = match Catalog::open(&path).await {
                        Ok(catalog) => catalog,
                        Err(err) => {
                            if let Ok(mut guard) = w_error.lock() {
                                *guard = Some(err.to_string());
                            }
                            w_done.store(true, Ordering::Relaxed);
                            return;
                        }
                    };
                    if force_reset && let Err(err) = task.reset(&mut catalog).await {
                        if let Ok(mut guard) = w_error.lock() {
                            *guard = Some(err.to_string());
                        }
                        let _ = catalog.close().await;
                        w_done.store(true, Ordering::Relaxed);
                        return;
                    }
                    let initial = task.pending_count(&mut catalog).await.unwrap_or(0);
                    w_total.store(initial, Ordering::Relaxed);
                    w_remaining.store(initial, Ordering::Relaxed);
                    if initial > 0 {
                        let batch = task.batch_size();
                        while !w_cancel.load(Ordering::Relaxed) {
                            match task.run_batch(&mut catalog, batch).await {
                                Ok(0) => break,
                                Err(err) => {
                                    if let Ok(mut guard) = w_error.lock() {
                                        *guard = Some(err.to_string());
                                    }
                                    break;
                                }
                                Ok(count) => {
                                    w_processed.fetch_add(count as u64, Ordering::Relaxed);
                                    let left = task.pending_count(&mut catalog).await.unwrap_or(0);
                                    w_remaining.store(left, Ordering::Relaxed);
                                    if left == 0 {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(20));
                                }
                            }
                        }
                    }
                    let _ = catalog.close().await;
                    w_done.store(true, Ordering::Relaxed);
                });
            });

        Self {
            id: job.id,
            path: job.path,
            library_name: job.library_name,
            task: job.task,
            cancel,
            done,
            total,
            processed,
            remaining,
            error,
        }
    }

    pub(super) fn pause(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub(super) fn is_pausing(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(super) fn is_visible(&self) -> bool {
        !self.done.load(Ordering::Relaxed) && self.total.load(Ordering::Relaxed) > 0
    }

    pub(super) fn is_done(&self) -> bool {
        self.done.load(Ordering::Relaxed)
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
            format!("{processed} / {total} assets ({remaining} remaining)")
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

/// Central orchestrator for all incremental, resumable per-library background jobs.
/// Runs jobs for different libraries in parallel (up to `MAX_PARALLEL_JOBS`) while
/// strictly serializing jobs targeting the same SQLite catalog to prevent lock
/// collisions and deadlocks.
#[derive(Default)]
pub(super) struct BackgroundJobManager {
    next_id: u64,
    active: Vec<RunningBackgroundJob>,
    queued: VecDeque<QueuedBackgroundJob>,
    paused: Vec<PausedBackgroundJob>,
}

impl BackgroundJobManager {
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
        // Remove any stale paused entry for the same (library, task).
        self.paused
            .retain(|job| !(job.path == path && job.task == task));

        // Skip if already active or queued for the same (library, task) unless force_reset.
        if !force_reset
            && (self
                .active
                .iter()
                .any(|job| job.path == path && job.task == task && !job.is_done())
                || self
                    .queued
                    .iter()
                    .any(|job| job.path == path && job.task == task))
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
        }

        self.next_id = self.next_id.wrapping_add(1);
        let job = QueuedBackgroundJob {
            id: self.next_id,
            path,
            library_name,
            task,
            force_reset,
        };
        if self.active.len() < MAX_PARALLEL_JOBS && !self.catalog_busy(&job.path, None) {
            self.active.push(RunningBackgroundJob::start(job));
        } else {
            self.queued.push_back(job);
        }
    }

    pub(super) fn enqueue_library_defaults(&mut self, path: PathBuf, library_name: String) {
        self.enqueue(path, library_name, IncrementalTask::IndexMetadata, false);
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
        for active in self.active.drain(..) {
            active.pause();
        }
        self.queued.clear();
        self.paused.clear();
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        external_busy_catalog: Option<&std::path::Path>,
    ) -> Vec<BackgroundJobCompletion> {
        let mut completions = Vec::new();
        let mut still_running = Vec::with_capacity(self.active.len());
        for job in self.active.drain(..) {
            if job.is_done() {
                let total = job.total.load(Ordering::Relaxed);
                let processed = job.processed.load(Ordering::Relaxed);
                let remaining = job.remaining.load(Ordering::Relaxed);
                let err = job.error.lock().ok().and_then(|mut g| g.take());
                if let Some(err) = err {
                    completions.push(BackgroundJobCompletion {
                        title: job.task.report_title(&job.library_name),
                        tone: Tone::Bad,
                        summary: format!("Failed after {processed} assets"),
                        details: vec![err],
                    });
                } else if total > 0 {
                    if remaining == 0 {
                        completions.push(BackgroundJobCompletion {
                            title: job.task.report_title(&job.library_name),
                            tone: Tone::Good,
                            summary: format!("Completed ({processed} assets)"),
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

        // Start queued jobs in parallel for any non-busy catalog up to MAX_PARALLEL_JOBS.
        let mut idx = 0;
        while self.active.len() < MAX_PARALLEL_JOBS && idx < self.queued.len() {
            let can_run = !self.catalog_busy(&self.queued[idx].path, external_busy_catalog);
            if can_run {
                if let Some(next) = self.queued.remove(idx) {
                    self.active.push(RunningBackgroundJob::start(next));
                }
            } else {
                idx += 1;
            }
        }

        if !self.active.is_empty() || !self.queued.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        completions
    }
}
