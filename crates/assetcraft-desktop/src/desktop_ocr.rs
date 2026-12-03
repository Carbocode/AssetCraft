use assetcraft::{
    Catalog, DEFAULT_BACKGROUND_PDF_MAX_PAGES, OcrDownloadProgress, OcrsEngine,
    download_ocrs_models, ocrs_model_status,
};
use craft::egui::Context;
use futures_executor::block_on;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// Shared, lazily loaded `OcrsEngine` reused across background and on-demand OCR jobs.
#[derive(Clone, Default)]
pub(super) struct SharedOcrEngine {
    inner: Arc<Mutex<Option<Arc<OcrsEngine>>>>,
}

impl SharedOcrEngine {
    pub(super) fn get_or_load(&self) -> Result<Arc<OcrsEngine>, String> {
        if let Ok(guard) = self.inner.lock()
            && let Some(engine) = guard.as_ref()
        {
            return Ok(Arc::clone(engine));
        }
        let loaded = Arc::new(OcrsEngine::load_default().map_err(|err| err.to_string())?);
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some(Arc::clone(&loaded));
        }
        Ok(loaded)
    }

    pub(super) fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = None;
        }
    }
}

/// Action to run automatically right after OCR models finish downloading.
#[derive(Clone)]
pub(super) enum PendingOcrAction {
    RunLibrary {
        path: PathBuf,
        library_name: String,
        force_reset: bool,
    },
    RunAsset {
        path: PathBuf,
        asset_id: Uuid,
        force_pdf: bool,
    },
}

#[derive(Clone, Default)]
pub(super) struct DownloadSnapshot {
    pub(super) file_name: String,
    pub(super) downloaded_bytes: u64,
    pub(super) total_bytes: u64,
    pub(super) done: bool,
    pub(super) cancelled: bool,
    pub(super) error: Option<String>,
}

pub(super) struct OcrModelDownloadDialog {
    pub(super) pending_action: Option<PendingOcrAction>,
    pub(super) install_dir: String,
    pub(super) approx_bytes: u64,
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<DownloadSnapshot>>,
    started: bool,
}

impl OcrModelDownloadDialog {
    pub(super) fn new(pending_action: Option<PendingOcrAction>) -> Self {
        let status = ocrs_model_status();
        let install_dir = status
            .install_dir
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Platform cache directory".to_owned());
        Self {
            pending_action,
            install_dir,
            approx_bytes: status.total_download_bytes,
            cancel: Arc::new(AtomicBool::new(false)),
            state: Arc::new(Mutex::new(DownloadSnapshot::default())),
            started: false,
        }
    }

    pub(super) fn is_downloading(&self) -> bool {
        self.started && !self.snapshot().done
    }

    pub(super) fn snapshot(&self) -> DownloadSnapshot {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub(super) fn start_download(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.cancel.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = self.state.lock() {
            *guard = DownloadSnapshot {
                total_bytes: self.approx_bytes,
                ..Default::default()
            };
        }
        let cancel = Arc::clone(&self.cancel);
        let state = Arc::clone(&self.state);
        let _ = std::thread::Builder::new()
            .name("assetcraft-ocr-download".to_owned())
            .spawn(move || {
                let result = download_ocrs_models(|progress: OcrDownloadProgress| {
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
                        Err(assetcraft::OcrError::Cancelled) => {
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

pub(super) struct OnDemandOcrResult {
    pub(super) asset_id: Uuid,
    pub(super) text: Result<String, String>,
}

pub(super) struct OnDemandOcrJob {
    pub(super) asset_id: Uuid,
    done: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Result<String, String>>>>,
}

impl OnDemandOcrJob {
    pub(super) fn start(
        path: PathBuf,
        asset_id: Uuid,
        force_pdf: bool,
        shared_engine: SharedOcrEngine,
    ) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let w_done = Arc::clone(&done);
        let w_result = Arc::clone(&result);

        let _ = std::thread::Builder::new()
            .name("assetcraft-ocr-single".to_owned())
            .spawn(move || {
                let outcome = match shared_engine.get_or_load() {
                    Ok(engine) => block_on(async move {
                        let mut catalog = Catalog::open(&path).await.map_err(|e| e.to_string())?;
                        let res = catalog
                            .ocr_asset(
                                asset_id,
                                engine.as_ref(),
                                DEFAULT_BACKGROUND_PDF_MAX_PAGES,
                                force_pdf,
                            )
                            .await
                            .map_err(|e| e.to_string());
                        let _ = catalog.close().await;
                        res
                    }),
                    Err(err) => Err(err),
                };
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

    pub(super) fn poll(&self, ctx: &Context) -> Option<OnDemandOcrResult> {
        if !self.done.load(Ordering::Relaxed) {
            ctx.request_repaint_after(Duration::from_millis(120));
            return None;
        }
        let text = self
            .result
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .unwrap_or_else(|| Err("OCR task terminated unexpectedly".to_owned()));
        Some(OnDemandOcrResult {
            asset_id: self.asset_id,
            text,
        })
    }
}
