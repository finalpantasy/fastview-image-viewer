//! Editing state and the on-screen overlays. Nothing here exists until the first edit, `I`
//! or message, so opening a picture pays nothing for it.
use fastview_core::decode::Image;
use fastview_core::draw::{text_width, Canvas, Shape, Tool};
use fastview_core::edit::{compose, map_point, transformed};
use std::sync::Arc;
use std::time::Instant;

pub const COLORS: [[u8; 3]; 6] = [[232, 17, 35], [255, 185, 0], [16, 160, 60], [0, 120, 215], [0, 0, 0], [255, 255, 255]];
/// Stroke widths and text heights, in screen pixels at 100% display scaling.
const WIDTHS: [f32; 3] = [3.0, 6.0, 12.0];
const TEXT_HEIGHTS: [f32; 3] = [22.0, 34.0, 52.0];
const TOOLS: [(Tool, &str); 5] = [(Tool::Pen, "Pen P"), (Tool::Marker, "Marker M"), (Tool::Arrow, "Arrow A"), (Tool::Box, "Box B"), (Tool::Text, "Text T")];

#[derive(Clone, Copy)]
pub enum Item {
    Tool(Tool),
    Color(usize),
    Width(usize),
    Bar,
}

pub struct Markup {
    pub tool: Tool,
    pub color: usize,
    pub width: usize,
    /// The shape under the mouse button or the keyboard.
    pub current: Option<Shape>,
}

#[derive(Default)]
pub struct Editor {
    /// Orientation applied on top of the file's picture (1 = none).
    pub turn: u16,
    /// The turned picture, when `turn` is not 1.
    pub turned: Option<Arc<Image>>,
    pub shapes: Vec<Shape>,
    pub redo: Vec<Shape>,
    pub markup: Option<Markup>,
    /// There is markup that has not been saved.
    pub dirty: bool,
}

impl Editor {
    pub fn new() -> Self {
        Editor { turn: 1, ..Default::default() }
    }

    /// Rotate or flip what is on screen. `base` is the picture as decoded.
    pub fn turn(&mut self, base: &Image, turn: u16) {
        let shown = self.turned.as_deref().unwrap_or(base);
        let (w, h) = (shown.width as f32, shown.height as f32);
        for s in self.shapes.iter_mut().chain(self.redo.iter_mut()) {
            for p in &mut s.points {
                *p = map_point(*p, w, h, turn);
            }
        }
        self.turn = compose(self.turn, turn);
        self.turned = (self.turn != 1).then(|| Arc::new(transformed(base, self.turn)));
        self.dirty |= !self.shapes.is_empty();
    }

    pub fn toggle_markup(&mut self) {
        match self.markup {
            Some(_) => {
                self.finish();
                self.markup = None;
            }
            None => self.markup = Some(Markup { tool: Tool::Pen, color: 0, width: 1, current: None }),
        }
    }

    /// Start a shape at an image point; `scale` is screen pixels per image pixel.
    pub fn begin(&mut self, at: (f32, f32), scale: f32, dpi: f32) {
        self.finish();
        let Some(m) = &mut self.markup else { return };
        let screen = if m.tool == Tool::Text { TEXT_HEIGHTS[m.width] } else { WIDTHS[m.width] };
        let points = if matches!(m.tool, Tool::Arrow | Tool::Box) { vec![at, at] } else { vec![at] };
        m.current = Some(Shape { tool: m.tool, color: COLORS[m.color], width: screen * dpi / scale, points, text: String::new() });
    }

    pub fn drag(&mut self, to: (f32, f32)) {
        let Some(shape) = self.markup.as_mut().and_then(|m| m.current.as_mut()) else { return };
        match shape.tool {
            Tool::Pen | Tool::Marker => shape.points.push(to),
            Tool::Arrow | Tool::Box => shape.points[1] = to,
            Tool::Text => {}
        }
    }

    pub fn typing(&mut self) -> Option<&mut Shape> {
        self.markup.as_mut()?.current.as_mut().filter(|s| s.tool == Tool::Text)
    }

    /// Mouse button up: text stays open for typing.
    pub fn release(&mut self) {
        if self.typing().is_none() {
            self.finish();
        }
    }

    pub fn finish(&mut self) {
        let Some(shape) = self.markup.as_mut().and_then(|m| m.current.take()) else { return };
        let empty = match shape.tool {
            Tool::Text => shape.text.trim().is_empty(),
            Tool::Arrow | Tool::Box => shape.points.first() == shape.points.last(),
            _ => false,
        };
        if !empty {
            self.shapes.push(shape);
            self.redo.clear();
            self.dirty = true;
        }
    }

    pub fn undo(&mut self) {
        self.finish();
        if let Some(s) = self.shapes.pop() {
            self.redo.push(s);
            self.dirty = true;
        }
    }

    pub fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            self.shapes.push(s);
            self.dirty = true;
        }
    }

    pub fn pick(&mut self, item: Item) {
        self.finish();
        let Some(m) = &mut self.markup else { return };
        match item {
            Item::Tool(t) => m.tool = t,
            Item::Color(c) => m.color = c.min(COLORS.len() - 1),
            Item::Width(w) => m.width = w.min(WIDTHS.len() - 1),
            Item::Bar => {}
        }
    }

    /// Markup over the picture: image point p appears at `origin + p * scale`.
    pub fn draw_shapes(&self, canvas: &mut Canvas, scale: f32, origin: (f32, f32)) {
        for s in &self.shapes {
            canvas.shape(s, scale, origin);
        }
        let Some(s) = self.markup.as_ref().and_then(|m| m.current.as_ref()) else { return };
        canvas.shape(s, scale, origin);
        if s.tool == Tool::Text {
            // A caret after the text being typed.
            let h = s.width * scale;
            let x = origin.0 + s.points[0].0 * scale + text_width(&s.text, h);
            let y = origin.1 + s.points[0].1 * scale;
            canvas.rect(x as i32, y as i32, 2, h as i32, s.color, 1.0);
        }
    }
}

/// The toolbar's boxes in window pixels: (x, y, width, height, item).
pub fn toolbar(dpi: f32) -> Vec<(i32, i32, i32, i32, Item)> {
    let s = |v: f32| (v * dpi).round() as i32;
    let (mut x, y, h) = (s(16.0), s(16.0), s(30.0));
    let mut out = Vec::new();
    for (tool, label) in TOOLS {
        let w = text_width(label, 16.0 * dpi) as i32 + s(16.0);
        out.push((x, y, w, h, Item::Tool(tool)));
        x += w + s(4.0);
    }
    x += s(12.0);
    for c in 0..COLORS.len() {
        out.push((x, y, h, h, Item::Color(c)));
        x += h + s(4.0);
    }
    x += s(12.0);
    for w in 0..WIDTHS.len() {
        out.push((x, y, h, h, Item::Width(w)));
        x += h + s(4.0);
    }
    out.insert(0, (s(8.0), s(8.0), x - s(4.0), h + s(16.0), Item::Bar));
    out
}

pub fn draw_toolbar(canvas: &mut Canvas, markup: &Markup, dpi: f32) {
    let s = |v: f32| (v * dpi).round() as i32;
    for (x, y, w, h, item) in toolbar(dpi) {
        match item {
            Item::Bar => {
                canvas.rect(x, y, w, h, [24, 24, 24], 0.85);
                let hint = "Ctrl+Z/Y undo/redo   Ctrl+S save   Ctrl+Shift+S save copy   Esc done";
                label(canvas, (x, y + h + s(6.0)), hint, dpi);
            }
            Item::Tool(t) => {
                if t == markup.tool {
                    canvas.rect(x, y, w, h, [0, 120, 215], 1.0);
                }
                let text = TOOLS.iter().find(|e| e.0 == t).map_or("", |e| e.1);
                canvas.text(((x + s(8.0)) as f32, (y + s(7.0)) as f32), text, 16.0 * dpi, [255, 255, 255]);
            }
            Item::Color(c) => {
                if c == markup.color {
                    canvas.rect(x, y, w, h, [0, 120, 215], 1.0);
                }
                canvas.rect(x + s(4.0), y + s(4.0), w - s(8.0), h - s(8.0), COLORS[c], 1.0);
            }
            Item::Width(i) => {
                if i == markup.width {
                    canvas.rect(x, y, w, h, [0, 120, 215], 1.0);
                }
                let d = s([4.0, 9.0, 16.0][i]);
                canvas.rect(x + (w - d) / 2, y + (h - d) / 2, d, d, [255, 255, 255], 1.0);
            }
        }
    }
}

/// The previous and next buttons: center x of each and their shared radius.
fn arrows(width: usize, dpi: f32) -> [(f32, isize); 2] {
    let inset = ARROW_RADIUS * dpi + 16.0 * dpi;
    [(inset, -1), (width as f32 - inset, 1)]
}

const ARROW_RADIUS: f32 = 26.0;

/// Which arrow is under the pointer: -1 previous, 1 next.
pub fn arrow_at(win: (u32, u32), dpi: f32, at: (f64, f64)) -> Option<isize> {
    let (x, y) = (at.0 as f32, at.1 as f32 - win.1 as f32 / 2.0);
    arrows(win.0 as usize, dpi).into_iter().find(|a| (x - a.0).hypot(y) <= ARROW_RADIUS * dpi).map(|a| a.1)
}

/// A translucent disc with a chevron at each side, darker under the pointer.
pub fn draw_arrows(canvas: &mut Canvas, over: Option<isize>, dpi: f32) {
    let y = canvas.height as f32 / 2.0;
    for (x, offset) in arrows(canvas.width, dpi) {
        let mut shape = |tool, color, width, points| canvas.shape(&Shape { tool, color, width: width * dpi, points, text: String::new() }, 1.0, (0.0, 0.0));
        // A marker dot is translucent and has twice its width as radius.
        for _ in 0..if over == Some(offset) { 3 } else { 1 } {
            shape(Tool::Marker, [0, 0, 0], ARROW_RADIUS / 2.0, vec![(x, y)]);
        }
        let d = offset as f32 * 5.0 * dpi;
        shape(Tool::Pen, [255, 255, 255], 3.0, vec![(x - d, y - 10.0 * dpi), (x + d, y), (x - d, y + 10.0 * dpi)]);
    }
}

/// White text on a dark box.
fn label(canvas: &mut Canvas, (x, y): (i32, i32), text: &str, dpi: f32) {
    let h = 16.0 * dpi;
    let pad = (6.0 * dpi) as i32;
    canvas.rect(x, y, text_width(text, h) as i32 + 2 * pad, h as i32 + 2 * pad, [24, 24, 24], 0.78);
    canvas.text(((x + pad) as f32, (y + pad) as f32), text, h, [255, 255, 255]);
}

/// Name, size, zoom and position in the bottom left corner.
pub fn draw_info(canvas: &mut Canvas, lines: &[String], dpi: f32) {
    let step = (30.0 * dpi) as i32;
    let mut y = canvas.height as i32 - lines.len() as i32 * step - (8.0 * dpi) as i32;
    for line in lines {
        label(canvas, ((8.0 * dpi) as i32, y), line, dpi);
        y += step;
    }
}

/// A short message, bottom center.
pub fn draw_toast(canvas: &mut Canvas, text: &str, dpi: f32) {
    let w = text_width(text, 16.0 * dpi) as i32 + (12.0 * dpi) as i32;
    label(canvas, ((canvas.width as i32 - w) / 2, canvas.height as i32 - (60.0 * dpi) as i32), text, dpi);
}

pub struct Toast {
    pub text: String,
    pub until: Instant,
}
