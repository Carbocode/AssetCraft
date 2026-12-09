use std::path::Path;

use craft::egui::{
    Color32, FontId, Rect, Stroke, StrokeKind,
    text::{LayoutJob, TextFormat},
    vec2,
};
use craft::theme::Srgba;
use craft::ui::primitives::{ContentPainterCx, textures::fit_rect};
use unicode_width::UnicodeWidthChar;

use crate::desktop_text_syntax::{self, Syntax, SyntaxSpan, line_body};

const WIDTH: f32 = 210.0 * 72.0 / 25.4;
const HEIGHT: f32 = 297.0 * 72.0 / 25.4;
const MARGIN: f32 = 48.0;
const FONT_SIZE: f32 = 11.0;
const LINE_HEIGHT: f32 = 14.0;
const COLUMNS: usize = ((WIDTH - 2.0 * MARGIN) / (FONT_SIZE * 0.62)) as usize;
const ROWS: usize = ((HEIGHT - 2.0 * MARGIN) / LINE_HEIGHT) as usize;

struct Line {
    text: String,
    spans: Vec<SyntaxSpan>,
}

pub(super) struct TextPage {
    lines: Vec<Line>,
}

impl TextPage {
    pub(super) fn first(text: &str, name: &Path) -> Self {
        let mut syntax = Syntax::for_path(name);
        let mut lines = Vec::new();
        'page: for source in text.split_inclusive('\n') {
            let body = line_body(source);
            let spans = syntax
                .as_mut()
                .map_or_else(Vec::new, |syntax| syntax.spans(source, body.len()));
            let mut start = 0;
            loop {
                let end = start + printable_line_end(&body[start..]);
                let first_span = spans.partition_point(|(range, _)| range.end <= start);
                let spans = spans[first_span..]
                    .iter()
                    .take_while(|(range, _)| range.start < end)
                    .map(|(range, tone)| {
                        (
                            (range.start.max(start) - start)..(range.end.min(end) - start),
                            *tone,
                        )
                    })
                    .collect();
                lines.push(Line {
                    text: body[start..end].to_owned(),
                    spans,
                });
                if lines.len() == ROWS {
                    break 'page;
                }
                if end == body.len() {
                    break;
                }
                start = end;
            }
        }
        Self { lines }
    }

    pub(super) fn paint(&self, cx: &ContentPainterCx<'_>, rect: Rect) {
        let style = cx.style_cx();
        let colors = &style.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
        let room = rect.shrink(style.tokens.space.gap.tight);
        if !room.is_positive() {
            return;
        }
        let paper = fit_rect(room, vec2(WIDTH, HEIGHT));
        let scale = paper.height() / HEIGHT;
        let painter = cx
            .painter
            .with_clip_rect(paper.intersect(cx.painter.clip_rect()));
        painter.rect(
            paper,
            0.0,
            color(colors.surface.panel),
            Stroke::new(1.0, color(colors.line.border)),
            StrokeKind::Inside,
        );
        let printable = paper.shrink(MARGIN * scale);
        let palette = desktop_text_syntax::palette(colors);
        let mut format = TextFormat::simple(FontId::monospace(FONT_SIZE * scale), palette[0]);
        format.line_height = Some(LINE_HEIGHT * scale);
        let mut layout = LayoutJob::default();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                layout.append("\n", 0.0, format.clone());
            }
            desktop_text_syntax::append_line(
                &mut layout,
                &line.text,
                &line.spans,
                &format,
                &palette,
            );
        }
        let painter = painter.with_clip_rect(printable.intersect(painter.clip_rect()));
        painter.galley(printable.min, painter.layout_job(layout), palette[0]);
    }
}

fn printable_line_end(text: &str) -> usize {
    let mut columns = 0;
    for (offset, ch) in text.char_indices() {
        let width = if ch == '\t' {
            4 - columns % 4
        } else {
            ch.width().unwrap_or(0)
        };
        if columns + width > COLUMNS {
            return offset;
        }
        columns += width;
    }
    text.len()
}

#[cfg(test)]
#[test]
fn first_page_wraps_at_a4_margins_and_keeps_syntax() {
    let text = format!(
        "let count = 42;\n{}é\n{}",
        "x".repeat(COLUMNS),
        "more lines\n".repeat(ROWS)
    );
    let page = TextPage::first(&text, Path::new("example.rs"));
    assert_eq!(page.lines.len(), ROWS);
    let first = &page.lines[0];
    assert!(
        first
            .spans
            .iter()
            .any(|(range, tone)| *tone != 0 && &first.text[range.clone()] == "42")
    );
    assert_eq!(page.lines[1].text.len(), COLUMNS);
    assert_eq!(page.lines[2].text, "é");
}
