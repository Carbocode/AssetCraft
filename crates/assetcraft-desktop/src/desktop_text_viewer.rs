use std::{
    collections::HashMap,
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use assetcraft::text_preview::TextPreview;
use craft::egui::{
    self, Align2, Color32, Context, CursorIcon, FontId, Frame, Id, Key, Margin, Modifiers, Rect,
    ScrollArea, Sense, Stroke, TextStyle, Ui, UiBuilder, Vec2,
    epaint::text::{Galley, LayoutJob, TextFormat, cursor::CCursor},
};
use craft::host::queue::{Cancel, JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::i18n::Word;
use craft::theme::{ControlSize, Srgba, TypeRole, ensure_contrast, variant::Tone};
use craft::ui::buttons::ToggleButton;
use craft::ui::contract::{Bind, Props, Show, ShowContainer};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::notices::Notice;
use craft::ui::runtime::{
    env::{Env, Label},
    focus,
};
use craft::ui::value_drag::{Slider, SliderScale};
use unicode_width::UnicodeWidthStr;

use crate::desktop_text_syntax::{self, Syntax, SyntaxSpan, TONES, line_body};
#[path = "desktop_text_minimap.rs"]
mod minimap;
use minimap::Minimap;
#[path = "desktop_text_render.rs"]
mod rendered;
use rendered::Rendered;

struct Line {
    bytes: Range<usize>,
    spans: Vec<SyntaxSpan>,
}

struct Document {
    preview: TextPreview,
    lines: Vec<Line>,
    columns: usize,
    minimap: Minimap,
    rendered: Option<Rendered>,
}

impl Document {
    fn open(path: &Path, name: &Path, cancel: &Cancel) -> io::Result<Self> {
        let preview = TextPreview::open(path)?;
        let mut lines = Vec::new();
        let mut columns = 0;
        let mut offset = 0;
        for line in preview.text.split_inclusive('\n') {
            if cancel.is_cancelled() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let display = line_body(line);
            columns = columns
                .max(display.width() + display.bytes().filter(|&ch| ch == b'\t').count() * 4);
            lines.push(Line {
                bytes: offset..offset + display.len(),
                spans: Vec::new(),
            });
            offset += line.len();
        }
        if lines.is_empty() || preview.text.ends_with('\n') {
            lines.push(Line {
                bytes: offset..offset,
                spans: Vec::new(),
            });
        }
        let minimap = Minimap::new(&preview.text);
        let rendered = Rendered::parse(&preview.text, name, cancel);
        Ok(Self {
            preview,
            lines,
            columns,
            minimap,
            rendered,
        })
    }
}

fn highlight(text: &str, name: &Path, cancel: &Cancel) -> Vec<Vec<SyntaxSpan>> {
    let Some(mut syntax) = Syntax::for_path(name) else {
        return Vec::new();
    };
    text.split_inclusive('\n')
        .take_while(|_| !cancel.is_cancelled())
        .map(|line| syntax.spans(line, line_body(line).len()))
        .collect()
}

#[derive(Clone, PartialEq)]
struct TextLook {
    font: FontId,
    palette: [Color32; TONES],
    scale: f32,
}

#[derive(Default)]
struct Editor {
    field: Option<Id>,
    anchor: usize,
    caret: usize,
    look: Option<TextLook>,
    rows: HashMap<usize, Arc<Galley>>,
    scroll_to_row: Option<f32>,
    first_visible_row: f32,
}

impl Editor {
    fn show(&mut self, ui: &mut Ui, document: &Document, key: u64, zoom: f64) {
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
        let surface = colors.surface.panel;
        let palette = desktop_text_syntax::palette(colors);
        let mut font = TextStyle::Monospace.resolve(ui.style());
        font.size *= zoom as f32;
        let look = TextLook {
            font: font.clone(),
            palette,
            scale: ui.ctx().pixels_per_point(),
        };
        if self.look.as_ref() != Some(&look) {
            self.rows.clear();
            self.look = Some(look);
        }
        let row_height = ui.fonts_mut(|fonts| fonts.row_height(&font)) + 3.0;
        let digit_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
        let pad = env.tokens.space.pad.control;
        let gutter =
            (document.lines.len().to_string().len().max(2) as f32 * digit_width) + 2.0 * pad;
        let padding = Margin::same(crate::panel_padding(ui));
        let label = Label::from(Word::plain("Text preview")).resolved(&env.words);
        let ink = color(ensure_contrast(
            colors.text.muted,
            colors.surface.canvas,
            4.5,
        ));
        let divider = Stroke::new(1.0, color(colors.line.border));
        let text = &document.preview.text;
        ui.push_id(("text-preview", key), |ui| {
            Frame::new().inner_margin(padding).show(ui, |ui| {
                let footer = if document.preview.truncated {
                    env.tokens.size.control.sm
                } else {
                    0.0
                };
                let scroll_height = (ui.available_height() - footer).max(0.0);
                Frame::new()
                    .fill(color(surface))
                    .stroke(divider)
                    .corner_radius(crate::UiTokens::corner(env.tokens.shape.radius.panel))
                    .show(ui, |ui| {
                        let room = ui.available_rect_before_wrap();
                        if !room.is_positive() || scroll_height <= 0.0 {
                            return;
                        }
                        ui.set_min_size(egui::vec2(room.width(), scroll_height));
                        let minimap_width = if room.width() >= 320.0 {
                            (room.width() * 0.14).clamp(68.0, 144.0)
                        } else {
                            0.0
                        };
                        let editor = Rect::from_min_max(
                            room.min,
                            egui::pos2(room.right() - minimap_width, room.top() + scroll_height),
                        );
                        let mut scroll = ScrollArea::both()
                            .auto_shrink([false; 2])
                            .max_width(editor.width())
                            .max_height(editor.height());
                        if let Some(first_row) = self.scroll_to_row.take() {
                            scroll = scroll.vertical_scroll_offset(first_row * row_height);
                        }
                        let output = ui
                            .scope_builder(
                                UiBuilder::new().id_salt("editor-scroll").max_rect(editor),
                                |ui| {
                                    ui.shrink_clip_rect(editor);
                                    scroll.show_viewport(ui, |ui, viewport| {
                                        let origin = ui.max_rect().min;
                                        let height =
                                            document.lines.len() as f32 * row_height + pad * 2.0;
                                        let width = gutter
                                            + pad * 2.0
                                            + document.columns as f32 * digit_width;
                                        ui.set_min_size(egui::vec2(width, height));
                                        let visible = viewport.translate(origin.to_vec2());
                                        let first =
                                            ((viewport.top() - pad) / row_height).floor().max(0.0)
                                                as usize;
                                        let end = (((viewport.bottom() - pad) / row_height).ceil()
                                            as usize
                                            + 1)
                                        .min(document.lines.len());
                                        let range = first.min(end)..end;
                                        self.rows.retain(|row, _| range.contains(row));
                                        for row in range.clone() {
                                            self.rows.entry(row).or_insert_with(|| {
                                                let line = &document.lines[row];
                                                let value = &text[line.bytes.clone()];
                                                let mut job = LayoutJob::default();
                                                desktop_text_syntax::append_line(
                                                    &mut job,
                                                    value,
                                                    &line.spans,
                                                    &TextFormat::simple(font.clone(), palette[0]),
                                                    &palette,
                                                );
                                                ui.fonts_mut(|fonts| fonts.layout_job(job))
                                            });
                                        }
                                        let text_left = origin.x + gutter + pad;
                                        let text_top = origin.y + pad;
                                        let hit = Rect::from_min_max(
                                            visible.min + egui::vec2(gutter, 0.0),
                                            visible.max,
                                        );
                                        let response = ui
                                            .interact(
                                                hit,
                                                ui.make_persistent_id("select-text"),
                                                Sense::click_and_drag(),
                                            )
                                            .on_hover_cursor(CursorIcon::Text);
                                        self.field = Some(response.id);
                                        let (pressed, shift) = ui.input(|input| {
                                            (input.pointer.primary_pressed(), input.modifiers.shift)
                                        });
                                        if let Some(pointer) = response.interact_pointer_pos()
                                            && (pressed
                                                || response
                                                    .dragged_by(egui::PointerButton::Primary))
                                        {
                                            let row = (((pointer.y - text_top) / row_height)
                                                .floor()
                                                .max(0.0)
                                                as usize)
                                                .clamp(
                                                    range.start,
                                                    range.end.saturating_sub(1).max(range.start),
                                                );
                                            if let Some(galley) = self.rows.get(&row) {
                                                let line = &document.lines[row];
                                                let column = galley
                                                    .cursor_from_pos(Vec2::new(
                                                        pointer.x - text_left,
                                                        0.0,
                                                    ))
                                                    .index;
                                                let offset = text[line.bytes.clone()]
                                                    .char_indices()
                                                    .nth(column.into())
                                                    .map_or(line.bytes.end, |(pos, _)| {
                                                        line.bytes.start + pos
                                                    });
                                                if pressed {
                                                    response.request_focus();
                                                    if !shift {
                                                        self.anchor = offset;
                                                    }
                                                }
                                                self.caret = offset;
                                            }
                                        }
                                        if response.has_focus() {
                                            self.keyboard(ui, text);
                                        }
                                        let selected = self.anchor.min(self.caret)
                                            ..self.anchor.max(self.caret);
                                        response.context_menu(|ui| {
                                            if ui
                                                .add_enabled(
                                                    !selected.is_empty(),
                                                    egui::Button::new("Copy"),
                                                )
                                                .clicked()
                                            {
                                                ui.ctx()
                                                    .copy_text(text[selected.clone()].to_owned());
                                                ui.close();
                                            }
                                            if ui.button("Copy all").clicked() {
                                                ui.ctx().copy_text(text.clone());
                                                ui.close();
                                            }
                                        });
                                        response.widget_info(|| {
                                            egui::WidgetInfo::labeled(
                                                egui::Role::TextInput,
                                                true,
                                                label.as_str(),
                                            )
                                        });
                                        ui.ctx().accesskit_node_builder(response.id, |node| {
                                            node.set_label(label.as_str());
                                            node.set_role(
                                                egui::accesskit::Role::MultilineTextInput,
                                            );
                                            node.set_read_only();
                                            node.set_value(text.as_str());
                                        });
                                        let gutter_rect = Rect::from_min_max(
                                            visible.min,
                                            egui::pos2(visible.left() + gutter, visible.bottom()),
                                        );
                                        let painter = ui.painter_at(visible);
                                        let code_painter = painter
                                            .with_clip_rect(hit.intersect(painter.clip_rect()));
                                        for row in range {
                                            let galley = &self.rows[&row];
                                            let line = &document.lines[row];
                                            let y = text_top + row as f32 * row_height;
                                            let row_y = y + (row_height - galley.size().y) * 0.5;
                                            let position = |offset: usize| {
                                                let offset =
                                                    offset.clamp(line.bytes.start, line.bytes.end);
                                                let cursor = CCursor::new(
                                                    text[line.bytes.start..offset].chars().count(),
                                                );
                                                text_left + galley.pos_from_cursor(cursor).left()
                                            };
                                            if !selected.is_empty()
                                                && selected.start <= line.bytes.end
                                                && selected.end > line.bytes.start
                                            {
                                                let start = position(selected.start);
                                                let end = position(selected.end)
                                                    + if selected.end > line.bytes.end {
                                                        digit_width
                                                    } else {
                                                        0.0
                                                    };
                                                code_painter.rect_filled(
                                                    Rect::from_min_max(
                                                        egui::pos2(start, y),
                                                        egui::pos2(end, y + row_height),
                                                    ),
                                                    0.0,
                                                    color(colors.data.selection),
                                                );
                                            } else if response.has_focus()
                                                && selected.is_empty()
                                                && line.bytes.contains(&self.caret)
                                            {
                                                let x = position(self.caret);
                                                code_painter.vline(
                                                    x,
                                                    y..=y + row_height,
                                                    Stroke::new(1.0, palette[0]),
                                                );
                                            }
                                            code_painter.galley(
                                                egui::pos2(text_left, row_y),
                                                Arc::clone(galley),
                                                palette[0],
                                            );
                                            painter.text(
                                                egui::pos2(
                                                    gutter_rect.right() - pad,
                                                    y + row_height * 0.5,
                                                ),
                                                Align2::RIGHT_CENTER,
                                                row + 1,
                                                font.clone(),
                                                ink,
                                            );
                                        }
                                        // The gutter stays fixed while code scrolls horizontally.
                                        painter.vline(
                                            gutter_rect.right(),
                                            gutter_rect.y_range(),
                                            divider,
                                        );
                                    })
                                },
                            )
                            .inner;
                        self.first_visible_row = output.state.clamped_offset().y / row_height;
                        if minimap_width > 0.0 {
                            let rect = Rect::from_min_max(
                                editor.right_top(),
                                egui::pos2(room.right(), editor.bottom()),
                            );
                            let first = self.first_visible_row;
                            let rows = first..first + output.inner_rect.height() / row_height;
                            if let Some(row) = document.minimap.show(ui, rect, palette, rows) {
                                self.scroll_to_row = Some(row);
                                ui.ctx().request_repaint();
                            }
                        }
                    });
                if document.preview.truncated {
                    Text::new(Word::plain("Showing the first 128 KiB"))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                }
            });
        });
    }

    fn keyboard(&mut self, ui: &Ui, text: &str) {
        let (select_all, copy, movement, extend) = ui.input_mut(|input| {
            let select_all = input.consume_key(Modifiers::COMMAND, Key::A);
            let mut copy = input.consume_key(Modifiers::COMMAND, Key::C);
            input.events.retain(|event| {
                let event_is_copy = matches!(event, egui::Event::Copy);
                copy |= event_is_copy;
                !event_is_copy
            });
            let extend = input.modifiers.shift;
            let arrow_modifiers = if extend {
                Modifiers::SHIFT
            } else {
                Modifiers::NONE
            };
            let movement = if input.consume_key(arrow_modifiers, Key::ArrowLeft) {
                -1
            } else if input.consume_key(arrow_modifiers, Key::ArrowRight) {
                1
            } else {
                0
            };
            (select_all, copy, movement, extend)
        });
        if select_all {
            self.anchor = 0;
            self.caret = text.len();
        } else if movement != 0 {
            self.caret = if !extend && self.anchor != self.caret {
                if movement < 0 {
                    self.anchor.min(self.caret)
                } else {
                    self.anchor.max(self.caret)
                }
            } else if movement < 0 {
                text.floor_char_boundary(self.caret.saturating_sub(1))
            } else {
                text.ceil_char_boundary((self.caret + 1).min(text.len()))
            };
            if !extend {
                self.anchor = self.caret;
            }
        }
        if copy && self.anchor != self.caret {
            ui.ctx().copy_text(
                text[self.anchor.min(self.caret)..self.anchor.max(self.caret)].to_owned(),
            );
        }
    }
}

pub(super) struct TextViewer {
    jobs: JobQueue<u64, Update>,
    key: u64,
    preview: Option<io::Result<Document>>,
    editor: Editor,
    zoom: f64,
    source: bool,
    mode_controls: [Option<Id>; 2],
}

enum Update {
    Opened(io::Result<Document>, PathBuf),
    Highlighted(Vec<Vec<SyntaxSpan>>, Option<Minimap>),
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
            editor: Editor::default(),
            zoom: 1.0,
            source: false,
            mode_controls: [None; 2],
        }
    }

    pub(super) fn close(&mut self) {
        self.jobs.reprioritize(|_, _| None);
        self.key = self.key.wrapping_add(1);
        self.preview = None;
        self.editor = Editor::default();
        self.source = false;
        self.mode_controls = [None; 2];
    }

    pub(super) fn open(&mut self, path: PathBuf, display_name: PathBuf) {
        self.jobs
            .submit(self.key, Priority::VISIBLE, move |cancel| {
                Update::Opened(Document::open(&path, &display_name, cancel), display_name)
            });
    }

    pub(super) fn receive(&mut self) -> Option<Word> {
        let mut announcement = None;
        while let Some(job) = self.jobs.try_recv() {
            if job.key != self.key {
                continue;
            }
            match job.result {
                Update::Opened(opened, name) => {
                    announcement = Some(Word::plain(if let Ok(document) = &opened {
                        let text = document.preview.text.clone();
                        self.jobs
                            .submit(self.key, Priority::VISIBLE, move |cancel| {
                                let highlights = highlight(&text, &name, cancel);
                                let minimap = (!highlights.is_empty() && !cancel.is_cancelled())
                                    .then(|| {
                                        let mut minimap = Minimap::new(&text);
                                        minimap.apply_highlights(&text, &highlights);
                                        minimap
                                    });
                                Update::Highlighted(highlights, minimap)
                            });
                        "Text preview ready"
                    } else {
                        "Could not open text preview"
                    }));
                    self.preview = Some(opened);
                }
                Update::Highlighted(highlights, Some(minimap)) => {
                    if let Some(Ok(document)) = &mut self.preview {
                        document.minimap = minimap;
                        for (line, spans) in document.lines.iter_mut().zip(highlights) {
                            line.spans = spans;
                        }
                        self.editor.rows.clear();
                    }
                }
                Update::Highlighted(_, None) => {}
            }
        }
        announcement
    }

    pub(super) fn focused(&self, ctx: &Context) -> bool {
        self.editor
            .field
            .is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)))
            || self
                .mode_controls
                .iter()
                .flatten()
                .any(|id| focus::has(ctx, *id))
    }

    pub(super) fn zoom_controls(&mut self, ui: &mut Ui) -> Id {
        let units = Env::of(ui).units();
        let before = self.zoom;
        let response = Slider::new(Bind::bound(&mut self.zoom).reset(1.0), 0.5..=3.0)
            .scale(SliderScale::Log)
            .short(true)
            .label(Word::plain("Text zoom"))
            .value_text(units.zoom_percent(before * 100.0))
            .size(ControlSize::Md)
            .show(ui);
        Text::new(units.zoom_percent(self.zoom * 100.0))
            .role(TypeRole::Caption)
            .show(ui);
        if self.zoom != before {
            self.editor.scroll_to_row = Some(self.editor.first_visible_row);
            ui.ctx().request_repaint();
        }
        response.response.id
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        match &self.preview {
            None => super::show_asset_loading(
                ui,
                ui.available_rect_before_wrap(),
                Word::plain("Loading text…"),
            ),
            Some(Err(error)) => {
                Notice::new(Tone::Bad, Word::plain("Could not open text preview"))
                    .lines([error.to_string()])
                    .show(ui);
            }
            Some(Ok(document))
                if !craft::ui::runtime::measure::active(ui.ctx()) && !ui.is_sizing_pass() =>
            {
                if let Some(rendered) = &document.rendered {
                    ui.push_id(("text-preview-mode", self.key), |ui| {
                        Frame::new()
                            .inner_margin(Margin::symmetric(crate::panel_padding(ui), 0))
                            .show(ui, |ui| {
                                Row::new().show(ui, |ui, _| {
                                    let choices = [(false, "Rendered"), (true, "Source")];
                                    for ((source, label), focus_id) in
                                        choices.into_iter().zip(&mut self.mode_controls)
                                    {
                                        let mut selected = self.source == source;
                                        let response = ToggleButton::new(
                                            Word::plain(label),
                                            Bind::bound(&mut selected),
                                        )
                                        .size(ControlSize::Sm)
                                        .show(ui);
                                        *focus_id = Some(response.response.id);
                                        if selected {
                                            self.source = source;
                                        }
                                    }
                                });
                            });
                    });
                    if !self.source {
                        self.editor.field = None;
                        ui.push_id(("text-rendered", self.key), |ui| {
                            rendered.show(ui, self.zoom as f32, document.preview.truncated);
                        });
                        return;
                    }
                }
                self.editor.show(ui, document, self.key, self.zoom);
            }
            Some(Ok(_)) => {}
        }
    }
}
