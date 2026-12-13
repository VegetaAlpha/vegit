//! Commit graph: lane layout + rendering the graph column as an image.
//!
//! The graph is drawn as a picture (kitty / iTerm2 / Sixel via `ratatui-image`, halfblocks as
//! the fallback) so lanes are continuous and curves are smooth — see `CLAUDE.md`.

use gix::ObjectId;
use image::RgbaImage;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::repo::CommitInfo;

/// Lane colours (One Dark–like), shared with the text UI.
pub const LANE_COLORS: [(u8, u8, u8); 8] = [
    (0x61, 0xaf, 0xef),
    (0xe5, 0xc0, 0x7b),
    (0x98, 0xc3, 0x79),
    (0xc6, 0x78, 0xdd),
    (0x56, 0xb6, 0xc2),
    (0xe0, 0x6c, 0x75),
    (0xd1, 0x9a, 0x66),
    (0xa9, 0xb6, 0x65),
];

/// One row of the graph. Kept small: there is one per loaded commit (50 000+ on big repos), so
/// the three lane lists share a single `u16` allocation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphRow {
    /// Lane of this commit's node.
    pub col: usize,
    /// [pass…, merge_in…, parents…]
    lanes: Box<[u16]>,
    n_pass: u16,
    n_merge: u16,
    /// True if a line comes from above into the node in its own lane.
    pub from_above: bool,
    pub is_merge: bool,
}

impl GraphRow {
    /// Lanes that just pass through this row (vertical lines).
    pub fn pass(&self) -> impl Iterator<Item = usize> + '_ {
        self.lanes[..self.n_pass as usize].iter().map(|&x| x as usize)
    }
    /// Lanes (other than `col`) that end in this commit (curves from the top into the node).
    pub fn merge_in(&self) -> impl Iterator<Item = usize> + '_ {
        self.lanes[self.n_pass as usize..(self.n_pass + self.n_merge) as usize].iter().map(|&x| x as usize)
    }
    /// Lanes the parents continue in (curves/lines from the node to the bottom).
    pub fn parents(&self) -> impl Iterator<Item = usize> + '_ {
        self.lanes[(self.n_pass + self.n_merge) as usize..].iter().map(|&x| x as usize)
    }
    /// Number of lanes this row touches.
    pub fn width(&self) -> usize {
        self.lanes.iter().map(|&x| x as usize).chain([self.col]).max().unwrap_or(0) + 1
    }
}

/// Incremental lane assignment: feed commits in display order (children before parents).
#[derive(Default)]
pub struct Layouter {
    lanes: Vec<Option<ObjectId>>,
}

impl Layouter {
    pub fn push(&mut self, c: &CommitInfo) -> GraphRow {
        let before = std::mem::take(&mut self.lanes);
        let mut after = before.clone();
        let col = before
            .iter()
            .position(|l| *l == Some(c.id))
            .unwrap_or_else(|| after.iter().position(Option::is_none).unwrap_or(after.len()));
        let mut merge_in = Vec::new();
        for (i, l) in after.iter_mut().enumerate() {
            if *l == Some(c.id) {
                *l = None;
                if i != col {
                    merge_in.push(i);
                }
            }
        }
        let from_above = before.get(col).copied().flatten() == Some(c.id);
        while after.len() <= col {
            after.push(None);
        }
        let mut parents = Vec::new();
        for (k, p) in c.parents.iter().enumerate() {
            let j = match after.iter().position(|l| *l == Some(*p)) {
                Some(j) => j,
                None => {
                    let j = if k == 0 && after[col].is_none() {
                        col
                    } else {
                        match after.iter().position(Option::is_none) {
                            Some(j) => j,
                            None => {
                                after.push(None);
                                after.len() - 1
                            }
                        }
                    };
                    after[j] = Some(*p);
                    j
                }
            };
            parents.push(j);
        }
        while after.last() == Some(&None) {
            after.pop();
        }
        let pass: Vec<usize> = before.iter().enumerate().filter(|(_, l)| l.is_some() && **l != Some(c.id)).map(|(i, _)| i).collect();
        self.lanes = after;
        let lanes: Box<[u16]> = pass.iter().chain(&merge_in).chain(&parents).map(|&x| x as u16).collect();
        GraphRow { col, lanes, n_pass: pass.len() as u16, n_merge: merge_in.len() as u16, from_above, is_merge: c.parents.len() > 1 }
    }
}

/// Lay out a whole list at once.
pub fn layout(commits: &[CommitInfo]) -> Vec<GraphRow> {
    let mut l = Layouter::default();
    commits.iter().map(|c| l.push(c)).collect()
}

/// Width of the graph column in terminal cells for the given lane count.
pub fn cells_for_lanes(lanes: usize) -> u16 {
    (lanes.max(1) * 2 + 1) as u16
}

pub struct RenderOpts {
    pub cell_w: f32,
    pub cell_h: f32,
    /// Row (relative to the slice) to paint with the selection colour.
    pub selected: Option<usize>,
    pub selected_rgb: (u8, u8, u8),
    /// Row (relative) of HEAD, drawn with a ring.
    pub head: Option<usize>,
}

/// Render `rows` into an RGBA image `cells_w` cells wide, one cell row per commit.
pub fn render(rows: &[GraphRow], cells_w: u16, o: &RenderOpts) -> RgbaImage {
    let (cw, ch) = (o.cell_w, o.cell_h);
    let w = ((cells_w as f32) * cw).round().max(1.0) as u32;
    let h = ((rows.len() as f32) * ch).round().max(1.0) as u32;
    let mut pm = Pixmap::new(w, h).expect("pixmap size");
    let lane_x = |i: usize| (2 * i + 1) as f32 * cw;
    let stroke = Stroke { width: (cw * 0.2).max(1.6), ..Stroke::default() };
    let paint_of = |rgb: (u8, u8, u8), a: u8| {
        let mut p = Paint::default();
        p.set_color_rgba8(rgb.0, rgb.1, rgb.2, a);
        p.anti_alias = true;
        p
    };
    let color = |lane: usize| LANE_COLORS[lane % LANE_COLORS.len()];

    if let Some(s) = o.selected.filter(|s| *s < rows.len())
        && let Some(r) = Rect::from_xywh(0.0, s as f32 * ch, w as f32, ch) {
            pm.fill_rect(r, &paint_of(o.selected_rgb, 255), Transform::identity(), None);
        }

    let seg = |pm: &mut Pixmap, x1: f32, y1: f32, x2: f32, y2: f32, lane: usize| {
        let mut pb = PathBuilder::new();
        pb.move_to(x1, y1);
        if (x1 - x2).abs() < 0.5 {
            pb.line_to(x2, y2);
        } else {
            let my = (y1 + y2) / 2.0;
            pb.cubic_to(x1, my, x2, my, x2, y2);
        }
        if let Some(path) = pb.finish() {
            pm.stroke_path(&path, &paint_of(color(lane), 255), &stroke, Transform::identity(), None);
        }
    };

    for (r, row) in rows.iter().enumerate() {
        let top = r as f32 * ch;
        let mid = top + ch / 2.0;
        let bot = top + ch;
        for i in row.pass() {
            seg(&mut pm, lane_x(i), top, lane_x(i), bot, i);
        }
        for i in row.merge_in() {
            seg(&mut pm, lane_x(i), top, lane_x(row.col), mid, i);
        }
        if row.from_above {
            seg(&mut pm, lane_x(row.col), top, lane_x(row.col), mid, row.col);
        }
        for j in row.parents() {
            seg(&mut pm, lane_x(row.col), mid, lane_x(j), bot, j);
        }
        // node
        let rad = (cw.min(ch) * 0.34).max(2.5);
        let (nx, c) = (lane_x(row.col), color(row.col));
        if let Some(circle) = PathBuilder::from_circle(nx, mid, rad) {
            if row.is_merge {
                let bg = if o.selected == Some(r) { o.selected_rgb } else { (0x1a, 0x1b, 0x1f) };
                pm.fill_path(&circle, &paint_of(bg, 255), FillRule::Winding, Transform::identity(), None);
                pm.stroke_path(&circle, &paint_of(c, 255), &stroke, Transform::identity(), None);
            } else {
                pm.fill_path(&circle, &paint_of(c, 255), FillRule::Winding, Transform::identity(), None);
            }
        }
        if o.head == Some(r)
            && let Some(ring) = PathBuilder::from_circle(nx, mid, rad + stroke.width * 1.6) {
                let thin = Stroke { width: stroke.width * 0.8, ..Stroke::default() };
                pm.stroke_path(&ring, &paint_of(c, 255), &thin, Transform::identity(), None);
            }
    }

    let mut img = RgbaImage::new(w, h);
    for (px, out) in pm.pixels().iter().zip(img.pixels_mut()) {
        let c = px.demultiply();
        *out = image::Rgba([c.red(), c.green(), c.blue(), c.alpha()]);
    }
    img
}

/// One graph cell drawn with a character, for terminals that cannot show images (Terminal.app,
/// plain xterm…): halfblocks shrink the picture to 1×2 dots per cell and the thin lines vanish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextCell {
    pub ch: char,
    pub rgb: (u8, u8, u8),
}

/// The graph row as characters, `cells_w` cells wide: lane `i` sits in cell `2i + 1` like the
/// image, curves become rounded corners (`╭ ╮ ╰ ╯`), nodes `●` (merge `○`, HEAD `◉`).
pub fn text_row(row: &GraphRow, cells_w: u16, head: bool) -> Vec<Option<TextCell>> {
    const UP: u8 = 1;
    const DOWN: u8 = 2;
    const LEFT: u8 = 4;
    const RIGHT: u8 = 8;
    let n = cells_w as usize;
    let mut mask = vec![0u8; n];
    let mut rgb: Vec<Option<(u8, u8, u8)>> = vec![None; n];
    let color = |lane: usize| LANE_COLORS[lane % LANE_COLORS.len()];
    let x = |lane: usize| 2 * lane + 1;
    // vertical parts win the colour of a shared cell: the lane you follow down stays one colour
    let mut vert = |cell: usize, bits: u8, lane: usize, mask: &mut Vec<u8>| {
        if cell < n {
            mask[cell] |= bits;
            rgb[cell] = Some(color(lane));
        }
    };
    let mut horiz = Vec::new();
    for i in row.pass() {
        vert(x(i), UP | DOWN, i, &mut mask);
    }
    for i in row.merge_in() {
        vert(x(i), UP | if i > row.col { LEFT } else { RIGHT }, i, &mut mask);
        horiz.push(i);
    }
    for j in row.parents().filter(|&j| j != row.col) {
        vert(x(j), DOWN | if j > row.col { LEFT } else { RIGHT }, j, &mut mask);
        horiz.push(j);
    }
    for lane in horiz {
        let (a, b) = (x(lane.min(row.col)), x(lane.max(row.col)));
        for cell in a + 1..b.min(n) {
            mask[cell] |= LEFT | RIGHT;
            rgb[cell].get_or_insert(color(lane));
        }
    }
    let mut out: Vec<Option<TextCell>> = mask
        .iter()
        .zip(&rgb)
        .map(|(&m, &c)| {
            let ch = match m {
                0 => return None,
                m if m == UP | DOWN || m == UP || m == DOWN => '│',
                m if m == LEFT | RIGHT || m == LEFT || m == RIGHT => '─',
                m if m == UP | LEFT => '╯',
                m if m == UP | RIGHT => '╰',
                m if m == DOWN | LEFT => '╮',
                m if m == DOWN | RIGHT => '╭',
                m if m == UP | DOWN | LEFT => '┤',
                m if m == UP | DOWN | RIGHT => '├',
                m if m == LEFT | RIGHT | DOWN => '┬',
                m if m == LEFT | RIGHT | UP => '┴',
                // a lane crossing a horizontal one: draw the lane on top — `┼` would read as a join
                _ => '│',
            };
            Some(TextCell { ch, rgb: c.unwrap_or(color(0)) })
        })
        .collect();
    if x(row.col) < n {
        let ch = if head { '◉' } else if row.is_merge { '○' } else { '●' };
        out[x(row.col)] = Some(TextCell { ch, rgb: color(row.col) });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> ObjectId {
        let mut b = [0u8; 20];
        b[0] = n;
        ObjectId::from_bytes_or_panic(&b)
    }
    fn c(n: u8, parents: &[u8]) -> CommitInfo {
        CommitInfo {
            id: oid(n),
            short: n.to_string(),
            parents: parents.iter().map(|p| oid(*p)).collect(),
            summary: String::new(),
            body: String::new(),
            author: "".into(),
            time: 0,
            tz: 0,
        }
    }
    fn run(cs: Vec<CommitInfo>) -> Vec<GraphRow> {
        layout(&cs)
    }

    #[test]
    fn linear_history_stays_in_lane_zero() {
        let rows = run(vec![c(3, &[2]), c(2, &[1]), c(1, &[])]);
        assert!(rows.iter().all(|r| r.col == 0));
        assert!(rows[1].from_above && rows[2].from_above);
        assert_eq!(rows[0].parents().collect::<Vec<_>>(), vec![0]);
        assert!(rows[2].parents().next().is_none());
    }

    #[test]
    fn merge_opens_second_lane_and_closes_it() {
        // 4 = merge(3, 2); 3 -> 1; 2 -> 1
        let rows = run(vec![c(4, &[3, 2]), c(3, &[1]), c(2, &[1]), c(1, &[])]);
        assert!(rows[0].is_merge);
        assert_eq!(rows[0].parents().collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(rows[1].col, 0);
        assert_eq!(rows[1].pass().collect::<Vec<_>>(), vec![1]);
        assert_eq!(rows[2].col, 1);
        assert_eq!(rows[2].parents().collect::<Vec<_>>(), vec![0]); // joins lane 0, which already expects 1
        assert_eq!(rows[3].col, 0);
        assert!(rows[3].from_above);
    }

    #[test]
    fn two_tips_sharing_a_parent_merge_in() {
        // 3 -> 1, 2 -> 1 (two branch tips)
        let rows = run(vec![c(3, &[1]), c(2, &[1]), c(1, &[])]);
        assert_eq!(rows[1].col, 1);
        assert_eq!(rows[1].parents().collect::<Vec<_>>(), vec![0]); // curves back into lane 0 inside its own row
        assert_eq!(rows[2].col, 0);
        assert!(rows[2].from_above && rows[2].merge_in().next().is_none());
    }

    #[test]
    fn text_row_draws_merges_and_forks() {
        let rows = run(vec![c(4, &[3, 2]), c(3, &[1]), c(2, &[1]), c(1, &[])]);
        let s = |r: &GraphRow, head| text_row(r, cells_for_lanes(2), head).iter().map(|c| c.map_or(' ', |c| c.ch)).collect::<String>();
        assert_eq!(s(&rows[0], true), " ◉─╮ ");
        assert_eq!(s(&rows[1], false), " ● │ ");
        assert_eq!(s(&rows[2], false), " ├─● "); // lane 0 passes, 2 curves back into it
        assert_eq!(s(&rows[3], false), " ●   ");
    }

    #[test]
    fn text_row_lane_stays_on_top_of_a_crossing() {
        // 3 = merge(1, 7) in lane 0 while lane 1 (8 -> 2) passes: the curve to lane 2 goes under it
        let rows = run(vec![c(9, &[3]), c(8, &[2]), c(3, &[1, 7])]);
        let s: String = text_row(&rows[2], cells_for_lanes(3), false).iter().map(|c| c.map_or(' ', |c| c.ch)).collect();
        assert_eq!(s, " ○─│─╮ ");
    }

    #[test]
    fn render_produces_expected_size() {
        let rows = run(vec![c(4, &[3, 2]), c(3, &[1]), c(2, &[1]), c(1, &[])]);
        let o = RenderOpts { cell_w: 8.0, cell_h: 16.0, selected: Some(1), selected_rgb: (40, 60, 110), head: Some(0) };
        let img = render(&rows, cells_for_lanes(2), &o);
        assert_eq!((img.width(), img.height()), (40, 64));
    }
}
