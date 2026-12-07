use assetcraft::{Catalog, WatchFolder};
use futures_executor::block_on;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

const WATCH_DEBOUNCE: Duration = Duration::from_millis(800);

#[derive(Clone, Debug)]
pub(super) struct WatchFoldersDialogState {
    pub(super) catalog_path: PathBuf,
    pub(super) library_name: String,
    pub(super) watches: Vec<WatchFolder>,
    pub(super) loading: bool,
    pub(super) draft_folder: Option<PathBuf>,
    pub(super) draft_category: Option<Uuid>,
    pub(super) draft_recursive: bool,
    pub(super) status: Option<String>,
}

impl WatchFoldersDialogState {
    pub(super) fn new(catalog_path: PathBuf, library_name: String) -> Self {
        Self {
            catalog_path,
            library_name,
            watches: Vec::new(),
            loading: true,
            draft_folder: None,
            draft_category: None,
            draft_recursive: false,
            status: None,
        }
    }
}

pub(super) struct WatchScanEvent {
    pub(super) catalog_path: PathBuf,
    pub(super) watches: Vec<WatchFolder>,
    pub(super) imported: usize,
    pub(super) indexed: usize,
    pub(super) errors: Vec<String>,
}

struct ActiveWatchKey {
    catalog_path: PathBuf,
    targets: Vec<(PathBuf, bool)>,
}

#[derive(Default)]
pub(super) struct LibraryWatchRuntime {
    active: Option<ActiveWatchKey>,
    watchers: Vec<RecommendedWatcher>,
    dirty: Arc<AtomicBool>,
    last_event: Option<Instant>,
    scan_rx: Option<Receiver<WatchScanEvent>>,
    cancel: Arc<AtomicBool>,
}

impl LibraryWatchRuntime {
    pub(super) fn stop_watchers(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.active = None;
        self.watchers.clear();
        self.dirty = Arc::default();
        self.last_event = None;
    }

    pub(super) fn clear(&mut self) {
        self.stop_watchers();
        self.scan_rx = None;
    }

    pub(super) fn is_scanning(&self) -> bool {
        self.scan_rx.is_some()
    }

    pub(super) fn sync(
        &mut self,
        catalog_path: Option<&Path>,
        watches: &[WatchFolder],
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        let Some(catalog_path) = catalog_path else {
            self.clear();
            return;
        };
        let mut targets: Vec<(PathBuf, bool)> = watches
            .iter()
            .filter(|w| w.enabled)
            .map(|w| (w.folder_path.clone(), w.recursive))
            .collect();
        targets.sort();

        if let Some(active) = &self.active
            && active.catalog_path == catalog_path
            && active.targets == targets
        {
            return;
        }

        self.watchers.clear();
        self.dirty = Arc::default();
        self.last_event = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.active = Some(ActiveWatchKey {
            catalog_path: catalog_path.to_path_buf(),
            targets: targets.clone(),
        });

        if targets.is_empty() {
            return;
        }

        let wake = Arc::new(wake);
        for (folder, recursive) in targets {
            let dirty = Arc::clone(&self.dirty);
            let wake_cb = Arc::clone(&wake);
            let mode = if recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            let built = notify::recommended_watcher(move |result: notify::Result<Event>| {
                if result.is_ok_and(|event| {
                    matches!(event.kind, EventKind::Access(_)) && !event.need_rescan()
                }) {
                    return;
                }
                if !dirty.swap(true, Ordering::AcqRel) {
                    wake_cb();
                }
            })
            .and_then(|mut watcher| {
                watcher.watch(&folder, mode)?;
                Ok(watcher)
            });
            if let Ok(watcher) = built {
                self.watchers.push(watcher);
            }
        }
    }

    pub(super) fn next_wake(&self) -> Option<Duration> {
        if self.scan_rx.is_some() {
            return None;
        }
        if !self.dirty.load(Ordering::Acquire) {
            return None;
        }
        let now = Instant::now();
        let due = self.last_event.map_or(now, |t| t + WATCH_DEBOUNCE);
        Some(due.saturating_duration_since(now))
    }

    /// Drive debouncing and spawn a background auto-import scan when a watched folder changes.
    pub(super) fn poll(
        &mut self,
        can_scan: bool,
        wake: impl Fn() + Send + 'static,
    ) -> Option<WatchScanEvent> {
        if let Some(rx) = &self.scan_rx {
            match rx.try_recv() {
                Ok(event) => {
                    self.scan_rx = None;
                    return Some(event);
                }
                Err(TryRecvError::Disconnected) => {
                    self.scan_rx = None;
                }
                Err(TryRecvError::Empty) => {
                    return None;
                }
            }
        }

        if !can_scan {
            return None;
        }

        if self.dirty.load(Ordering::Acquire) {
            let now = Instant::now();
            match self.last_event {
                None => {
                    self.last_event = Some(now);
                    return None;
                }
                Some(first) if now.duration_since(first) < WATCH_DEBOUNCE => {
                    return None;
                }
                Some(_) => {
                    self.dirty.store(false, Ordering::Release);
                    self.last_event = None;
                    if let Some(active) = &self.active {
                        self.spawn_scan(active.catalog_path.clone(), wake);
                    }
                }
            }
        }
        None
    }

    fn spawn_scan(&mut self, catalog_path: PathBuf, wake: impl Fn() + Send + 'static) {
        let cancel = Arc::clone(&self.cancel);
        let (tx, rx) = mpsc::channel();
        self.scan_rx = Some(rx);
        let _ = thread::Builder::new()
            .name("assetcraft-watch-scan".to_owned())
            .spawn(move || {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let result = block_on(async {
                    let mut catalog = Catalog::open(&catalog_path).await?;
                    let summaries = catalog.scan_enabled_watch_folders().await;
                    let watches = catalog.list_watch_folders().await;
                    let closed = catalog.close().await;
                    let summaries = summaries?;
                    let watches = watches?;
                    closed?;
                    Ok::<_, assetcraft::Error>((summaries, watches))
                });
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                if let Ok((summaries, watches)) = result {
                    let imported: usize = summaries.iter().map(|s| s.imported).sum();
                    let indexed: usize = summaries.iter().map(|s| s.indexed).sum();
                    let errors: Vec<String> =
                        summaries.into_iter().flat_map(|s| s.errors).collect();
                    let _ = tx.send(WatchScanEvent {
                        catalog_path,
                        watches,
                        imported,
                        indexed,
                        errors,
                    });
                    wake();
                }
            });
    }
}

impl Drop for LibraryWatchRuntime {
    fn drop(&mut self) {
        self.clear();
    }
}
