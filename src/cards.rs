//! Titled boxes with rows of facts.

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{DT_NOPREFIX, DT_RIGHT};

use crate::look::{Color, Painter, theme};

pub struct Card {
    title: &'static str,
    pub rows: Vec<CardRow>,
    pub note: String,
}

pub struct CardRow {
    /// Empty when the value belongs to the row above.
    label: String,
    value: String,
    /// A verdict at the right edge, with its color.
    rating: Option<(&'static str, Color)>,
}

impl Card {
    pub fn new(title: &'static str) -> Card {
        Card { title, rows: Vec::new(), note: String::new() }
    }

    pub fn row(&mut self, label: &str, value: String) {
        self.rows.push(CardRow { label: label.into(), value, rating: None });
    }

    pub fn rated(&mut self, label: &str, value: String, rating: &'static str, color: Color) {
        self.rows.push(CardRow { label: label.into(), value, rating: Some((rating, color)) });
    }
}

const PADDING: i32 = 16;
const TITLE: i32 = 34;
const LABEL: i32 = 106;
const RATING: i32 = 64;
const ROW_GAP: i32 = 8;

/// The parts of a row, for a card that starts at `left`.
fn split(paint: &Painter, row: &CardRow, left: i32, right: i32) -> (RECT, RECT, RECT) {
    let s = |v| paint.scale(v);
    let (left, right) = (left + s(PADDING), right - s(PADDING));
    let part = |left, right| RECT { left, top: 0, right, bottom: 0 };
    if row.rating.is_none() {
        return (part(left, left + s(LABEL)), part(left + s(LABEL + 8), right), part(right, right));
    }
    // These labels are long, so they share the room evenly with the values.
    let end = right - s(RATING);
    let middle = left + (end - left) * 3 / 5;
    (part(left, middle - s(8)), part(middle, end - s(8)), part(end, right))
}

fn row_height(paint: &Painter, row: &CardRow, width: i32) -> i32 {
    let (label, value, _) = split(paint, row, 0, width);
    let font = paint.fonts().normal;
    let height = |text: &str, area: RECT| paint.measure(text, font, area.right - area.left).1;
    height(&row.label, label).max(height(&row.value, value)).max(height("X", label))
}

fn note_height(paint: &Painter, card: &Card, width: i32) -> i32 {
    if card.note.is_empty() {
        return 0;
    }
    let inner = width - 2 * paint.scale(PADDING);
    paint.measure(&card.note, paint.fonts().normal, inner).1 + paint.scale(ROW_GAP)
}

pub fn card_height(paint: &Painter, card: &Card, width: i32) -> i32 {
    let gap = paint.scale(ROW_GAP);
    let rows: i32 = card.rows.iter().map(|r| row_height(paint, r, width) + gap).sum();
    paint.scale(PADDING - 4 + TITLE + PADDING) - gap + rows + note_height(paint, card, width)
}

pub fn draw_card(paint: &Painter, card: &Card, area: RECT) {
    let theme = theme();
    let s = |v| paint.scale(v);
    let (normal, strong) = (paint.fonts().normal, paint.fonts().strong);
    paint.round(&area, 8, theme.card, theme.border);
    let (left, right) = (area.left + s(PADDING), area.right - s(PADDING));
    let mut y = area.top + s(PADDING - 4);
    let title = RECT { left, top: y, right, bottom: y + s(24) };
    paint.line(card.title, title, strong, theme.text, DT_NOPREFIX);
    y += s(TITLE);
    for row in &card.rows {
        let height = row_height(paint, row, area.right - area.left);
        let (label, value, rating) = split(paint, row, area.left, area.right);
        let at = |part: RECT| RECT { top: y, bottom: y + height, ..part };
        paint.block(&row.label, at(label), normal, theme.dim);
        paint.block(&row.value, at(value), normal, theme.text);
        if let Some((text, color)) = row.rating {
            let line = paint.measure("X", normal, 100).1;
            let area = RECT { bottom: y + line, ..at(rating) };
            paint.line(text, area, strong, color, DT_RIGHT | DT_NOPREFIX);
        }
        y += height + s(ROW_GAP);
    }
    let note = RECT { left, top: y, right, bottom: area.bottom };
    paint.block(&card.note, note, normal, theme.dim);
}
