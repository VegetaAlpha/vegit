//! Mouse text selection: drag inside a panel to select, let go to copy.
//!
//! The selection never leaves the panel it started in (and in a split diff, the side it
//! started on). On diff lines only the code is taken — no line numbers or +/- signs — and a
//! long line that wraps over several screen rows is copied back as one line.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use std::cell::RefCell;
use unicode_width::UnicodeWidthStr;

const SEL_BG: Color = Color::Rgb(0x26, 0x4f, 0x78);

/// A screen row the diff painter filled with code.
#[derive(Clone, Copy, Debug)]
pub struct CodeRow {
    pub y: u16,
    /// x and width of the pane (one side of a split diff, or the whole diff)
    pub pane: (u16, u16),
    /// first column of the code and the column after its last character
    pub code: (u16, u16),
    /// a continuation row of a wrapped line
    pub cont: bool,
}

thread_local! {
    static CODE_ROWS: RefCell<Vec<CodeRow>> = const { RefCell::new(Vec::new()) };
}

/// Start of a frame: forget the code rows of the last one.
pub fn clear_rows() {
    CODE_ROWS.with(|c| c.borrow_mut().clear());
}

pub fn note_row(r: CodeRow) {
    CODE_ROWS.with(|c| c.borrow_mut().push(r));
}

#[derive(Clone, Copy, Debug)]
pub struct Sel {
    /// inside of the panel the drag started in
    pub area: Rect,
    /// where the drag started and where the mouse is now
    pub a: (u16, u16),
    pub b: (u16, u16),
    /// copy the text on the next frame (the mouse button was let go)
    pub copy: bool,
}

/// Paint the selection over the frame and return its text.
pub fn apply(buf: &mut Buffer, sel: &Sel) -> String {
    let rows = CODE_ROWS.with(|c| c.borrow().clone());
    rows_text(buf, sel, &rows, true)
}

fn rows_text(buf: &mut Buffer, sel: &Sel, rows: &[CodeRow], paint: bool) -> String {
    let area = sel.area.intersection(buf.area);
    if area.is_empty() {
        return String::new();
    }
    let (s, e) = if (sel.a.1, sel.a.0) <= (sel.b.1, sel.b.0) { (sel.a, sel.b) } else { (sel.b, sel.a) };
    let (mut left, mut right) = (area.x, area.right());
    // started on one side of a split diff: stay on that side
    if let Some(r) = rows.iter().find(|r| r.y == sel.a.1 && sel.a.0 >= r.pane.0 && sel.a.0 < r.pane.0 + r.pane.1) {
        left = left.max(r.pane.0);
        right = right.min(r.pane.0 + r.pane.1);
    }
    let mut out = String::new();
    let mut first = true;
    for y in s.1.max(area.y)..=e.1.min(area.bottom().saturating_sub(1)) {
        let mut x0 = if y == s.1 { s.0 } else { left }.clamp(left, right);
        let mut x1 = if y == e.1 { e.0.saturating_add(1) } else { right }.clamp(left, right);
        let code = rows.iter().find(|r| r.y == y && r.pane.0 >= left && r.pane.0 + r.pane.1 <= right);
        if let Some(r) = code {
            x0 = x0.max(r.code.0);
            x1 = x1.min(r.code.1);
        }
        let mut line = String::new();
        let mut x = x0;
        while x < x1 {
            let sym = buf[(x, y)].symbol().to_string();
            let w = sym.width().max(1) as u16;
            if paint {
                for dx in 0..w.min(right - x) {
                    buf[(x + dx, y)].set_bg(SEL_BG);
                }
            }
            line.push_str(&sym);
            x += w;
        }
        // a wrapped line continues on this row: no line break
        if !first && !code.is_some_and(|r| r.cont) {
            out.push('\n');
        }
        out.push_str(if code.is_some() { &line } else { line.trim_end() });
        first = false;
    }
    out.trim_end_matches('\n').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(lines: &[&str]) -> Buffer {
        Buffer::with_lines(lines.iter().copied())
    }

    #[test]
    fn plain_rows_stay_in_panel() {
        let mut b = buf(&["|abc def  |", "|ghi      |", "|jkl mno  |"]);
        let sel = Sel { area: Rect::new(1, 0, 9, 3), a: (5, 0), b: (3, 2), copy: true };
        assert_eq!(rows_text(&mut b, &sel, &[], false), "def\nghi\njkl");
    }

    #[test]
    fn code_rows_skip_gutter_and_join_wraps() {
        let mut b = buf(&["  1 + let x = 12", "    ↪ 34;      ", "  2 + y();     "]);
        let rows = [
            CodeRow { y: 0, pane: (0, 16), code: (6, 16), cont: false },
            CodeRow { y: 1, pane: (0, 16), code: (6, 9), cont: true },
            CodeRow { y: 2, pane: (0, 16), code: (6, 10), cont: false },
        ];
        let sel = Sel { area: Rect::new(0, 0, 16, 3), a: (0, 0), b: (15, 2), copy: true };
        assert_eq!(rows_text(&mut b, &sel, &rows, false), "let x = 1234;\ny();");
    }

    #[test]
    fn split_side_is_kept() {
        let mut b = buf(&["  1 a()  │  1 b()  ", "  2 c()  │  2 d()  "]);
        let rows = [
            CodeRow { y: 0, pane: (0, 9), code: (4, 7), cont: false },
            CodeRow { y: 0, pane: (10, 9), code: (14, 17), cont: false },
            CodeRow { y: 1, pane: (0, 9), code: (4, 7), cont: false },
            CodeRow { y: 1, pane: (10, 9), code: (14, 17), cont: false },
        ];
        let sel = Sel { area: Rect::new(0, 0, 19, 2), a: (12, 0), b: (18, 1), copy: true };
        assert_eq!(rows_text(&mut b, &sel, &rows, false), "b()\nd()");
    }
}
