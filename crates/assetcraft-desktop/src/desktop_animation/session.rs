use super::*;
use craft::egui::ColorImage;
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex},
    thread,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Request {
    generation: u64,
    epoch: u64,
    index: usize,
}
struct Mailbox {
    requested: Request,
    ready: VecDeque<(usize, ColorImage)>,
    error: Option<String>,
    cancel: Cancel,
    closed: bool,
    wake: Option<craft::host::Wake>,
}
type Shared = Arc<(Mutex<Mailbox>, Condvar)>;
pub(crate) struct AnimationSession {
    pub timeline: Arc<AnimationTimeline>,
    shared: Shared,
}
impl Drop for AnimationSession {
    fn drop(&mut self) {
        let (lock, wake) = &*self.shared;
        if let Ok(mut m) = lock.lock() {
            m.closed = true;
            m.cancel.cancel();
            wake.notify_one()
        }
    }
}
impl AnimationSession {
    pub fn start(animation: Animation, generation: u64) -> Result<Self, ThumbError> {
        let shared = Arc::new((
            Mutex::new(Mailbox {
                requested: Request {
                    generation,
                    epoch: 0,
                    index: 0,
                },
                ready: VecDeque::new(),
                error: None,
                cancel: Cancel::new(),
                closed: false,
                wake: None,
            }),
            Condvar::new(),
        ));
        let worker = shared.clone();
        let timeline = animation.timeline.clone();
        thread::Builder::new()
            .name("animation".into())
            .spawn(move || {
                if let Err(e) = run(animation, &worker)
                    && let Ok(mut m) = worker.0.lock()
                {
                    m.error = Some(match e {
                        ThumbError::Failed(s) => s,
                        _ => "Could not decode animation".into(),
                    });
                    let ui_wake = m.wake.clone();
                    drop(m);
                    if let Some(ui_wake) = ui_wake {
                        ui_wake.wake();
                    }
                }
            })
            .map_err(failed)?;
        Ok(Self { timeline, shared })
    }
    pub(crate) fn set_wake(&self, wake: craft::host::Wake) {
        let (lock, _) = &*self.shared;
        let should_wake = if let Ok(mut m) = lock.lock() {
            let has_pending = !m.ready.is_empty() || m.error.is_some();
            m.wake = Some(wake.clone());
            has_pending
        } else {
            false
        };
        if should_wake {
            wake.wake();
        }
    }
    pub fn poll(&self, index: usize, seek: bool) -> Result<Option<(usize, ColorImage)>, String> {
        let (lock, wake) = &*self.shared;
        let mut m = lock.lock().map_err(|_| "Animation worker stopped")?;
        // An exact hit in the lookahead is already composited. In particular,
        // stepping forward should not replay the entire file from frame zero.
        let hit = m.ready.iter().any(|(i, _)| *i == index);
        if !hit && let Some(error) = &m.error {
            return Err(error.clone());
        }
        if index < m.requested.index || (seek && !hit && index != m.requested.index) {
            m.requested.epoch = m.requested.epoch.wrapping_add(1);
            m.cancel.cancel();
            m.cancel = Cancel::new();
            m.ready.clear();
        }
        m.requested.index = index;
        let mut frame = None;
        while m.ready.front().is_some_and(|(i, _)| *i <= index) {
            frame = m.ready.pop_front()
        }
        wake.notify_one();
        Ok(frame)
    }
}
fn run(animation: Animation, shared: &Shared) -> Result<(), ThumbError> {
    let (lock, wake) = &**shared;
    let timeline = &animation.timeline;
    let mut decoder = animation.stream()?;
    let mut next = 0;
    let mut epoch = 0;
    loop {
        let mut m = lock.lock().map_err(|_| scan::invalid())?;
        while !m.closed
            && epoch == m.requested.epoch
            && (next >= timeline.timestamps_ns.len()
                || next >= m.requested.index + timeline.capacity
                || m.ready.len() >= timeline.capacity)
        {
            m = wake.wait(m).map_err(|_| scan::invalid())?;
        }
        if m.closed {
            return Ok(());
        }
        let request = m.requested;
        let cancel = m.cancel.clone();
        drop(m);
        if epoch != request.epoch {
            epoch = request.epoch;
            if next > request.index {
                drop(decoder);
                decoder = animation.stream()?;
            }
            next = request.index;
        }
        let index = next.max(request.index);
        let image = match decoder.read(index, &cancel) {
            Err(_) if cancel.is_cancelled() => {
                next = decoder.next;
                continue;
            }
            value => value?,
        };
        next = index + 1;
        if cancel.is_cancelled() {
            continue;
        }
        let (w, h) = timeline.stored_size;
        if image.dimensions() != (w, h) {
            return Err(scan::invalid());
        }
        let size = [w as usize, h as usize];
        let pixels = if image.layout() == ChannelLayout::Rgb {
            ColorImage::from_rgb(size, image.data())
        } else {
            ColorImage::from_rgba_unmultiplied(size, image.data())
        };
        let mut m = lock.lock().map_err(|_| scan::invalid())?;
        let ui_wake = if m.requested.generation == request.generation
            && m.requested.epoch == epoch
            && !m.closed
        {
            m.ready.push_back((index, pixels));
            m.wake.clone()
        } else {
            None
        };
        drop(m);
        if let Some(ui_wake) = ui_wake {
            ui_wake.wake();
        }
    }
}

#[test]
fn seeks_coalesce_and_drop_cancels_worker() {
    use std::time::{Duration, Instant};
    let clip = Animation::prepare(&super::tests::gif(10_000), Format::Gif, 768, &Cancel::new())
        .unwrap()
        .unwrap();
    let session = AnimationSession::start(clip, 17).unwrap();
    let shared = session.shared.clone();
    let original = shared.0.lock().unwrap().cancel.clone();
    for target in [9999, 500, 7000, 2] {
        assert!(session.poll(target, true).unwrap().is_none())
    }
    assert!(original.is_cancelled());
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some((index, _)) = session.poll(2, false).unwrap() {
            assert_eq!(index, 2);
            break;
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
    let cancel = {
        let m = shared.0.lock().unwrap();
        assert_eq!(m.requested.generation, 17);
        assert_eq!(m.requested.epoch, 4);
        assert!(m.ready.len() <= 2);
        m.cancel.clone()
    };
    drop(session);
    assert!(cancel.is_cancelled());
}

#[test]
fn session_invokes_wake_when_frames_become_ready() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let clip = Animation::prepare(&super::tests::gif(4), Format::Gif, 768, &Cancel::new())
        .unwrap()
        .unwrap();
    let session = AnimationSession::start(clip, 99).unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    session.set_wake(craft::host::Wake::new(move || {
        wakes_clone.fetch_add(1, Ordering::Relaxed);
    }));
    let until = Instant::now() + Duration::from_secs(5);
    while wakes.load(Ordering::Relaxed) == 0 {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
    assert!(wakes.load(Ordering::Relaxed) >= 1);
}
