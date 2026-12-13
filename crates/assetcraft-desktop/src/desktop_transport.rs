use std::time::{Duration, Instant};

use craft::behavior::EditPolicy;
use craft::egui::{self, Color32, Id, Rect, Ui};
use craft::i18n::Word;
use craft::theme::{
    ControlSize, Srgba, TypeRole,
    variant::{Tone, Variant},
};
use craft::ui::contract::{Bind, Props, Show, ShowContainer, Sizing, Trigger};
use craft::ui::display::{Elide, Text};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::runtime::env::{Env, in_room};
use craft::ui::value_drag::Slider;

use crate::chrome_icon;

#[derive(Default)]
pub struct Transport {
    pub position: i64,
    pub looping: bool,
    anchor: Option<(Instant, i64)>,
    waiting: bool,
}

pub struct Timeline {
    pub id: Id,
    pub track: Rect,
    pub shown: i64,
    pub seek: Option<i64>,
}

pub struct Input {
    pub toggle: bool,
    pub seek: Option<i64>,
}

// Millisecond container timestamps alternate between 16 and 17 ms at
// 60 fps. Allow one timestamp tick of rounding without moving the audio clock.
pub(super) fn presentation_cutoff(position: i64, frames: &[i64]) -> i64 {
    let next = frames.partition_point(|&frame| frame <= position);
    if next > 0
        && next < frames.len()
        && frames[next].saturating_sub(frames[next - 1]) <= 20_000_000
    {
        position.saturating_add(1_000_000)
    } else {
        position
    }
}

impl Transport {
    pub fn playing(&self) -> bool {
        self.waiting || self.anchor.is_some()
    }

    pub fn pause(&mut self) {
        self.anchor = None;
        self.waiting = false;
    }

    pub fn play(&mut self, duration: i64) {
        if self.position >= duration {
            self.position = 0;
        }
        self.begin(Instant::now());
    }

    pub fn defer_start(&mut self) {
        self.anchor = None;
        self.waiting = true;
    }

    pub fn begin(&mut self, at: Instant) {
        self.waiting = false;
        self.anchor = Some((at, self.position));
    }

    pub fn waiting(&self) -> bool {
        self.waiting
    }

    pub fn seek(&mut self, position: i64) {
        self.position = position.max(0);
        if self.playing() {
            self.waiting = false;
            self.anchor = Some((Instant::now(), self.position));
        }
    }

    /// Advance the playhead, reporting when the decoder must jump back to the start.
    pub fn advance_audio(&mut self, ui: &Ui, duration: i64) {
        self.advance(ui, duration, &[], true);
    }

    pub fn advance_at_frames(&mut self, ui: &Ui, duration: i64, frames: &[i64]) -> bool {
        self.advance(ui, duration, frames, false)
    }

    fn advance(&mut self, ui: &Ui, duration: i64, frames: &[i64], wait_for_audio: bool) -> bool {
        let Some((started, initial)) = self.anchor else {
            return false;
        };
        let now = Instant::now();
        if now < started {
            ui.ctx().request_repaint_after(started - now);
            return false;
        }
        if duration <= 0 {
            self.position = 0;
            self.pause();
            return false;
        }
        let elapsed = i64::try_from((now - started).as_nanos()).unwrap_or(i64::MAX);
        let time = initial.saturating_add(elapsed);
        if time >= duration && (wait_for_audio || !self.looping) {
            self.position = duration;
            if !wait_for_audio {
                self.pause();
            }
        } else {
            self.position = time.rem_euclid(duration.max(1));
            let delay = if frames.is_empty() {
                Duration::from_millis(20)
            } else {
                let cutoff = presentation_cutoff(self.position, frames);
                let next = frames.partition_point(|&frame| frame <= cutoff);
                let deadline = frames.get(next).copied().unwrap_or(duration).min(duration);
                Duration::from_nanos(deadline.saturating_sub(self.position).max(1) as u64)
            };
            // Let vsync pace imminent video frames. A timer for the full
            // interval can wake after the compositor's submission deadline.
            if !frames.is_empty() && delay <= Duration::from_millis(20) {
                ui.ctx().request_repaint();
            } else {
                ui.ctx().request_repaint_after(delay);
            }
            if time >= duration {
                self.anchor = Some((now, self.position));
                return true;
            }
        }
        false
    }

    pub fn show_timeline(
        &self,
        ui: &mut Ui,
        timeline: Rect,
        duration: i64,
        audio: bool,
    ) -> Timeline {
        let colors = &Env::of(ui).tokens.color;
        let time_width = (timeline.width() * 0.22).min(66.0);
        let track = timeline.shrink2(egui::vec2(time_width + 3.0, 0.0));
        let mut position = self.position as f64 / 1e9;
        let scrub = in_room(ui, track, |ui| {
            Slider::new(
                Bind::bound(&mut position).policy(EditPolicy::OnCommit),
                0.0..=(duration.max(1) as f64 / 1e9),
            )
            .label(Word::plain("Playback position"))
            .value_text(media_timestamp(self.position, duration, audio))
            .sizing(Sizing::FillWidth)
            .enabled(duration > 0)
            .show(ui)
        });
        let shown = scrub
            .shown
            .as_ref()
            .and_then(|value| value.same())
            .map_or(self.position, |seconds| (**seconds * 1e9) as i64);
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
                Color32::from(Srgba::from(colors.text.muted)),
            );
        }
        Timeline {
            id: scrub.response.id,
            track,
            shown,
            seek: scrub.events.committed().map(|time| (*time * 1e9) as i64),
        }
    }

    pub fn show_buttons(
        &mut self,
        ui: &mut Ui,
        controls: Rect,
        duration: i64,
        marks: &[i64],
    ) -> Input {
        let colors = &Env::of(ui).tokens.color;
        let mut toggle = false;
        let mut restart = false;
        let mut frame_seek = None;
        let (icon, label) = if self.playing() {
            ("pause", "Pause")
        } else {
            ("play", "Play")
        };
        let next = marks.partition_point(|&ns| ns <= self.position);
        let actions = Rect::from_min_size(
            controls.left_top(),
            egui::vec2((controls.width() * 0.5 - 24.0).max(28.0), controls.height()),
        );
        in_room(ui, actions, |ui| {
            ui.horizontal(|ui| {
                if marks.len() > 1 && actions.width() < 140.0 {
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
                                .check(self.looping)
                                .enabled(duration > 0)
                                .show(ui)
                                .ran
                            {
                                self.looping = !self.looping;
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
                    .selected(self.looping)
                    .enabled(duration > 0)
                    .show(ui)
                    .clicked()
                {
                    self.looping = !self.looping;
                }
                if marks.len() > 1 && actions.width() >= 140.0 {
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
        ui.painter().circle_filled(
            play.center(),
            16.0,
            Color32::from(Srgba::from(colors.state.selected)),
        );
        in_room(ui, play, |ui| {
            toggle = chrome_icon(icon, label)
                .id(ui.scope_id().with("play-pause"))
                .variant(Variant::PRIMARY)
                .enabled(can_play)
                .show_at(ui, play.shrink(4.0))
                .clicked();
        });
        Input {
            toggle,
            seek: frame_seek.or(restart.then_some(0)),
        }
    }
}

pub struct PlaybackPanel {
    pub bounds: Rect,
    pub media: Rect,
    pub timeline: Rect,
    pub controls: Rect,
}

impl PlaybackPanel {
    pub fn show(ui: &mut Ui, name: &str, audio: bool, error: Option<&str>) -> Option<Self> {
        let room = ui.available_rect_before_wrap();
        if room.width() < 80.0 || room.height() < 120.0 {
            return None;
        }
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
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
            if let Some(message) = error {
                Text::new(message.to_owned())
                    .role(TypeRole::Caption)
                    .tone(Tone::Bad)
                    .elide(Elide::End)
                    .show(ui);
            }
        });

        let controls = band(content.bottom() - 34.0, content.bottom());
        let timeline = band(controls.top() - 34.0, controls.top());
        let media = band(header.bottom() + 4.0, timeline.top() - 4.0);
        if media.height() > 10.0 {
            ui.painter()
                .rect_filled(media, radius, color(colors.surface.sunken));
        }
        Some(Self {
            bounds: panel,
            media,
            timeline,
            controls,
        })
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
