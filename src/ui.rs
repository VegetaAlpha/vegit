//! Drawing. Layout, colours and keys follow `docs/tui-mockup.html`.

use image::DynamicImage;
use ratatui::layout::{Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as TLine, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui::Frame;
use ratatui_image::{Image, Resize};
use unicode_width::UnicodeWidthStr;

use std::rc::Rc;

use crate::app::{App, Focus, GraphKey, Hit, SearchMode, SideItem, View};
use crate::changes::{CItem, Side};
use crate::diff::{FileDiff, Line, LineKind};
use crate::filetree::Item;
use crate::graph::{self, RenderOpts};
use crate::highlight::{HLine, Highlighter};
use crate::popup::{FieldKind, Popup};
use crate::repo::RefKind;
use crate::status::OpKind;
use crate::ui2;

// ---- palette (fixed, no settings — see CLAUDE.md) ----
pub(crate) const BORDER: Color = Color::Rgb(0x5f, 0x66, 0x73);
pub(crate) const FOCUS: Color = Color::Rgb(0x98, 0xc3, 0x79);
pub(crate) const TITLE: Color = Color::Rgb(0xae, 0xb3, 0xbd);
pub(crate) const DIM: Color = Color::Rgb(0x7c, 0x81, 0x8c);
pub(crate) const FAINT: Color = Color::Rgb(0x57, 0x5c, 0x66);
pub(crate) const FG: Color = Color::Rgb(0xd4, 0xd7, 0xdd);
pub(crate) const BLUE: Color = Color::Rgb(0x61, 0xaf, 0xef);
pub(crate) const CYAN: Color = Color::Rgb(0x56, 0xb6, 0xc2);
pub(crate) const GREEN: Color = Color::Rgb(0x98, 0xc3, 0x79);
pub(crate) const YELLOW: Color = Color::Rgb(0xe5, 0xc0, 0x7b);
pub(crate) const RED: Color = Color::Rgb(0xe0, 0x6c, 0x75);
pub(crate) const MAGENTA: Color = Color::Rgb(0xc6, 0x78, 0xdd);
pub(crate) const BAR_BG: Color = Color::Rgb(0x22, 0x24, 0x2a);
pub(crate) const POP_BG: Color = Color::Rgb(0x20, 0x22, 0x27);
pub(crate) const INPUT_BG: Color = Color::Rgb(0x2a, 0x2d, 0x34);
pub(crate) const ADD_BG: Color = Color::Rgb(0x1e, 0x33, 0x22);
pub(crate) const DEL_BG: Color = Color::Rgb(0x3b, 0x20, 0x23);
pub(crate) const ADD_STRONG: Color = Color::Rgb(0x2f, 0x5d, 0x36);
pub(crate) const DEL_STRONG: Color = Color::Rgb(0x6b, 0x2b, 0x31);
pub(crate) const VOID: Color = Color::Rgb(0x14, 0x15, 0x18);
pub(crate) const SEL: (u8, u8, u8) = (0x2f, 0x41, 0x70);
pub(crate) const SEL_DIM: (u8, u8, u8) = (0x2a, 0x2e, 0x37);

pub(crate) fn rgb(c: (u8, u8, u8)) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}
pub(crate) fn st(fg: Color) -> Style {
    Style::default().fg(fg)
}
pub(crate) fn bold(fg: Color) -> Style {
    st(fg).add_modifier(Modifier::BOLD)
}
pub(crate) fn sel_bg(focused: bool) -> Style {
    Style::default().bg(rgb(if focused { SEL } else { SEL_DIM }))
}

/// Write styled segments on one row, clipped to `max_w` cells. Returns the next x.
pub(crate) fn put(f: &mut Frame, x: u16, y: u16, max_w: u16, segs: &[(&str, Style)]) -> u16 {
    let buf = f.buffer_mut();
    if y < buf.area.y || y >= buf.area.bottom() {
        return x;
    }
    let end = x.saturating_add(max_w).min(buf.area.right());
    let mut cx = x;
    for (t, s) in segs {
        if cx >= end {
            break;
        }
        let (nx, _) = buf.set_stringn(cx, y, t, (end - cx) as usize, *s);
        cx = nx;
    }
    cx
}

pub(crate) fn fit(s: &str, w: usize) -> String {
    if w == 0 {
        return String::new();
    }
    if s.width() <= w {
        return format!("{s}{}", " ".repeat(w - s.width()));
    }
    let mut out = String::new();
    for ch in s.chars() {
        if out.width() + 2 > w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

pub(crate) fn rel_time(t: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(t);
    let s = (now - t).max(0);
    match s {
        0..3600 => format!("{}m", (s / 60).max(1)),
        3600..86400 => format!("{}h", s / 3600),
        86400..2_592_000 => format!("{}d", s / 86400),
        _ => {
            let (y, m, d) = civil(t / 86400);
            format!("{y}-{m:02}-{d:02}")
        }
    }
}

/// Days since epoch → (year, month, day). (Howard Hinnant's algorithm.)
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub(crate) fn full_date(t: i64, tz: i32) -> String {
    let local = t + tz as i64;
    let (y, m, d) = civil(local.div_euclid(86400));
    let secs = local.rem_euclid(86400);
    let sign = if tz < 0 { '-' } else { '+' };
    let tza = tz.abs();
    format!("{y}-{m:02}-{d:02} {:02}:{:02} {sign}{:02}{:02}", secs / 3600, secs % 3600 / 60, tza / 3600, tza % 3600 / 60)
}

pub(crate) fn home_path(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    if !home.is_empty() && s.starts_with(&home) { format!("~{}", &s[home.len()..]) } else { s }
}

pub(crate) fn panel(f: &mut Frame, app: &mut App, area: Rect, focus: Focus, title: &str, footer: &str) -> Rect {
    let focused = app.focus == focus;
    let bs = if focused { bold(FOCUS) } else { st(BORDER) };
    let ts = if focused { bold(FOCUS) } else { st(TITLE) };
    let mut b = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(bs)
        .title(TLine::from(Span::styled(format!(" [{}] {title} ", focus.number()), ts)));
    if !footer.is_empty() {
        b = b.title_bottom(TLine::from(Span::styled(format!(" {footer} "), st(if focused { DIM } else { FAINT }))).right_aligned());
    }
    let inner = b.inner(area);
    f.render_widget(b, area);
    app.hits.push((area, Hit::Panel(focus)));
    inner
}

pub fn draw(f: &mut Frame, app: &mut App) {
    app.hits.clear();
    let area = f.area();
    if area.height < 8 || area.width < 40 {
        f.render_widget(Paragraph::new("Terminal too small for vegit"), area);
        return;
    }
    draw_header(f, app, Rect { height: 1, ..area });
    draw_keybar(f, app, Rect { y: area.bottom() - 1, height: 1, ..area });
    let mut body = Rect { y: area.y + 1, height: area.height - 2, ..area };
    if app.show_cmd_log && body.height > 18 {
        let h = 8;
        ui2::draw_cmd_log(f, app, Rect { y: body.bottom() - h, height: h, ..body });
        body.height -= h;
    }
    if !app.panels().contains(&app.focus) {
        app.focus = *app.panels().last().unwrap_or(&Focus::Diff);
    }
    match app.view {
        View::Log => draw_log_view(f, app, body),
        View::Changes => ui2::draw_changes(f, app, body),
    }
    if app.blame.is_some() {
        draw_blame(f, app, area);
    }
    let n = app.popups.len();
    for i in 0..n {
        ui2::draw_popup(f, app, area, i, i + 1 == n);
    }
    if app.palette.is_some() {
        ui2::draw_palette(f, app, area);
    }
}

/// Popups / blame / command bar cover the screen: the graph image must not be drawn over them.
pub(crate) fn overlay_open(app: &App) -> bool {
    app.blame.is_some() || !app.popups.is_empty() || app.palette.is_some()
}

fn draw_log_view(f: &mut Frame, app: &mut App, body: Rect) {
    match app.zoom {
        2 => draw_review(f, app, body),
        1 => {
            let fw = ((body.width as f32 * 0.22).round() as u16).clamp(28, 44).min(body.width / 2);
            draw_files(f, app, Rect { width: fw, ..body });
            draw_diff(f, app, Rect { x: body.x + fw, width: body.width - fw, ..body });
        }
        _ => {
            let main = draw_sidebar(f, app, body);
            let log_h = ((main.height as f32 * 0.56).round() as u16).max(6).min(main.height.saturating_sub(4));
            draw_commits(f, app, Rect { height: log_h, ..main });
            let bottom = Rect { y: main.y + log_h, height: main.height - log_h, ..main };
            let files_w = ((bottom.width as f32 * 0.34).round() as u16).clamp(26, 60).min(bottom.width.saturating_sub(20));
            draw_files(f, app, Rect { width: files_w, ..bottom });
            draw_diff(f, app, Rect { x: bottom.x + files_w, width: bottom.width - files_w, ..bottom });
        }
    }
}

/// Draw the Refs sidebar if it fits; returns the remaining area.
pub(crate) fn draw_sidebar(f: &mut Frame, app: &mut App, body: Rect) -> Rect {
    let sb_w = if app.sidebar_visible && body.width >= 96 { ((body.width as f32 * 0.18).round() as u16).clamp(24, 34) } else { 0 };
    if sb_w == 0 && app.focus == Focus::Refs {
        app.focus = if app.view == View::Log { Focus::Commits } else { Focus::Unstaged };
    }
    if sb_w > 0 {
        draw_refs(f, app, Rect { width: sb_w, ..body });
    }
    Rect { x: body.x + sb_w, width: body.width - sb_w, ..body }
}

pub(crate) fn draw_header(f: &mut Frame, app: &mut App, r: Rect) {
    f.buffer_mut().set_style(r, Style::default().bg(BAR_BG));
    // long paths are shortened from the left so the branch and badges stay visible
    let full = home_path(&app.data.workdir);
    let budget = (r.width as usize / 3).max(16);
    let shown: String = if full.chars().count() > budget {
        let tail: String = full.chars().rev().take(budget - 1).collect::<Vec<_>>().into_iter().rev().collect();
        format!("…{tail}")
    } else {
        full
    };
    let path = format!(" {shown} ");
    let head = match (&app.data.head_branch, app.data.head_id) {
        (Some(b), _) => b.clone(),
        (None, Some(id)) => format!("HEAD@{}", id.to_hex_with_len(7)),
        _ => "(no commits)".into(),
    };
    let detached = app.data.head_branch.is_none() && app.data.head_id.is_some();
    // tabs on the right: they also tell how many local changes there are
    let n = app.status.change_count();
    let tabs = [(View::Changes, if n > 0 { format!(" 2 Changes ({n}) ") } else { " 2 Changes ".to_string() }), (View::Log, " 3 Log ".to_string())];
    let tabs_w: u16 = tabs.iter().map(|(_, t)| t.width() as u16 + 1).sum();
    let right_x = r.right().saturating_sub(tabs_w + 1);
    let mut tx = right_x;
    for (v, t) in &tabs {
        let on = app.view == *v;
        let w = t.width() as u16;
        put(f, tx, r.y, w, &[(t, if on { bold(Color::Black).bg(GREEN) } else { st(DIM) })]);
        app.hits.push((Rect { x: tx, y: r.y, width: w, height: 1 }, Hit::Tab(*v)));
        tx += w + 1;
    }
    let lim = right_x.saturating_sub(1);
    let mut x = put(f, r.x, r.y, lim, &[(" vegit ", bold(Color::Black).bg(BLUE)), (&path, st(DIM)), ("→ ", st(DIM)), (&head, bold(if detached { RED } else { GREEN }))]);
    if let Some(b) = &app.data.head_branch
        && let Some((a, be)) = app.data.ahead_behind(b)
    {
        let (s1, s2) = (format!("  ↑{a}"), format!(" ↓{be}"));
        x = put(f, x, r.y, lim.saturating_sub(x), &[(&s1, st(if a > 0 { GREEN } else { DIM })), (&s2, st(if be > 0 { YELLOW } else { DIM }))]);
    }
    let badge = |f: &mut Frame, x: u16, t: &str, bg: Color| put(f, x + 2, r.y, lim.saturating_sub(x + 2), &[(t, bold(Color::Black).bg(bg))]);
    if let Some(op) = &app.status.op {
        let t = match (op.kind, op.step) {
            (OpKind::Rebase, Some((a, b))) => format!(" REBASING {a}/{b} "),
            (OpKind::Rebase, None) => " REBASING ".into(),
            (OpKind::Merge, _) => " MERGING ".into(),
            (OpKind::SquashMerge, _) => " SQUASH MERGING ".into(),
            (OpKind::CherryPick, _) => " CHERRY-PICKING ".into(),
            (OpKind::Revert, _) => " REVERTING ".into(),
        };
        x = badge(f, x, &t, YELLOW);
    }
    if app.status.bisecting {
        x = badge(f, x, " BISECTING ", MAGENTA);
    }
    match app.zoom {
        1 => x = badge(f, x, " REVIEW ", CYAN),
        2 => x = badge(f, x, " REVIEW · FULL SCREEN ", CYAN),
        _ => {}
    }
    if app.compare_a.is_some() && app.view == View::Log {
        x = badge(f, x, " COMPARE ", MAGENTA);
    }
    if let Some((p, _)) = &app.history {
        x = badge(f, x, &format!(" HISTORY {p} "), MAGENTA);
    }
    if !app.scope_all {
        x = badge(f, x, " CURRENT BRANCH ONLY ", BLUE);
    }
    if let Some(b) = app.busy.first() {
        const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let s = format!("  {} {b}", SPIN[app.spin % 10]);
        put(f, x, r.y, lim.saturating_sub(x), &[(&s, st(CYAN))]);
    } else if app.data.loading {
        let s = format!("  ⟳ loading history… {}", app.data.commits.len());
        put(f, x, r.y, lim.saturating_sub(x), &[(&s, st(CYAN))]);
    } else if app.data.truncated {
        let s = format!("  (newest {} commits)", app.data.commits.len());
        put(f, x, r.y, lim.saturating_sub(x), &[(&s, st(FAINT))]);
    }
}

pub(crate) fn hints(app: &mut App) -> Vec<(&'static str, String)> {
    let h = |v: &[(&'static str, &str)]| v.iter().map(|(k, d)| (*k, d.to_string())).collect::<Vec<_>>();
    if app.palette.is_some() {
        return h(&[("Tab", "complete / cycle"), ("↑↓", "select"), ("→", "accept suggestion"), ("Enter", "run"), ("Esc", "close")]);
    }
    if let Some(p) = app.popups.last() {
        return match p {
            Popup::Menu(_) => h(&[("↑↓", "select"), ("Enter", "run"), ("letter", "shortcut"), ("Esc", "close")]),
            Popup::Form(f) => match f.fields.get(f.fi).map(|x| &x.kind) {
                Some(FieldKind::Area(_)) => h(&[("Ctrl+S", "OK"), ("Enter", "new line"), ("Tab", "next field"), ("Esc", "cancel")]),
                Some(FieldKind::Check(_)) => h(&[("Space", "toggle"), ("Enter", "OK"), ("Tab", "next field"), ("Esc", "cancel")]),
                Some(FieldKind::Radio(..)) => h(&[("↑↓", "choose"), ("Enter", "OK"), ("Tab", "next field"), ("Esc", "cancel")]),
                _ => h(&[("Enter", "OK"), ("Tab", "next field"), ("Esc", "cancel")]),
            },
            Popup::Confirm(_) => h(&[("y", "confirm"), ("n", "cancel")]),
            Popup::Info(_) => h(&[("↑↓", "scroll"), ("Esc", "close")]),
            Popup::Ask(_) => h(&[("Enter", "send"), ("Esc", "cancel")]),
            Popup::IRebase(_) => h(&[("↑↓", "select"), ("p", "pick"), ("r", "reword"), ("s", "squash"), ("f", "fixup"), ("d", "drop"), ("J/K", "reorder"), ("Enter", "start"), ("Esc", "cancel")]),
        };
    }
    if app.blame.is_some() {
        return h(&[("↑↓", "scroll"), ("Esc", "close")]);
    }
    if app.search.as_ref().is_some_and(|s| s.typing) {
        return h(&[("Enter", "search"), ("Tab", "message ↔ code content"), ("Esc", "cancel")]);
    }
    let mut v: Vec<(&'static str, String)> = match app.focus {
        Focus::Refs => match app.side.get(app.side_sel).cloned() {
            Some(SideItem::Header { key, .. }) if key == "sec:worktrees" => h(&[("Enter", "open / close"), ("n", "new worktree")]),
            Some(SideItem::Header { key, .. }) if key == "sec:subs" => h(&[("Enter", "open / close"), ("n", "add submodule"), ("u", "update all")]),
            Some(SideItem::Header { .. } | SideItem::Folder { .. }) => h(&[("↑↓", "select"), ("Enter", "open / close"), ("\\", "hide sidebar"), ("^r", "recent repos")]),
            Some(SideItem::Changes) => h(&[("Enter", "stage & commit")]),
            Some(SideItem::AllCommits) => h(&[("Enter", "graph of all branches")]),
            Some(SideItem::Stash(_)) => h(&[("Space", "apply"), ("g", "pop"), ("Enter", "view"), ("R", "rename"), ("d", "drop")]),
            Some(SideItem::Worktree(i)) => {
                if app.worktrees.get(i).is_some_and(|w| w.main || w.current) {
                    h(&[("n", "new worktree")])
                } else {
                    h(&[("Enter", "open worktree"), ("n", "new worktree"), ("d", "remove")])
                }
            }
            Some(SideItem::Submodule(_)) => h(&[("Enter", "menu"), ("u", "update"), ("n", "add submodule")]),
            Some(SideItem::Ref { idx, .. }) => match app.data.refs[idx].kind {
                RefKind::Local => {
                    let pr = app.forge.as_ref().map(|f| f.abbr()).unwrap_or("PR");
                    let mut x = h(&[("↑↓", "select"), ("Space", "checkout"), ("Enter", "go to commit"), ("=", "compare"), ("m", "merge"), ("r", "rebase"), ("d", "delete")]);
                    x.insert(4, ("o", pr.to_string()));
                    x
                }
                _ => h(&[("↑↓", "select"), ("Space", "checkout"), ("Enter", "go to commit"), ("=", "compare"), ("m", "merge"), ("d", "delete")]),
            },
            None => vec![],
        },
        Focus::Commits if app.range_log.is_some() => h(&[("↑↓", "extend range"), ("C", "cherry-pick range"), ("R", "revert range"), ("y", "copy SHAs"), ("Esc", "clear")]),
        Focus::Commits if app.status.bisecting => h(&[("G", "good (works)"), ("B", "bad (broken)"), ("x", "menu / exit bisect"), ("↑↓", "select")]),
        Focus::Commits if app.filtering() => h(&[("n/N", "next/prev match"), ("Enter", "files"), ("Esc", "clear filter"), ("/", "new search")]),
        Focus::Commits if app.compare_a.is_some() => h(&[("↑↓", "choose B"), ("4", "files"), ("5", "diff"), ("=", "stop comparing")]),
        Focus::Commits => h(&[
            ("↑↓", "select"),
            ("Enter", "files"),
            ("r", "reword"),
            ("s", "squash"),
            ("d", "drop"),
            ("J/K", "move"),
            ("v", "multi-select"),
            ("=", "compare"),
            ("/", "search"),
            ("f", "fetch"),
            ("p", "pull"),
            ("P", "push"),
        ]),
        Focus::Files if app.tree.is_some() => h(&[("↑↓", "select"), ("Enter", "open / close folder"), ("t", "back to changed files"), ("B", "blame"), ("H", "file history")]),
        Focus::Files => h(&[("↑↓", "select file"), ("Enter", "diff"), ("t", "file tree"), ("B", "blame"), ("H", "file history"), ("e", "editor")]),
        Focus::Diff if app.tree.is_some() => h(&[("↑↓", "scroll"), ("]/[", "next/prev file"), ("B", "blame"), ("H", "file history"), (if app.zoom == 0 { "Enter" } else { "Esc" }, if app.zoom == 0 { "zoom" } else { "exit zoom" })]),
        Focus::Diff if app.zoom == 2 => h(&[("↑↓", "scroll"), ("Enter", "open in $EDITOR"), ("]/[", "next/prev file"), ("}/{", "older/newer commit"), ("_", "smaller"), ("Esc", "exit review")]),
        Focus::Diff => {
            let mut x = h(&[("↑↓", "scroll"), ("Enter", if app.zoom == 1 { "full screen" } else { "zoom (review)" }), ("]/[", "next/prev file"), ("|", "split")]);
            x.push(("w", if app.ignore_ws { "show whitespace".into() } else { "ignore whitespace".into() }));
            x.push(("Esc", if app.zoom > 0 { "exit review".into() } else { "back".into() }));
            x
        }
        Focus::Unstaged | Focus::Staged => {
            let side = if app.focus == Focus::Staged { Side::Staged } else { Side::Unstaged };
            let un = side == Side::Unstaged;
            let it = app.cur_item(side);
            if matches!(&app.range_f, Some((s, _)) if *s == side) {
                h(&[("↑↓", "extend range"), ("Space", if un { "stage range" } else { "unstage range" }), ("x", "menu (stash range…)"), ("Esc", "clear")])
            } else {
                match it {
                    Some(CItem::File { entry, .. }) if app.status.entries.get(entry).is_some_and(|e| e.conflict) => {
                        if app.status.op.is_some() {
                            h(&[("Enter", "resolve"), ("Space", "mark resolved"), ("M", "continue / abort")])
                        } else {
                            h(&[("Enter", "resolve"), ("Space", "mark resolved")])
                        }
                    }
                    Some(CItem::Dir { closed, .. }) => {
                        let mut x = h(&[("↑↓", "select"), ("Space", if un { "stage folder" } else { "unstage folder" }), ("Enter", if closed { "open" } else { "collapse" })]);
                        if un {
                            x.push(("d", "discard".into()));
                        }
                        x.extend(h(&[("v", "multi-select"), ("`", "tree/flat"), ("c", "commit")]));
                        x
                    }
                    _ => {
                        let mut x = h(&[("↑↓", "select"), ("Space", if un { "stage" } else { "unstage" }), ("a", if un { "stage all" } else { "unstage all" }), ("Enter", "open diff"), ("v", "multi-select")]);
                        if un {
                            x.extend(h(&[("d", "discard"), ("D", "discard options")]));
                        }
                        x.extend(h(&[("c", "commit"), ("A", "amend"), ("s", "stash"), ("`", "tree/flat")]));
                        x
                    }
                }
            }
        }
        Focus::CDiff => match app.cdiff_file() {
            Some((_, e)) if e.conflict => {
                let mut x = h(&[("↑↓", "block"), ("o", "ours"), ("t", "theirs"), ("b", "both"), ("u", "undo"), ("Space", "mark resolved")]);
                if app.status.op.is_some() {
                    x.push(("M", "continue/abort".into()));
                }
                x.push(("Esc", "back".into()));
                x
            }
            None if app.cur_item(app.last_side).is_none() => h(&[("Esc", "back")]),
            None => h(&[("↑↓", "scroll"), ("Space", if app.last_side == Side::Staged { "unstage folder" } else { "stage folder" }), ("Esc", "back")]),
            Some((side, _)) => {
                let st_ = side == Side::Staged;
                let mut x = h(&[("↑↓", "line"), ("Space", if st_ { "unstage line" } else { "stage line" }), ("v", "select range"), ("a", if st_ { "unstage hunk" } else { "stage hunk" })]);
                if !st_ {
                    x.push(("d", "discard".into()));
                }
                x.extend(h(&[("Enter", if app.zoom == 2 { "open in $EDITOR" } else { "zoom" }), ("]/[", "next/prev file"), ("Esc", if app.vstart.is_some() { "clear range" } else { "back" })]));
                x
            }
        },
    };
    v.extend(h(&[("1-5", "panels"), (":", "commands"), ("x", "menu"), ("z", "undo"), ("?", "help"), ("q", "quit")]));
    v
}

pub(crate) fn draw_keybar(f: &mut Frame, app: &mut App, r: Rect) {
    f.buffer_mut().set_style(r, Style::default().bg(BAR_BG));
    // the toast takes the right end; hints stop before it instead of being overwritten
    let mut end = r.right().saturating_sub(1);
    if let Some((m, _)) = &app.msg {
        let w = (m.width() as u16 + 2).min(r.width * 2 / 3);
        let bx = r.right() - w;
        let tone = if m.contains("failed") || m.contains("Couldn't") || m.contains("error") || m.contains("rejected") { RED } else { YELLOW };
        put(f, bx + 1, r.y, w - 1, &[(m, bold(tone))]);
        end = bx.saturating_sub(2);
    }
    let mut x = r.x + 1;
    let mut seen = std::collections::HashSet::new();
    let all: Vec<(&str, String)> = hints(app).into_iter().filter(|(k, _)| seen.insert(*k)).collect();
    // ": commands" and "? help" are the way in when a key is forgotten: they always stay visible
    let essential = |k: &str| matches!(k, ":" | "?");
    let tail_w: u16 = all.iter().filter(|(k, _)| essential(k)).map(|(k, d)| (k.width() + d.width() + 3) as u16).sum();
    let mut shown_all = true;
    for (k, d) in all.iter().filter(|(k, _)| !essential(k)) {
        let w = (k.width() + d.width() + 1) as u16;
        if x + w + tail_w > end {
            shown_all = false;
            break;
        }
        x = put(f, x, r.y, w, &[(k, bold(BLUE)), (" ", st(DIM)), (d, st(DIM))]) + 2;
    }
    let _ = shown_all;
    for (k, d) in all.iter().filter(|(k, _)| essential(k)) {
        let w = (k.width() + d.width() + 1) as u16;
        if x + w > end {
            break;
        }
        x = put(f, x, r.y, w, &[(k, bold(BLUE)), (" ", st(DIM)), (d, st(DIM))]) + 2;
    }
}

// ------------------------------------------------------------------ Refs

pub(crate) fn draw_refs(f: &mut Frame, app: &mut App, area: Rect) {
    let inner = panel(f, app, area, Focus::Refs, "Refs", "");
    let explain = if app.focus == Focus::Refs { ref_explain(app) } else { String::new() };
    let ex_lines = wrap(&explain, inner.width.saturating_sub(2) as usize);
    let list_h = inner.height.saturating_sub(if ex_lines.is_empty() { 0 } else { ex_lines.len() as u16 + 1 }) as usize;
    if app.focus == Focus::Refs {
        app.page = list_h;
        if app.side_sel < app.side_off {
            app.side_off = app.side_sel;
        }
        if list_h > 0 && app.side_sel >= app.side_off + list_h {
            app.side_off = app.side_sel + 1 - list_h;
        }
    }
    app.side_off = app.side_off.min(app.side.len().saturating_sub(list_h.max(1)));
    let focused = app.focus == Focus::Refs;
    let w = inner.width;
    for (row, i) in (app.side_off..app.side.len()).take(list_h).enumerate() {
        let y = inner.y + row as u16;
        match app.side[i].clone() {
            SideItem::Changes => {
                let n = app.status.change_count();
                let c = if n > 0 { n.to_string() } else { String::new() };
                put(f, inner.x + 1, y, w - 1, &[("● ", st(if n > 0 { YELLOW } else { DIM })), ("Local Changes", bold(if app.view == View::Changes { GREEN } else { FG }))]);
                if n > 0 {
                    put(f, inner.right() - c.width() as u16 - 1, y, c.width() as u16, &[(&c, bold(YELLOW))]);
                }
            }
            SideItem::AllCommits => {
                put(f, inner.x + 1, y, w - 1, &[("≡ ", st(DIM)), (if app.scope_all { "All Commits" } else { "Commits (current branch)" }, bold(if app.view == View::Log { GREEN } else { FG }))]);
            }
            SideItem::Stash(si) => {
                if let Some(stx) = app.stashes.get(si) {
                    let lab = format!("{{{si}}} ");
                    put(f, inner.x + 1, y, w - 1, &[(&lab, st(MAGENTA)), (&fit(&stx.msg, (w as usize).saturating_sub(lab.width() + 2)), st(FG))]);
                }
            }
            SideItem::Worktree(wi) => {
                if let Some(wt) = app.worktrees.get(wi) {
                    let name = wt.path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    let br = wt.branch.clone().unwrap_or_else(|| "detached".into());
                    let br = fit(br.rsplit('/').next().unwrap_or(&br), 12).trim_end().to_string();
                    let rw = br.width() as u16;
                    put(f, inner.x + 1, y, w.saturating_sub(rw + 2), &[(if wt.current { "✓ " } else { "⌂ " }, if wt.current { bold(GREEN) } else { st(CYAN) }), (&name, if wt.current { bold(FG) } else { st(FG) })]);
                    put(f, inner.right() - rw - 1, y, rw, &[(&br, st(GREEN))]);
                }
            }
            SideItem::Submodule(mi) => {
                if let Some(sm) = app.submodules.get(mi) {
                    let name = sm.path.rsplit('/').next().unwrap_or(&sm.path).to_string();
                    let (r, c) = match sm.state {
                        '-' => ("not init".to_string(), RED),
                        '+' => ("changed".to_string(), YELLOW),
                        'U' => ("conflict".to_string(), RED),
                        _ => (sm.sha.clone(), FAINT),
                    };
                    let rw = r.width() as u16;
                    put(f, inner.x + 1, y, w.saturating_sub(rw + 2), &[("◫ ", st(DIM)), (&name, st(FG))]);
                    put(f, inner.right() - rw - 1, y, rw, &[(&r, st(c))]);
                }
            }
            SideItem::Header { title, count, closed, .. } => {
                let c = format!(" {count}");
                put(f, inner.x + 1, y, w - 1, &[(if closed { "▸ " } else { "▾ " }, st(DIM)), (title, bold(DIM)), (&c, st(FAINT))]);
            }
            SideItem::Folder { label, depth, closed, .. } => {
                let ind = " ".repeat(depth as usize * 2 - 1);
                put(f, inner.x, y, w, &[(&ind, Style::default()), (if closed { "▸ " } else { "▾ " }, st(DIM)), (&label, st(DIM))]);
            }
            SideItem::Ref { idx, depth, label } => {
                let r = &app.data.refs[idx];
                let head = r.kind == RefKind::Local && app.data.head_branch.as_deref() == Some(&r.name);
                let mut right: Vec<(String, Color)> = Vec::new();
                if r.kind == RefKind::Local {
                    if let Some((a, b)) = app.data.ahead_behind(&r.name) {
                        if a > 0 {
                            right.push((format!("↑{a}"), GREEN));
                        }
                        if b > 0 {
                            right.push((format!(" ↓{b}"), YELLOW));
                        }
                    }
                    if let (Some(pr), Some(fg)) = (app.prs.get(&r.name), &app.forge) {
                        let (mark, c) = match pr.ci {
                            "ok" => ("✓", GREEN),
                            "fail" => ("✗", RED),
                            "run" => ("…", YELLOW),
                            _ => ("", CYAN),
                        };
                        right.push((format!(" {}{}{mark}", fg.num(), pr.number), c));
                    }
                    if app.worktrees.iter().any(|w| !w.current && w.branch.as_deref() == Some(r.name.as_str())) {
                        right.push((" ⌂".into(), CYAN));
                    }
                }
                let right_s: String = right.iter().map(|(t, _)| t.as_str()).collect::<String>().trim_start().to_string();
                let rw = right_s.width() as u16;
                let (icon, name_style) = match r.kind {
                    RefKind::Local if head => ("✓ ", bold(GREEN)),
                    RefKind::Local => ("  ", st(FG)),
                    RefKind::Remote => ("  ", st(RED)),
                    RefKind::Tag => ("◆ ", st(YELLOW)),
                };
                let ind = " ".repeat(depth as usize * 2 - 1);
                let icon_style = if r.kind == RefKind::Tag { st(YELLOW) } else { bold(GREEN) };
                let avail = w.saturating_sub(rw + 1 + ind.width() as u16 + 2) as usize;
                let name = fit(&label, avail);
                put(f, inner.x, y, w.saturating_sub(rw + 1), &[(&ind, Style::default()), (icon, icon_style), (&name, name_style)]);
                if rw > 0 {
                    let mut segs: Vec<(String, Style)> = right.iter().map(|(t, c)| (t.clone(), st(*c))).collect();
                    if let Some(first) = segs.first_mut() {
                        first.0 = first.0.trim_start().to_string();
                    }
                    let b: Vec<(&str, Style)> = segs.iter().map(|(t, s)| (t.as_str(), *s)).collect();
                    put(f, inner.right() - rw - 1, y, rw, &b);
                }
            }
        }
        if i == app.side_sel {
            f.buffer_mut().set_style(Rect { x: inner.x, y, width: w, height: 1 }, sel_bg(focused));
        }
        app.hits.push((Rect { x: inner.x, y, width: w, height: 1 }, Hit::Side(i)));
    }
    if !ex_lines.is_empty() && inner.height as usize > ex_lines.len() + 2 {
        let top = inner.bottom() - ex_lines.len() as u16 - 1;
        put(f, inner.x, top, w, &[(&"─".repeat(w as usize), st(BORDER))]);
        for (k, l) in ex_lines.iter().enumerate() {
            put(f, inner.x + 1, top + 1 + k as u16, w - 1, &[(l, st(CYAN))]);
        }
    }
}

pub(crate) fn ref_explain(app: &App) -> String {
    match app.side.get(app.side_sel) {
        Some(SideItem::Changes) => {
            let n = app.status.change_count();
            if n == 0 { "working tree clean".into() } else { format!("{n} changed file{} — Enter to stage & commit", if n == 1 { "" } else { "s" }) }
        }
        Some(SideItem::AllCommits) => "the graph of every branch".into(),
        Some(SideItem::Header { count, closed, .. }) => format!("{count} item{}{}", if *count == 1 { "" } else { "s" }, if *closed { " (collapsed)" } else { "" }),
        Some(SideItem::Folder { .. }) => "folder".into(),
        Some(SideItem::Stash(i)) => app.stashes.get(*i).map(|s| format!("stash on {} · {}", if s.branch.is_empty() { "?" } else { &s.branch }, rel_time(s.time))).unwrap_or_default(),
        Some(SideItem::Worktree(i)) => app
            .worktrees
            .get(*i)
            .map(|w| if w.current { "this folder".to_string() } else { format!("separate folder {}", home_path(&w.path)) })
            .unwrap_or_default(),
        Some(SideItem::Submodule(i)) => app
            .submodules
            .get(*i)
            .map(|s| match s.state {
                '-' => "submodule not downloaded yet".to_string(),
                '+' => "checked out commit differs from the recorded one".to_string(),
                _ => format!("submodule at {}", s.sha),
            })
            .unwrap_or_default(),
        Some(SideItem::Ref { idx, .. }) => {
            let r = &app.data.refs[*idx];
            match r.kind {
                RefKind::Local => {
                    let mut p = Vec::new();
                    if app.data.head_branch.as_deref() == Some(&r.name) {
                        p.push("current branch".to_string());
                    }
                    match app.data.ahead_behind(&r.name) {
                        None if app.data.has_upstream(&r.name) => p.push("checking origin…".into()),
                        None => p.push("not pushed yet".into()),
                        Some((0, 0)) => p.push("in sync with origin".into()),
                        Some((a, b)) => {
                            if a > 0 {
                                p.push(format!("{a} to push"));
                            }
                            if b > 0 {
                                p.push(format!("{b} to pull"));
                            }
                        }
                    }
                    if let (Some(pr), Some(fg)) = (app.prs.get(&r.name), &app.forge) {
                        let ci = match pr.ci {
                            "ok" => ", CI passed",
                            "fail" => ", CI failed",
                            "run" => ", CI running",
                            _ => "",
                        };
                        p.push(format!("{} {}{} {}{ci}", fg.abbr(), fg.num(), pr.number, if pr.draft { "draft" } else { "open" }));
                    }
                    if let Some(w) = app.worktrees.iter().find(|w| !w.current && w.branch.as_deref() == Some(r.name.as_str())) {
                        p.push(format!("open in worktree {}", w.path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()));
                    }
                    if !app.data.index.contains_key(&r.target) {
                        p.push("older than the loaded history".into());
                    }
                    p.join(" · ")
                }
                RefKind::Remote => format!("{} on the remote", r.name),
                RefKind::Tag => format!("tag at {}", r.target.to_hex_with_len(7)),
            }
        }
        None => String::new(),
    }
}

pub(crate) fn wrap(t: &str, w: usize) -> Vec<String> {
    if t.is_empty() || w == 0 {
        return vec![];
    }
    let mut out = Vec::new();
    let mut line = String::new();
    for word in t.split(' ') {
        let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if cand.width() <= w {
            line = cand;
        } else {
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            line = word.to_string();
        }
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

// ------------------------------------------------------------------ Commits

pub(crate) fn draw_commits(f: &mut Frame, app: &mut App, area: Rect) {
    let n = app.data.commits.len();
    let footer = if n == 0 { String::new() } else { format!("{}/{}", app.sel + 1, n) };
    let title = if app.scope_all { "Commits · All branches" } else { "Commits · Current branch" };
    let inner = panel(f, app, area, Focus::Commits, title, &footer);
    if n == 0 {
        put(f, inner.x + 2, inner.y, inner.width.saturating_sub(2), &[(if app.data.loading { "Loading…" } else { "No commits yet" }, st(DIM))]);
        return;
    }
    let bar = commit_bar(app);
    let ih = (inner.height as usize).saturating_sub(usize::from(bar.is_some()));
    if app.focus == Focus::Commits {
        app.page = ih;
    }
    if app.follow {
        if app.sel < app.off {
            app.off = app.sel;
        }
        if ih > 0 && app.sel >= app.off + ih {
            app.off = app.sel + 1 - ih;
        }
    }
    app.off = app.off.min(n.saturating_sub(ih.max(1)));
    let (off, end) = (app.off, (app.off + ih).min(n));
    let focused = app.focus == Focus::Commits;
    let lanes = app.rows[off..end].iter().map(|r| r.width()).max().unwrap_or(1).min(64);
    let gw = graph::cells_for_lanes(lanes).min(inner.width / 2);

    // ---- graph (image) ----
    let key = GraphKey { off, rows: end - off, sel: (app.sel >= off && app.sel < end).then(|| app.sel - off), cells_w: gw, focused, loaded: end };
    if app.graph_cache.as_ref().map(|(k, _)| *k) != Some(key) {
        let fs = app.picker.font_size();
        let head = app.data.head_id.and_then(|h| app.data.index.get(&h).copied()).filter(|&i| i >= off && i < end).map(|i| i - off);
        let img = graph::render(
            &app.rows[off..end],
            gw,
            &RenderOpts { cell_w: fs.width as f32, cell_h: fs.height as f32, selected: key.sel, selected_rgb: if focused { SEL } else { SEL_DIM }, head },
        );
        app.graph_cache = app
            .picker
            .new_protocol(DynamicImage::ImageRgba8(img), Size::new(gw, (end - off) as u16), Resize::Fit(None))
            .ok()
            .map(|p| (key, p));
    }
    if !overlay_open(app)
        && let Some((_, p)) = &app.graph_cache
    {
        f.render_widget(Image::new(p), Rect { x: inner.x, y: inner.y, width: gw, height: (end - off) as u16 });
    }

    // ---- text ----
    let meta = inner.width >= 86;
    let right_w: u16 = if meta { 34 } else { 8 };
    let filtering = app.filtering();
    for i in off..end {
        let y = inner.y + (i - off) as u16;
        let c = &app.data.commits[i];
        let dim = filtering && !app.is_match(i);
        let tx = inner.x + gw + 1;
        let avail = inner.width.saturating_sub(gw + 1 + right_w);
        let in_range = app.range_log.is_some_and(|a| (a.min(app.sel)..=a.max(app.sel)).contains(&i));
        if i == app.sel {
            f.buffer_mut().set_style(Rect { x: inner.x + gw, y, width: inner.width - gw, height: 1 }, sel_bg(focused));
        } else if in_range {
            f.buffer_mut().set_style(Rect { x: inner.x + gw, y, width: inner.width - gw, height: 1 }, sel_bg(false));
        }
        let mut segs: Vec<(String, Style)> = Vec::new();
        if app.compare_a == Some(i) {
            segs.push((" A ".into(), bold(Color::Black).bg(MAGENTA)));
            segs.push((" ".into(), Style::default()));
        } else if app.compare_a.is_some() && i == app.sel {
            segs.push((" B ".into(), bold(Color::Black).bg(MAGENTA)));
            segs.push((" ".into(), Style::default()));
        }
        if app.data.head_branch.is_none() && app.data.head_id == Some(c.id) {
            segs.push((" HEAD ".into(), bold(Color::Black).bg(RED)));
            segs.push((" ".into(), Style::default()));
        }
        // remotes that a local branch here tracks are shown as ⇅ on that branch instead
        let tracked: Vec<String> = app
            .data
            .refs_at(&c.id)
            .filter(|r| r.kind == RefKind::Local)
            .filter_map(|r| app.data.upstreams.get(&r.name).map(|u| u.short.clone()))
            .collect();
        let mut here: Vec<&crate::repo::RefInfo> = app.data.refs_at(&c.id).collect();
        let rank = |k: RefKind| match k {
            RefKind::Local => 0,
            RefKind::Remote => 1,
            RefKind::Tag => 2,
        };
        here.sort_by(|a, b| rank(a.kind).cmp(&rank(b.kind)).then_with(|| crate::repo::natural_cmp(&a.name, &b.name)));
        for r in here {
            let is_head = r.kind == RefKind::Local && app.data.head_branch.as_deref() == Some(&r.name);
            match r.kind {
                RefKind::Local if is_head => segs.push((format!(" {} ", r.name), bold(Color::Black).bg(GREEN))),
                RefKind::Local => segs.push((r.name.clone(), bold(GREEN))),
                RefKind::Remote => {
                    if tracked.contains(&r.name) {
                        continue; // shown as ⇅ on the local branch
                    }
                    segs.push((r.name.clone(), st(RED)));
                }
                RefKind::Tag => segs.push((format!("◆{}", r.name), bold(YELLOW))),
            }
            if r.kind == RefKind::Local && app.data.upstreams.get(&r.name).is_some_and(|u| app.data.refs_at(&c.id).any(|o| o.kind == RefKind::Remote && o.name == u.short)) {
                segs.push(("⇅".into(), st(DIM)));
            }
            segs.push((" ".into(), Style::default()));
        }
        let total: usize = segs.iter().map(|(s, _)| s.width()).sum();
        let refs_w: usize = total.min((avail as usize).saturating_sub(12));
        let borrowed: Vec<(&str, Style)> = segs.iter().map(|(s, st)| (s.as_str(), *st)).collect();
        let mut x = put(f, tx, y, refs_w as u16, &borrowed);
        if total > refs_w && refs_w >= 2 {
            // too many labels: mark the cut and keep a gap before the subject
            put(f, tx + refs_w as u16 - 2, y, 2, &[("… ", st(DIM))]);
            x = tx + refs_w as u16;
        }
        let summary = fit(&c.summary, (avail as usize).saturating_sub(refs_w));
        let ms = if dim { st(FAINT) } else if filtering { st(YELLOW) } else { st(FG) };
        put(f, x, y, avail.saturating_sub(x - tx), &[(&summary, ms)]);
        let mx = inner.right() - right_w;
        let (ca, cd, cs) = if dim { (FAINT, FAINT, FAINT) } else { (CYAN, DIM, YELLOW) };
        if meta {
            let a = fit(&c.author, 13);
            let d = format!(" {}", fit(&rel_time(c.time), 10));
            put(f, mx, y, right_w, &[(&a, st(ca)), (&d, st(cd)), (&format!(" {}", c.short), st(cs))]);
        } else {
            put(f, mx + 1, y, right_w - 1, &[(&c.short, st(cs))]);
        }
        app.hits.push((Rect { x: inner.x, y, width: inner.width, height: 1 }, Hit::Commit(i)));
    }
    if let Some(segs) = bar {
        let y = inner.bottom() - 1;
        f.buffer_mut().set_style(Rect { x: inner.x, y, width: inner.width, height: 1 }, Style::default().bg(INPUT_BG));
        let b: Vec<(&str, Style)> = segs.iter().map(|(s, st)| (s.as_str(), *st)).collect();
        put(f, inner.x, y, inner.width, &b);
    }
}

/// Status line at the bottom of the Commits panel (search input / filter / compare).
pub(crate) fn commit_bar(app: &App) -> Option<Vec<(String, Style)>> {
    if let Some(s) = &app.search {
        let mode = if s.mode == SearchMode::Text { "[message] " } else { "[code content -S] " };
        if s.typing {
            return Some(vec![("/".into(), bold(YELLOW)), (mode.into(), st(MAGENTA)), (s.q.clone(), st(FG)), ("█".into(), st(FG))]);
        }
        if !s.q.is_empty() {
            let n = (0..app.data.commits.len()).filter(|&i| app.is_match(i)).count();
            return Some(vec![(format!("/{}", s.q), st(YELLOW)), (format!(" {mode}"), st(MAGENTA)), (format!(" {n} result{}", if n == 1 { "" } else { "s" }), st(DIM))]);
        }
    }
    if let Some((p, set)) = &app.history {
        return Some(vec![("HISTORY ".into(), bold(MAGENTA)), (p.clone(), st(FG)), (format!("  {} commits", set.len()), st(DIM))]);
    }
    if let Some(a) = app.compare_a {
        let c = &app.data.commits[a];
        return Some(vec![("COMPARE  ".into(), bold(MAGENTA)), (format!("A = {} ", c.short), st(YELLOW)), ("· now select B — the Commit panel shows what B changed since A".into(), st(DIM))]);
    }
    None
}

// ------------------------------------------------------------------ Files

pub(crate) fn file_status_color(s: char) -> Color {
    match s {
        'A' => GREEN,
        'D' => RED,
        'R' => MAGENTA,
        _ => YELLOW,
    }
}

pub(crate) fn counts_of(fd: &FileDiff) -> (String, String) {
    if fd.binary {
        return ("bin".into(), String::new());
    }
    let a = if fd.adds > 0 { format!("+{}", fd.adds) } else { String::new() };
    let d = if fd.dels > 0 { format!("{}-{}", if a.is_empty() { "" } else { " " }, fd.dels) } else { String::new() };
    (a, d)
}

pub(crate) fn draw_files(f: &mut Frame, app: &mut App, area: Rect) {
    if app.tree.is_some() {
        return draw_tree(f, app, area);
    }
    let diff = app.selected_diff();
    let count = match diff.as_deref() {
        Some(Ok(v)) => format!("{} file{}", v.len(), if v.len() == 1 { "" } else { "s" }),
        _ => String::new(),
    };
    let comparing = app.compare_a.is_some_and(|a| a != app.sel) && app.stash_commit.is_none();
    let title = if app.stash_commit.is_some() { "Stash" } else if comparing { "Compare A → B" } else { "Commit" };
    let inner = panel(f, app, area, Focus::Files, title, &count);
    let Some(c) = app.detail_commit().cloned() else { return };
    let w = inner.width;
    let mut y = inner.y;
    let hb = inner.bottom();
    if comparing {
        let a = app.data.commits[app.compare_a.unwrap_or(0)].clone();
        if y < hb {
            put(f, inner.x, y, w, &[(" A ", bold(Color::Black).bg(MAGENTA)), (&format!(" {} ", a.short), st(YELLOW)), (&a.summary, st(FG))]);
        }
        y += 1;
        if y < hb {
            put(f, inner.x, y, w, &[(" B ", bold(Color::Black).bg(MAGENTA)), (&format!(" {} ", c.short), st(YELLOW)), (&c.summary, st(FG))]);
        }
        y += 1;
        if y < hb {
            put(f, inner.x + 1, y, w - 1, &[("older → newer · if they diverged: B since the fork", st(FAINT))]);
        }
        y += 1;
    } else {
        if y < hb {
            put(f, inner.x, y, w, &[(&format!(" {} ", c.short), bold(YELLOW)), (&c.summary, bold(FG))]);
        }
        y += 1;
        if y < hb {
            put(f, inner.x, y, w, &[(&format!(" {}", c.author), st(CYAN)), (&format!(" <{}>", c.email), st(FAINT)), (&format!(" · {}", full_date(c.time, c.tz)), st(DIM))]);
        }
        y += 1;
        if !c.parents.is_empty() {
            let ps: Vec<String> = c.parents.iter().map(|p| p.to_hex_with_len(7).to_string()).collect();
            if y < hb {
                put(f, inner.x, y, w, &[(if ps.len() > 1 { " parents: " } else { " parent: " }, st(DIM)), (&ps.join(" "), st(YELLOW))]);
            }
            y += 1;
        }
        if c.parents.len() > 1 {
            if y < hb {
                put(f, inner.x + 1, y, w - 1, &[("merge commit · diff against first parent", st(FAINT))]);
            }
            y += 1;
        }
        // the full message, wrapped — but leave room for the file list
        let room = (hb.saturating_sub(y) as usize / 2).max(2);
        let mut shown = 0;
        let mut lines = c.body.lines().peekable();
        while let Some(l) = lines.next() {
            if shown >= room {
                if y < hb {
                    put(f, inner.x + 1, y, w - 1, &[("… (full-screen review shows the whole message)", st(FAINT))]);
                }
                y += 1;
                break;
            }
            if l.trim().is_empty() {
                if lines.peek().is_some_and(|n| !n.trim().is_empty()) && shown > 0 {
                    y += 1;
                    shown += 1;
                }
                continue;
            }
            for part in wrap(l, w.saturating_sub(2) as usize) {
                if y < hb {
                    put(f, inner.x + 1, y, w - 1, &[(&part, st(DIM))]);
                }
                y += 1;
                shown += 1;
            }
        }
    }
    if y < hb {
        put(f, inner.x, y, w, &[(&"─".repeat(w as usize), st(BORDER))]);
    }
    y += 1;
    let y = y.min(hb);
    let list = Rect { x: inner.x, y, width: w, height: hb.saturating_sub(y) };
    let ih = list.height as usize;
    if app.focus == Focus::Files {
        app.page = ih;
    }
    let files = match diff.as_deref() {
        Some(Ok(v)) => v,
        Some(Err(e)) => {
            put(f, list.x + 1, list.y, w - 1, &[(e, st(RED))]);
            return;
        }
        None => {
            put(f, list.x + 1, list.y, w - 1, &[("…", st(FAINT))]);
            return;
        }
    };
    if files.is_empty() {
        put(f, list.x + 1, list.y, w - 1, &[("(no file changes)", st(FAINT))]);
        return;
    }
    if let Some(p) = app.want_file.take()
        && let Some(i) = files.iter().position(|f| f.path == p || f.old_path.as_deref() == Some(p.as_str()))
    {
        app.file_sel = i;
        app.diff_off = 0;
    }
    app.file_sel = app.file_sel.min(files.len() - 1);
    if app.focus == Focus::Files || app.zoom == 1 {
        if app.file_sel < app.file_off {
            app.file_off = app.file_sel;
        }
        if ih > 0 && app.file_sel >= app.file_off + ih {
            app.file_off = app.file_sel + 1 - ih;
        }
    }
    app.file_off = app.file_off.min(files.len().saturating_sub(ih.max(1)));
    let focused = app.focus == Focus::Files;
    for (row, i) in (app.file_off..files.len()).take(ih).enumerate() {
        let fd = &files[i];
        let yy = list.y + row as u16;
        let (a, d) = counts_of(fd);
        let cw = (a.width() + d.width()) as u16;
        let status = fd.status.to_string();
        let (dir, name) = match fd.path.rfind('/') {
            Some(p) => (&fd.path[..=p], &fd.path[p + 1..]),
            None => ("", fd.path.as_str()),
        };
        let name_style = match fd.status {
            'A' => st(GREEN),
            'D' => st(RED).add_modifier(Modifier::CROSSED_OUT),
            'R' => st(MAGENTA),
            _ => st(FG),
        };
        put(f, list.x + 1, yy, w.saturating_sub(cw + 3), &[(&status, bold(file_status_color(fd.status))), (" ", Style::default()), (dir, st(DIM)), (name, name_style)]);
        if cw > 0 {
            put(f, list.right() - cw - 1, yy, cw, &[(&a, st(if fd.binary { CYAN } else { GREEN })), (&d, st(RED))]);
        }
        if i == app.file_sel {
            f.buffer_mut().set_style(Rect { x: list.x, y: yy, width: w, height: 1 }, sel_bg(focused));
        }
        app.hits.push((Rect { x: list.x, y: yy, width: w, height: 1 }, Hit::File(i)));
    }
}

pub(crate) fn draw_tree(f: &mut Frame, app: &mut App, area: Rect) {
    let (rev, nfiles, n) = app
        .tree
        .as_ref()
        .map(|t| (t.rev.to_hex_with_len(7).to_string(), t.ft.files.len(), t.ft.items.len()))
        .unwrap_or_default();
    let inner = panel(f, app, area, Focus::Files, &format!("File tree @ {rev}"), &format!("{nfiles} files"));
    let ih = inner.height as usize;
    let focused = app.focus == Focus::Files;
    if focused {
        app.page = ih;
    }
    let Some(t) = &mut app.tree else { return };
    t.sel = t.sel.min(n.saturating_sub(1));
    if focused {
        if t.sel < t.off {
            t.off = t.sel;
        }
        if ih > 0 && t.sel >= t.off + ih {
            t.off = t.sel + 1 - ih;
        }
    }
    t.off = t.off.min(n.saturating_sub(ih.max(1)));
    let rows: Vec<(usize, Item)> = (t.off..n).take(ih).map(|i| (i, t.ft.items[i].clone())).collect();
    let sel = t.sel;
    let w = inner.width;
    for (row, (i, item)) in rows.into_iter().enumerate() {
        let y = inner.y + row as u16;
        match item {
            Item::Dir { label, depth, open, count, .. } => {
                let x = inner.x + 1 + depth as u16 * 2;
                let c = format!(" {count}");
                put(f, x, y, w.saturating_sub(x - inner.x), &[(if open { "▾ " } else { "▸ " }, st(DIM)), (&label, bold(BLUE)), (&c, st(FAINT))]);
            }
            Item::File { idx, depth } => {
                let path = &app.tree.as_ref().map(|t| t.ft.files[idx].clone()).unwrap_or_default();
                let name = path.rsplit('/').next().unwrap_or(path);
                let x = inner.x + 3 + depth as u16 * 2;
                put(f, x, y, w.saturating_sub(x - inner.x), &[(name, st(FG))]);
            }
        }
        if i == sel {
            f.buffer_mut().set_style(Rect { x: inner.x, y, width: w, height: 1 }, sel_bg(focused));
        }
        app.hits.push((Rect { x: inner.x, y, width: w, height: 1 }, Hit::File(i)));
    }
}

// ------------------------------------------------------------------ Diff rendering

/// Highlighted text of a line: the block it belongs to and its index.
pub(crate) type Hl = Option<(Rc<Vec<HLine>>, usize)>;

pub(crate) enum DRow<'a> {
    Sep,
    FileHead(&'a FileDiff, usize, usize),
    Note(String, Color),
    Uni(&'a Line, Option<&'a str>, Hl),
    Split(Option<(&'a Line, Option<&'a str>, Hl)>, Option<(&'a Line, Option<&'a str>, Hl)>),
    Text(u32, &'a str, Hl),
}

/// For every line of a hunk, the text of the line it replaces / is replaced by (for word highlight).
pub(crate) fn partners(lines: &[Line]) -> Vec<Option<usize>> {
    let mut p = vec![None; lines.len()];
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != LineKind::Del {
            i += 1;
            continue;
        }
        let ds = i;
        while i < lines.len() && lines[i].kind == LineKind::Del {
            i += 1;
        }
        let as_ = i;
        while i < lines.len() && lines[i].kind == LineKind::Add {
            i += 1;
        }
        for k in 0..(as_ - ds).min(i - as_) {
            p[ds + k] = Some(as_ + k);
            p[as_ + k] = Some(ds + k);
        }
    }
    p
}

pub(crate) fn file_rows<'a>(fd: &'a FileDiff, split: bool, hl: &mut Highlighter, out: &mut Vec<DRow<'a>>) {
    if fd.binary {
        out.push(DRow::Note("binary file — no text diff".into(), CYAN));
        return;
    }
    if let Some((a, b)) = &fd.mode {
        let exec = |m: &str| if m.ends_with("755") { " (executable)" } else { "" };
        out.push(DRow::Note(format!("mode changed {a}{} → {b}{}", exec(a), exec(b)), YELLOW));
    }
    if let Some(old) = &fd.old_path
        && !fd.hunks.is_empty()
    {
        out.push(DRow::Note(format!("renamed from {old}"), MAGENTA));
    }
    if fd.hunks.iter().flat_map(|h| &h.lines).any(|l| l.text.starts_with("version https://git-lfs.github.com/spec/")) {
        out.push(DRow::Note("Git LFS pointer — the real file is stored in LFS".into(), CYAN));
    }
    if fd.hunks.is_empty() {
        let note = match &fd.old_path {
            Some(old) => format!("renamed: {old} → {}  (content identical)", fd.path),
            None if fd.mode.is_some() => return,
            None => "(no textual changes)".into(),
        };
        out.push(DRow::Note(note, MAGENTA));
        return;
    }
    for h in &fd.hunks {
        out.push(DRow::Sep);
        let p = partners(&h.lines);
        let partner = |i: usize| p[i].map(|j| h.lines[j].text.as_str());
        let texts: Vec<&str> = h.lines.iter().map(|l| l.text.as_str()).collect();
        let block = hl.block(&fd.path, &texts);
        let hli = |i: usize| block.as_ref().map(|b| (b.clone(), i));
        if split {
            let mut i = 0;
            while i < h.lines.len() {
                if h.lines[i].kind == LineKind::Context {
                    out.push(DRow::Split(Some((&h.lines[i], None, hli(i))), Some((&h.lines[i], None, hli(i)))));
                    i += 1;
                    continue;
                }
                let mut dels = vec![];
                while i < h.lines.len() && h.lines[i].kind == LineKind::Del {
                    dels.push(i);
                    i += 1;
                }
                let mut adds = vec![];
                while i < h.lines.len() && h.lines[i].kind == LineKind::Add {
                    adds.push(i);
                    i += 1;
                }
                for k in 0..dels.len().max(adds.len()) {
                    out.push(DRow::Split(dels.get(k).map(|&d| (&h.lines[d], partner(d), hli(d))), adds.get(k).map(|&a| (&h.lines[a], partner(a), hli(a)))));
                }
            }
        } else {
            for (i, l) in h.lines.iter().enumerate() {
                out.push(DRow::Uni(l, partner(i), hli(i)));
            }
        }
    }
}

/// Changed character ranges of `s` compared to `other`, word by word: both lines are split into
/// words / spaces / symbols and the words not in their longest common subsequence are marked.
/// `None` when (almost) the whole line changed — then the line colour says enough.
pub(crate) fn changed_spans(s: &str, other: &str) -> Option<Vec<(usize, usize)>> {
    fn tokens(t: &str) -> Vec<(usize, String)> {
        let mut out: Vec<(usize, String)> = Vec::new();
        let mut cur = String::new();
        let mut start = 0;
        let mut kind = 0u8;
        for (i, c) in t.chars().enumerate() {
            let k = if c.is_alphanumeric() || c == '_' { 1 } else if c.is_whitespace() { 2 } else { 3 };
            if cur.is_empty() || k != kind || k == 3 {
                if !cur.is_empty() {
                    out.push((start, std::mem::take(&mut cur)));
                }
                start = i;
                kind = k;
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            out.push((start, cur));
        }
        out
    }
    if s == other {
        return None;
    }
    let a = tokens(s);
    let b = tokens(other);
    if a.len() * b.len() > 40_000 {
        return None;
    }
    // LCS table
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i].1 == b[j].1 { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let mut keep = vec![false; n];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i].1 == b[j].1 {
            keep[i] = true;
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    let total = s.chars().count();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut changed = 0;
    for (k, (st, t)) in a.iter().enumerate() {
        if keep[k] || t.trim().is_empty() {
            continue;
        }
        let e = st + t.chars().count();
        changed += e - st;
        match spans.last_mut() {
            // join neighbours separated only by spaces
            Some(last) if a[..k].iter().rev().take_while(|(p, _)| *p >= last.1).all(|(_, x)| x.trim().is_empty()) => last.1 = e,
            _ => spans.push((*st, e)),
        }
    }
    let nonspace = s.chars().filter(|c| !c.is_whitespace()).count().max(1);
    (!spans.is_empty() && changed * 10 < nonspace * 8 && total > 0).then_some(spans)
}

/// Draw code text: syntax colours + the word-level change highlight.
pub(crate) fn put_code(f: &mut Frame, x: u16, y: u16, w: u16, l: &Line, partner: Option<&str>, hl: Option<&HLine>) {
    let base_bg = match l.kind {
        LineKind::Add => Some(ADD_BG),
        LineKind::Del => Some(DEL_BG),
        LineKind::Context => None,
    };
    let strong_bg = if l.kind == LineKind::Add { ADD_STRONG } else { DEL_STRONG };
    let spans = if l.kind != LineKind::Context { partner.and_then(|o| changed_spans(&l.text, o)) } else { None };
    let runs: Vec<(Color, &str)> = match hl {
        Some(h) if h.iter().map(|(_, t)| t.chars().count()).sum::<usize>() == l.text.chars().count() => h.iter().map(|(c, t)| (*c, t.as_str())).collect(),
        _ => vec![(FG, l.text.as_str())],
    };
    let mut out: Vec<(String, Style)> = Vec::new();
    let mut ci = 0;
    for (c, t) in runs {
        let fg = if c == Color::Reset { FG } else { c };
        for ch in t.chars() {
            let strong = spans.as_ref().is_some_and(|v| v.iter().any(|&(a, b)| ci >= a && ci < b));
            let mut s = Style::default().fg(fg);
            if let Some(b) = if strong { Some(strong_bg) } else { base_bg } {
                s = s.bg(b);
            }
            match out.last_mut() {
                Some(last) if last.1 == s => last.0.push(ch),
                _ => out.push((ch.to_string(), s)),
            }
            ci += 1;
        }
    }
    let b: Vec<(&str, Style)> = out.iter().map(|(t, s)| (t.as_str(), *s)).collect();
    put(f, x, y, w, &b);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_line(f: &mut Frame, x: u16, y: u16, w: u16, l: &Line, partner: Option<&str>, both_numbers: bool, hl: &Hl) {
    let (sign, sign_style, bg) = match l.kind {
        LineKind::Add => ("+", bold(GREEN), Some(ADD_BG)),
        LineKind::Del => ("-", bold(RED), Some(DEL_BG)),
        LineKind::Context => (" ", st(DIM), None),
    };
    if let Some(bg) = bg {
        f.buffer_mut().set_style(Rect { x, y, width: w, height: 1 }, Style::default().bg(bg));
    }
    let nums = if both_numbers {
        format!("{}{} ", l.old.map(|n| format!("{n:>4}")).unwrap_or_else(|| "    ".into()), l.new.map(|n| format!(" {n:>4}")).unwrap_or_else(|| "     ".into()))
    } else {
        format!("{} ", l.new.or(l.old).map(|n| format!("{n:>4}")).unwrap_or_else(|| "    ".into()))
    };
    let nx = put(f, x, y, w, &[(&nums, st(FAINT)), (sign, sign_style), (" ", Style::default())]);
    let h = hl.as_ref().and_then(|(b, i)| b.get(*i));
    put_code(f, nx, y, w.saturating_sub(nx - x), l, partner, h);
    if l.no_eol {
        let tx = nx + l.text.width() as u16 + 1;
        if tx + 4 < x + w {
            put(f, tx, y, x + w - tx, &[("⊘ no newline at end of file", st(FAINT))]);
        }
    }
}

pub(crate) fn draw_drow(f: &mut Frame, x: u16, y: u16, w: u16, row: &DRow) {
    match row {
        DRow::Sep => {
            put(f, x, y, w, &[(&"┄".repeat(w as usize), st(BORDER))]);
        }
        DRow::FileHead(fd, i, n) => {
            f.buffer_mut().set_style(Rect { x, y, width: w, height: 1 }, Style::default().bg(INPUT_BG));
            let tag = format!("file {}/{}", i + 1, n);
            let (a, d) = counts_of(fd);
            put(f, x, y, w.saturating_sub(tag.width() as u16 + 2), &[(&format!(" {} ", fd.status), bold(file_status_color(fd.status))), (&fd.path, bold(FG)), ("   ", Style::default()), (&a, st(GREEN)), (&d, st(RED))]);
            put(f, x + w - tag.width() as u16 - 1, y, tag.width() as u16, &[(&tag, st(FAINT))]);
        }
        DRow::Note(t, c) => {
            put(f, x + 1, y, w.saturating_sub(1), &[(t, st(*c))]);
        }
        DRow::Uni(l, p, h) => draw_line(f, x, y, w, l, *p, true, h),
        DRow::Split(a, b) => {
            let half = (w.saturating_sub(1)) / 2;
            for (side, xx, ww) in [(a, x, half), (b, x + half + 1, w - half - 1)] {
                match side {
                    Some((l, p, h)) => draw_line(f, xx, y, ww, l, *p, false, h),
                    None => f.buffer_mut().set_style(Rect { x: xx, y, width: ww, height: 1 }, Style::default().bg(VOID)),
                }
            }
            put(f, x + half, y, 1, &[("│", st(BORDER))]);
        }
        DRow::Text(n, t, h) => {
            let nx = put(f, x, y, w, &[(&format!("{n:>5}  "), st(FAINT))]);
            match h.as_ref().and_then(|(b, i)| b.get(*i)) {
                Some(runs) => {
                    let segs: Vec<(&str, Style)> = runs.iter().map(|(c, t)| (t.as_str(), st(if *c == Color::Reset { FG } else { *c }))).collect();
                    put(f, nx, y, w.saturating_sub(nx - x), &segs);
                }
                None => {
                    put(f, nx, y, w.saturating_sub(nx - x), &[(t, st(FG))]);
                }
            }
        }
    }
}

pub(crate) fn draw_diff(f: &mut Frame, app: &mut App, area: Rect) {
    if app.tree.is_some() {
        let content = app.tree_content();
        let title = content.as_ref().map(|(p, _)| p.clone()).unwrap_or_else(|| "File".into());
        let inner = panel(f, app, area, Focus::Diff, &title, "file content");
        let Some((_, c)) = content else {
            put(f, inner.x + 1, inner.y, inner.width.saturating_sub(1), &[("Folder — open it to see its files", st(FAINT))]);
            return;
        };
        let ih = inner.height as usize;
        if app.focus == Focus::Diff {
            app.page = ih;
        }
        match c.as_ref() {
            Err(e) => {
                put(f, inner.x + 1, inner.y, inner.width - 1, &[(e, st(RED))]);
            }
            Ok(None) => {
                put(f, inner.x + 1, inner.y, inner.width - 1, &[("binary file", st(CYAN))]);
            }
            Ok(Some(lines)) => {
                app.diff_off = app.diff_off.min(lines.len().saturating_sub(ih));
                let path = app.tree.as_ref().and_then(|t| t.content.as_ref().map(|c| c.0.clone())).unwrap_or_default();
                let texts: Vec<&str> = lines.iter().map(String::as_str).collect();
                let block = app.hl.block(&path, &texts);
                for (r, (i, l)) in lines.iter().enumerate().skip(app.diff_off).take(ih).enumerate() {
                    let h = block.as_ref().map(|b| (b.clone(), i));
                    draw_drow(f, inner.x, inner.y + r as u16, inner.width, &DRow::Text(i as u32 + 1, l, h));
                }
            }
        }
        return;
    }
    let diff = app.selected_diff();
    let file = match diff.as_deref() {
        Some(Ok(v)) => v.get(app.file_sel),
        _ => None,
    };
    let title = file.map(|fd| format!("Diff · {}", fd.path)).unwrap_or_else(|| "Diff".into());
    let footer = if file.is_some() { format!("{}{}", if app.split { "split" } else { "unified" }, if app.ignore_ws { " · ignoring whitespace" } else { "" }) } else { String::new() };
    let inner = panel(f, app, area, Focus::Diff, &title, &footer);
    let Some(fd) = file else { return };
    let mut rows = Vec::new();
    file_rows(fd, app.split, &mut app.hl, &mut rows);
    let ih = inner.height as usize;
    if app.focus == Focus::Diff {
        app.page = ih;
    }
    app.diff_off = app.diff_off.min(rows.len().saturating_sub(ih));
    for (r, row) in rows.iter().skip(app.diff_off).take(ih).enumerate() {
        draw_drow(f, inner.x, inner.y + r as u16, inner.width, row);
    }
}

/// Review mode, full screen: every file of the commit on one page.
pub(crate) fn draw_review(f: &mut Frame, app: &mut App, area: Rect) {
    let diff = app.selected_diff();
    let c = app.detail_commit().cloned();
    let files: &[FileDiff] = match diff.as_deref() {
        Some(Ok(v)) => v,
        _ => &[],
    };
    let mut rows: Vec<DRow> = Vec::new();
    let mut heads = Vec::new();
    // the full commit message first (the Commit panel only has room for part of it)
    let comparing_here = app.compare_a.is_some_and(|a| a != app.sel) && app.stash_commit.is_none();
    if let Some(c) = &c
        && !comparing_here
        && !c.body.trim().is_empty()
    {
        for l in c.body.lines() {
            rows.push(DRow::Note(l.to_string(), FG));
        }
        rows.push(DRow::Note(String::new(), FAINT));
    }
    for (i, fd) in files.iter().enumerate() {
        heads.push(rows.len());
        rows.push(DRow::FileHead(fd, i, files.len()));
        file_rows(fd, app.split, &mut app.hl, &mut rows);
        rows.push(DRow::Note(String::new(), FAINT));
    }
    let ih = area.height.saturating_sub(3) as usize;
    // the last file may start near the end: let it scroll to the top anyway
    let max_off = rows.len().saturating_sub(ih).max(heads.last().copied().unwrap_or(0));
    app.rev_off = app.rev_off.min(max_off);
    let cur = heads.iter().filter(|&&h| h <= app.rev_off + 1).count().max(1);
    let comparing = app.compare_a.is_some_and(|a| a != app.sel) && app.stash_commit.is_none();
    let title = match &c {
        Some(c) if comparing => {
            let a = app.compare_a.and_then(|a| app.data.commits.get(a)).map(|a| a.short.clone()).unwrap_or_default();
            format!("Review · compare {a} → {}", c.short)
        }
        Some(c) => format!("Review · {} · {}", c.short, c.summary),
        None => "Review".into(),
    };
    // opened from a selected file: start the page there
    if let Some(fi) = app.rev_goto.take() {
        if let Some(&h) = heads.get(fi) {
            // the first file: start at the top so the message is visible too
            app.rev_off = if fi == 0 { 0 } else { h.min(max_off) };
        } else if diff.is_none() {
            app.rev_goto = Some(fi);
        }
    }
    let footer = format!("file {}/{} · {}", cur.min(files.len()), files.len(), if app.split { "split" } else { "unified" });
    let inner = panel(f, app, area, Focus::Diff, &title, &footer);
    app.rev_heads = heads;
    app.page = ih;
    if let Some(c) = &c {
        if comparing {
            let a = app.compare_a.and_then(|a| app.data.commits.get(a)).cloned();
            let (ash, asum) = a.map(|a| (a.short, a.summary)).unwrap_or_default();
            put(f, inner.x, inner.y, inner.width, &[(" A ", bold(Color::Black).bg(MAGENTA)), (&format!(" {ash} "), st(YELLOW)), (&asum, st(FG)), ("   →   ", st(DIM)), (" B ", bold(Color::Black).bg(MAGENTA)), (&format!(" {} ", c.short), st(YELLOW)), (&c.summary, st(FG))]);
        } else {
            put(f, inner.x, inner.y, inner.width, &[(&format!(" {} ", c.short), bold(YELLOW)), (&c.summary, bold(FG)), (&format!("   {} · {}", c.author, full_date(c.time, c.tz)), st(DIM))]);
        }
    }
    if diff.is_none() {
        put(f, inner.x + 1, inner.y + 1, inner.width - 1, &[("…", st(FAINT))]);
    }
    for (r, row) in rows.iter().skip(app.rev_off).take(ih).enumerate() {
        draw_drow(f, inner.x, inner.y + 1 + r as u16, inner.width, row);
    }
}

// ------------------------------------------------------------------ popups

pub(crate) fn popup(f: &mut Frame, area: Rect, w: u16, h: u16, title: &str) -> Rect {
    let w = w.min(area.width - 4);
    let h = h.min(area.height - 2);
    let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, r);
    let b = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(bold(FOCUS))
        .title(TLine::from(Span::styled(format!(" {title} "), bold(FOCUS))))
        .style(Style::default().bg(POP_BG));
    let inner = b.inner(r);
    f.render_widget(b, r);
    inner
}

pub(crate) fn draw_blame(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(b) = &app.blame else { return };
    let title = format!("Blame · {} @ {}", b.path, b.rev);
    let inner = popup(f, area, 120, area.height - 2, &title);
    let mut prev = None;
    if b.off > 0 {
        prev = b.lines.get(b.off - 1).map(|l| l.id);
    }
    for (r, l) in b.lines.iter().skip(b.off).take(inner.height as usize).enumerate() {
        let first = prev != Some(l.id);
        prev = Some(l.id);
        let y = inner.y + r as u16;
        let (sha, au, dt) = if first {
            (l.id.to_hex_with_len(7).to_string(), fit(&l.author, 12), fit(&rel_time(l.time), 10))
        } else {
            ("       ".into(), " ".repeat(12), " ".repeat(10))
        };
        put(f, inner.x + 1, y, inner.width - 1, &[(&sha, st(YELLOW)), (" ", Style::default()), (&au, st(CYAN)), (" ", Style::default()), (&dt, st(DIM)), (" │", st(BORDER)), (&format!("{:>5} ", l.line), st(FAINT)), (&l.text, st(FG))]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_span() {
        assert_eq!(changed_spans("let x = 1;", "let x = 2;"), Some(vec![(8, 9)]));
        assert_eq!(changed_spans("abc", "abc"), None);
        assert_eq!(changed_spans("totally", "different"), None); // whole line → no inner highlight
        // only the changed words, not everything up to the end of the line
        assert_eq!(changed_spans("x = 2;    // tab changed", "x = 1;    // tab"), Some(vec![(4, 5), (17, 24)]));
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_000), (2024, 10, 4));
    }
}
