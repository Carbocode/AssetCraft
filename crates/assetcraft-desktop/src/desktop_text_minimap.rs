use std::ops::Range;

use craft::egui::{
    self, Color32, CursorIcon, Key, Modifiers, PointerButton, Rect, Sense, Stroke, StrokeKind, Ui,
    WidgetInfo,
};
use craft::theme::{Srgba, ensure_contrast};
use craft::ui::runtime::env::{Env, Label};
use unicode_width::UnicodeWidthChar as _;

const COLUMNS: usize = 120;
const ROW_PITCH: f32 = 2.5;

struct Mark {
    start: u8,
    end: u8,
    tone: u8,
}

struct Line {
    index: usize,
    marks: Vec<Mark>,
}

pub(super) struct Minimap {
    rows: usize,
    lines: Vec<Line>,
}

impl Minimap {
    pub(super) fn new(text: &str) -> Self {
        Self::from_text(text, &[])
    }

    pub(super) fn apply_highlights(
        &mut self,
        text: &str,
        highlights: &[Vec<(Range<usize>, usize)>],
    ) {
        if !highlights.is_empty() {
            *self = Self::from_text(text, highlights);
        }
    }

    fn from_text(text: &str, highlights: &[Vec<(Range<usize>, usize)>]) -> Self {
        let mut rows = 0;
        let mut lines = Vec::new();
        for (index, line) in text.split('\n').enumerate() {
            rows += 1;
            let spans = highlights.get(index).map_or(&[][..], Vec::as_slice);
            let marks = line_marks(line, spans);
            if !marks.is_empty() {
                lines.push(Line { index, marks });
            }
        }
        Self { rows, lines }
    }

    pub(super) fn show(
        &self,
        ui: &mut Ui,
        rect: Rect,
        palette: [Color32; 7],
        visible_rows: Range<f32>,
    ) -> Option<f32> {
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
        let background = colors.surface.sunken;
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, color(background));
        painter.vline(
            rect.left(),
            rect.y_range(),
            Stroke::new(1.0, color(colors.line.border)),
        );
        let pad = env.tokens.space.gap.inline.min(rect.width() * 0.1);
        let map = rect.shrink(pad);
        if !map.is_positive() || map.height() < 2.0 {
            return None;
        }
        let map = Rect::from_min_size(
            map.min,
            egui::vec2(map.width(), map.height().min(self.rows as f32 * ROW_PITCH)),
        );
        let visible = (visible_rows.end - visible_rows.start).clamp(0.0, self.rows as f32);
        let last = (self.rows as f32 - visible).max(0.0);
        let first = visible_rows.start.clamp(0.0, last);
        let overlay_height = (map.height() * visible / self.rows as f32)
            .clamp(env.tokens.space.gap.item.min(map.height()), map.height());
        let travel = map.height() - overlay_height;
        let top = if last > 0.0 {
            travel * first / last
        } else {
            0.0
        };
        let overlay = Rect::from_min_size(
            egui::pos2(map.left(), map.top() + top),
            egui::vec2(map.width(), overlay_height),
        );
        if last > 0.0 {
            painter.rect_filled(overlay, 2.0, color(colors.data.selection));
        }

        let pixels_per_point = ui.ctx().pixels_per_point().max(1.0);
        let pixel = pixels_per_point.recip();
        let count = self
            .rows
            .min(((map.height() * pixels_per_point).floor() as usize).clamp(1, 4096));
        let cell = map.width() / COLUMNS as f32;
        let row_height = map.height() / count as f32;
        let mut line = 0;
        for row in 0..count {
            let start = row * self.rows / count;
            let end = (row + 1) * self.rows / count;
            while self
                .lines
                .get(line)
                .is_some_and(|entry| entry.index < start)
            {
                line += 1;
            }
            let Some(entry) = self.lines.get(line).filter(|entry| entry.index < end) else {
                continue;
            };
            let y = map.top() + row as f32 * row_height;
            for mark in &entry.marks {
                let area = Rect::from_min_max(
                    egui::pos2(map.left() + f32::from(mark.start) * cell, y),
                    egui::pos2(map.left() + f32::from(mark.end) * cell, y + pixel),
                );
                painter.rect_filled(
                    area,
                    0.0,
                    palette[usize::from(mark.tone)].gamma_multiply(0.68),
                );
            }
        }
        if last <= 0.0 || travel <= 0.0 {
            return None;
        }

        let id = ui.make_persistent_id("text-minimap");
        let response = ui.interact(rect, id, Sense::click_and_drag());
        let label = Label::from(craft::i18n::Word::plain("Document minimap")).resolved(&env.words);
        response.widget_info(|| WidgetInfo::slider(true, first as f64, label.as_str()));
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        let edge = if response.hovered() || response.has_focus() {
            colors.accent.text
        } else {
            colors.line.border
        };
        painter.rect_stroke(
            overlay,
            2.0,
            Stroke::new(1.0, color(ensure_contrast(edge, background, 3.0))),
            StrokeKind::Inside,
        );
        let pressed = response.is_pointer_button_down_on()
            && ui.input(|input| input.pointer.primary_pressed());
        if let Some(position) = response.interact_pointer_pos() {
            let center = overlay_height * 0.5;
            if pressed {
                let offset = if overlay.contains(position) {
                    position.y - overlay.top()
                } else {
                    center
                };
                ui.ctx().data_mut(|data| data.insert_temp(id, offset));
            }
            if pressed || response.dragged_by(PointerButton::Primary) {
                let offset = ui
                    .ctx()
                    .data(|data| data.get_temp::<f32>(id))
                    .unwrap_or(center);
                return Some(map_position(position.y - map.top() - offset, travel, last));
            }
            if response.clicked_by(PointerButton::Primary) && !overlay.contains(position) {
                return Some(map_position(position.y - map.top() - center, travel, last));
            }
        }
        if response.has_focus() {
            return ui.input_mut(|input| {
                for (key, target) in [
                    (Key::ArrowUp, first - 1.0),
                    (Key::ArrowDown, first + 1.0),
                    (Key::PageUp, first - visible),
                    (Key::PageDown, first + visible),
                    (Key::Home, 0.0),
                    (Key::End, last),
                ] {
                    if input.consume_key(Modifiers::NONE, key) {
                        return Some(target.clamp(0.0, last));
                    }
                }
                None
            });
        }
        None
    }
}

fn map_position(top: f32, travel: f32, last: f32) -> f32 {
    (top / travel).clamp(0.0, 1.0) * last
}

fn line_marks(line: &str, spans: &[(Range<usize>, usize)]) -> Vec<Mark> {
    let mut column = 0;
    let mut marks: Vec<Mark> = Vec::new();
    let mut spans = spans.iter().peekable();
    for (byte, ch) in line.char_indices() {
        if column >= COLUMNS {
            break;
        }
        let width = if ch == '\t' {
            4 - column % 4
        } else {
            ch.width().unwrap_or(0)
        };
        let end = (column + width).min(COLUMNS);
        if width > 0 && !ch.is_whitespace() {
            while spans.peek().is_some_and(|(span, _)| span.end <= byte) {
                spans.next();
            }
            let tone = spans
                .peek()
                .filter(|(span, _)| span.contains(&byte))
                .map_or(0, |(_, tone)| (*tone).min(6)) as u8;
            if let Some(mark) = marks
                .last_mut()
                .filter(|mark| mark.end == column as u8 && mark.tone == tone)
            {
                mark.end = end as u8;
            } else {
                marks.push(Mark {
                    start: column as u8,
                    end: end as u8,
                    tone,
                });
            }
        }
        column = end;
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimap_preserves_indentation_and_syntax_runs() {
        let mut minimap = Minimap::new("\tfn main()\n");
        minimap.apply_highlights("\tfn main()\n", &[vec![(1..3, 4), (4..8, 5)]]);
        let marks = &minimap.lines[0].marks;
        assert_eq!(minimap.rows, 2);
        assert_eq!((marks[0].start, marks[0].end, marks[0].tone), (4, 6, 4));
        assert_eq!((marks[1].start, marks[1].end, marks[1].tone), (7, 11, 5));
    }

    #[test]
    fn minimap_navigation_clamps_to_first_and_last_page() {
        assert_eq!(map_position(-5.0, 80.0, 120.0), 0.0);
        assert_eq!(map_position(40.0, 80.0, 120.0), 60.0);
        assert_eq!(map_position(85.0, 80.0, 120.0), 120.0);
    }
}
