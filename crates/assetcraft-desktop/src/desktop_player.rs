use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

use assetcraft::{Format, local_file};
use craft::behavior::EditPolicy;
use craft::browse::thumbs::ThumbError;
use craft::egui::{
    self, Color32, ColorImage, Context, Id, Rect, Sense, TextureHandle, TextureOptions, Ui,
};
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::i18n::Word;
use craft::image_codecs::Image;
use craft::theme::{
    ControlSize, Srgba, TypeRole,
    variant::{Tone, Variant},
};
use craft::ui::contract::{Bind, Props, Show, ShowContainer, Sizing, Trigger};
use craft::ui::display::{Elide, Text};
use craft::ui::menu::{Menu, MenuItem};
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
    desktop_thumbnails::decode_preview,
    desktop_transport::Transport,
    desktop_video::stream::{FrameUpdate, Quality, Video},
};

type Session = Arc<Mutex<Video>>;

struct Clip {
    session: Option<Session>,
    marks: Arc<[i64]>,
    duration: i64,
    audio_offset: Option<i64>,
    waveform: Option<Waveform>,
}

enum Update {
    Opened {
        clip: Option<Clip>,
        frame: Option<Box<Image>>,
        error: Option<String>,
    },
    Frame(Result<FrameUpdate, ThumbError>),
}

pub struct Player {
    jobs: JobQueue<u64, Update>,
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
    pixels: Option<ColorImage>,
    texture: Option<TextureHandle>,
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
        }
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
                let mut video = Video::open(&path, format, cancel)?;
                let first = loop {
                    if let FrameUpdate::Ready(frame) =
                        video.frame(0, false, Quality::Still, cancel)?
                    {
                        break frame.ok_or(ThumbError::Unsupported)?;
                    }
                };
                Ok::<_, ThumbError>((
                    Clip {
                        marks: video.timeline(),
                        duration: video.duration(),
                        audio_offset: video.audio_offset(),
                        waveform: None,
                        session: Some(Arc::new(Mutex::new(video))),
                    },
                    Some(first),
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
                        .then(|| decode_preview(&path, format, cancel).ok())
                        .flatten()
                        .map(|preview| Box::new(preview.image));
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
                        self.set_pixels(*frame);
                    }
                    announcement = Some(if self.clip.is_some() {
                        Word::plain("Player ready")
                    } else {
                        Word::plain("Playback unavailable")
                    });
                }
                Update::Frame(Ok(FrameUpdate::Ready(Some(frame)))) => self.set_pixels(*frame),
                Update::Frame(Ok(FrameUpdate::Ready(None))) => {}
                Update::Frame(Ok(FrameUpdate::Pending)) => self.last_request = None,
                Update::Frame(Err(error)) => {
                    self.error = Some(error_text(error));
                    self.transport.pause();
                    self.sound.stop();
                    announcement = Some(Word::plain("Could not decode video frame"));
                }
            }
        }
        announcement
    }

    fn set_pixels(&mut self, image: Image) {
        let (w, h) = image.dimensions();
        self.pixels = Some(ColorImage::from_rgba_unmultiplied(
            [w as usize, h as usize],
            &image.to_rgba8(),
        ));
    }

    fn stop_decode(&mut self) {
        self.jobs.reprioritize(|_, _| None);
        self.pending = None;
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
    }

    fn sound_toggle(&mut self) {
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

    pub fn pause(&mut self) {
        if self.transport.playing() {
            self.transport.pause();
            let audio = self
                .source
                .as_ref()
                .is_some_and(|(_, format)| format.is_audio());
            if !audio {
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
        let real = !craft::ui::runtime::measure::active(ui.ctx());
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
            self.seek = true;
            self.stop_decode();
        }

        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
        let room = ui.available_rect_before_wrap();
        if room.width() < 80.0 || room.height() < 120.0 {
            if real && (wrapped || playing != self.transport.playing()) {
                self.sound_toggle();
            }
            return (None, None);
        }
        if real && let Some(pixels) = self.pixels.take() {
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

        let pad = env.tokens.space.pad.regular;
        let max_width = if audio {
            760.0
        } else {
            (room.width() - 2.0 * pad).max(80.0)
        };
        let max_height = if audio {
            320.0
        } else {
            (room.height() - 2.0 * pad).max(120.0)
        };
        let width = (room.width() - 2.0 * pad).clamp(80.0, max_width);
        let height = (room.height() - 2.0 * pad).clamp(120.0, max_height);
        let panel = Rect::from_center_size(room.center(), egui::vec2(width, height));
        let radius = crate::UiTokens::corner(env.tokens.shape.radius.panel);
        ui.painter().rect(
            panel,
            radius,
            color(colors.surface.panel),
            egui::Stroke::new(1.0, color(colors.line.border)),
            egui::StrokeKind::Inside,
        );
        let content = panel.shrink2(egui::vec2(pad.min(width * 0.08), pad.min(height * 0.06)));
        let band = |top, bottom| {
            Rect::from_min_max(
                egui::pos2(content.left(), top),
                egui::pos2(content.right(), bottom),
            )
        };
        let header = band(content.top(), content.top() + 44.0);
        in_room(ui, header, |ui| {
            Text::new(name.to_owned())
                .role(TypeRole::Heading)
                .elide(Elide::Middle)
                .show(ui);
            if let Some(message) = self.error.as_ref().or(self.audio_error.as_ref()) {
                Text::new(message.clone())
                    .role(TypeRole::Caption)
                    .tone(Tone::Bad)
                    .elide(Elide::End)
                    .show(ui);
            }
        });

        let controls = band(content.bottom() - 34.0, content.bottom());
        let timeline = band(controls.top() - 34.0, controls.top());
        let time_width = (timeline.width() * 0.22).min(66.0);
        let track = timeline.shrink2(egui::vec2(time_width + 3.0, 0.0));
        let mut position = self.transport.position as f64 / 1e9;
        let scrub = in_room(ui, track, |ui| {
            Slider::new(
                Bind::bound(&mut position).policy(EditPolicy::OnCommit),
                0.0..=(duration.max(1) as f64 / 1e9),
            )
            .label(Word::plain("Playback position"))
            .value_text(media_timestamp(self.transport.position, duration, audio))
            .sizing(Sizing::FillWidth)
            .enabled(duration > 0)
            .show(ui)
        });
        let (marker_seek_ms, comment_edit) = if real && duration > 0 {
            ui.scope_builder(
                egui::UiBuilder::new()
                    .id_salt("player-timed-comment-markers")
                    .max_rect(panel),
                |ui| comments.timeline_markers(ui, panel, track, duration, writable),
            )
            .inner
        } else {
            (None, None)
        };
        let shown = scrub
            .shown
            .as_ref()
            .and_then(|value| value.same())
            .map_or(self.transport.position, |seconds| (**seconds * 1e9) as i64);
        let time_font = egui::FontId::monospace(if time_width < 52.0 { 10.0 } else { 12.0 });
        for (x, align, value) in [
            (timeline.left(), egui::Align2::LEFT_CENTER, shown),
            (timeline.right(), egui::Align2::RIGHT_CENTER, duration),
        ] {
            ui.painter().text(
                egui::pos2(x, timeline.center().y),
                align,
                media_timestamp(value, duration, audio),
                time_font.clone(),
                color(colors.text.muted),
            );
        }

        let media = band(header.bottom() + 4.0, timeline.top() - 4.0);
        let mut toggle = false;
        let mut waveform_seek = None;
        if media.height() > 10.0 {
            ui.painter()
                .rect_filled(media, radius, color(colors.surface.sunken));
            if audio {
                let plot = media.shrink2(egui::vec2(8.0, 6.0));
                let hit = ui.interact(plot, ui.scope_id().with("audio-waveform"), Sense::click());
                let peaks = self.clip.as_ref().and_then(|clip| clip.waveform.as_deref());
                if let Some(peaks) = peaks {
                    let progress = (shown as f64 / duration.max(1) as f64).clamp(0.0, 1.0) as f32;
                    paint_waveform(
                        ui,
                        plot,
                        peaks,
                        progress,
                        color(colors.accent.strong),
                        color(colors.text.faint),
                    );
                    if hit.clicked()
                        && let Some(pointer) = hit.interact_pointer_pos()
                    {
                        let part = ((pointer.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
                        waveform_seek = Some((f64::from(part) * duration as f64) as i64);
                    }
                } else {
                    let message = if self.started {
                        "Waveform unavailable"
                    } else {
                        "Loading waveform…"
                    };
                    ui.painter().text(
                        plot.center(),
                        egui::Align2::CENTER_CENTER,
                        message,
                        egui::FontId::proportional(12.0),
                        color(colors.text.muted),
                    );
                }
            } else if let Some(texture) = &self.texture {
                let inner = media.shrink(4.0);
                let size = texture.size_vec2();
                let scale = (inner.width() / size.x)
                    .min(inner.height() / size.y)
                    .max(0.0);
                let image = Rect::from_center_size(inner.center(), size * scale);
                ui.painter().image(
                    texture.id(),
                    image,
                    Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                    Color32::WHITE,
                );
                let hit = ui.interact(media, ui.scope_id().with("video-surface"), Sense::click());
                toggle = hit.clicked();
            } else {
                let message = if !self.started {
                    "Opening video…"
                } else if self.error.is_some() {
                    "Playback unavailable"
                } else {
                    "Loading video…"
                };
                ui.painter().text(
                    media.center(),
                    egui::Align2::CENTER_CENTER,
                    message,
                    egui::FontId::proportional(12.0),
                    color(colors.text.muted),
                );
            }
        }

        let mut restart = false;
        let mut frame_seek = None;
        let (icon, label) = if self.transport.playing() {
            ("pause", "Pause")
        } else {
            ("play", "Play")
        };
        let next = marks.partition_point(|&ns| ns <= self.transport.position);
        let actions = Rect::from_min_size(
            controls.left_top(),
            egui::vec2((controls.width() * 0.5 - 24.0).max(28.0), controls.height()),
        );
        in_room(ui, actions, |ui| {
            ui.horizontal(|ui| {
                if !audio && marks.len() > 1 && actions.width() < 140.0 {
                    let opener = chrome_icon("chevron_down", "Playback actions")
                        .size(ControlSize::Sm)
                        .show(ui);
                    Menu::new(Word::plain("Playback actions"))
                        .opened_by(&opener, Trigger::Click)
                        .show(ui, |ui, _| {
                            restart = MenuItem::new(Word::plain("Restart"))
                                .enabled(duration > 0)
                                .show(ui)
                                .ran;
                            if MenuItem::new(Word::plain("Loop"))
                                .check(self.transport.looping)
                                .enabled(duration > 0)
                                .show(ui)
                                .ran
                            {
                                self.transport.looping = !self.transport.looping;
                            }
                            if MenuItem::new(Word::plain("Previous frame"))
                                .enabled(duration > 0)
                                .show(ui)
                                .ran
                            {
                                frame_seek = Some(marks[next.saturating_sub(2)]);
                            }
                            if MenuItem::new(Word::plain("Next frame"))
                                .enabled(duration > 0)
                                .show(ui)
                                .ran
                            {
                                frame_seek = marks.get(next).or_else(|| marks.last()).copied();
                            }
                        });
                    return;
                }
                if actions.width() >= 59.0 {
                    restart = chrome_icon("arrow_left_fixed", "Restart")
                        .size(ControlSize::Sm)
                        .enabled(duration > 0)
                        .show(ui)
                        .clicked();
                }
                if chrome_icon("reset", "Loop")
                    .size(ControlSize::Sm)
                    .selected(self.transport.looping)
                    .enabled(duration > 0)
                    .show(ui)
                    .clicked()
                {
                    self.transport.looping = !self.transport.looping;
                }
                if !audio && marks.len() > 1 && actions.width() >= 140.0 {
                    if chrome_icon("step_back", "Previous frame")
                        .size(ControlSize::Sm)
                        .enabled(duration > 0)
                        .show(ui)
                        .clicked()
                    {
                        frame_seek = Some(marks[next.saturating_sub(2)]);
                    }
                    if chrome_icon("step_forward", "Next frame")
                        .size(ControlSize::Sm)
                        .enabled(duration > 0)
                        .show(ui)
                        .clicked()
                    {
                        frame_seek = marks.get(next).copied().or_else(|| marks.last().copied());
                    }
                }
            });
        });
        let can_play = duration > 0;
        let play = Rect::from_center_size(controls.center(), egui::Vec2::splat(32.0));
        ui.painter()
            .circle_filled(play.center(), 16.0, color(colors.state.selected));
        in_room(ui, play, |ui| {
            toggle |= chrome_icon(icon, label)
                .id(ui.scope_id().with("play-pause"))
                .variant(Variant::PRIMARY)
                .enabled(can_play)
                .show_at(ui, play.shrink(4.0))
                .clicked();
        });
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
                .or_else(|| scrub.events.committed().map(|time| (*time * 1e9) as i64))
                .or(waveform_seek)
                .or(frame_seek)
                .or(restart.then_some(0));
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
                    if !audio {
                        self.stop_decode();
                        self.last_request = None;
                    }
                } else {
                    if !audio {
                        self.seek |= self.transport.position >= duration;
                    }
                    self.transport.play(duration);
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

        if !audio
            && real
            && self.pending.is_none()
            && let Some(&timestamp) = marks.get(
                marks
                    .partition_point(|&ns| ns <= self.transport.position)
                    .saturating_sub(1),
            )
            && (self.seek || self.last_request != Some((timestamp, self.quality())))
            && let Some(session) = self.clip.as_ref().and_then(|clip| clip.session.clone())
        {
            let seek = std::mem::take(&mut self.seek);
            self.last_request = Some((timestamp, self.quality()));
            let key = self.next_key();
            let quality = self.quality();
            self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
                Update::Frame(
                    session
                        .lock()
                        .map_err(|_| ThumbError::Failed("Video decoder is unavailable".into()))
                        .and_then(|mut video| video.frame(timestamp, seek, quality, cancel)),
                )
            });
        }
        (Some(scrub.response.id), comment_edit)
    }

    fn quality(&self) -> Quality {
        if self.transport.playing() {
            Quality::Playback
        } else {
            Quality::Still
        }
    }
}

fn media_timestamp(ns: i64, duration: i64, audio: bool) -> String {
    let seconds = ns.max(0) / 1_000_000_000;
    let mut text = if duration >= 3_600_000_000_000 {
        format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    };
    if !audio {
        use std::fmt::Write;
        let _ = write!(text, ".{:03}", ns.max(0) / 1_000_000 % 1000);
    }
    text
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
