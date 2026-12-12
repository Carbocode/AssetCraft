use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
        mpsc::{self, Receiver},
    },
    time::Instant,
};

use assetcraft::{Format, local_file};
use craft::browse::thumbs::ThumbError;
use craft::egui::{
    self, Color32, ColorImage, Context, Id, Rect, Sense, TextureHandle, TextureOptions, Ui,
};
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::i18n::Word;

use craft::theme::{ControlSize, Srgba};
use craft::ui::contract::{Bind, Props, Show, Sizing};
use craft::ui::runtime::{
    env::{Env, in_room},
    focus,
};
use craft::ui::value_drag::Slider;

use crate::{
    chrome_icon,
    desktop_audio::{self, Waveform},
    desktop_comments::{CommentEdit, PointComments},
    desktop_sound::{self, Sound},
    desktop_thumbnails::decode_poster,
    desktop_transport::{PlaybackPanel, Transport},
    desktop_video::stream::{FrameUpdate, PlaybackPicture, Quality, Video},
    desktop_video_gpu::VideoGpu,
    desktop_viewer::show_asset_loading,
};

type Session = Arc<Mutex<Video>>;

struct Clip {
    session: Option<Session>,
    marks: Arc<[i64]>,
    duration: i64,
    audio_offset: Option<i64>,
    waveform: Option<Waveform>,
}

enum ReadyFrame {
    Gpu(Box<PlaybackPicture>),
    Cpu(ColorImage),
}

struct BufferedPlayback {
    frames: Receiver<(i64, ReadyFrame)>,
    next: Option<(i64, ReadyFrame)>,
    clock: Arc<AtomicI64>,
    edge: u32,
    native_picture: bool,
}

impl BufferedPlayback {
    fn should_stop(&self, playing: bool, edge: u32) -> bool {
        self.edge != edge || (!playing && !self.native_picture)
    }

    fn due(&mut self, now: i64) -> Option<ReadyFrame> {
        self.clock.store(now, Ordering::Relaxed);
        let mut latest = None;
        loop {
            let frame = self.next.take().or_else(|| self.frames.try_recv().ok());
            match frame {
                Some((pts, image)) if pts <= now => latest = Some(image),
                later => {
                    self.next = later;
                    return latest;
                }
            }
        }
    }
}

enum Update {
    Playback(Result<(), ThumbError>),
    Opened {
        clip: Option<Clip>,
        frame: Option<Box<ColorImage>>,
        error: Option<String>,
    },
    Frame(Result<FrameUpdate<ReadyFrame>, ThumbError>),
}

pub struct Player {
    jobs: JobQueue<u64, Update>,
    playback: Option<BufferedPlayback>,
    awaiting_picture: bool,
    wake: Wake,
    key: u64,
    pending: Option<u64>,
    clip: Option<Clip>,
    source: Option<(PathBuf, Format)>,
    started: bool,
    last_request: Option<(i64, Quality)>,
    seek: bool,
    transport: Transport,
    volume: f64,
    muted: bool,
    volume_control: Option<Id>,
    sound: Sound,
    error: Option<String>,
    audio_error: Option<String>,
    pixels: Option<ReadyFrame>,
    texture: Option<TextureHandle>,
    video_gpu: Option<VideoGpu>,
    gpu_texture: Option<(egui::TextureId, [u32; 2])>,
}

impl Player {
    pub fn new(host: &Host, wake: Wake) -> Self {
        Self {
            jobs: JobQueue::new(
                host.jobs_shared().clone(),
                wake.clone(),
                QueueOptions {
                    lanes: 1,
                    name: "Decode video playback",
                    ..Default::default()
                },
            ),
            playback: None,
            awaiting_picture: false,
            wake: wake.clone(),
            sound: Sound::new(host, wake),
            key: 0,
            pending: None,
            clip: None,
            source: None,
            started: false,
            last_request: None,
            seek: false,
            transport: Transport::default(),
            volume: 1.0,
            muted: false,
            volume_control: None,
            error: None,
            audio_error: None,
            pixels: None,
            texture: None,
            video_gpu: None,
            gpu_texture: None,
        }
    }

    pub(crate) fn set_graphics(
        &mut self,
        state: Option<&eframe::egui_wgpu::RenderState>,
        ctx: &Context,
    ) {
        self.gpu_texture = None;
        self.video_gpu = state.and_then(|state| VideoGpu::new(state, ctx));
    }

    fn next_key(&mut self) -> u64 {
        self.key = self.key.wrapping_add(1);
        self.pending = Some(self.key);
        self.key
    }

    pub fn open(&mut self, path: PathBuf, format: Format) {
        self.close();
        let key = self.next_key();
        self.source = Some((path.clone(), format));
        #[cfg(target_os = "linux")]
        let gpu_interop = self.video_gpu.as_ref().and_then(VideoGpu::gpu_interop);
        self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
            let opened = (|| {
                if format.is_audio() {
                    let duration = desktop_sound::duration(&path, format, cancel)
                        .map_err(ThumbError::Failed)?;
                    let waveform = local_file::open_read(&path)
                        .ok()
                        .and_then(|file| desktop_audio::inspect(file, format, 768, cancel).ok())
                        .and_then(|(_, waveform)| waveform);
                    return Ok((
                        Clip {
                            marks: Arc::from([]),
                            duration,
                            audio_offset: Some(0),
                            session: None,
                            waveform,
                        },
                        None,
                    ));
                }
                #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
                let mut video = Video::open(&path, format, cancel)?;
                #[cfg(target_os = "linux")]
                video.set_gpu_interop(gpu_interop);
                Ok::<_, ThumbError>((
                    Clip {
                        marks: video.timeline(),
                        duration: video.duration(),
                        audio_offset: video.audio_offset(),
                        waveform: None,
                        session: Some(Arc::new(Mutex::new(video))),
                    },
                    None,
                ))
            })();
            match opened {
                Ok((clip, frame)) => Update::Opened {
                    clip: Some(clip),
                    frame,
                    error: None,
                },
                Err(error) => {
                    let frame = (!format.is_audio() && !cancel.is_cancelled())
                        .then(|| decode_poster(&path, format, cancel).ok())
                        .flatten()
                        .map(|preview| Box::new(crate::desktop_video::image_pixels(&preview)));
                    Update::Opened {
                        clip: None,
                        frame,
                        error: Some(error_text(error)),
                    }
                }
            }
        });
    }

    pub fn receive(&mut self) -> Option<Word> {
        if let Some(start) = self.sound.receive_start()
            && self.transport.waiting()
        {
            self.transport.begin(start);
        }
        match self.sound.receive_completion() {
            Some(Ok(())) => {
                if let Some(clip) = self.clip.as_ref().filter(|clip| clip.session.is_none()) {
                    if self.transport.looping && self.transport.playing() {
                        self.transport.seek(0);
                        self.sound_toggle();
                    } else {
                        self.transport.position = clip.duration;
                        self.transport.pause();
                    }
                }
            }
            Some(Err(error)) => {
                self.audio_error = Some(error);
                if self
                    .clip
                    .as_ref()
                    .is_some_and(|clip| clip.session.is_none())
                {
                    self.transport.pause();
                } else if self.transport.waiting() {
                    self.transport.begin(Instant::now());
                }
            }
            None => {}
        }
        let mut announcement = None;
        while let Some(job) = self.jobs.try_recv() {
            if self.pending != Some(job.key) {
                continue;
            }
            self.pending = None;
            match job.result {
                Update::Opened { clip, frame, error } => {
                    self.started = true;
                    self.clip = clip;
                    self.error = error;
                    if let Some(frame) = frame {
                        self.pixels = Some(ReadyFrame::Cpu(*frame));
                    }
                    announcement = Some(if self.clip.is_some() {
                        Word::plain("Player ready")
                    } else {
                        Word::plain("Playback unavailable")
                    });
                }
                Update::Frame(Ok(FrameUpdate::Ready(Some(frame)))) => self.pixels = Some(*frame),
                Update::Frame(Ok(FrameUpdate::Progress(frame))) => {
                    self.last_request = None;
                    self.pixels = Some(*frame);
                }
                Update::Frame(Ok(FrameUpdate::Ready(None))) => {}
                Update::Frame(Ok(FrameUpdate::Pending)) => self.last_request = None,
                Update::Playback(Ok(())) => {}
                Update::Playback(Err(error)) | Update::Frame(Err(error)) => {
                    self.playback = None;
                    self.error = Some(error_text(error));
                    self.transport.pause();
                    self.sound.stop();
                    announcement = Some(Word::plain("Could not decode video frame"));
                }
            }
        }
        announcement
    }

    fn stop_decode(&mut self) {
        self.playback = None;
        self.jobs.reprioritize(|_, _| None);
        self.pending = None;
    }

    fn start_playback(&mut self, session: Session, timestamp: i64, edge: u32) {
        self.seek = false;
        let (sender, frames) = mpsc::sync_channel(4);
        let clock = Arc::new(AtomicI64::new(timestamp));
        self.playback = Some(BufferedPlayback {
            frames,
            next: None,
            native_picture: false,
            clock: Arc::clone(&clock),
            edge,
        });
        let wake = self.wake.clone();
        let use_gpu = self.video_gpu.is_some();
        let key = self.next_key();
        self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
            let result = if use_gpu {
                // GPU YUV→RGB runs on the render thread; skip the CPU conversion thread and
                // intermediate channel hop completely.
                let mut video = match session.lock() {
                    Ok(v) => v,
                    Err(_) => {
                        return Update::Playback(Err(ThumbError::Failed(
                            "Video decoder is unavailable".into(),
                        )));
                    }
                };
                let marks = video.timeline();
                let mut i = marks
                    .partition_point(|&ns| ns <= timestamp)
                    .saturating_sub(1);
                let mut seek = true;
                let mut res = Ok(());
                while let Some(&target) = marks.get(i) {
                    let update = match video.playback_picture(
                        target,
                        std::mem::take(&mut seek),
                        edge,
                        cancel,
                    ) {
                        Ok(u) => u,
                        Err(e) => {
                            res = Err(e);
                            break;
                        }
                    };
                    let complete = matches!(update, FrameUpdate::Ready(_));
                    if let FrameUpdate::Ready(Some(picture)) | FrameUpdate::Progress(picture) =
                        update
                    {
                        let pts = picture.timestamp(target);
                        if pts >= timestamp {
                            if sender.send((pts, ReadyFrame::Gpu(picture))).is_err() {
                                break;
                            }
                            wake.wake();
                        }
                    }
                    if complete {
                        i = (i + 1).max(
                            marks
                                .partition_point(|&ns| ns <= clock.load(Ordering::Relaxed))
                                .saturating_sub(1),
                        );
                    }
                }
                res
            } else {
                std::thread::scope(|scope| {
                    // Overlap CPU decode and CPU YUV→RGB conversion with a small bounded queue.
                    let (pictures, incoming) = mpsc::sync_channel::<(i64, Box<PlaybackPicture>)>(2);
                    let convert = std::thread::Builder::new()
                        .name("Video preview pixels".into())
                        .spawn_scoped(scope, move || {
                            for (pts, picture) in incoming {
                                if cancel.is_cancelled() {
                                    break;
                                }
                                let ready = ReadyFrame::Cpu(picture.pixels()?);
                                if sender.send((pts, ready)).is_err() {
                                    break;
                                }
                                wake.wake();
                            }
                            Ok::<_, ThumbError>(())
                        })
                        .map_err(|error| ThumbError::Failed(error.to_string()))?;
                    let decode = (|| {
                        let mut video = session.lock().map_err(|_| {
                            ThumbError::Failed("Video decoder is unavailable".into())
                        })?;
                        let marks = video.timeline();
                        let mut i = marks
                            .partition_point(|&ns| ns <= timestamp)
                            .saturating_sub(1);
                        let mut seek = true;
                        while let Some(&target) = marks.get(i) {
                            let update = video.playback_picture(
                                target,
                                std::mem::take(&mut seek),
                                edge,
                                cancel,
                            )?;
                            let complete = matches!(update, FrameUpdate::Ready(_));
                            if let FrameUpdate::Ready(Some(picture))
                            | FrameUpdate::Progress(picture) = update
                            {
                                let pts = picture.timestamp(target);
                                if pts >= timestamp && pictures.send((pts, picture)).is_err() {
                                    break;
                                }
                            }
                            if complete {
                                // Drop late presentation targets, keeping every packet needed for prediction.
                                i = (i + 1).max(
                                    marks
                                        .partition_point(|&ns| ns <= clock.load(Ordering::Relaxed))
                                        .saturating_sub(1),
                                );
                            }
                        }
                        Ok(())
                    })();
                    drop(pictures);
                    convert.join().map_err(|_| {
                        ThumbError::Failed("Video frame conversion stopped".into())
                    })??;
                    decode
                })
            };
            Update::Playback(result)
        });
    }

    pub fn close(&mut self) {
        self.stop_decode();
        self.sound.stop();
        self.clip = None;
        self.source = None;
        self.started = false;
        self.last_request = None;
        self.seek = false;
        self.volume_control = None;
        self.transport = Transport::default();
        self.error = None;
        self.audio_error = None;
        self.pixels = None;
        self.texture = None;
        self.gpu_texture = None;
        if let Some(gpu) = &mut self.video_gpu {
            gpu.clear();
        }
        self.awaiting_picture = false;
    }

    fn sound_toggle(&mut self) {
        if self.awaiting_picture && self.transport.playing() {
            self.sound.stop();
            return;
        }
        self.awaiting_picture = false;
        if self.transport.playing()
            && let Some(offset) = self.clip.as_ref().and_then(|clip| clip.audio_offset)
            && let Some((path, format)) = self.source.clone()
        {
            self.audio_error = None;
            self.transport.defer_start();
            self.sound
                .start(path, format, self.transport.position, offset);
        } else {
            self.sound.stop();
        }
    }

    pub fn has_clip(&self) -> bool {
        self.clip.is_some()
    }

    pub fn position_ms(&self) -> u64 {
        (self.transport.position.max(0) / 1_000_000) as u64
    }

    fn has_native_picture(&self) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|stream| stream.native_picture)
    }

    pub fn pause(&mut self) {
        if self.transport.playing() {
            self.transport.pause();
            let audio = self
                .source
                .as_ref()
                .is_some_and(|(_, format)| format.is_audio());
            if !audio && !self.has_native_picture() {
                self.stop_decode();
                self.last_request = None;
            }
            self.sound.stop();
        }
    }

    pub fn seek_ms(&mut self, timestamp_ms: u64) {
        let Some(duration) = self.clip.as_ref().map(|clip| clip.duration) else {
            return;
        };
        let audio = self
            .source
            .as_ref()
            .is_some_and(|(_, format)| format.is_audio());
        let target_ns = i64::try_from(timestamp_ms)
            .unwrap_or(i64::MAX)
            .saturating_mul(1_000_000)
            .clamp(0, duration);
        if !audio {
            self.transport.pause();
        }
        self.transport.seek(target_ns);
        if !audio {
            self.seek = true;
            self.error = None;
            self.stop_decode();
        }
        self.sound_toggle();
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        name: &str,
        comments: &mut PointComments,
        writable: bool,
    ) -> (Option<Id>, Option<CommentEdit>) {
        let audio = self
            .source
            .as_ref()
            .is_some_and(|(_, format)| format.is_audio());
        self.show_media(ui, name, audio, comments, writable)
    }

    pub fn control_focused(&self, ctx: &Context) -> bool {
        self.volume_control.is_some_and(|id| focus::has(ctx, id))
    }

    fn show_media(
        &mut self,
        ui: &mut Ui,
        name: &str,
        audio: bool,
        comments: &mut PointComments,
        writable: bool,
    ) -> (Option<Id>, Option<CommentEdit>) {
        let real = !craft::ui::runtime::measure::active(ui.ctx()) && !ui.is_sizing_pass();
        let duration = self.clip.as_ref().map_or(0, |clip| clip.duration);
        let has_audio = audio
            || self
                .clip
                .as_ref()
                .is_some_and(|clip| clip.audio_offset.is_some());
        let playing = self.transport.playing();
        let marks = self
            .clip
            .as_ref()
            .map_or_else(|| Arc::from([]), |clip| Arc::clone(&clip.marks));
        let wrapped = if audio {
            if real {
                self.transport.advance_audio(ui, duration);
            }
            false
        } else {
            real && self.transport.advance_at_frames(ui, duration, &marks)
        };
        if wrapped && !audio {
            self.transport.defer_start();
            self.awaiting_picture = true;
            self.seek = true;
            self.stop_decode();
        }

        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
        let error = self.error.as_deref().or(self.audio_error.as_deref());
        let Some(PlaybackPanel {
            bounds: panel,
            media,
            timeline,
            controls,
        }) = PlaybackPanel::show(ui, name, audio, error)
        else {
            if real && (wrapped || playing != self.transport.playing()) {
                self.sound_toggle();
            }
            return (None, None);
        };
        if real
            && (self.transport.playing() || playing)
            && let Some(stream) = &mut self.playback
        {
            let cutoff =
                crate::desktop_transport::presentation_cutoff(self.transport.position, &marks);
            let frame = stream.due(cutoff);
            let ready = frame.is_some() || stream.next.is_some();
            if let Some(frame) = frame {
                self.pixels = Some(frame);
            }
            if self.awaiting_picture && ready {
                self.awaiting_picture = false;
                if has_audio {
                    self.sound_toggle();
                } else {
                    self.transport.begin(Instant::now());
                }
            }
        }
        if real && let Some(ready) = self.pixels.take() {
            if let Some(stream) = &mut self.playback {
                stream.native_picture = false;
            }
            let cpu_pixels = match ready {
                ReadyFrame::Gpu(picture) => {
                    if let Some(uploaded) = self.video_gpu.as_mut().and_then(|gpu| {
                        gpu.upload_frame(&picture.frame, picture.rotation, picture.edge)
                    }) {
                        #[cfg(target_os = "linux")]
                        if let Some(stream) = &mut self.playback {
                            stream.native_picture = matches!(
                                picture.frame.as_ref(),
                                assetcraft_hwvideo::PlaybackFrame::GpuBuffer(_)
                            );
                        }
                        self.gpu_texture = Some(uploaded);
                        self.texture = None;
                        None
                    } else {
                        self.gpu_texture = None;
                        if let Some(gpu) = self.video_gpu.as_mut() {
                            gpu.clear();
                        }
                        picture.pixels().ok()
                    }
                }
                ReadyFrame::Cpu(pixels) => {
                    self.gpu_texture = None;
                    Some(pixels)
                }
            };
            if let Some(pixels) = cpu_pixels {
                if let Some(texture) = &mut self.texture {
                    texture.set(pixels, TextureOptions::LINEAR);
                } else {
                    self.texture = Some(ui.ctx().load_texture(
                        "video-frame",
                        pixels,
                        TextureOptions::LINEAR,
                    ));
                }
            }
        }

        let scrub = self.transport.show_timeline(ui, timeline, duration, audio);
        let (marker_seek_ms, comment_edit) = if real && duration > 0 {
            ui.scope_builder(
                egui::UiBuilder::new()
                    .id_salt("player-timed-comment-markers")
                    .max_rect(panel),
                |ui| comments.timeline_markers(ui, panel, scrub.track, duration, writable),
            )
            .inner
        } else {
            (None, None)
        };
        let mut toggle = false;
        let mut waveform_seek = None;
        if media.height() > 10.0 {
            if audio {
                let plot = media.shrink2(egui::vec2(8.0, 6.0));
                let hit = real.then(|| {
                    ui.interact(plot, ui.scope_id().with("audio-waveform"), Sense::click())
                });
                let peaks = self.clip.as_ref().and_then(|clip| clip.waveform.as_deref());
                if let Some(peaks) = peaks {
                    let progress =
                        (scrub.shown as f64 / duration.max(1) as f64).clamp(0.0, 1.0) as f32;
                    paint_waveform(
                        ui,
                        plot,
                        peaks,
                        progress,
                        color(colors.accent.strong),
                        color(colors.text.faint),
                    );
                    if let Some(hit) = hit.filter(|hit| hit.clicked())
                        && let Some(pointer) = hit.interact_pointer_pos()
                    {
                        let part = ((pointer.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
                        waveform_seek = Some((f64::from(part) * duration as f64) as i64);
                    }
                } else if self.started {
                    ui.painter().text(
                        plot.center(),
                        egui::Align2::CENTER_CENTER,
                        "Waveform unavailable",
                        egui::FontId::proportional(12.0),
                        color(colors.text.muted),
                    );
                } else {
                    show_asset_loading(ui, plot, Word::plain("Loading waveform…"));
                }
            } else if let Some((texture_id, size)) = self
                .gpu_texture
                .map(|(id, [w, h])| (id, egui::vec2(w as f32, h as f32)))
                .or_else(|| self.texture.as_ref().map(|t| (t.id(), t.size_vec2())))
            {
                let inner = media.shrink(4.0);
                let scale = (inner.width() / size.x)
                    .min(inner.height() / size.y)
                    .max(0.0);
                let image = Rect::from_center_size(inner.center(), size * scale);
                ui.painter().image(
                    texture_id,
                    image,
                    Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                    Color32::WHITE,
                );
                if real {
                    toggle = ui
                        .interact(media, ui.scope_id().with("video-surface"), Sense::click())
                        .clicked();
                }
            } else if self.error.is_some() {
                ui.painter().text(
                    media.center(),
                    egui::Align2::CENTER_CENTER,
                    "Playback unavailable",
                    egui::FontId::proportional(12.0),
                    color(colors.text.muted),
                );
            } else {
                let label = if self.started {
                    Word::plain("Loading video…")
                } else {
                    Word::plain("Opening video…")
                };
                show_asset_loading(ui, media, label);
            }
        }

        let buttons =
            self.transport
                .show_buttons(ui, controls, duration, if audio { &[] } else { &marks });
        toggle |= buttons.toggle;
        let control_width = (controls.width() * 0.5 - 24.0).clamp(28.0, 164.0);
        let volume = Rect::from_min_max(
            egui::pos2(controls.right() - control_width, controls.top()),
            controls.right_bottom(),
        );
        if has_audio {
            in_room(ui, volume, |ui| {
                ui.horizontal(|ui| {
                    let label = if self.muted { "Unmute" } else { "Mute" };
                    if chrome_icon("track_mute", label)
                        .id(ui.scope_id().with("mute"))
                        .size(ControlSize::Sm)
                        .selected(self.muted)
                        .show(ui)
                        .clicked()
                    {
                        self.muted = !self.muted;
                    }
                    if control_width >= 66.0 {
                        let volume_text = format!("{:.0}%", self.volume * 100.0);
                        let output = Slider::new(Bind::bound(&mut self.volume), 0.0..=1.0)
                            .label(Word::plain("Volume"))
                            .value_text(volume_text)
                            .short(true)
                            .sizing(Sizing::FillWidth)
                            .size(ControlSize::Sm)
                            .enabled(!self.muted)
                            .show(ui);
                        self.volume_control = Some(output.response.id);
                    } else {
                        self.volume_control = None;
                    }
                })
            });
        } else {
            self.volume_control = None;
        }

        if real {
            let marker_seek = marker_seek_ms.map(|ms| {
                i64::try_from(ms)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(1_000_000)
            });
            let seek = marker_seek
                .or(scrub.seek)
                .or(waveform_seek)
                .or(buttons.seek);
            if let Some(next) = seek {
                if !audio {
                    self.transport.pause();
                }
                self.transport.seek(next.clamp(0, duration));
                if !audio {
                    self.seek = true;
                    self.error = None;
                    self.stop_decode();
                }
            }
            if toggle {
                if self.transport.playing() {
                    self.transport.pause();
                } else {
                    if !audio && self.transport.position >= duration {
                        self.seek = true;
                        self.stop_decode();
                    }
                    self.transport.play(duration);
                    if !audio && self.clip.is_some() && !self.has_native_picture() {
                        self.awaiting_picture = true;
                        self.transport.defer_start();
                    }
                    ui.ctx().request_repaint();
                }
            }
            if has_audio {
                self.sound
                    .set_volume(if self.muted { 0.0 } else { self.volume });
            }
            if playing != self.transport.playing() || wrapped || seek.is_some() {
                self.sound_toggle();
                ui.ctx().request_repaint();
            }
        }

        let edge = ((media.width().max(media.height()) * ui.ctx().pixels_per_point()).ceil()
            as u32)
            .clamp(1, 1440);
        // Native VRAM frames survive resize and pause. The bounded queue parks
        // the decoder once full, retaining its reference pictures for resume.
        #[cfg(target_os = "linux")]
        let edge = if self
            .video_gpu
            .as_ref()
            .and_then(VideoGpu::gpu_interop)
            .is_some()
        {
            crate::desktop_video_gpu::MAX_VIDEO_EDGE
        } else {
            edge
        };
        if real && !audio {
            if self
                .playback
                .as_ref()
                .is_some_and(|stream| stream.should_stop(self.transport.playing(), edge))
            {
                self.stop_decode();
                self.last_request = None;
            }
            if self.playback.is_none()
                && self.pending.is_none()
                && let Some(&timestamp) = marks.get(
                    marks
                        .partition_point(|&ns| ns <= self.transport.position)
                        .saturating_sub(1),
                )
                && let Some(session) = self.clip.as_ref().and_then(|clip| clip.session.clone())
            {
                if self.transport.playing() {
                    self.start_playback(session, timestamp, edge);
                } else if self.seek || self.last_request != Some((timestamp, Quality::Still)) {
                    let seek = std::mem::take(&mut self.seek);
                    self.last_request = Some((timestamp, Quality::Still));
                    let use_gpu = self.video_gpu.is_some();
                    let key = self.next_key();
                    self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
                        Update::Frame(
                            session
                                .lock()
                                .map_err(|_| {
                                    ThumbError::Failed("Video decoder is unavailable".into())
                                })
                                .and_then(|mut video| {
                                    video.frame_with(
                                        timestamp,
                                        seek,
                                        Quality::Still,
                                        cancel,
                                        |frame, rotation, edge| {
                                            let picture = PlaybackPicture {
                                                frame: Arc::clone(frame),
                                                rotation,
                                                edge,
                                            };
                                            if use_gpu {
                                                Ok(ReadyFrame::Gpu(Box::new(picture)))
                                            } else {
                                                picture.pixels().map(ReadyFrame::Cpu)
                                            }
                                        },
                                    )
                                }),
                        )
                    });
                }
            }
        }
        (Some(scrub.id), comment_edit)
    }
}

fn paint_waveform(
    ui: &Ui,
    plot: Rect,
    peaks: &[[f32; 2]],
    progress: f32,
    played: Color32,
    pending: Color32,
) {
    if peaks.is_empty() {
        return;
    }
    let columns = (plot.width() / 3.0).round().max(1.0) as usize;
    let center = plot.center().y;
    let peak = peaks
        .iter()
        .flatten()
        .fold(0.0f32, |peak, value| peak.max(value.abs()));
    let amplitude = plot.height() * 0.42 / peak.max(0.15);
    for column in 0..columns {
        let start = column * peaks.len() / columns;
        let end = ((column + 1) * peaks.len() / columns).max(start + 1);
        let [low, high] = peaks[start..end]
            .iter()
            .fold([0.0f32; 2], |[low, high], &[a, b]| {
                [low.min(a), high.max(b)]
            });
        let t = (column as f32 + 0.5) / columns as f32;
        let x = egui::lerp(plot.x_range(), t);
        ui.painter().line_segment(
            [
                egui::pos2(x, center - (high * amplitude).max(0.75)),
                egui::pos2(x, center + (-low * amplitude).max(0.75)),
            ],
            egui::Stroke::new(1.5, if t <= progress { played } else { pending }),
        );
    }
    let x = egui::lerp(plot.x_range(), progress);
    ui.painter()
        .vline(x, plot.y_range(), egui::Stroke::new(1.0, played));
}

fn error_text(error: ThumbError) -> String {
    match error {
        ThumbError::Failed(error) => error,
        ThumbError::Missing => String::from("Original unavailable"),
        _ => String::from("Playback unavailable for this codec or file variant"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_retains_future_frames_and_drops_only_superseded_frames() {
        let (sender, frames) = mpsc::sync_channel(3);
        let mut stream = BufferedPlayback {
            frames,
            next: None,
            native_picture: false,
            clock: Arc::new(AtomicI64::new(0)),
            edge: 1,
        };
        for pts in [12, 31, 83] {
            sender
                .send((
                    pts,
                    ReadyFrame::Cpu(ColorImage::filled([1, 1], Color32::from_gray(pts as u8))),
                ))
                .unwrap();
        }
        assert!(stream.due(0).is_none());
        let ReadyFrame::Cpu(frame) = stream.due(32).unwrap() else {
            panic!("expected CPU frame");
        };
        assert_eq!(frame.pixels[0].r(), 31);
        assert!(stream.due(82).is_none());
        let ReadyFrame::Cpu(frame) = stream.due(83).unwrap() else {
            panic!("expected CPU frame");
        };
        assert_eq!(frame.pixels[0].r(), 83);
        assert!(stream.due(90).is_none());
        assert_eq!(stream.clock.load(Ordering::Relaxed), 90);
    }

    #[test]
    fn rounded_millisecond_timestamps_present_once_per_60hz_refresh() {
        let marks: Vec<i64> = (0..=60).map(|i| (i * 1000 + 30) / 60 * 1_000_000).collect();
        let (sender, frames) = mpsc::sync_channel(marks.len());
        let mut stream = BufferedPlayback {
            frames,
            next: None,
            clock: Arc::new(AtomicI64::new(0)),
            edge: 1,
            native_picture: false,
        };
        for (i, &pts) in marks.iter().enumerate() {
            sender
                .send((
                    pts,
                    ReadyFrame::Cpu(ColorImage::filled([1, 1], Color32::from_gray(i as u8))),
                ))
                .unwrap();
        }
        for i in 0..=60 {
            let now = i * 1_000_000_000 / 60;
            let cutoff = crate::desktop_transport::presentation_cutoff(now, &marks);
            let Some(ReadyFrame::Cpu(frame)) = stream.due(cutoff) else {
                panic!("missed refresh {i}")
            };
            assert_eq!(frame.pixels[0].r(), i as u8);
            assert!(stream.due(cutoff).is_none());
        }
    }

    #[test]
    fn native_pause_keeps_the_next_frame_for_resume() {
        let (sender, frames) = mpsc::sync_channel(1);
        let mut stream = BufferedPlayback {
            frames,
            next: None,
            clock: Arc::new(AtomicI64::new(0)),
            edge: 4096,
            native_picture: true,
        };
        sender
            .send((
                17,
                ReadyFrame::Cpu(ColorImage::filled([1, 1], Color32::BLACK)),
            ))
            .unwrap();
        assert!(stream.due(12).is_none());
        assert!(!stream.should_stop(false, 4096));
        assert!(!stream.should_stop(true, 4096));
        assert!(stream.due(17).is_some());
        stream.native_picture = false;
        assert!(stream.should_stop(false, 4096));
        assert!(stream.should_stop(true, 1440));
    }

    /// Headless release benchmark for a constant-rate MKV with one picture per timestamp.
    /// Wait for actual GPU completion so submission time cannot hide a backlog.
    #[test]
    #[ignore = "requires a GPU and ASSETCRAFT_VIDEO_BENCH pointing to a local MKV"]
    fn benchmark_mkv_playback() {
        use craft::host::queue::Cancel;
        use eframe::egui_wgpu::{RenderState, wgpu};
        let path = PathBuf::from(std::env::var_os("ASSETCRAFT_VIDEO_BENCH").unwrap());
        let edge = std::env::var("ASSETCRAFT_VIDEO_EDGE").map_or(3840, |s| s.parse().unwrap());
        let cancel = Cancel::new();
        let mut video = Video::open(&path, Format::Mkv, &cancel).unwrap();
        let state = futures_executor::block_on(RenderState::create(
            &Default::default(),
            &wgpu::Instance::default(),
            None,
            Default::default(),
        ))
        .unwrap();
        let mut gpu = VideoGpu::new(&state, &Context::default()).unwrap();
        #[cfg(target_os = "linux")]
        video.set_gpu_interop(gpu.gpu_interop());
        let (sender, frames) = mpsc::sync_channel(4);
        let mut stream = BufferedPlayback {
            frames,
            next: None,
            native_picture: false,
            clock: Arc::new(AtomicI64::new(0)),
            edge,
        };
        let mut samples = Vec::new();
        let mut totals = [0.0; 3];
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut zero_copy_frames = 0usize;
        for (i, &target) in video.timeline().iter().take(610).enumerate() {
            let start = Instant::now();
            let picture = (0..64)
                .find_map(|attempt| {
                    match video
                        .playback_picture(target, i == 0 && attempt == 0, edge, &cancel)
                        .unwrap()
                    {
                        FrameUpdate::Ready(Some(p)) => Some(p),
                        FrameUpdate::Ready(None) => panic!("missing frame at {target}"),
                        _ => None,
                    }
                })
                .expect("decoder failed to advance");
            assert_eq!(picture.timestamp(-1), target);
            #[cfg(target_os = "linux")]
            if matches!(
                picture.frame.as_ref(),
                assetcraft_hwvideo::PlaybackFrame::GpuBuffer(_)
            ) {
                zero_copy_frames += 1;
            }
            let decoded = Instant::now();
            sender.send((target, ReadyFrame::Gpu(picture))).unwrap();
            let Some(ReadyFrame::Gpu(picture)) = stream.due(target) else {
                panic!("missing due frame")
            };
            let due = Instant::now();
            let (_, size) = gpu
                .upload_frame(&picture.frame, picture.rotation, picture.edge)
                .unwrap();
            if i == 0 {
                eprintln!("Output {size:?}");
            }
            state
                .device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            let end = Instant::now();
            if i >= 10 {
                for (total, elapsed) in
                    totals
                        .iter_mut()
                        .zip([decoded - start, due - decoded, end - due])
                {
                    *total += elapsed.as_secs_f64() * 1000.0;
                }
                samples.push((end - start).as_secs_f64() * 1000.0);
            }
        }
        samples.sort_by(f64::total_cmp);
        let n = samples.len();
        assert!(n > 0);
        eprintln!(
            "{n} frames (zero-copy VRAM: {zero_copy_frames}), mean ms [decode, queue, GPU] {:?}, total p95 {:.3} ms, over 16.67 ms {}",
            totals.map(|t| t / n as f64),
            samples[n * 95 / 100],
            samples.iter().filter(|&&ms| ms > 1000.0 / 60.0).count()
        );
    }
}
