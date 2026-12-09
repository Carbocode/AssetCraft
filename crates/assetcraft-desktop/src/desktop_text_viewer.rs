use std::{io, path::PathBuf};

use assetcraft::text_preview::TextPreview;
use craft::egui::{
    Color32, Context, Frame, Id, Margin, ScrollArea, Stroke, TextEdit, TextStyle, Ui,
};
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::i18n::Word;
use craft::theme::{ControlSize, Srgba, TypeRole, variant::Tone};
use craft::ui::buttons::Button;
use craft::ui::contract::{Props, Show};
use craft::ui::display::{Shade, Text};
use craft::ui::notices::Notice;
use craft::ui::runtime::env::{Env, Label};

pub(super) struct TextViewer {
    jobs: JobQueue<u64, io::Result<TextPreview>>,
    key: u64,
    preview: Option<io::Result<TextPreview>>,
    field: Option<Id>,
}

impl TextViewer {
    pub(super) fn new(host: &Host, wake: Wake) -> Self {
        Self {
            jobs: JobQueue::new(
                host.jobs_shared().clone(),
                wake,
                QueueOptions {
                    lanes: 1,
                    name: "Load text preview",
                    ..Default::default()
                },
            ),
            key: 0,
            preview: None,
            field: None,
        }
    }

    pub(super) fn close(&mut self) {
        self.jobs.reprioritize(|_, _| None);
        self.key = self.key.wrapping_add(1);
        self.preview = None;
        self.field = None;
    }

    pub(super) fn open(&mut self, path: PathBuf) {
        self.jobs.submit(self.key, Priority::VISIBLE, move |_| {
            TextPreview::open(&path)
        });
    }

    pub(super) fn receive(&mut self) -> Option<Word> {
        let mut announcement = None;
        while let Some(job) = self.jobs.try_recv() {
            if job.key == self.key {
                announcement = Some(Word::plain(if job.result.is_ok() {
                    "Text preview ready"
                } else {
                    "Could not open text preview"
                }));
                self.preview = Some(job.result);
            }
        }
        announcement
    }

    pub(super) fn focused(&self, ctx: &Context) -> bool {
        self.field
            .is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)))
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        let Some(preview) = &self.preview else {
            super::show_asset_loading(
                ui,
                ui.available_rect_before_wrap(),
                Word::plain("Loading text…"),
            );
            return;
        };
        let preview = match preview {
            Ok(preview) => preview,
            Err(error) => {
                Notice::new(Tone::Bad, Word::plain("Could not open text preview"))
                    .lines([error.to_string()])
                    .show(ui);
                return;
            }
        };
        if preview.text.is_empty() {
            Text::new(Word::plain("Empty file"))
                .shade(Shade::Muted)
                .show(ui);
            return;
        }
        if craft::ui::runtime::measure::active(ui.ctx()) || ui.is_sizing_pass() {
            return;
        }
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
        let padding = Margin::same(crate::panel_padding(ui));
        let label = Label::from(Word::plain("Text preview")).resolved(&env.words);
        ui.push_id(("text-preview", self.key), |ui| {
            Frame::new().inner_margin(padding).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if Button::new(Word::plain("Copy text"))
                        .size(ControlSize::Sm)
                        .show(ui)
                        .clicked()
                    {
                        ui.ctx().copy_text(preview.text.clone());
                    }
                    if preview.truncated {
                        Text::new(Word::plain("Showing the first 128 KiB"))
                            .role(TypeRole::Caption)
                            .shade(Shade::Muted)
                            .show(ui);
                    }
                });
                ui.add_space(env.tokens.space.gap.item);
                Frame::new()
                    .fill(color(colors.surface.panel))
                    .stroke(Stroke::new(1.0, color(colors.line.border)))
                    .corner_radius(crate::UiTokens::corner(env.tokens.shape.radius.panel))
                    .show(ui, |ui| {
                        ScrollArea::vertical()
                            .auto_shrink([false; 2])
                            .show(ui, |ui| {
                                let mut text = preview.text.as_str();
                                let response = ui.add(
                                    TextEdit::multiline(&mut text)
                                        .id_salt("text-content")
                                        .font(TextStyle::Monospace)
                                        .text_color(color(colors.text.normal))
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(1)
                                        .frame(Frame::new().inner_margin(padding)),
                                );
                                ui.ctx().accesskit_node_builder(response.id, |node| {
                                    node.set_label(label.as_str())
                                });
                                self.field = Some(response.id);
                            });
                    });
            });
        });
    }
}
