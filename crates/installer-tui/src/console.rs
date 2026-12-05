//! Drawing on kmscon, the console of the live ISO (ADR 0013 "Boot").
//!
//! kmscon's software renderer (`text_bbulk.c`) keeps its own cache of what
//! it drew in each cell and repaints a cell only when its character or
//! attributes differ from that cache, with special cases around
//! double-width glyphs. With Hangul on screen, ratatui's partial updates
//! leave halves of old glyphs and old characters behind; neither erasing
//! lines nor clearing the screen removes them (checked on the ISO). The
//! first frame, which the renderer paints completely, is always clean.
//!
//! [`Repaint`] makes every changed frame such a complete paint: the cells
//! with the default background alternate between "default background"
//! (`Color::Reset`) and palette black (`Color::Black`) each time the
//! content changes. Both are black on the console, but they are different
//! attributes, so ratatui rewrites every cell and the renderer repaints
//! every cell, in order. Frames that did not change keep their colours and
//! write nothing. Other terminals draw normally.

use ratatui::buffer::Buffer;
use ratatui::style::Color;

/// Forces complete repaints of changed frames on kmscon.
#[derive(Debug, Default)]
pub struct Repaint {
    prev: Option<Buffer>,
    black: bool,
}

impl Repaint {
    pub fn new() -> Self {
        Self::default()
    }

    /// Call with each frame after drawing it: flips the background of the
    /// default-background cells when the frame differs from the last one.
    pub fn apply(&mut self, buf: &mut Buffer) {
        if self.prev.as_ref() != Some(&*buf) {
            self.black = !self.black;
            self.prev = Some(buf.clone());
        }
        if self.black {
            for cell in buf.content.iter_mut() {
                if cell.bg == Color::Reset {
                    cell.bg = Color::Black;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    fn bgs(buf: &Buffer) -> Vec<Color> {
        buf.content().iter().map(|c| c.bg).collect()
    }

    #[test]
    fn each_change_flips_every_default_background() {
        let mut repaint = Repaint::new();
        let mut first = Buffer::with_lines(["정상", "ok  "]);
        repaint.apply(&mut first);
        let mut second = Buffer::with_lines(["상태", "ok  "]);
        repaint.apply(&mut second);
        // Consecutive changed frames differ in every cell, so all are
        // rewritten, including the rows whose text stayed the same.
        assert!(bgs(&first).iter().all(|c| *c == Color::Black));
        assert!(bgs(&second).iter().all(|c| *c == Color::Reset));
        assert!(first
            .content()
            .iter()
            .zip(second.content())
            .all(|(a, b)| a != b));
    }

    #[test]
    fn an_unchanged_frame_keeps_its_colours() {
        let mut repaint = Repaint::new();
        let mut first = Buffer::with_lines(["정상"]);
        repaint.apply(&mut first);
        let mut again = Buffer::with_lines(["정상"]);
        repaint.apply(&mut again);
        // Identical output: ratatui writes nothing.
        assert_eq!(first, again);
    }

    #[test]
    fn explicit_backgrounds_are_kept() {
        let mut repaint = Repaint::new();
        let mut buf = Buffer::with_lines(["ab"]);
        buf.set_style(
            ratatui::layout::Rect::new(0, 0, 1, 1),
            Style::default().bg(Color::Cyan),
        );
        repaint.apply(&mut buf);
        assert_eq!(bgs(&buf), vec![Color::Cyan, Color::Black]);
    }

    #[test]
    fn the_text_is_not_changed() {
        let mut repaint = Repaint::new();
        let mut buf = Buffer::with_lines(["네트워크 a"]);
        let before: Vec<String> = buf.content().iter().map(|c| c.symbol().into()).collect();
        repaint.apply(&mut buf);
        let after: Vec<String> = buf.content().iter().map(|c| c.symbol().into()).collect();
        assert_eq!(before, after);
    }
}
