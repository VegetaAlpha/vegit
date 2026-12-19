//! Drawing, part 2: the Changes view (lists, line-staging diff, conflict resolver), popups,
//! the `:` command bar and the git command log.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as TLine, Span};
use ratatui::widgets::{Block, BorderType, Clear};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Focus, Hit, View};
use crate::changes::{CItem, CSeg, DIFF_BATCH, Side, dir_status, status_label};
use crate::diff::LineKind;
use crate::palette::{self, Row};
use crate::popup::{FieldKind, Popup, RAction, TextInput, Tone};
use crate::status::OpKind;
use crate::ui::*;

const OURS_BG: Color = Color::Rgb(0x1d, 0x2b, 0x40);
const THEIRS_BG: Color = Color::Rgb(0x33, 0x22, 0x3d);
const WARN_BG: Color = Color::Rgb(0x3a, 0x31, 0x1a);
const OK_BG: Color = Color::Rgb(0x1e, 0x33, 0x22);
const CUR_BG: Color = Color::Rgb(0x3a, 0x4f, 0x8a);

/// A resolver row: styled segments, background, and the block index if it's a block header.
type CRow = (Vec<(String, Style)>, Option<Color>, Option<usize>);

fn tone(t: Tone) -> Style {
    match t {
        Tone::Normal => st(FG),
        Tone::Dim => st(DIM),
        Tone::Title => bold(YELLOW),
        Tone::Key => bold(BLUE),
        Tone::Good => bold(GREEN),
        Tone::Bad => bold(RED),
        Tone::Warn => st(YELLOW),
    }
}

// ------------------------------------------------------------------ Changes view

pub fn draw_changes(f: &mut Frame, app: &mut App, body: Rect) {
    let mut body = body;
    if app.status.op.is_some() || app.status.conflicts() > 0 {
        draw_op_banner(f, app, Rect { height: 1, ..body });
        body.y += 1;
        body.height = body.height.saturating_sub(1);
    }
    if let Some(e) = &app.status.error {
        let e = e.clone();
        put(f, body.x + 2, body.y + 1, body.width.saturating_sub(4), &[(&format!("git status failed: {e}"), st(RED))]);
        return;
    }
    if app.zoom == 2 {
        return draw_cdiff(f, app, body);
    }
    let main = if app.zoom == 0 { draw_sidebar(f, app, body) } else { body };
    let lw = if app.zoom == 1 {
        ((main.width as f32 * 0.22).round() as u16).clamp(28, 44)
    } else {
        ((main.width as f32 * 0.38).round() as u16).clamp(30, 64)
    }
    .min(main.width / 2);
    // staged on top, what is still to stage below (like SourceTree / VS Code)
    // Staged folds to its title row by itself while empty (or by hand: ▾ / ▸)
    let staged_folded = app.staged_folded();
    let sh = if staged_folded {
        let n = app.status.staged().count();
        panel(f, app, Rect { width: lw, height: 2, ..main }, Focus::Staged, &format!("Staged ({n} file{})", if n == 1 { "" } else { "s" }), "");
        2
    } else {
        main.height / 2
    };
    if !staged_folded {
        draw_list(f, app, Side::Staged, Rect { width: lw, height: sh, ..main });
    }
    draw_list(f, app, Side::Unstaged, Rect { y: main.y + sh, width: lw, height: main.height - sh, ..main });
    draw_cdiff(f, app, Rect { x: main.x + lw, width: main.width - lw, ..main });
}

fn draw_op_banner(f: &mut Frame, app: &mut App, r: Rect) {
    let unres = app.status.conflicts();
    f.buffer_mut().set_style(r, Style::default().bg(if unres > 0 { WARN_BG } else { OK_BG }));
    let head = app.head_name();
    let mut segs: Vec<(String, Style)> = Vec::new();
    let split = app.splitting.map(|s| (s.to_hex_with_len(7).to_string(), app.data.index.get(&s).and_then(|&i| app.data.commits.get(i)).map(|c| c.summary.clone()).unwrap_or_default()));
    match &app.status.op {
        Some(_) if unres == 0 && let Some((short, subj)) = split => {
            segs.push(("✂ SPLITTING ".into(), bold(YELLOW)));
            segs.push((format!("{short} {subj}"), bold(FG)));
            segs.push(("  ·  commit it in parts — Continue puts what is left in a last commit with the original message".into(), st(DIM)));
        }
        Some(op) => {
            let (word, detail) = match op.kind {
                OpKind::Rebase => (
                    "REBASING ",
                    format!(
                        "{} onto {}{}",
                        if op.head_name.is_empty() { head.clone() } else { op.head_name.clone() },
                        op.onto,
                        op.step.map(|(a, b)| format!(" · commit {a}/{b}")).unwrap_or_default()
                    ),
                ),
                OpKind::Merge => ("MERGING ", format!("into {head}")),
                OpKind::SquashMerge => ("SQUASH MERGING ", format!("into {head}")),
                OpKind::CherryPick => ("CHERRY-PICKING ", format!("onto {head}")),
                OpKind::Revert => ("REVERTING ", format!("on {head}")),
            };
            segs.push((format!("{} {word}", if unres > 0 { "⚠" } else { "✓" }), bold(YELLOW)));
            segs.push((detail, bold(FG)));
            segs.push((
                if unres > 0 {
                    format!("  ·  {unres} conflicted file(s) — pick Ours / Theirs, then mark resolved")
                } else if matches!(op.kind, OpKind::Merge | OpKind::SquashMerge) {
                    "  ·  all resolved — commit the merge".to_string()
                } else {
                    "  ·  all resolved — continue".to_string()
                },
                st(DIM),
            ));
        }
        None => {
            segs.push(("⚠ CONFLICTS ".into(), bold(YELLOW)));
            segs.push((format!("{unres} file(s) — after applying a stash"), st(DIM)));
        }
    }
    let b: Vec<(&str, Style)> = segs.iter().map(|(t, s)| (t.as_str(), *s)).collect();
    put(f, r.x + 1, r.y, r.width.saturating_sub(2), &b);
}

fn draw_list(f: &mut Frame, app: &mut App, side: Side, area: Rect) {
    let items = app.items(side);
    let sel = app.sel_index(side);
    let n_files = if side.staged() { app.status.staged().count() } else { app.status.unstaged().count() };
    let focus = side.focus();
    let focused = app.focus == focus;
    let range: Option<(usize, usize)> = match (&app.range_f, sel) {
        (Some((s, k)), Some(cur)) if *s == side => items.iter().position(|it| it.key() == k).map(|a| (a.min(cur), a.max(cur))),
        _ => None,
    };
    // the footer explains the selected row in words
    let footer = if let Some((a, b)) = range {
        format!("{} selected", b - a + 1)
    } else if focused && let Some(i) = sel {
        match &items[i] {
            CItem::Dir { files, path, .. } => dir_status(&app.status, path, files, side).1.to_string(),
            CItem::File { entry, .. } => {
                let e = &app.status.entries[*entry];
                if e.conflict {
                    "conflicted · Enter to resolve".into()
                } else {
                    let c = e.letter(side.staged());
                    match (&e.orig, c) {
                        (Some(o), 'R') => format!("renamed from {o}"),
                        _ => status_label(c).to_string(),
                    }
                }
            }
        }
    } else {
        String::new()
    };
    let title = format!("{} ({n_files} file{})", if side.staged() { "Staged" } else { "Unstaged" }, if n_files == 1 { "" } else { "s" });
    let inner = panel(f, app, area, focus, &title, &footer);
    let ih = inner.height as usize;
    if focused {
        app.page = ih;
    }
    if items.is_empty() {
        let (t, c) = if side.staged() { ("(nothing staged — Space in Unstaged)", FAINT) } else { ("✓ nothing left to stage", GREEN) };
        put(f, inner.x + 2, inner.y, inner.width.saturating_sub(2), &[(t, st(c))]);
        return;
    }
    let follow = app.ch_follow;
    let off = if side.staged() { &mut app.off_s } else { &mut app.off_u };
    if focused && follow && let Some(s) = sel {
        if s < *off {
            *off = s;
        }
        if ih > 0 && s >= *off + ih {
            *off = s + 1 - ih;
        }
    }
    *off = (*off).min(items.len().saturating_sub(ih.max(1)));
    let off = *off;
    let w = inner.width;
    for (row, i) in (off..items.len()).take(ih).enumerate() {
        let y = inner.y + row as u16;
        let it = &items[i];
        if let Some((a, b)) = range
            && i >= a
            && i <= b
        {
            f.buffer_mut().set_style(Rect { x: inner.x, y, width: w, height: 1 }, sel_bg(false));
        }
        match it {
            CItem::Dir { label, depth, closed, files, path, .. } => {
                let (ch, _) = dir_status(&app.status, path, files, side);
                let c = status_color(ch);
                put(f, inner.x + 1, y, 1, &[(&ch.to_string(), bold(c))]);
                let x = inner.x + 3 + *depth as u16 * 2;
                let ls = if ch == ' ' { bold(BLUE) } else { bold(c) };
                put(f, x, y, w.saturating_sub(x - inner.x), &[(if *closed { "▸ " } else { "▾ " }, st(DIM)), (&format!("{label}/"), ls)]);
            }
            CItem::File { entry, depth, label, .. } => {
                let e = &app.status.entries[*entry];
                let ch = e.letter(side.staged());
                put(f, inner.x + 1, y, 1, &[(&ch.to_string(), bold(status_color(ch)))]);
                let indent = if app.ch_tree { 2 } else { 0 };
                let x = inner.x + 3 + *depth as u16 * 2 + indent;
                let avail = w.saturating_sub(x - inner.x);
                if e.conflict {
                    put(f, x, y, avail.saturating_sub(10), &[(label, st(RED))]);
                    put(f, inner.right() - 9, y, 8, &[("conflict", bold(RED))]);
                } else if ch == 'R' {
                    let old = e.orig.clone().unwrap_or_default();
                    put(f, x, y, avail, &[(label, st(MAGENTA)), (&format!("  ← {old}"), st(DIM))]);
                } else {
                    let counts = if side.staged() { app.status.counts_s.get(&e.path) } else { app.status.counts_u.get(&e.path) };
                    let (a, d) = counts.copied().unwrap_or((0, 0));
                    let cs = match (a, d) {
                        (0, 0) => String::new(),
                        (a, 0) => format!("+{a}"),
                        (0, d) => format!("-{d}"),
                        (a, d) => format!("+{a} -{d}"),
                    };
                    let cw = cs.width() as u16;
                    let name_style = match ch {
                        '?' | 'A' => st(ADD_FG),
                        'D' => st(RED).add_modifier(Modifier::CROSSED_OUT),
                        _ => st(FG),
                    };
                    let (dir, name) = if app.ch_tree {
                        ("", label.as_str())
                    } else {
                        match label.rfind('/') {
                            Some(p) => (&label[..=p], &label[p + 1..]),
                            None => ("", label.as_str()),
                        }
                    };
                    put(f, x, y, avail.saturating_sub(cw + 2), &[(dir, st(DIM)), (name, name_style)]);
                    if cw > 0 {
                        let (pa, pd) = cs.split_once(' ').map(|(a, d)| (a.to_string(), format!(" {d}"))).unwrap_or_else(|| if a > 0 { (cs.clone(), String::new()) } else { (String::new(), cs.clone()) });
                        put(f, inner.right() - cw - 1, y, cw, &[(&pa, st(ADD_FG)), (&pd, st(RED))]);
                    }
                }
            }
        }
        if Some(i) == sel {
            f.buffer_mut().set_style(Rect { x: inner.x, y, width: w, height: 1 }, sel_bg(focused));
        }
        app.hits.push((Rect { x: inner.x, y, width: w, height: 1 }, Hit::CItem(side, i)));
    }
}

fn status_color(c: char) -> Color {
    match c {
        '?' | 'A' => ADD_FG,
        'M' => YELLOW,
        'D' | 'U' => RED,
        'R' => MAGENTA,
        _ => DIM,
    }
}

/// Where the changed lines of a diff are drawn, found by the line itself (so notes above the
/// hunks don't shift them).
struct PickCells {
    /// For each pick: its row and, in the split view, its side (`Some(true)` = right).
    cells: Vec<(usize, Option<bool>)>,
    /// For each row: the picks drawn on it (the whole row or the left side first, then the right).
    on_row: Vec<[Option<usize>; 2]>,
}

/// `picks`: (hunk, line) of every changed line, as [`App::picks`] makes it; every hunk's rows
/// start with a separator.
fn pick_cells(fd: &crate::diff::FileDiff, picks: &[(usize, usize)], rows: &[DRow]) -> PickCells {
    // the pick of every line of the diff, hunk after hunk (`None`: a context line)
    let mut first_line = Vec::with_capacity(fd.hunks.len());
    let mut total = 0;
    for h in &fd.hunks {
        first_line.push(total);
        total += h.lines.len();
    }
    let mut pick_of = vec![None; total];
    for (pi, &(h, i)) in picks.iter().enumerate() {
        pick_of[first_line[h] + i] = Some(pi);
    }
    let mut cells = vec![(0, None); picks.len()];
    let mut on_row = vec![[None; 2]; rows.len()];
    let mut hunk: Option<usize> = None;
    for (r, row) in rows.iter().enumerate() {
        let sides = match row {
            DRow::Sep => {
                hunk = Some(hunk.map_or(0, |h| h + 1));
                continue;
            }
            DRow::Uni(l, ..) => [(Some(*l), None), (None, None)],
            DRow::Split(left, right) => [(left.as_ref().map(|s| s.0), Some(false)), (right.as_ref().map(|s| s.0), Some(true))],
            _ => continue,
        };
        let Some(h) = hunk.filter(|&h| h < fd.hunks.len()) else { continue };
        for (k, (line, side)) in sides.into_iter().enumerate() {
            let Some(i) = line.and_then(|l| index_in(&fd.hunks[h].lines, l)) else { continue };
            if let Some(pi) = pick_of[first_line[h] + i] {
                cells[pi] = (r, side);
                on_row[r][k] = Some(pi);
            }
        }
    }
    PickCells { cells, on_row }
}

/// The index of `item` in `slice`, from its address (`item` is one of the slice's own elements).
fn index_in<T>(slice: &[T], item: &T) -> Option<usize> {
    let size = std::mem::size_of::<T>().max(1);
    let start = slice.as_ptr().addr();
    let at = std::ptr::from_ref(item).addr();
    (at >= start && at < start + slice.len() * size).then(|| (at - start) / size)
}

fn draw_cdiff(f: &mut Frame, app: &mut App, area: Rect) {
    let side = app.last_side;
    let it = app.cur_item(side);
    let key = format!("{side:?}:{}", it.as_ref().map(|i| i.key().to_string()).unwrap_or_default());
    if key != app.cd_key {
        app.cd_key = key;
        app.dcur = 0;
        app.vstart = None;
        app.cd_off = 0;
    }
    let focused = app.focus == Focus::CDiff;
    match it {
        None => {
            let inner = panel(f, app, area, Focus::CDiff, "Diff", "");
            let clean = app.status.entries.is_empty() && app.status.op.is_none();
            if clean {
                put(f, inner.x + 2, inner.y + 1, inner.width.saturating_sub(4), &[("✓ Working tree clean", bold(GREEN))]);
                put(f, inner.x + 2, inner.y + 2, inner.width.saturating_sub(4), &[("No changes. Edit some code and come back.", st(DIM))]);
            } else {
                put(f, inner.x + 2, inner.y + 1, inner.width.saturating_sub(4), &[("Select a file on the left", st(DIM))]);
            }
        }
        Some(CItem::Dir { path, files, .. }) => {
            let inner = panel(f, app, area, Focus::CDiff, &format!("{} · {path}/ · {} files", if side.staged() { "Staged" } else { "Unstaged" }, files.len()), "");
            let ih = inner.height as usize;
            if focused {
                app.page = ih;
            }
            // only the files that fill the panel down to where it is scrolled, and a page more:
            // a folder can hold hundreds of changed files; scrolling on reads the next ones
            let paths: Vec<String> = files.iter().map(|&i| app.status.entries[i].path.clone()).collect();
            let want = app.cd_off.saturating_add(ih * 2);
            let mut diffs = Vec::new();
            let mut height = 0;
            let mut loading = false;
            for (i, p) in paths.iter().enumerate() {
                if height >= want {
                    break;
                }
                if !app.diff_asked(side, p) {
                    app.request_diffs(side, &paths[i..(i + DIFF_BATCH).min(paths.len())]);
                }
                let Some(d) = app.known_diff(side, p) else {
                    loading = true;
                    break;
                };
                if let Ok(Some(fd)) = d.as_ref() {
                    height += 2 + fd.hunks.iter().map(|h| h.lines.len() + 1).sum::<usize>();
                }
                diffs.push(d);
            }
            let mut rows: Vec<DRow> = Vec::new();
            for (i, d) in diffs.iter().enumerate() {
                if let Ok(Some(fd)) = d.as_ref() {
                    rows.push(DRow::FileHead(fd, i, paths.len()));
                    file_rows(fd, app.split, &mut app.hl, &mut rows);
                    rows.push(DRow::Note(String::new(), FAINT));
                }
            }
            if loading {
                rows.push(DRow::Note("loading…".into(), FAINT));
            }
            let vr = visual_rows(&rows, inner.width, app.wrap);
            app.cd_off = app.cd_off.min(vr.len().saturating_sub(ih));
            for (k, &(ri, part)) in vr.iter().skip(app.cd_off).take(ih).enumerate() {
                draw_drow_part(f, inner.x, inner.y + k as u16, inner.width, &rows[ri], part);
            }
        }
        Some(CItem::File { entry, .. }) => {
            let e = app.status.entries[entry].clone();
            if e.conflict {
                return draw_resolver(f, app, area, &e.path);
            }
            let Some(wd) = app.diff_to_show(side, &e.path, !focused) else {
                let inner = panel(f, app, area, Focus::CDiff, &e.path, "");
                put(f, inner.x + 1, inner.y, inner.width.saturating_sub(1), &[("loading…", st(FAINT))]);
                return;
            };
            let fd = match wd.as_ref() {
                Ok(Some(fd)) => fd,
                Ok(None) => {
                    let inner = panel(f, app, area, Focus::CDiff, &e.path, "");
                    put(f, inner.x + 1, inner.y, inner.width.saturating_sub(1), &[("(no diff)", st(FAINT))]);
                    return;
                }
                Err(err) => {
                    let inner = panel(f, app, area, Focus::CDiff, &e.path, "");
                    put(f, inner.x + 1, inner.y, inner.width.saturating_sub(1), &[(err, st(RED))]);
                    return;
                }
            };
            let title = format!("{} · {}", if side.staged() { "Staged" } else { "Unstaged" }, e.path);
            // a changed picture: Before | After instead of "binary file" (Space stages it whole)
            if fd.binary && crate::imgdiff::is_image(&e.path) {
                let inner = panel(f, app, area, Focus::CDiff, &title, "picture");
                let (old, new) = app.change_pictures(side, &e);
                return draw_pictures(f, app, inner, old, new);
            }
            let picks = App::picks(fd);
            app.dcur = app.dcur.min(picks.len().saturating_sub(1));
            let (a, b) = match app.vstart {
                Some(v) => (v.min(app.dcur), v.max(app.dcur)),
                None => (app.dcur, app.dcur),
            };
            let footer = if app.vstart.is_some() { format!("{} lines selected", b - a + 1) } else if fd.binary { "binary".into() } else { String::new() };
            let mut rows: Vec<DRow> = Vec::new();
            file_rows(fd, app.split, &mut app.hl, &mut rows);
            let pick_at = pick_cells(fd, &picks, &rows);
            let inner = panel(f, app, area, Focus::CDiff, &title, &footer);
            let ((lx, lw), (rx, rw)) = split_cols(inner.width);
            let cell = |y: u16, side: Option<bool>| match side {
                None => Rect { x: inner.x, y, width: inner.width, height: 1 },
                Some(false) => Rect { x: inner.x + lx, y, width: lw, height: 1 },
                Some(true) => Rect { x: inner.x + rx, y, width: rw, height: 1 },
            };
            let ih = inner.height as usize;
            // long lines wrap: scrolling and the cursor work in screen rows
            let vr = visual_rows(&rows, inner.width, app.wrap);
            let first_v = |ri: usize| vr.iter().position(|&(r, _)| r == ri).unwrap_or(0);
            if focused {
                app.page = ih;
                if let Some(&(cr, _)) = pick_at.cells.get(app.dcur) {
                    let top = first_v(cr);
                    let bottom = top + row_parts(&rows[cr], inner.width, app.wrap) - 1;
                    if top < app.cd_off + 1 {
                        app.cd_off = top.saturating_sub(1);
                    }
                    if ih > 2 && bottom + 2 > app.cd_off + ih {
                        app.cd_off = bottom + 2 - ih;
                    }
                }
            }
            app.cd_off = app.cd_off.min(vr.len().saturating_sub(ih));
            for (k, &(r, part)) in vr.iter().enumerate().skip(app.cd_off).take(ih) {
                let y = inner.y + (k - app.cd_off) as u16;
                draw_drow_part(f, inner.x, y, inner.width, &rows[r], part);
                // a split row holds up to two changed lines: the removed one left, the added one right
                for pi in pick_at.on_row[r].into_iter().flatten() {
                    let side = pick_at.cells[pi].1;
                    if focused && pi >= a && pi <= b {
                        let bg = if pi == app.dcur { CUR_BG } else { rgb(SEL) };
                        f.buffer_mut().set_style(cell(y, side), Style::default().bg(bg));
                    }
                    app.hits.push((cell(y, side), Hit::CLine(pi)));
                }
            }
            if matches!(fd.hunks.first().and_then(|h| h.lines.first()).map(|l| l.kind), Some(LineKind::Context)) || fd.hunks.is_empty() {
                // nothing extra
            }
        }
    }
}

/// A changed picture in a diff panel: Before | After side by side (one copy when the file is
/// added / deleted), each fitted to its half, its size and weight under it.
pub(crate) fn draw_pictures(f: &mut Frame, app: &mut App, inner: Rect, old: Option<crate::imgdiff::Src>, new: Option<crate::imgdiff::Src>) {
    use crate::imgdiff;
    if inner.width < 16 || inner.height < 4 {
        put(f, inner.x + 1, inner.y, inner.width.saturating_sub(1), &[("picture — make the panel bigger to see it", st(FAINT))]);
        return;
    }
    let both = old.is_some() && new.is_some();
    let sides: Vec<(&str, Color, imgdiff::Src)> = match (old, new) {
        (Some(o), Some(n)) => vec![("Before", RED, o), ("After", ADD_FG, n)],
        (Some(o), None) => vec![("Deleted", RED, o)],
        (None, Some(n)) => vec![("Added", ADD_FG, n)],
        (None, None) => return,
    };
    let font = app.picker.font_size();
    let cell = (font.width.max(1) as f32, font.height.max(1) as f32);
    let wd = app.data.workdir.clone();
    let hidden = overlay_open(app);
    // (the copy the picture is of — the last version while a new one decodes —, the picture)
    let loaded: Vec<Option<(imgdiff::Src, imgdiff::Loaded)>> = sides.iter().map(|(_, _, src)| app.imgs.get(&wd, src)).collect();
    // side by side, or one above the other when that shows them larger (wide pictures, tall panel)
    let sizes: Vec<(u32, u32)> = loaded.iter().flatten().filter_map(|(_, l)| l.as_ref().ok()).map(|p| (p.width, p.height)).collect();
    let stack = both && imgdiff::stacked(&sizes, inner.width, inner.height, cell);
    // each slot: the picture's area and the row of its caption under it
    let slots: Vec<(Rect, u16)> = if !both {
        vec![(Rect { x: inner.x + 1, y: inner.y, width: inner.width.saturating_sub(2), height: inner.height.saturating_sub(2) }, inner.bottom() - 1)]
    } else if stack {
        // picture, its caption, a blank row; then the other picture and its caption — both
        // halves the same height, so two pictures of one size show at one size
        let each = inner.height.saturating_sub(3) / 2;
        let a = Rect { x: inner.x + 1, y: inner.y, width: inner.width.saturating_sub(2), height: each };
        let b = Rect { y: a.bottom() + 2, ..a };
        vec![(a, a.bottom()), (b, b.bottom())]
    } else {
        let col_w = inner.width.saturating_sub(2 + imgdiff::GAP) / 2;
        let a = Rect { x: inner.x + 1, y: inner.y, width: col_w, height: inner.height.saturating_sub(2) };
        let b = Rect { x: a.x + col_w + imgdiff::GAP, ..a };
        vec![(a, inner.bottom() - 1), (b, inner.bottom() - 1)]
    };
    for (((label, color, _), loaded), (area, caption_y)) in sides.into_iter().zip(loaded).zip(slots) {
        let (x0, col_w) = (area.x, area.width);
        let centre = |f: &mut Frame, y: u16, segs: &[(&str, Style)]| {
            let w: usize = segs.iter().map(|(s, _)| s.width()).sum();
            let x = x0 + col_w.saturating_sub(w as u16) / 2;
            put(f, x, y, col_w.saturating_sub(x - x0), segs);
        };
        let info = match loaded {
            None => {
                centre(f, area.y + area.height / 2, &[("loading…", st(FAINT))]);
                String::new()
            }
            Some((_, Err(e))) => {
                centre(f, area.y + area.height / 2, &[(&format!("can't show it: {e}"), st(FAINT))]);
                String::new()
            }
            Some((shown, Ok(pic))) => {
                let (c, r) = imgdiff::fit(pic.width, pic.height, area.width, area.height, cell);
                // drawn on the picture thread; meanwhile a version / size of it that fits
                let picker = app.picker.clone();
                if let Some(((dc, dr), proto)) = app.imgs.drawn(&(shown, c, r), &pic, cell, &picker)
                    // a popup / the command bar on top: the picture would stay above it
                    && !hidden
                {
                    let rect = Rect { x: area.x + (area.width - dc) / 2, y: area.y + (area.height - dr) / 2, width: dc, height: dr };
                    f.render_widget(ratatui_image::Image::new(proto), rect);
                }
                format!("{}×{} · {}", pic.width, pic.height, imgdiff::size_text(pic.bytes))
            }
        };
        if info.is_empty() {
            centre(f, caption_y, &[(label, bold(color))]);
        } else {
            centre(f, caption_y, &[(label, bold(color)), ("  ", st(DIM)), (&info, st(DIM))]);
        }
    }
}

fn draw_resolver(f: &mut Frame, app: &mut App, area: Rect, path: &str) {
    let focused = app.focus == Focus::CDiff;
    let Some(cv) = app.conflict_view(path).cloned() else { return };
    let blocks = cv.blocks();
    let done = blocks.len() - cv.unresolved();
    let title = format!("Conflict · {path} · {done}/{} blocks", blocks.len());
    let footer = if !blocks.is_empty() && done == blocks.len() { "all blocks resolved — Space marks the file resolved" } else { "" };
    let inner = panel(f, app, area, Focus::CDiff, &title, footer);
    if let Some(note) = &cv.deleted_note {
        put(f, inner.x + 2, inner.y + 1, inner.width.saturating_sub(4), &[(note, bold(YELLOW))]);
        put(f, inner.x + 2, inner.y + 3, inner.width.saturating_sub(4), &[("Choose to keep the file or delete it", st(DIM))]);
        return;
    }
    // (segments, background, block index for the clickable header)
    let mut rows: Vec<CRow> = Vec::new();
    let mut cur_row = 0;
    for (si, s) in cv.segs.iter().enumerate() {
        match s {
            CSeg::Ctx(lines) => {
                for l in lines {
                    rows.push((vec![("      ".into(), Style::default()), (l.clone(), st(DIM))], None, None));
                }
            }
            CSeg::Block { ours, base, base_label, theirs, ours_label, theirs_label, choice } => {
                let bi = blocks.iter().position(|&b| b == si).unwrap_or(0);
                if bi == cv.cur {
                    cur_row = rows.len();
                }
                match choice {
                    Some(c) => {
                        rows.push((vec![(format!("  ✓ Chosen: {}", c.label()), bold(GREEN)), ("   u: undo".into(), st(DIM))], None, Some(bi)));
                        for l in s.result() {
                            rows.push((vec![("    + ".into(), st(ADD_FG)), (l, st(FG))], Some(ADD_BG), None));
                        }
                    }
                    None => {
                        rows.push((vec![("  <<<<<<< OURS ".into(), bold(BLUE)), (format!("({ours_label})"), st(DIM))], None, Some(bi)));
                        for l in ours {
                            rows.push((vec![("      ".into(), Style::default()), (l.clone(), st(FG))], Some(OURS_BG), None));
                        }
                        if let Some(bl) = base_label {
                            rows.push((vec![("  ||||||| BASE ".into(), bold(DIM)), (format!("({bl})"), st(FAINT))], None, None));
                            for l in base {
                                rows.push((vec![("      ".into(), Style::default()), (l.clone(), st(DIM))], None, None));
                            }
                        }
                        rows.push((vec![("  =======".into(), st(DIM))], None, None));
                        for l in theirs {
                            rows.push((vec![("      ".into(), Style::default()), (l.clone(), st(FG))], Some(THEIRS_BG), None));
                        }
                        rows.push((vec![("  >>>>>>> THEIRS ".into(), bold(MAGENTA)), (format!("({theirs_label})"), st(DIM))], None, None));
                        rows.push((
                            vec![
                                ("    ".into(), Style::default()),
                                ("Ours".into(), bold(BLUE)),
                                ("  ·  ".into(), st(FAINT)),
                                ("Theirs".into(), bold(MAGENTA)),
                                ("  ·  ".into(), st(FAINT)),
                                ("Both".into(), bold(GREEN)),
                                ("  ·  ".into(), st(FAINT)),
                                ("Both, theirs first".into(), st(GREEN)),
                            ],
                            None,
                            None,
                        ));
                    }
                }
            }
        }
    }
    let ih = inner.height as usize;
    if focused {
        app.page = ih;
    }
    let mut off = cv.off;
    if focused {
        if cur_row < off {
            off = cur_row;
        }
        if cur_row + 6 > off + ih {
            off = (cur_row + 6).saturating_sub(ih);
        }
    }
    off = off.min(rows.len().saturating_sub(ih));
    if let Some(c) = &mut app.conflict {
        c.off = off;
    }
    for (r, (segs, bg, head)) in rows.iter().enumerate().skip(off).take(ih) {
        let y = inner.y + (r - off) as u16;
        if let Some(bg) = bg {
            f.buffer_mut().set_style(Rect { x: inner.x, y, width: inner.width, height: 1 }, Style::default().bg(*bg));
        }
        let b: Vec<(&str, Style)> = segs.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        put(f, inner.x, y, inner.width, &b);
        if let Some(bi) = head {
            if focused && *bi == cv.cur {
                f.buffer_mut().set_style(Rect { x: inner.x, y, width: inner.width, height: 1 }, Style::default().bg(CUR_BG));
            }
            app.hits.push((Rect { x: inner.x, y, width: inner.width, height: 1 }, Hit::Block(*bi)));
        }
    }
}

// ------------------------------------------------------------------ git command log

pub fn draw_cmd_log(f: &mut Frame, app: &mut App, r: Rect) {
    let b = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(st(BORDER))
        .title(TLine::from(vec![Span::styled(" ×", bold(DIM)), Span::styled(" Git log — every write is a real git command ", st(TITLE))]))
        .title_bottom(TLine::from(Span::styled(format!(" {} commands ", app.cmd_log.len()), st(FAINT))).right_aligned());
    let inner = b.inner(r);
    f.render_widget(b, r);
    app.hits.push((Rect { x: r.x + 1, y: r.y, width: 2, height: 1 }, Hit::HideCmdLog));
    let mut lines: Vec<(Vec<(String, Style)>,)> = Vec::new();
    for (t, cmd, out, ok) in &app.cmd_log {
        let secs = t.rem_euclid(86400);
        let tz = 0;
        let _ = tz;
        lines.push((vec![(format!("{:02}:{:02}:{:02} ", secs / 3600, secs % 3600 / 60, secs % 60), st(FAINT)), ("$ ".into(), st(GREEN)), (cmd.clone(), st(if *ok { CYAN } else { RED }))],));
        for l in out.lines().take(6) {
            lines.push((vec![("         ".into(), Style::default()), (l.to_string(), st(DIM))],));
        }
    }
    let ih = inner.height as usize;
    let start = lines.len().saturating_sub(ih);
    for (i, (segs,)) in lines.iter().skip(start).enumerate() {
        let b: Vec<(&str, Style)> = segs.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        put(f, inner.x + 1, inner.y + i as u16, inner.width.saturating_sub(1), &b);
    }
    if lines.is_empty() {
        put(f, inner.x + 1, inner.y, inner.width.saturating_sub(1), &[("(no git commands run yet)", st(FAINT))]);
    }
}

// ------------------------------------------------------------------ popups

fn frame(f: &mut Frame, app: &mut App, area: Rect, w: u16, h: u16, title: &str, danger: bool) -> Rect {
    let w = w.min(area.width.saturating_sub(4)).max(20);
    let h = h.min(area.height.saturating_sub(2)).max(3);
    let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
    f.render_widget(Clear, r);
    let c = if danger { RED } else { FOCUS };
    let b = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(bold(c))
        .title(TLine::from(Span::styled(format!(" {title} "), bold(c))))
        .style(Style::default().bg(POP_BG));
    let inner = b.inner(r);
    f.render_widget(b, r);
    app.hits.push((r, Hit::Popup));
    inner
}

/// Text input with a visible cursor (and • for passwords).
fn draw_input(f: &mut Frame, x: u16, y: u16, w: u16, t: &TextInput, focused: bool) {
    f.buffer_mut().set_style(Rect { x, y, width: w, height: 1 }, Style::default().bg(INPUT_BG));
    let chars: Vec<char> = if t.masked { t.text.iter().map(|_| '•').collect() } else { t.text.clone() };
    // keep the cursor visible
    let avail = w.saturating_sub(2) as usize;
    let mut start = 0;
    let widths: Vec<usize> = chars.iter().map(|c| unicode_width::UnicodeWidthChar::width(*c).unwrap_or(1)).collect();
    while widths[start..t.cur.min(chars.len())].iter().sum::<usize>() >= avail && start < chars.len() {
        start += 1;
    }
    let mut cx = x + 1;
    for (i, ch) in chars.iter().enumerate().skip(start) {
        if cx >= x + w - 1 {
            break;
        }
        let s = if focused && i == t.cur { Style::default().fg(INK).bg(FG) } else { Style::default().fg(FG).bg(INPUT_BG) };
        cx = put(f, cx, y, x + w - cx, &[(&ch.to_string(), s)]);
    }
    if focused && t.cur >= chars.len() && cx < x + w {
        put(f, cx, y, 1, &[(" ", Style::default().bg(FG))]);
    }
}

pub fn draw_popup(f: &mut Frame, app: &mut App, area: Rect, idx: usize, top: bool) {
    // popups are drawn bottom to top; take the one we need out to avoid borrowing the app twice
    let Some(p) = app.popups.get(idx) else { return };
    match p {
        Popup::Menu(m) => {
            let m = m.clone();
            let lw = m.items.iter().flatten().map(|i| i.label.width() + i.key.width() + 6 + i.dis.as_ref().map(|d| d.width() + 3).unwrap_or(0)).max().unwrap_or(20);
            let w = (lw as u16 + 4).max(m.title.width() as u16 + 6).min(90);
            let inner = frame(f, app, area, w, m.items.len() as u16 + 2, &m.title, false);
            // short terminals: scroll so the selected row stays visible
            let ih = inner.height as usize;
            let off = if m.sel >= ih { m.sel + 1 - ih } else { 0 };
            for (i, it) in m.items.iter().enumerate().skip(off).take(ih) {
                let y = inner.y + (i - off) as u16;
                match it {
                    None => {
                        put(f, inner.x, y, inner.width, &[(&"─".repeat(inner.width as usize), st(BORDER))]);
                    }
                    Some(it) => {
                        let ks = format!(" {:<6}", it.key);
                        let ls = if it.dis.is_some() {
                            st(FAINT)
                        } else if it.danger {
                            st(RED)
                        } else {
                            st(FG)
                        };
                        let mut segs: Vec<(String, Style)> = vec![(ks, if it.dis.is_some() { st(FAINT) } else { bold(BLUE) }), (it.label.clone(), ls)];
                        if let Some(d) = &it.dis {
                            segs.push((format!("  — {d}"), st(FAINT).add_modifier(Modifier::ITALIC)));
                        }
                        let b: Vec<(&str, Style)> = segs.iter().map(|(t, s)| (t.as_str(), *s)).collect();
                        put(f, inner.x, y, inner.width, &b);
                        if i == m.sel {
                            f.buffer_mut().set_style(Rect { x: inner.x, y, width: inner.width, height: 1 }, Style::default().bg(rgb(SEL)));
                        }
                        if top {
                            app.hits.push((Rect { x: inner.x, y, width: inner.width, height: 1 }, Hit::MenuItem(i)));
                        }
                    }
                }
            }
        }
        Popup::Confirm(c) => {
            let c = c.clone();
            let w = c.lines.iter().map(|l| l.width()).max().unwrap_or(10).max(c.title.width()) as u16 + 8;
            let inner = frame(f, app, area, w.max(44), c.lines.len() as u16 + 5, &c.title, c.danger);
            for (i, l) in c.lines.iter().enumerate() {
                put(f, inner.x + 2, inner.y + 1 + i as u16, inner.width.saturating_sub(4), &[(l, st(FG))]);
            }
            let y = inner.bottom().saturating_sub(1);
            let yes = format!(" {} ", c.yes);
            let x0 = inner.x + 2;
            let x = put(f, x0, y, inner.width, &[(&yes, bold(INK).bg(if c.danger { RED } else { GREEN }))]);
            let x2 = put(f, x + 2, y, inner.width, &[(" Cancel ", st(FG).bg(INPUT_BG))]);
            app.hits.push((Rect { x: x0, y, width: x - x0, height: 1 }, Hit::Button(true)));
            app.hits.push((Rect { x: x + 2, y, width: x2 - x - 2, height: 1 }, Hit::Button(false)));
        }
        Popup::Info(i) => {
            let i = i.clone();
            let h = (i.lines.len() as u16 + 2).min(area.height.saturating_sub(2));
            let inner = frame(f, app, area, i.width, h, &i.title, false);
            let ih = inner.height as usize;
            let off = i.off.min(i.lines.len().saturating_sub(ih));
            app.info_vis = ih;
            if let Some(Popup::Info(x)) = app.popups.get_mut(idx) {
                x.off = off;
            }
            for (r, line) in i.lines.iter().skip(off).take(ih).enumerate() {
                let segs: Vec<(&str, Style)> = line.iter().map(|(t, tn)| (t.as_str(), tone(*tn))).collect();
                let end = put(f, inner.x + 1, inner.y + r as u16, inner.width.saturating_sub(2), &segs);
                // a mouse selection takes the text without the margin
                crate::select::note_row(crate::select::CodeRow { y: inner.y + r as u16, pane: (inner.x, inner.width), code: (inner.x + 1, end.max(inner.x + 1)), cont: false });
            }
            if i.lines.len() > ih {
                let pct = format!(" {}/{} ", (off + ih).min(i.lines.len()), i.lines.len());
                put(f, inner.right().saturating_sub(pct.width() as u16 + 1), inner.bottom().saturating_sub(1), pct.width() as u16, &[(&pct, st(FAINT))]);
            }
        }
        Popup::Ask(a) if !a.choices.is_empty() => {
            let choices = a.choices.clone();
            let sel = a.sel;
            let host = crate::auth::parse_prompt(&a.prompt).map(|p| p.host).unwrap_or_default();
            let inner = frame(f, app, area, 76, choices.len() as u16 + 7, &format!("Sign in to {host}"), false);
            put(f, inner.x + 2, inner.y + 1, inner.width.saturating_sub(4), &[("This remote uses HTTPS — pick how to sign in:", st(FG))]);
            for (i, c) in choices.iter().enumerate() {
                let y = inner.y + 3 + i as u16;
                let row = Rect { x: inner.x + 1, y, width: inner.width.saturating_sub(2), height: 1 };
                put(f, row.x, y, row.width, &[(&format!(" {:<4}", i + 1), bold(BLUE)), (&c.label(), st(FG))]);
                if i == sel {
                    f.buffer_mut().set_style(row, Style::default().bg(rgb(SEL)));
                }
                if top {
                    app.hits.push((row, Hit::MenuItem(i)));
                }
            }
            let y = inner.y + 4 + choices.len() as u16;
            put(f, inner.x + 2, y, inner.width.saturating_sub(4), &[("vegit keeps no passwords — git's credential helper does", st(FAINT))]);
        }
        Popup::Ask(a) => {
            let prompt = a.prompt.clone();
            let input = a.input.clone();
            let plain = a.note.is_empty();
            let note = if plain { "Asked by git / ssh — vegit doesn't store it".to_string() } else { a.note.clone() };
            let lines = wrap(&prompt, 64);
            let notes = wrap(&note, 64);
            let inner = frame(f, app, area, 72, lines.len() as u16 + notes.len() as u16 + 7, if input.masked { "Password / passphrase" } else { "git asks" }, false);
            for (i, l) in lines.iter().enumerate() {
                put(f, inner.x + 2, inner.y + 1 + i as u16, inner.width.saturating_sub(4), &[(l, st(FG))]);
            }
            let y = inner.y + 2 + lines.len() as u16;
            draw_input(f, inner.x + 2, y, inner.width.saturating_sub(4), &input, true);
            for (i, l) in notes.iter().enumerate() {
                put(f, inner.x + 2, y + 2 + i as u16, inner.width.saturating_sub(4), &[(l, st(if plain { FAINT } else { YELLOW }))]);
            }
            buttons(f, app, inner.x + 2, y + 3 + notes.len() as u16, "Send");
        }
        Popup::IRebase(ir) => {
            let ir = ir.clone();
            let inner = frame(f, app, area, 96, ir.items.len() as u16 + 6, &format!("Interactive rebase after {} — newest on top", ir.label), false);
            for (i, it) in ir.items.iter().enumerate().take(inner.height.saturating_sub(4) as usize) {
                let y = inner.y + i as u16;
                app.hits.push((Rect { x: inner.x, y, width: inner.width, height: 1 }, Hit::MenuItem(i)));
                let (word, ws) = match it.action {
                    RAction::Pick => ("pick  ", bold(BLUE)),
                    RAction::Reword => ("reword", bold(YELLOW)),
                    RAction::Edit => ("edit  ", bold(YELLOW)),
                    RAction::Squash => ("squash", bold(MAGENTA)),
                    RAction::Fixup => ("fixup ", bold(MAGENTA)),
                    RAction::Drop => ("drop  ", bold(RED)),
                };
                let msg = it.msg.clone().unwrap_or_else(|| it.summary.clone());
                let ms = if it.action == RAction::Drop { st(FAINT).add_modifier(Modifier::CROSSED_OUT) } else { st(FG) };
                put(f, inner.x + 1, y, inner.width.saturating_sub(2), &[(word, ws), ("  ", Style::default()), (&format!("{} ", it.id.to_hex_with_len(7)), st(YELLOW)), (&msg, ms)]);
                if i == ir.sel {
                    f.buffer_mut().set_style(Rect { x: inner.x, y, width: inner.width, height: 1 }, Style::default().bg(rgb(SEL)));
                }
            }
            put(f, inner.x + 1, inner.bottom().saturating_sub(3), inner.width.saturating_sub(2), &[("squash / fixup join a commit into the one below it", st(FAINT))]);
            buttons(f, app, inner.x + 1, inner.bottom().saturating_sub(1), "Start rebase");
        }
        Popup::Form(fm) => {
            let fm = fm.clone();
            let field_h = |k: &FieldKind| -> u16 {
                match k {
                    FieldKind::Text(_) => 2,
                    FieldKind::Area(t) => 1 + (t.text.iter().filter(|c| **c == '\n').count() as u16 + 1).clamp(3, 8),
                    FieldKind::Check(_) | FieldKind::Note(_) => 1,
                    FieldKind::Radio(o, _) => 1 + o.len() as u16,
                }
            };
            let body_h: u16 = fm.fields.iter().map(|x| field_h(&x.kind) + 1).sum::<u16>() + fm.desc.len() as u16 + if fm.desc.is_empty() { 0 } else { 1 };
            // + a blank row between the last field and the buttons
            let inner = frame(f, app, area, fm.width, body_h + 4, &fm.title, false);
            let w = inner.width.saturating_sub(4);
            let x = inner.x + 2;
            let mut y = inner.y + 1;
            for d in &fm.desc {
                put(f, x, y, w, &[(d, st(DIM))]);
                y += 1;
            }
            if !fm.desc.is_empty() {
                y += 1;
            }
            for (i, fl) in fm.fields.iter().enumerate() {
                if y >= inner.bottom().saturating_sub(1) {
                    break;
                }
                let foc = i == fm.fi;
                // field titles look like the sidebar sections: BOLD CAPITALS
                let ls = if foc { bold(GREEN) } else { bold(TITLE) };
                let title = fl.label.to_uppercase();
                // every field can be clicked: a text box takes the focus, a check box toggles,
                // a radio option is picked
                match &fl.kind {
                    FieldKind::Radio(opts, _) => {
                        for k in 0..opts.len() {
                            app.hits.push((Rect { x, y: y + 1 + k as u16, width: w, height: 1 }, Hit::FormField(i, k)));
                        }
                    }
                    FieldKind::Note(_) => {}
                    k => app.hits.push((Rect { x, y, width: w, height: field_h(k) }, Hit::FormField(i, 0))),
                }
                match &fl.kind {
                    FieldKind::Text(t) => {
                        put(f, x, y, w, &[(&title, ls)]);
                        draw_input(f, x, y + 1, w, t, foc);
                        if t.text.is_empty() && !fl.hint.is_empty() && !foc {
                            put(f, x + 1, y + 1, w.saturating_sub(2), &[(&fl.hint, st(FAINT).bg(INPUT_BG))]);
                        } else if t.text.is_empty() && !fl.hint.is_empty() {
                            put(f, x + 2, y + 1, w.saturating_sub(3), &[(&fl.hint, st(FAINT).bg(INPUT_BG))]);
                        }
                        if fl.key == "s" && matches!(fm.kind, crate::popup::FormKind::Commit { .. } | crate::popup::FormKind::Reword { .. }) {
                            let n = t.text.len();
                            let c = format!("{n}/50");
                            put(f, x + w - c.width() as u16, y, c.width() as u16, &[(&c, st(if n > 72 { RED } else if n > 50 { YELLOW } else { FAINT }))]);
                        }
                    }
                    FieldKind::Area(t) => {
                        put(f, x, y, w, &[(&title, ls)]);
                        let rows = field_h(&fl.kind) - 1;
                        let (cl, cc) = t.cursor_line_col();
                        let lines: Vec<String> = t.value().split('\n').map(str::to_string).collect();
                        let first = cl.saturating_sub(rows as usize - 1);
                        for r in 0..rows {
                            let yy = y + 1 + r;
                            f.buffer_mut().set_style(Rect { x, y: yy, width: w, height: 1 }, Style::default().bg(INPUT_BG));
                            let li = first + r as usize;
                            if let Some(l) = lines.get(li) {
                                // long line: keep the cursor in view by scrolling it sideways
                                let vis = w.saturating_sub(3) as usize;
                                let skip = if foc && li == cl && cc > vis { cc - vis } else { 0 };
                                let shown: String = l.chars().skip(skip).collect();
                                put(f, x + 1, yy, w.saturating_sub(2), &[(&shown, st(FG).bg(INPUT_BG))]);
                                if foc && li == cl {
                                    let cc = cc - skip;
                                    let l = &shown;
                                    let cx = x + 1 + l.chars().take(cc).collect::<String>().width() as u16;
                                    let ch = l.chars().nth(cc).map(|c| c.to_string()).unwrap_or_else(|| " ".into());
                                    put(f, cx, yy, 1, &[(&ch, Style::default().fg(INK).bg(FG))]);
                                }
                            } else if foc && li == cl {
                                put(f, x + 1, yy, 1, &[(" ", Style::default().bg(FG))]);
                            }
                        }
                    }
                    FieldKind::Check(b) => {
                        let mark = if *b { "[x] " } else { "[ ] " };
                        put(f, x, y, w, &[(mark, if foc { bold(GREEN) } else { st(FG) }), (&fl.label, ls), (&format!("  {}", fl.hint), st(FAINT))]);
                    }
                    FieldKind::Radio(opts, sel) => {
                        put(f, x, y, w, &[(&title, ls)]);
                        for (k, (_, lab, desc)) in opts.iter().enumerate() {
                            let on = k == *sel;
                            put(f, x + 1, y + 1 + k as u16, w.saturating_sub(1), &[(if on { "(•) " } else { "( ) " }, if on { bold(GREEN) } else { st(DIM) }), (lab, if on { bold(FG) } else { st(FG) }), (&format!("  {desc}"), st(FAINT))]);
                        }
                    }
                    FieldKind::Note(t) => {
                        put(f, x, y, w, &[(t, st(DIM))]);
                    }
                }
                y += field_h(&fl.kind) + 1;
            }
            buttons(f, app, x, inner.bottom().saturating_sub(1), &fm.ok);
        }
    }
}

/// The OK / Cancel buttons every popup ends with (clickable).
fn buttons(f: &mut Frame, app: &mut App, x: u16, y: u16, ok: &str) {
    let ok = format!(" {ok} ");
    let nx = put(f, x, y, 40, &[(&ok, bold(INK).bg(GREEN))]);
    let n2 = put(f, nx + 2, y, 12, &[(" Cancel ", st(FG).bg(INPUT_BG))]);
    app.hits.push((Rect { x, y, width: nx - x, height: 1 }, Hit::Button(true)));
    app.hits.push((Rect { x: nx + 2, y, width: n2 - nx - 2, height: 1 }, Hit::Button(false)));
}

// ------------------------------------------------------------------ command bar

pub fn draw_palette(f: &mut Frame, app: &mut App, area: Rect) {
    let rows = app.palette_rows();
    let tree = app.cmd_tree();
    let Some(p) = &app.palette else { return };
    let input = p.input.clone();
    let sel = p.sel;
    let base = p.base.clone();
    let q = base.clone().unwrap_or_else(|| input.value());
    let part = palette::resolve(&tree, &q).part.to_lowercase();
    let first_sel = rows.iter().position(Row::selectable);
    let w = area.width.saturating_sub(2).min(110);
    let max_rows = (area.height.saturating_sub(6)).clamp(4, 18) as usize;
    let ih = rows.len().clamp(1, max_rows);
    let h = ih as u16 + 2;
    let r = Rect { x: area.x + 1, y: area.bottom().saturating_sub(1 + h), width: w, height: h };
    f.render_widget(Clear, r);
    let b = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(bold(FOCUS))
        .title(TLine::from(Span::styled(" Commands ", bold(FOCUS))))
        .style(Style::default().bg(POP_BG));
    let inner = b.inner(r);
    f.render_widget(b, r);
    app.hits.push((r, Hit::Popup));
    let mut off = app.palette.as_ref().map(|p| p.off).unwrap_or(0);
    if let Some(s) = sel {
        if s < off {
            off = s;
        }
        if s >= off + ih {
            off = s + 1 - ih;
        }
    }
    off = off.min(rows.len().saturating_sub(ih));
    if let Some(p) = &mut app.palette {
        p.off = off;
    }
    let name_w = (w as usize * 36 / 100).min(34);
    for (i, row) in rows.iter().enumerate().skip(off).take(ih) {
        let y = inner.y + (i - off) as u16;
        match row {
            Row::Header(t) => {
                put(f, inner.x + 1, y, inner.width.saturating_sub(2), &[(t, bold(YELLOW))]);
            }
            Row::Info(l, d) => {
                put(f, inner.x + 1, y, inner.width.saturating_sub(2), &[(l, bold(GREEN)), (&format!("   {d}"), st(DIM))]);
            }
            Row::Item { label, desc, key, dis, more, .. } => {
                let m = if !part.is_empty() && label.to_lowercase().starts_with(&part) { part.chars().count() } else { 0 };
                let (a, b2): (String, String) = (label.chars().take(m).collect(), label.chars().skip(m).collect());
                let name_style = if dis.is_some() { st(FAINT) } else { st(FG) };
                put(
                    f,
                    inner.x + 2,
                    y,
                    name_w as u16,
                    &[(&a, if dis.is_some() { st(FAINT) } else { bold(FG).add_modifier(Modifier::UNDERLINED) }), (&b2, name_style), (if *more { " …" } else { "" }, st(DIM))],
                );
                let dtext = dis.clone().unwrap_or_else(|| desc.clone());
                put(f, inner.x + 3 + name_w as u16, y, inner.width.saturating_sub(name_w as u16 + 12), &[(&dtext, if dis.is_some() { st(FAINT).add_modifier(Modifier::ITALIC) } else { st(DIM) })]);
                if !key.is_empty() {
                    put(f, inner.right().saturating_sub(key.width() as u16 + 2), y, key.width() as u16, &[(key, bold(BLUE))]);
                }
                if sel == Some(i) {
                    f.buffer_mut().set_style(Rect { x: inner.x, y, width: inner.width, height: 1 }, Style::default().bg(rgb(SEL)));
                } else if sel.is_none() && Some(i) == first_sel && !input.text.is_empty() {
                    f.buffer_mut().set_style(Rect { x: inner.x, y, width: inner.width, height: 1 }, Style::default().bg(rgb(SEL_DIM)));
                }
                app.hits.push((Rect { x: inner.x, y, width: inner.width, height: 1 }, Hit::PaletteRow(i)));
            }
        }
    }
    // the input line replaces the key bar
    let y = area.bottom() - 1;
    // wipe the key bar under it, not just recolour it
    put(f, area.x, y, area.width, &[(&" ".repeat(area.width as usize), Style::default().bg(INPUT_BG))]);
    let x = put(f, area.x, y, area.width, &[(" ❯ ", bold(GREEN).bg(INPUT_BG))]);
    draw_input(f, x - 1, y, area.width.saturating_sub(x - area.x + 30), &input, true);
    if base.is_none()
        && let Some((rest, _)) = palette::ghost(&tree, &input.value())
    {
        let tx = x + input.value().width() as u16 + 1;
        put(f, tx, y, area.right().saturating_sub(tx), &[(&rest, st(FAINT).bg(INPUT_BG))]);
    }
    // right side of the input line: the message (errors from Enter) or the bar's own keys
    let right: Vec<(String, Style)> = match &app.msg {
        Some((m, _)) => vec![(m.clone(), bold(YELLOW).bg(INPUT_BG))],
        None => [("Tab", "complete"), ("↑↓", "select"), ("→", "accept"), ("Enter", "run"), ("Esc", "close")]
            .iter()
            .flat_map(|(k, d)| [(format!("{k} "), bold(BLUE).bg(INPUT_BG)), (format!("{d}  "), st(DIM).bg(INPUT_BG))])
            .collect(),
    };
    let rw: u16 = right.iter().map(|(t, _)| t.width() as u16).sum();
    let used = x + input.value().width() as u16 + 4;
    if rw + 2 < area.right().saturating_sub(used) {
        let b: Vec<(&str, Style)> = right.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        put(f, area.right() - rw - 1, y, rw, &b);
    }
    let _ = View::Log;
}

// ------------------------------------------------------------------ start screen (no repository)

pub fn draw_start(f: &mut Frame, app: &mut App, body: Rect) {
    use crate::ops::StartItem;
    let items = app.start_items();
    let recent = items.iter().any(|it| matches!(it, StartItem::Recent(_)));
    let w = body.width.saturating_sub(4).min(84);
    let rows = items.len() as u16 + 3;
    let h = (rows + 3).min(body.height);
    let area = Rect { x: body.x + (body.width - w) / 2, y: body.y + body.height.saturating_sub(h) / 3, width: w, height: h };
    let inner = panel_box(f, area, "Open a repository");
    let mut y = inner.y + 1;
    let mut header = false;
    for (i, it) in items.iter().enumerate() {
        if y >= inner.bottom() {
            break;
        }
        if matches!(it, StartItem::Recent(_)) && !header {
            header = true;
            put(f, inner.x + 1, y, inner.width.saturating_sub(2), &[(&"─".repeat(inner.width.saturating_sub(2) as usize), st(BORDER))]);
            put(f, inner.x + 3, y + 1, inner.width.saturating_sub(4), &[("Recent", bold(BRIGHT))]);
            y += 2;
        }
        let row = Rect { x: inner.x + 1, y, width: inner.width.saturating_sub(2), height: 1 };
        match it {
            StartItem::Open => {
                put(f, row.x + 2, y, row.width.saturating_sub(2), &[("› ", st(GREEN)), ("Open a repository on this computer…", bold(FG))]);
            }
            StartItem::Clone => {
                put(f, row.x + 2, y, row.width.saturating_sub(2), &[("+ ", st(GREEN)), ("Clone a repository…", bold(FG))]);
            }
            StartItem::Recent(p) => {
                let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let path = crate::ui::home_path(p);
                put(f, row.x + 4, y, row.width.saturating_sub(4), &[(&format!("{name:<22} "), st(FG)), (&path, st(DIM))]);
            }
        }
        if i == app.start_sel {
            f.buffer_mut().set_style(row, Style::default().bg(rgb(SEL)));
        }
        app.hits.push((row, Hit::Start(i)));
        y += 1;
    }
    if !recent && y + 1 < inner.bottom() {
        put(f, inner.x + 3, y + 1, inner.width.saturating_sub(4), &[("No recent repos yet — or start vegit inside one: vegit ~/path/to/repo", st(FAINT))]);
    }
}

/// A plain rounded box with a title (not a focusable panel).
fn panel_box(f: &mut Frame, area: Rect, title: &str) -> Rect {
    use ratatui::widgets::{Block, BorderType, Borders, Clear};
    f.render_widget(Clear, area);
    let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(st(BORDER)).title(ratatui::text::Span::styled(format!(" {title} "), bold(BRIGHT)));
    let inner = b.inner(area);
    f.render_widget(b, area);
    inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_lines_are_found_in_both_layouts() {
        let patch = "diff --git a/old.txt b/new.txt\nsimilarity index 80%\nrename from old.txt\nrename to new.txt\n--- a/old.txt\n+++ b/new.txt\n@@ -1,4 +1,4 @@\n a\n-b\n-c\n+B\n+C\n d\n";
        let fd = &crate::diff::parse(patch)[0];
        let picks = App::picks(fd);
        let mut hl = crate::highlight::Highlighter::default();
        // one column: the "renamed from" note, the hunk separator, then the lines in order
        let mut rows = Vec::new();
        file_rows(fd, false, &mut hl, &mut rows);
        let at = pick_cells(fd, &picks, &rows);
        assert_eq!(at.cells, vec![(3, None), (4, None), (5, None), (6, None)]);
        assert_eq!(at.on_row[3..7], [[Some(0), None], [Some(1), None], [Some(2), None], [Some(3), None]]);
        assert_eq!(at.on_row[2], [None, None], "a context line is not a pick");
        // split: b | B on one row, c | C on the next
        let mut rows = Vec::new();
        file_rows(fd, true, &mut hl, &mut rows);
        let at = pick_cells(fd, &picks, &rows);
        assert_eq!(at.cells, vec![(3, Some(false)), (4, Some(false)), (3, Some(true)), (4, Some(true))]);
        assert_eq!(at.on_row[3..5], [[Some(0), Some(2)], [Some(1), Some(3)]]);
        assert_eq!(at.on_row[2], [None, None], "a context line is not a pick");
    }

    #[test]
    fn changed_lines_of_a_later_hunk_are_found_too() {
        let patch = "diff --git a/x.txt b/x.txt\n--- a/x.txt\n+++ b/x.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n@@ -10,3 +10,3 @@\n x\n-y\n+Y\n z\n";
        let fd = &crate::diff::parse(patch)[0];
        let picks = App::picks(fd);
        let mut hl = crate::highlight::Highlighter::default();
        let mut rows = Vec::new();
        file_rows(fd, false, &mut hl, &mut rows);
        assert_eq!(pick_cells(fd, &picks, &rows).cells, vec![(2, None), (3, None), (7, None), (8, None)]);
        let mut rows = Vec::new();
        file_rows(fd, true, &mut hl, &mut rows);
        assert_eq!(pick_cells(fd, &picks, &rows).cells, vec![(2, Some(false)), (2, Some(true)), (6, Some(false)), (6, Some(true))]);
    }
}
