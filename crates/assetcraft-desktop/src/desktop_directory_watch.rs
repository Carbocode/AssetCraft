use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const DEBOUNCE: Duration = Duration::from_millis(150);

#[derive(Default)]
pub(super) struct DirectoryWatch {
    path: Option<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    dirty: Arc<AtomicBool>,
    forced: AtomicBool,
    last_taken: Option<Instant>,
}

impl DirectoryWatch {
    pub(super) fn set_path(&mut self, path: Option<&Path>, wake: impl Fn() + Send + 'static) {
        if self.path.as_deref() == path && (path.is_none() || self.watcher.is_some()) {
            return;
        }
        self.watcher = None;
        self.path = None;
        self.dirty = Arc::default();
        self.forced.store(false, Ordering::Release);
        self.last_taken = None;
        let Some(path) = path else { return };
        let dirty = self.dirty.clone();
        let watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            if result.is_ok_and(|event| {
                matches!(event.kind, EventKind::Access(_)) && !event.need_rescan()
            }) {
                return;
            }
            if !dirty.swap(true, Ordering::AcqRel) {
                wake();
            }
        })
        .and_then(|mut watcher| {
            watcher.watch(path, RecursiveMode::NonRecursive)?;
            Ok(watcher)
        });
        if let Ok(watcher) = watcher {
            self.watcher = Some(watcher);
            self.path = Some(path.to_path_buf());
            self.dirty.store(true, Ordering::Release);
            self.forced.store(true, Ordering::Release);
        }
    }

    pub(super) fn mark_changed(&self) {
        self.dirty.store(true, Ordering::Release);
        self.forced.store(true, Ordering::Release);
    }

    pub(super) fn take_changed(&mut self) -> bool {
        if self.forced.swap(false, Ordering::AcqRel) {
            self.dirty.store(false, Ordering::Release);
            return true;
        }
        if !self.dirty.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        if self
            .last_taken
            .is_some_and(|last| now.duration_since(last) < DEBOUNCE)
        {
            return false;
        }
        if self.dirty.swap(false, Ordering::AcqRel) {
            self.last_taken = Some(now);
            true
        } else {
            false
        }
    }
}
