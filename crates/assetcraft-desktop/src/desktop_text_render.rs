use std::path::Path;

use craft::egui::{
    self, Color32, FontId, Frame, Margin, Rect, ScrollArea, Stroke, Ui, UiBuilder,
    epaint::text::LayoutJob,
};
use craft::flow::{FBlock, Fmt, Inline, Kind, ListCounter, Para};
use craft::host::queue::Cancel;
use craft::i18n::Word;
use craft::theme::{Srgba, TypeRole, ensure_contrast};
use craft::ui::contract::Show;
use craft::ui::display::{Elide, Shade, Text};
use craft::ui::fonts::FontRef;
use craft::ui::primitives::DocRun;
use craft::ui::runtime::env::Env;
use unicode_width::UnicodeWidthStr;

const MAX_COLUMNS: usize = 256;
const MAX_RECORDS: usize = 10_000;
const MAX_CELL_LINES: usize = 8;

pub(super) enum Rendered {
    Markdown(Vec<MarkdownBlock>),
    Delimited(Records),
}

pub(super) enum MarkdownBlock {
    Paragraph(Box<Para>),
    Table(Records),
}

impl Rendered {
    pub(super) fn parse(text: &str, name: &Path, cancel: &Cancel) -> Option<Self> {
        if cancel.is_cancelled() {
            return None;
        }
        match name.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "md" | "markdown" => Some(Self::Markdown(
                craft::markdown::parse(text)
                    .blocks
                    .into_iter()
                    .map(|block| match block {
                        FBlock::Para(paragraph) => MarkdownBlock::Paragraph(Box::new(paragraph)),
                        FBlock::Table(table) => MarkdownBlock::Table(Records::new(
                            table
                                .rows
                                .iter()
                                .map(|row| row.iter().map(craft::flow::Cell::text).collect())
                                .collect(),
                            false,
                        )),
                    })
                    .collect(),
            )),
            "csv" => Some(Self::Delimited(Records::parse(
                text,
                char::from(craft::csv::sniff_delimiter(text, '"')),
                cancel,
            ))),
            "tsv" => Some(Self::Delimited(Records::parse(text, '\t', cancel))),
            _ => None,
        }
    }

    pub(super) fn show(&self, ui: &mut Ui, zoom: f32, truncated: bool) {
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let limited = matches!(self, Self::Delimited(records) if records.limited);
        Frame::new()
            .inner_margin(Margin::same(crate::panel_padding(ui)))
            .show(ui, |ui| {
                let footer = env.tokens.size.control.sm * f32::from(truncated || limited);
                let height = (ui.available_height() - footer).max(0.0);
                let width = ui.available_width();
                Frame::new()
                    .fill(rgba(colors.surface.panel))
                    .stroke(Stroke::new(1.0, rgba(colors.line.border)))
                    .corner_radius(crate::UiTokens::corner(env.tokens.shape.radius.panel))
                    .show(ui, |ui| {
                        if height <= 0.0 || width <= 0.0 {
                            return;
                        }
                        match self {
                            Self::Markdown(blocks) => {
                                ScrollArea::vertical()
                                    .max_height(height)
                                    .max_width(width)
                                    .auto_shrink([false; 2])
                                    .show(ui, |ui| {
                                        let pad = env.tokens.space.pad.regular;
                                        let reading_width = (ui.available_width() - 2.0 * pad)
                                            .clamp(0.0, 780.0 * zoom);
                                        ui.add_space(pad);
                                        ui.horizontal_top(|ui| {
                                            ui.add_space(
                                                (ui.available_width() - reading_width) * 0.5,
                                            );
                                            ui.vertical(|ui| {
                                                ui.set_max_width(reading_width);
                                                show_markdown(ui, blocks, zoom);
                                            });
                                        });
                                        ui.add_space(pad);
                                    })
                                    .inner
                            }
                            Self::Delimited(records) => records.show(ui, zoom, height),
                        }
                    });
                if truncated || limited {
                    Text::new(match (truncated, limited) {
                        (true, true) => {
                            Word::plain("Showing a limited table from the first 128 KiB")
                        }
                        (true, false) => Word::plain("Showing the first 128 KiB"),
                        _ => Word::plain("Showing up to 10,000 rows and 256 columns"),
                    })
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                }
            });
    }
}

fn show_markdown(ui: &mut Ui, blocks: &[MarkdownBlock], zoom: f32) {
    let env = Env::of(ui);
    let colors = &env.tokens.color;
    let mut list = ListCounter::default();
    for (index, block) in blocks.iter().enumerate() {
        ui.push_id(index, |ui| match block {
            MarkdownBlock::Paragraph(paragraph) => {
                let label = if let Some(item) = paragraph.list {
                    Some((item.level, list.label(item)))
                } else {
                    list.reset();
                    None
                };
                match paragraph.kind {
                    Kind::Rule => {
                        ui.separator();
                    }
                    Kind::Code | Kind::Quote => {
                        Frame::new()
                            .fill(rgba(colors.surface.sunken))
                            .corner_radius(crate::UiTokens::corner(env.tokens.shape.radius.panel))
                            .inner_margin(Margin::same(crate::panel_padding(ui)))
                            .show(ui, |ui| {
                                show_paragraph(ui, paragraph, label.as_ref(), zoom);
                            });
                    }
                    _ => show_paragraph(ui, paragraph, label.as_ref(), zoom),
                }
            }
            MarkdownBlock::Table(table) => {
                list.reset();
                table.show(ui, zoom, env.tokens.size.control.md * 8.0);
            }
        });
        if !matches!(block, MarkdownBlock::Paragraph(para) if para.kind == Kind::Code || para.list.is_some())
        {
            ui.add_space(env.tokens.space.gap.inline);
        }
    }
}

fn show_paragraph(ui: &mut Ui, para: &Para, label: Option<&(u8, String)>, zoom: f32) {
    let env = Env::of(ui);
    let colors = &env.tokens.color;
    let background = if matches!(para.kind, Kind::Code | Kind::Quote) {
        colors.surface.sunken
    } else {
        colors.surface.panel
    };
    let normal = rgba(ensure_contrast(colors.text.normal, background, 4.5));
    let link = rgba(ensure_contrast(colors.accent.strong, background, 4.5));
    let role = match para.kind {
        Kind::Title | Kind::Heading(1) => TypeRole::Title,
        Kind::Heading(2) => TypeRole::Heading,
        Kind::Heading(_) => TypeRole::BodyStrong,
        Kind::Code => TypeRole::Mono,
        _ => TypeRole::Body,
    };
    let size = env.tokens.typography.get(role).size * zoom;
    let run = |text, fmt: &Fmt| {
        let font = if fmt.code || para.kind == Kind::Code {
            FontRef::monospace()
        } else {
            FontRef::proportional()
        };
        let mut run = DocRun::new(
            text,
            font,
            size,
            if fmt.link.is_some() { link } else { normal }.into(),
        );
        if fmt.bold || matches!(para.kind, Kind::Title | Kind::Heading(_)) {
            run = run.bold();
        }
        if fmt.italic || para.kind == Kind::Quote {
            run = run.italic();
        }
        if fmt.underline || fmt.link.is_some() {
            run = run.underline();
        }
        if fmt.strike {
            run = run.strikethrough();
        }
        run
    };
    let plain = Fmt::default();
    let mut runs = Vec::new();
    let marker = label.map(|(level, text)| (f32::from(*level) * size, format!("{text} ")));
    if let Some((indent, marker)) = &marker {
        runs.push(run(marker.as_str(), &plain).indent(*indent));
    }
    runs.extend(para.inlines.iter().filter_map(|inline| match inline {
        Inline::Text(text, format) => Some(run(text, format)),
        Inline::Image(image) => Some(run(&image.alt, &plain)),
        _ => None,
    }));
    let response = Text::spans(&runs).show(ui);
    if let Kind::Heading(level) = para.kind {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Heading);
            node.set_level(usize::from(level));
        });
    }
}

pub(super) struct Records {
    rows: Vec<Vec<String>>,
    widths: Vec<usize>,
    offsets: Vec<usize>,
    limited: bool,
}

impl Records {
    fn parse(text: &str, delimiter: char, cancel: &Cancel) -> Self {
        let mut rows = Vec::new();
        let mut limited = false;
        craft::csv::parse_records(text, delimiter, '"', MAX_COLUMNS + 1, |mut cells| {
            if cancel.is_cancelled() || rows.len() == MAX_RECORDS {
                limited = true;
                return false;
            }
            limited |= cells.len() > MAX_COLUMNS;
            cells.truncate(MAX_COLUMNS);
            rows.push(cells);
            true
        });
        Self::new(rows, limited)
    }

    fn new(rows: Vec<Vec<String>>, limited: bool) -> Self {
        let mut widths = vec![6; rows.iter().map(Vec::len).max().unwrap_or(0)];
        let mut offsets = vec![0];
        let mut total_lines = 0;
        for row in &rows {
            let mut height = 1;
            for (width, cell) in widths.iter_mut().zip(row) {
                let mut lines = 0;
                for line in cell.lines() {
                    *width = (*width).max(line.width().min(36));
                    lines += 1;
                }
                height = height.max(lines.min(MAX_CELL_LINES));
            }
            total_lines += height;
            offsets.push(total_lines);
        }
        Self {
            rows,
            widths,
            offsets,
            limited,
        }
    }

    fn show(&self, ui: &mut Ui, zoom: f32, height: f32) {
        if self.rows.is_empty() {
            Text::new(Word::plain("No records"))
                .shade(Shade::Muted)
                .show(ui);
            return;
        }
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let font = FontId::proportional(env.tokens.typography.body.size * zoom);
        let (line_height, average) =
            ui.fonts_mut(|fonts| (fonts.row_height(&font), fonts.glyph_width(&font, 'n')));
        let padding = env.tokens.space.pad.control;
        let mut edges = vec![0.0];
        let mut total_width = 0.0;
        for width in &self.widths {
            total_width += *width as f32 * average + 2.0 * padding;
            edges.push(total_width);
        }
        let step = line_height + padding;
        let y = |row: usize| self.offsets[row] as f32 * step;
        let header_height = y(1);
        let header_color = rgba(colors.surface.sunken);
        let text = rgba(colors.text.normal);
        let border = Stroke::new(1.0, rgba(colors.line.border));
        ScrollArea::both()
            .max_height(height)
            .show_viewport(ui, |ui, viewport| {
                let origin = ui.max_rect().min;
                ui.set_min_size(egui::vec2(total_width, y(self.rows.len())));
                let left = edges
                    .partition_point(|edge| *edge <= viewport.left())
                    .saturating_sub(1);
                let right = edges
                    .partition_point(|edge| *edge < viewport.right())
                    .min(self.widths.len());
                let first = self
                    .offsets
                    .partition_point(|lines| *lines as f32 * step <= viewport.top() + header_height)
                    .saturating_sub(1)
                    .max(1);
                let last = self
                    .offsets
                    .partition_point(|lines| *lines as f32 * step < viewport.bottom())
                    .min(self.rows.len());
                let clip = ui.clip_rect();
                let header_bottom = origin.y + viewport.top() + header_height;
                ui.shrink_clip_rect(Rect::from_min_max(
                    egui::pos2(clip.left(), header_bottom),
                    clip.max,
                ));
                let rows = (first..last)
                    .map(|row| (row, y(row)))
                    .chain([(0, viewport.top())]);
                for (row, top) in rows {
                    let rect = Rect::from_min_size(
                        origin + egui::vec2(0.0, top),
                        egui::vec2(total_width, y(row + 1) - y(row)),
                    );
                    if row == 0 {
                        ui.set_clip_rect(clip);
                        ui.painter().rect_filled(rect, 0.0, header_color);
                    }
                    ui.painter().hline(rect.x_range(), rect.bottom(), border);
                    for column in left..right {
                        let cell = Rect::from_x_y_ranges(
                            (origin.x + edges[column])..=(origin.x + edges[column + 1]),
                            rect.y_range(),
                        );
                        ui.painter().vline(cell.right(), cell.y_range(), border);
                        if let Some(value) = self.rows[row].get(column) {
                            let cell = cell.shrink2(egui::vec2(padding, padding * 0.5));
                            ui.scope_builder(
                                UiBuilder::new().id_salt((row, column)).max_rect(cell),
                                |ui| {
                                    ui.shrink_clip_rect(cell);
                                    if row == 0 {
                                        let run = DocRun::new(
                                            value.as_str(),
                                            FontRef::proportional(),
                                            font.size,
                                            text.into(),
                                        )
                                        .bold();
                                        let response =
                                            Text::spans(&[run]).elide(Elide::End).show(ui);
                                        ui.ctx().accesskit_node_builder(response.id, |node| {
                                            node.set_role(egui::accesskit::Role::ColumnHeader)
                                        });
                                    } else {
                                        let mut job = LayoutJob::simple(
                                            value.clone(),
                                            font.clone(),
                                            text,
                                            cell.width(),
                                        );
                                        job.wrap.max_rows =
                                            self.offsets[row + 1] - self.offsets[row];
                                        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
                                        let elided = galley.elided;
                                        let response =
                                            ui.add(egui::Label::new(galley).selectable(true));
                                        if elided {
                                            response.on_hover_text(value);
                                        }
                                    }
                                },
                            );
                        }
                    }
                }
            });
    }
}

fn rgba(color: craft::theme::Rgba) -> Color32 {
    Color32::from(Srgba::from(color))
}
