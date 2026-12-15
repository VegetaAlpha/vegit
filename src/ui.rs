//! Drawing. The look follows Fork (see "Fork-style look" in CLAUDE.md).

use image::DynamicImage;
use ratatui::layout::{Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as TLine, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui::Frame;
use ratatui_image::protocol::{Protocol, iterm2::Iterm2};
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
/// Tree guide lines in the sidebar (a remote / folder down to its last row): barely there.
pub(crate) const GUIDE: Color = Color::Rgb(0x3e, 0x42, 0x4b);
pub(crate) const FOCUS: Color = Color::Rgb(0x7e, 0xc6, 0x99);
pub(crate) const TITLE: Color = Color::Rgb(0xae, 0xb3, 0xbd);
pub(crate) const DIM: Color = Color::Rgb(0x8f, 0x95, 0xa1);
pub(crate) const FAINT: Color = Color::Rgb(0x6e, 0x74, 0x80);
pub(crate) const FG: Color = Color::Rgb(0xd4, 0xd7, 0xdd);
/// Text on a coloured background (buttons, badges). A real near-black: the terminal's own
/// "black" is often a grey in the user's theme, which makes a button look disabled.
pub(crate) const INK: Color = Color::Rgb(0x12, 0x13, 0x16);
pub(crate) const BRIGHT: Color = Color::Rgb(0xf2, 0xf4, 0xf8);
/// Ref labels on the graph (Fork's colours): branches, remote-only branches, tags.
pub(crate) const BRANCH: Color = Color::Rgb(0xf0, 0xa4, 0x5d);
pub(crate) const BRANCH_DIM: Color = Color::Rgb(0xa8, 0x7d, 0x55);
pub(crate) const TAG: Color = Color::Rgb(0xb4, 0xa7, 0xf5);
pub(crate) const BLUE: Color = Color::Rgb(0x61, 0xaf, 0xef);
pub(crate) const CYAN: Color = Color::Rgb(0x56, 0xb6, 0xc2);
pub(crate) const GREEN: Color = Color::Rgb(0x7e, 0xc6, 0x99); // jade: stays apart from the yellow / orange
pub(crate) const YELLOW: Color = Color::Rgb(0xe5, 0xc0, 0x7b);
pub(crate) const RED: Color = Color::Rgb(0xe0, 0x6c, 0x75);
pub(crate) const MAGENTA: Color = Color::Rgb(0xc6, 0x78, 0xdd);
pub(crate) const BAR_BG: Color = Color::Rgb(0x22, 0x24, 0x2a);
pub(crate) const POP_BG: Color = Color::Rgb(0x20, 0x22, 0x27);
pub(crate) const INPUT_BG: Color = Color::Rgb(0x2a, 0x2d, 0x34);
/// Additions are blue, not green (like Claude Code's dark-daltonized theme: blue / red stay
/// apart even when green / red don't).
pub(crate) const ADD_FG: Color = Color::Rgb(0x56, 0xb4, 0xdb);
pub(crate) const ADD_BG: Color = Color::Rgb(0x03, 0x26, 0x33);
pub(crate) const DEL_BG: Color = Color::Rgb(0x3b, 0x20, 0x23);
pub(crate) const ADD_STRONG: Color = Color::Rgb(0x0b, 0x47, 0x5e);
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

/// Fit "dir/" + "name" into `w` cells: the folder shrinks first ("…/audio/"), then the name is
/// cut in the middle so its start and its extension stay visible ("en-ava-ac…ant.mp3").
pub(crate) fn fit_path(dir: &str, name: &str, w: usize) -> (String, String) {
    if dir.width() + name.width() <= w {
        return (dir.to_string(), name.to_string());
    }
    let nw = name.width();
    if nw + 2 <= w {
        // keep the last folders that fit, after "…/"
        let room = w - nw;
        let mut kept = String::new();
        for part in dir.trim_end_matches('/').rsplit('/') {
            let cand = format!("{part}/{kept}");
            if cand.width() + 2 > room {
                break;
            }
            kept = cand;
        }
        return (format!("…/{kept}"), name.to_string());
    }
    if w < 5 {
        return (String::new(), fit(name, w));
    }
    let chars: Vec<char> = name.chars().collect();
    let tail = (w / 2).min(chars.len());
    let head = w.saturating_sub(tail + 1);
    let s: String = chars[..head.min(chars.len())].iter().collect::<String>() + "…" + &chars[chars.len() - tail..].iter().collect::<String>();
    (String::new(), s)
}

/// `c` blended over the dark panel background (`a` = 0..1 of `c`).
pub(crate) fn tint((r, g, b): (u8, u8, u8), a: f32) -> Color {
    let base = (0x1b_u8, 0x1d_u8, 0x22_u8);
    let m = |c: u8, k: u8| (c as f32 * a + k as f32 * (1.0 - a)).round() as u8;
    Color::Rgb(m(r, base.0), m(g, base.1), m(b, base.2))
}

/// A stable colour per author (like Fork's avatars).
pub(crate) fn author_rgb(name: &str) -> (u8, u8, u8) {
    let h = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    graph::LANE_COLORS[h as usize % graph::LANE_COLORS.len()]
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

/// The machine's UTC offset in seconds (read once).
fn local_offset() -> i64 {
    static OFF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| gix::date::Time::now_local_or_utc().offset as i64)
}

/// Fork-style date in local time: `Today at 06:59`, `Yesterday at 22:30`,
/// `12 Dec at 18:40` (this year), `12 Dec 2025` (older).
pub(crate) fn when(t: i64) -> String {
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let off = local_offset();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(t) + off;
    let local = t + off;
    let (day, today) = (local.div_euclid(86400), now.div_euclid(86400));
    let secs = local.rem_euclid(86400);
    let hm = format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60);
    let (y, m, d) = civil(day);
    match today - day {
        0 => format!("Today at {hm}"),
        1 => format!("Yesterday at {hm}"),
        _ if y == civil(today).0 => format!("{d} {} at {hm}", MON[m as usize - 1]),
        _ => format!("{d} {} {y}", MON[m as usize - 1]),
    }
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
    // a small arrow before the title of the panel in the top-left corner shows / hides the
    // sidebar: ‹ (fold it away to the left) on the sidebar itself, › (bring it back) on
    // whichever panel is there while it is hidden. Faint; brighter on the focused panel.
    let sidebar_fits = f.area().width >= 96;
    let toggle = if focus == Focus::Refs {
        Some("‹")
    } else if !app.sidebar_visible && sidebar_fits && area.x == 0 && area.y == 1 {
        Some("›")
    } else {
        None
    };
    let mut spans = vec![];
    if let Some(t) = toggle {
        spans.push(Span::styled(format!(" {t}"), bold(if focused { FOCUS } else { DIM })));
    }
    // the main panel of each screen doubles as the screen tabs, Changes always first:
    //   Log:     2 Changes (8) ─ [3] Commits · All branches
    //   Changes: [2] Staged (0 files) ─ 3 Commits
    // the open screen's title is bright, the other tab faint; both are clickable
    let tabs_here = app.zoom == 0 && matches!((app.view, focus), (View::Log, Focus::Commits) | (View::Changes, Focus::Staged));
    let title_st = if tabs_here && !focused { bold(FG) } else { ts };
    // ▾ / ▸ right after: fold the main panel down to its title row / open it again
    let folded = match app.view {
        View::Log => app.commits_folded,
        View::Changes => app.staged_folded(),
    };
    let fold = tabs_here.then_some(if folded { "▸" } else { "▾" });
    if let Some(a) = fold {
        spans.push(Span::styled(format!(" {a}"), bold(if focused { FOCUS } else { DIM })));
    }
    let fold_x = area.x + 1 + toggle.map_or(0, |_| 2);
    let head = format!(" [{}] {title} ", focus.number());
    let mut x = fold_x + fold.map_or(0, |_| 2);
    let mut tab_hits = vec![];
    let mut tab = |spans: &mut Vec<Span<'static>>, x: &mut u16, t: String, v: View| {
        let w = t.width() as u16;
        tab_hits.push((Rect { x: *x, y: area.y, width: w, height: 1 }, Hit::Tab(v)));
        spans.push(Span::styled(t, st(DIM)));
        spans.push(Span::styled("─", bs));
        *x += w + 1;
    };
    if tabs_here && app.view == View::Log {
        let n = app.status.change_count();
        tab(&mut spans, &mut x, if n > 0 { format!(" 2 Changes ({n}) ") } else { " 2 Changes ".into() }, View::Changes);
    }
    x += head.width() as u16;
    spans.push(Span::styled(head, title_st));
    if tabs_here && app.view == View::Changes {
        spans.push(Span::styled("─", bs));
        x += 1;
        tab(&mut spans, &mut x, " 3 Commits ".into(), View::Log);
        spans.pop(); // no line after the last tab
    }
    let _ = x;
    let mut b = Block::bordered().border_type(BorderType::Rounded).border_style(bs).title(TLine::from(spans));
    if !footer.is_empty() {
        b = b.title_bottom(TLine::from(Span::styled(format!(" {footer} "), st(if focused { DIM } else { FAINT }))).right_aligned());
    }
    let inner = b.inner(area);
    f.render_widget(b, area);
    app.hits.push((area, Hit::Panel(focus)));
    if toggle.is_some() {
        app.hits.push((Rect { x: area.x + 1, y: area.y, width: 2, height: 1 }, Hit::ToggleSidebar));
    }
    let right = area.right().saturating_sub(1);
    app.hits.extend(tab_hits.into_iter().filter(|(r, _)| r.right() <= right));
    if fold.is_some() {
        app.hits.push((Rect { x: fold_x, y: area.y, width: 2, height: 1 }, Hit::Fold));
    }
    inner
}

pub fn draw(f: &mut Frame, app: &mut App) {
    app.hits.clear();
    app.graph_rect = None;
    crate::select::clear_rows();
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
    if app.start {
        ui2::draw_start(f, app, body);
    } else {
        if !app.panels().contains(&app.focus) {
            app.focus = *app.panels().last().unwrap_or(&Focus::Diff);
        }
        match app.view {
            View::Log => draw_log_view(f, app, body),
            View::Changes => ui2::draw_changes(f, app, body),
        }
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
    if let Some(sel) = &mut app.text_sel {
        let text = crate::select::apply(f.buffer_mut(), sel);
        if std::mem::take(&mut sel.copy) && !text.trim().is_empty() {
            app.copied = Some(text);
        }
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
            let log_h = if app.commits_folded {
                // folded: only the frame with its title (and the tabs) stays
                let title = commits_title(app);
                panel(f, app, Rect { height: 2, ..main }, Focus::Commits, &title, "");
                2
            } else {
                let h = ((main.height as f32 * 0.56).round() as u16).max(6).min(main.height.saturating_sub(4));
                draw_commits(f, app, Rect { height: h, ..main });
                h
            };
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

/// Width of the search field in the top bar (0 = too narrow, the Commits panel shows it).
pub(crate) fn header_search_w(total: u16) -> u16 {
    if total < 100 { 0 } else { (total / 4).clamp(24, 44) }
}

/// The commit search box. Empty: `/ Search commits` on a faint field. Typing: the same field a
/// shade lighter, the terminal's own (blinking) cursor, a faint hint while nothing is typed
/// yet and the number of results on the right. Done: the query in yellow + the count.
fn draw_search_field(f: &mut Frame, app: &mut App, r: Rect) {
    let (q, typing, code) = match &app.search {
        Some(s) => (s.q.clone(), s.typing, s.mode == SearchMode::Content),
        None => (String::new(), false, false),
    };
    let bg = if typing { Color::Rgb(0x33, 0x37, 0x40) } else { INPUT_BG };
    f.buffer_mut().set_style(r, Style::default().bg(bg));
    let on = |s: Style| s.bg(bg);
    let icon = if code { " -S " } else { " / " };
    let icon_st = on(bold(BLUE));
    let count = if !q.is_empty() && (!typing || !code) {
        let n = app.match_count();
        format!("{n} found ")
    } else {
        String::new()
    };
    let cw = count.width() as u16;
    let avail = r.width.saturating_sub(icon.width() as u16 + cw + 2) as usize;
    let text_x = r.x + icon.width() as u16;
    if q.is_empty() {
        let hint = match (typing, code) {
            (false, _) => "Search commits",
            (true, false) => "message, author or SHA",
            (true, true) => "code added or removed",
        };
        // while typing the hint starts one cell later: the cursor sits in front of it
        let pad = if typing { " " } else { "" };
        put(f, r.x, r.y, r.width, &[(icon, icon_st), (pad, on(st(FG))), (&fit(hint, avail), on(st(if typing { FAINT } else { DIM })))]);
        if typing {
            f.set_cursor_position((text_x, r.y));
        }
    } else {
        // the end of a long query stays visible while typing
        let qs: String = if q.width() + 1 > avail { format!("…{}", q.chars().rev().take(avail.saturating_sub(2)).collect::<Vec<_>>().into_iter().rev().collect::<String>()) } else { q.clone() };
        let end = put(f, r.x, r.y, r.width, &[(icon, icon_st), (&qs, on(if typing { st(BRIGHT) } else { bold(YELLOW) }))]);
        if typing {
            f.set_cursor_position((end.min(r.right().saturating_sub(cw + 1)), r.y));
        }
    }
    if cw > 0 {
        put(f, r.right() - cw, r.y, cw, &[(&count, on(st(DIM)))]);
    }
    app.hits.push((r, Hit::SearchBox));
}

pub(crate) fn draw_header(f: &mut Frame, app: &mut App, r: Rect) {
    f.buffer_mut().set_style(r, Style::default().bg(BAR_BG));
    if app.start {
        let v = concat!(" ", env!("CARGO_PKG_VERSION"), " ");
        let x = put(f, r.x, r.y, r.width, &[(" vegit ", bold(BRIGHT)), (v, st(FAINT))]);
        put(f, x + 1, r.y, r.width.saturating_sub(x + 1), &[("no repository open", st(DIM))]);
        return;
    }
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
    let n = app.status.change_count();
    // the tabs live next to the main panel's title; only while zoomed (that panel may be
    // hidden) they come back up here
    let tabs: Vec<(View, String)> = if app.zoom > 0 {
        vec![(View::Changes, if n > 0 { format!(" 2 Changes ({n}) ") } else { " 2 Changes ".to_string() }), (View::Log, " 3 Commits ".to_string())]
    } else {
        vec![]
    };
    let tabs_w: u16 = tabs.iter().map(|(_, t)| t.width() as u16 + 1).sum();
    let mut right_x = r.right().saturating_sub(tabs_w + 1);
    // what the left side needs (path → branch ↑↓ + state badges): the reset button and the
    // search field only take what is left, so a badge like REVIEW is never cut
    let badges = [
        app.status.op.as_ref().map_or(0, |_| 18),
        if app.status.bisecting { 13 } else { 0 },
        match app.zoom {
            1 => 10,
            2 => 24,
            _ => 0,
        },
        if app.compare_a.is_some() && app.view == View::Log { 11 } else { 0 },
        app.history.as_ref().map_or(0, |(p, _)| p.width() + 12),
        if app.scope_all { 0 } else { 23 },
    ];
    let left_need = (7 + path.width() + 2 + head.width() + 9 + badges.iter().sum::<usize>()) as u16;
    let avail = r.width.saturating_sub(tabs_w + 1 + left_need);
    let mut sw = header_search_w(r.width);
    let full_label = " ↺ Reset layout ";
    let label = if r.width >= 130 && avail > sw + 2 + full_label.width() as u16 { full_label } else { " ↺ " };
    let lw = label.width() as u16;
    if sw > 0 && avail < sw + 2 + lw + 1 {
        // shrink the field; too small to be useful → it moves down into the Commits panel
        sw = avail.saturating_sub(2 + lw + 1);
        if sw < 18 {
            sw = 0;
        }
    }
    app.search_in_header = sw > 0;
    // the commit search field sits at the right end, like a toolbar search box
    if sw > 0 {
        right_x = right_x.saturating_sub(sw + 2);
        draw_search_field(f, app, Rect { x: right_x + 1, y: r.y, width: sw, height: 1 });
    }
    // "↺ Reset layout" left of the search field: faint normally, yellow once something is
    // hidden / zoomed / folded differently, so a lost panel is one click away
    if avail > (if sw > 0 { sw + 2 } else { 0 }) + lw {
        right_x -= lw + 1;
        let changed = app.layout_changed();
        put(f, right_x + 1, r.y, lw, &[(label, if changed { bold(YELLOW) } else { st(FAINT) })]);
        app.hits.push((Rect { x: right_x + 1, y: r.y, width: lw, height: 1 }, Hit::ResetLayout));
    }
    let mut tx = r.right().saturating_sub(tabs_w + 1);
    for (v, t) in &tabs {
        let on = app.view == *v;
        let w = t.width() as u16;
        put(f, tx, r.y, w, &[(t, if on { bold(INK).bg(GREEN) } else { st(DIM) })]);
        app.hits.push((Rect { x: tx, y: r.y, width: w, height: 1 }, Hit::Tab(*v)));
        tx += w + 1;
    }
    let lim = right_x.saturating_sub(1);
    let version = concat!(" ", env!("CARGO_PKG_VERSION"), " ");
    let mut x = put(
        f,
        r.x,
        r.y,
        lim,
        &[(" vegit ", bold(INK).bg(BLUE)), (version, st(FAINT)), (&path, st(DIM)), ("→ ", st(DIM)), (&head, bold(if detached { RED } else { GREEN }))],
    );
    if let Some(b) = &app.data.head_branch {
        if let Some((a, be)) = app.data.ahead_behind(b) {
            let (s1, s2) = (format!("  ↑{a}"), format!(" ↓{be}"));
            x = put(f, x, r.y, lim.saturating_sub(x), &[(&s1, st(if a > 0 { GREEN } else { DIM })), (&s2, st(if be > 0 { YELLOW } else { DIM }))]);
        } else if let Some(&n) = app.data.unpushed.get(b) {
            // never pushed yet
            let s1 = format!("  ↑{n}");
            x = put(f, x, r.y, lim.saturating_sub(x), &[(&s1, st(if n > 0 { GREEN } else { DIM })), (" new", st(if n > 0 { GREEN } else { DIM }))]);
        }
    }
    let badge = |f: &mut Frame, x: u16, t: &str, bg: Color| put(f, x + 2, r.y, lim.saturating_sub(x + 2), &[(t, bold(INK).bg(bg))]);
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
        // Git Credential Manager signs in in a browser window, and git just waits meanwhile
        let slow = app.busy_since.is_some_and(|t| t.elapsed().as_secs() >= 5);
        let hint = if slow && app.data.cred_manager && app.remotes.iter().any(|(_, u)| crate::auth::https_host(u).is_some()) { "  · sign-in waiting in your browser?" } else { "" };
        put(f, x, r.y, lim.saturating_sub(x), &[(&s, st(CYAN)), (hint, st(YELLOW))]);
    } else if app.data.loading {
        let s = format!("  ⟳ loading history… {}", app.data.commits.len());
        put(f, x, r.y, lim.saturating_sub(x), &[(&s, st(CYAN))]);
    } else if app.data.truncated {
        let s = format!("  ({} commits loaded · older ones load as you scroll)", app.data.commits.len());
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
            Popup::Ask(a) if !a.choices.is_empty() => h(&[("↑↓", "select"), ("Enter", "choose"), ("1-9", "shortcut"), ("Esc", "cancel")]),
            Popup::Ask(_) => h(&[("Enter", "send"), ("Esc", "cancel")]),
            Popup::IRebase(_) => h(&[("↑↓", "select"), ("p", "pick"), ("r", "reword"), ("s", "squash"), ("f", "fixup"), ("d", "drop"), ("J/K", "reorder"), ("Enter", "start"), ("Esc", "cancel")]),
        };
    }
    if app.blame.is_some() {
        return h(&[("↑↓", "scroll"), ("Esc", "close")]);
    }
    if app.start {
        return h(&[("↑↓", "select"), ("Enter", "open"), ("o", "open a folder"), ("c", "clone"), ("q", "quit")]);
    }
    if app.search.as_ref().is_some_and(|s| s.typing) {
        return h(&[("Enter", "search"), ("Tab", "message ↔ code content"), ("Esc", "cancel")]);
    }
    let mut v: Vec<(&'static str, String)> = match app.focus {
        Focus::Refs => match app.side.get(app.side_sel).cloned() {
            Some(SideItem::Header { key, .. }) if key == "sec:worktrees" => h(&[("Enter", "open / close"), ("n", "new worktree")]),
            Some(SideItem::Header { key, .. }) if key == "sec:remotes" => h(&[("Enter", "open / close"), ("n", "add remote")]),
            Some(SideItem::Header { key, .. }) if key == "sec:subs" => h(&[("Enter", "open / close"), ("n", "add submodule"), ("u", "update all")]),
            Some(SideItem::Header { .. } | SideItem::Folder { .. }) => h(&[("Enter", "open / close"), ("^r", "recent repos"), ("\\", "hide sidebar")]),
            Some(SideItem::Remote { .. }) => h(&[("Enter", "open / close"), ("h", "show / hide in graph"), ("f", "fetch"), ("o", "open on web"), ("R", "edit"), ("d", "remove"), ("n", "add remote")]),
            Some(SideItem::Repo | SideItem::Rule) => vec![],
            Some(SideItem::Parent) => h(&[("Enter", "back to the parent repo")]),
            Some(SideItem::Changes) => h(&[("Enter", "stage & commit")]),
            Some(SideItem::AllCommits) => h(&[("Enter", "graph of all branches")]),
            Some(SideItem::Stash(_)) => h(&[("Space", "apply"), ("g", "pop"), ("Enter", "view"), ("d", "drop"), ("R", "rename")]),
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
                    let mut x = h(&[("Space", "checkout"), ("Enter", "go to commit"), ("m", "merge"), ("b", "new branch"), ("d", "delete"), ("r", "rebase"), ("=", "compare"), ("-", "close group")]);
                    x.insert(6, ("o", pr.to_string()));
                    x
                }
                _ => h(&[("Space", "checkout"), ("Enter", "go to commit"), ("m", "merge"), ("b", "new branch"), ("d", "delete"), ("=", "compare"), ("-", "close group")]),
            },
            None => vec![],
        },
        Focus::Commits if app.range_log.is_some() => h(&[("↑↓", "extend range"), ("C", "cherry-pick range"), ("R", "revert range"), ("y", "copy SHAs"), ("Esc", "clear")]),
        Focus::Commits if app.status.bisecting => h(&[("G", "good (works)"), ("B", "bad (broken)"), ("x", "menu / exit bisect"), ("↑↓", "select")]),
        Focus::Commits if app.filtering() => h(&[("n/N", "next/prev match"), ("Enter", "files"), ("Esc", "clear filter"), ("/", "new search")]),
        Focus::Commits if app.compare_a.is_some() => h(&[("↑↓", "choose B"), ("4", "files"), ("5", "diff"), ("=", "stop comparing")]),
        Focus::Commits => {
            // the selected commit: Space checks it out (not when it already is HEAD), b branches from it
            let at_head = app.data.commits.get(app.sel).is_some_and(|c| Some(c.id) == app.data.head_id);
            let mut v = h(&[("Enter", "files"), ("Space", "checkout"), ("b", "new branch"), ("/", "search"), ("r", "reword")]);
            if at_head {
                v.retain(|(k, _)| *k != "Space");
            }
            v
        }
        Focus::Files if app.tree.is_some() => h(&[("↑↓", "select"), ("Enter", "open / close folder"), ("t", "back to changed files"), ("B", "blame"), ("H", "file history")]),
        Focus::Files if app.file_on_dir().is_some() => h(&[("↑↓", "select"), ("Enter", "open / close folder"), ("`", "tree / flat"), ("+", "full screen")]),
        Focus::Files => h(&[("Enter", "diff"), ("+", "full screen"), ("B", "blame"), ("I", "commit info")]),
        Focus::Diff if app.tree.is_some() => h(&[("↑↓", "scroll"), ("]/[", "next/prev file"), ("B", "blame"), ("H", "file history"), (if app.zoom == 0 { "Enter" } else { "Esc" }, if app.zoom == 0 { "zoom" } else { "exit zoom" })]),
        Focus::Diff if app.zoom == 2 => h(&[("↑↓", "scroll"), ("Enter", "edit file"), ("]/[", "next/prev file"), ("}/{", "older/newer commit"), ("_", "smaller"), ("Esc", "exit review")]),
        Focus::Diff => {
            h(&[("Enter", if app.zoom == 1 { "full screen" } else { "zoom (review)" }), ("]/[", "next/prev file"), ("Esc", if app.zoom > 0 { "exit review" } else { "back" })])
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
                        let mut x = h(&[("Space", if un { "stage folder" } else { "unstage folder" }), ("c", "commit"), ("Enter", if closed { "open" } else { "collapse" })]);
                        if un {
                            x.push(("d", "discard".into()));
                        }
                        x
                    }
                    _ if app.splitting.is_some() => h(&[("Space", if un { "stage" } else { "unstage" }), ("c", "commit part"), ("Enter", "open diff"), ("M", "finish / abort split")]),
                    _ => {
                        let mut x = h(&[("Space", if un { "stage" } else { "unstage" }), ("c", "commit"), ("a", if un { "stage all" } else { "unstage all" }), ("Enter", "open diff")]);
                        if un {
                            x.push(("d", "discard".into()));
                        }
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
                let mut x = h(&[("Space", if st_ { "unstage line" } else { "stage line" }), ("a", if st_ { "unstage hunk" } else { "stage hunk" }), ("]/[", "next/prev file"), ("v", "select range")]);
                if !st_ {
                    x.push(("d", "discard".into()));
                }
                x.extend(h(&[("Enter", if app.zoom == 2 { "edit file" } else { "zoom" }), ("Esc", if app.vstart.is_some() { "clear range" } else { "back" })]));
                x
            }
        },
    };
    // most used first: the panel's top 3 actions, then fetch / pull / push (everyday, on every
    // panel), the panel's other actions, search from the sidebar, undo / menu, and at the end
    // reset layout (only while something is hidden) + commands / help. A narrow bar drops keys
    // from the end, so the least used go first.
    let at = v.len().min(3);
    v.splice(at..at, h(&[("f", "fetch"), ("p", "pull"), ("P", "push")]));
    if app.focus == Focus::Refs {
        v.push(("/", "search".into()));
    }
    v.extend(h(&[("z", "undo"), ("x", "menu")]));
    if app.layout_changed() {
        v.push(("^l", "reset layout".into()));
    }
    v.extend(h(&[(":", "commands"), ("?", "help")]));
    v
}

/// Arrow keys that only move the selection go without saying: leave them out of the key bar
/// (the ones that do something special — extend a range, choose B, jump between blocks — stay).
fn obvious(k: &str, d: &str) -> bool {
    k == "↑↓" && matches!(d, "select" | "select file" | "scroll" | "line")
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
    let all: Vec<(&str, String)> = hints(app).into_iter().filter(|(k, d)| !obvious(k, d) && seen.insert(*k)).collect();
    // ": commands" / "? help" (the way in when a key is forgotten) and "^l reset layout" (the way
    // back when something got hidden) always stay visible, at the right end
    let essential = |k: &str| matches!(k, "^l" | ":" | "?");
    let tail_w: u16 = all.iter().filter(|(k, _)| essential(k)).map(|(k, d)| (k.width() + d.width() + 3) as u16).sum();
    let mut shown_all = true;
    for (k, d) in all.iter().filter(|(k, _)| !essential(k)) {
        let w = (k.width() + d.width() + 1) as u16;
        if x + w + tail_w > end {
            shown_all = false;
            break;
        }
        key_hit(app, k, Rect { x, y: r.y, width: w, height: 1 });
        x = put(f, x, r.y, w, &[(k, bold(BLUE)), (" ", st(DIM)), (d, st(DIM))]) + 2;
    }
    let _ = shown_all;
    for (k, d) in all.iter().filter(|(k, _)| essential(k)) {
        let w = (k.width() + d.width() + 1) as u16;
        if x + w > end {
            break;
        }
        key_hit(app, k, Rect { x, y: r.y, width: w, height: 1 });
        x = put(f, x, r.y, w, &[(k, bold(BLUE)), (" ", st(DIM)), (d, st(DIM))]) + 2;
    }
}

/// Make a key of the bottom bar clickable (keys that name one real key press only).
fn key_hit(app: &mut App, k: &str, area: Rect) {
    use crossterm::event::{KeyCode, KeyModifiers};
    let none = KeyModifiers::NONE;
    let key = match k {
        "Enter" => Some((KeyCode::Enter, none)),
        "Esc" => Some((KeyCode::Esc, none)),
        "Tab" => Some((KeyCode::Tab, none)),
        "Space" => Some((KeyCode::Char(' '), none)),
        "←" => Some((KeyCode::Left, none)),
        "→" => Some((KeyCode::Right, none)),
        "↑↓" | "←→" => None,
        _ => {
            let mut cs = k.chars();
            match (cs.next(), cs.next(), cs.next()) {
                (Some(c), None, _) => Some((KeyCode::Char(c), none)),
                (Some('^'), Some(c), None) => Some((KeyCode::Char(c), KeyModifiers::CONTROL)),
                _ => None,
            }
        }
    };
    if let Some((code, mods)) = key {
        app.hits.push((area, Hit::Key(code, mods)));
    }
}

// ------------------------------------------------------------------ Refs

pub(crate) fn draw_refs(f: &mut Frame, app: &mut App, area: Rect) {
    let inner = panel(f, app, area, Focus::Refs, "Refs", "");
    let list_h = inner.height as usize;
    if app.focus == Focus::Refs {
        app.page = list_h;
    }
    // keep the selected row in view — unless the mouse wheel scrolled the list away from it
    if app.focus == Focus::Refs && app.side_follow {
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
    // every row: [indent][2-cell slot: arrow or icon][text …][right-aligned info]
    let x0 = inner.x + 1;
    let indent = |depth: u16| x0 + depth * 2;
    let arrow = |closed: bool| if closed { "▸ " } else { "▾ " };
    // a row at depth d hangs under the open remote / folders above it: a faint │ under each of
    // their arrows (depth 1 = right under a section title: no line)
    let guides = |f: &mut Frame, depth: u16, y: u16| {
        for k in 1..depth {
            put(f, indent(k), y, 1, &[("│", st(GUIDE))]);
        }
    };
    // calm by default: only the current branch and the screen being shown stand out (green);
    // section titles share one look, names are plain text, counts are faint
    for (row, i) in (app.side_off..app.side.len()).take(list_h).enumerate() {
        let y = inner.y + row as u16;
        let mut right: Vec<(String, Style)> = Vec::new();
        match app.side[i].clone() {
            SideItem::Parent => {
                let p = app.data.superproject.clone().unwrap_or_default();
                let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                put(f, x0, y, w - 1, &[("‹ ", st(DIM)), (&fit(&name, w.saturating_sub(12) as usize), st(DIM))]);
                right.push(("parent repo".into(), st(FAINT)));
            }
            SideItem::Repo => {
                let name = app.data.workdir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                put(f, x0, y, w - 1, &[(&fit(&name, w.saturating_sub(2) as usize), bold(BRIGHT))]);
            }
            SideItem::Rule => {
                put(f, inner.x, y, w, &[(&"─".repeat(w as usize), st(BORDER))]);
            }
            SideItem::Changes => {
                let n = app.status.change_count();
                let on = app.view == View::Changes;
                put(f, indent(1), y, w - 3, &[("± ", st(if n > 0 { YELLOW } else { DIM })), ("Local Changes", if on { bold(GREEN) } else { st(FG) })]);
                if n > 0 {
                    right.push((n.to_string(), st(YELLOW)));
                }
            }
            SideItem::AllCommits => {
                let on = app.view == View::Log;
                let label = if app.scope_all { "All Commits" } else { "Current Branch" };
                put(f, indent(1), y, w - 3, &[("≡ ", st(FAINT)), (label, if on { bold(GREEN) } else { st(FG) })]);
            }
            SideItem::Header { title, count, closed, .. } => {
                // Fork style: no icon, Title Case; the count only while closed (or "empty")
                put(f, x0, y, w - 1, &[(arrow(closed), st(FAINT)), (title, bold(BRIGHT))]);
                if count == 0 {
                    right.push(("empty".into(), st(FAINT)));
                } else if closed {
                    right.push((count.to_string(), st(DIM)));
                }
            }
            SideItem::Remote { name, count, closed, .. } => {
                // room for "▸ name" before the right-hand text (the name is cut, never overdrawn)
                let room = w.saturating_sub(indent(1) - inner.x + 2 + 1) as usize;
                if count == 0 {
                    // "not fetched" only when it fits next to the whole name
                    if name.width() + 1 + "not fetched".len() <= room {
                        right.push(("not fetched".into(), st(DIM)));
                    }
                } else if closed {
                    right.push((count.to_string(), st(DIM)));
                }
                let hidden = app.hidden_remotes().contains(&name);
                if hidden {
                    right.insert(0, ("hidden".into(), st(FAINT)));
                }
                let rw = right.iter().map(|(t, _)| t.width() + 1).sum::<usize>();
                // ● = the remote P pushes to (only marked when there is a choice)
                let def = app.remotes.len() > 1 && app.default_remote().as_deref() == Some(name.as_str());
                let dot = if def { "● " } else { "" };
                put(
                    f,
                    indent(1),
                    y,
                    w.saturating_sub(indent(1) - inner.x),
                    &[(arrow(closed), st(FAINT)), (dot, st(GREEN)), (&fit(&name, room.saturating_sub(rw + dot.width())), if hidden { st(FAINT) } else { bold(BRIGHT) })],
                );
            }
            SideItem::Folder { label, depth, closed, key } => {
                // how many branches are inside (shown while it's closed)
                let n = if closed {
                    // key = "dir:sec:branches:feature" / "dir:sec:remotes:origin/feature"
                    let p = key.strip_prefix("dir:sec:").and_then(|r| r.split_once(':')).map(|(_, p)| format!("{p}/")).unwrap_or_default();
                    app.data.refs.iter().filter(|r| r.kind != RefKind::Tag && r.name.starts_with(&p)).count()
                } else {
                    0
                };
                guides(f, depth, y);
                put(f, indent(depth), y, w.saturating_sub(indent(depth) - inner.x), &[(arrow(closed), st(DIM)), (&label, st(TITLE))]);
                if n > 0 {
                    right.push((n.to_string(), st(DIM)));
                }
            }
            SideItem::Stash(si) => {
                if let Some(stx) = app.stashes.get(si) {
                    let lab = format!("{{{si}}} ");
                    let when = rel_time(stx.time);
                    let avail = w.saturating_sub(indent(1) - inner.x + 2 + when.width() as u16 + 1) as usize;
                    put(f, indent(1), y, w, &[(&lab, st(MAGENTA)), (&fit(&stx.msg, avail.saturating_sub(lab.width())), st(FG))]);
                    right.push((when, st(FAINT)));
                }
            }
            SideItem::Worktree(wi) => {
                if let Some(wt) = app.worktrees.get(wi) {
                    let name = wt.path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    let br = wt.branch.clone().unwrap_or_else(|| "detached".into());
                    put(f, indent(1), y, w, &[(if wt.current { "● " } else { "  " }, bold(GREEN)), (&name, st(FG))]);
                    right.push((fit(br.rsplit('/').next().unwrap_or(&br), 12).trim_end().to_string(), st(DIM)));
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
                    put(f, indent(1), y, w, &[("  ", Style::default()), (&name, st(FG))]);
                    right.push((r, st(c)));
                }
            }
            SideItem::Ref { idx, depth, label } => {
                let r = &app.data.refs[idx];
                let head = r.kind == RefKind::Local && app.data.head_branch.as_deref() == Some(&r.name);
                if r.kind == RefKind::Local {
                    if let Some((a, b)) = app.data.ahead_behind(&r.name) {
                        if a > 0 {
                            right.push((format!("↑{a}"), st(GREEN)));
                        }
                        if b > 0 {
                            right.push((format!("↓{b}"), st(YELLOW)));
                        }
                    } else if let Some(&n) = app.data.unpushed.get(&r.name) {
                        // never pushed: "new", and how many of its commits no remote has yet
                        right.push(("new".into(), st(GREEN))); // same colour as the ↑ count
                        if n > 0 {
                            right.push((format!("↑{n}"), st(GREEN)));
                        }
                    }
                    if let (Some(pr), Some(fg)) = (app.prs.get(&r.name), &app.forge) {
                        let (mark, c) = match pr.ci {
                            "ok" => ("✓", GREEN),
                            "fail" => ("✗", RED),
                            "run" => ("…", YELLOW),
                            _ => ("", CYAN),
                        };
                        let c = if pr.draft { FAINT } else { c }; // a draft PR stays faint
                        right.push((format!("{}{}{mark}", fg.num(), pr.number), st(c)));
                    }
                    if app.worktrees.iter().any(|w| !w.current && w.branch.as_deref() == Some(r.name.as_str())) {
                        right.push(("⌂".into(), st(CYAN)));
                    }
                }
                let (icon, icon_style, name_style) = match r.kind {
                    RefKind::Local if head => ("● ", bold(GREEN), bold(GREEN)),
                    RefKind::Local => ("  ", st(FG), st(FG)),
                    RefKind::Remote => ("  ", st(FG), st(DIM)),
                    RefKind::Tag => ("  ", st(FG), st(TITLE)),
                };
                let x = indent(depth);
                guides(f, depth, y);
                let rw: u16 = right.iter().map(|(t, _)| t.width() as u16 + 1).sum();
                let avail = w.saturating_sub(x - inner.x + 2 + rw + 1) as usize;
                put(f, x, y, w.saturating_sub(x - inner.x), &[(icon, icon_style), (&fit(&label, avail), name_style)]);
            }
        }
        if !right.is_empty() {
            let segs: Vec<(String, Style)> = right.iter().enumerate().flat_map(|(k, (t, s))| if k == 0 { vec![(t.clone(), *s)] } else { vec![(" ".into(), Style::default()), (t.clone(), *s)] }).collect();
            let rw: u16 = segs.iter().map(|(t, _)| t.width() as u16).sum();
            let b: Vec<(&str, Style)> = segs.iter().map(|(t, s)| (t.as_str(), *s)).collect();
            put(f, inner.right().saturating_sub(rw + 1), y, rw, &b);
        }
        if i == app.side_sel {
            f.buffer_mut().set_style(Rect { x: inner.x, y, width: w, height: 1 }, sel_bg(focused));
        }
        app.hits.push((Rect { x: inner.x, y, width: w, height: 1 }, Hit::Side(i)));
    }
    // sticky header: scrolled deep into a long group (hundreds of tags), its title row is out of
    // view — pin it on the first row, with a − at the end; a click on it closes the group (for
    // mouse users; the key is `-`)
    let first = app.side_off;
    if list_h > 1
        && let Some(h) = (0..=first.min(app.side.len().saturating_sub(1))).rev().find(|&j| matches!(app.side[j], SideItem::Header { .. }))
        && h < first
        && let SideItem::Header { title, closed: false, .. } = app.side[h].clone()
    {
        let y = inner.y;
        f.buffer_mut().set_style(Rect { x: inner.x, y, width: w, height: 1 }, Style::default().bg(BAR_BG));
        put(f, inner.x, y, w, &[(&" ".repeat(w as usize), Style::default().bg(BAR_BG))]);
        put(f, x0, y, w - 1, &[("▾ ", st(FAINT).bg(BAR_BG)), (title, bold(BRIGHT).bg(BAR_BG))]);
        put(f, inner.right().saturating_sub(2), y, 1, &[("−", bold(BRIGHT).bg(BAR_BG))]);
        app.hits.push((Rect { x: inner.x, y, width: w, height: 1 }, Hit::Side(h)));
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

/// "Commits · All branches", and the remotes the graph leaves out.
fn commits_title(app: &App) -> String {
    if !app.scope_all {
        return "Commits · Current branch".into();
    }
    match app.hidden_remotes().as_slice() {
        [] => "Commits · All branches".into(),
        [one] => format!("Commits · All branches · {one} hidden"),
        many => format!("Commits · All branches · {} remotes hidden", many.len()),
    }
}

pub(crate) fn draw_commits(f: &mut Frame, app: &mut App, area: Rect) {
    let n = app.data.commits.len();
    // "1/3000+" while older pages are not loaded yet
    let footer = if n == 0 { String::new() } else { format!("{}/{}{}", app.sel + 1, n, if app.data.truncated { "+" } else { "" }) };
    let title = commits_title(app);
    let inner = panel(f, app, area, Focus::Commits, &title, &footer);
    if n == 0 {
        put(f, inner.x + 2, inner.y, inner.width.saturating_sub(2), &[(if app.data.loading { "Loading…" } else { "No commits yet" }, st(DIM))]);
        return;
    }
    let bar = commit_bar(app, !app.search_in_header);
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
    // the branch / tag picked in the sidebar: its row is lit as if the graph had the focus
    let picked: Option<String> = match (app.focus, app.side.get(app.side_sel)) {
        (Focus::Refs, Some(SideItem::Ref { idx, .. })) => app.data.refs.get(*idx).filter(|r| app.data.commits.get(app.sel).is_some_and(|c| c.id == r.target)).map(|r| r.name.clone()),
        _ => None,
    };
    let lit = focused || picked.is_some();
    let hidden = app.hidden_remotes();
    let lanes = app.rows[off..end].iter().map(|r| r.width()).max().unwrap_or(1).min(64);
    let gw = graph::cells_for_lanes(lanes).min(inner.width / 2);

    // ---- graph (image) ----
    let key = GraphKey { off, rows: end - off, sel: (app.sel >= off && app.sel < end).then(|| app.sel - off), cells_w: gw, focused: lit, loaded: end };
    if !app.text_graph && app.graph_cache.as_ref().map(|(k, _)| *k) != Some(key) {
        let fs = app.picker.font_size();
        let head = app.data.head_id.and_then(|h| app.data.index.get(&h).copied()).filter(|&i| i >= off && i < end).map(|i| i - off);
        // 2× for the iTerm2 protocol (sharp on Retina), see termimg
        let scale = crate::termimg::graph_scale(app.picker.protocol_type(), app.picker.tmux_detected());
        let img = graph::render(
            &app.rows[off..end],
            gw,
            &RenderOpts {
                cell_w: fs.width as f32 * scale,
                cell_h: fs.height as f32 * scale,
                selected: key.sel,
                selected_rgb: if lit { SEL } else { SEL_DIM },
                head,
            },
        );
        let size = Size::new(gw, (end - off) as u16);
        let proto = if scale > 1.0 {
            crate::termimg::iterm2_in_cells(&DynamicImage::ImageRgba8(img), size).map(|data| Protocol::ITerm2(Iterm2 { data, size, is_tmux: false }))
        } else {
            app.picker.new_protocol(DynamicImage::ImageRgba8(img), size, Resize::Fit(None)).ok()
        };
        app.graph_cache = proto.map(|p| (key, p));
    }
    let r = Rect { x: inner.x, y: inner.y, width: gw, height: (end - off) as u16 };
    if app.text_graph {
        let head = app.data.head_id.and_then(|h| app.data.index.get(&h).copied());
        let buf = f.buffer_mut();
        for (i, row) in app.rows.iter().enumerate().take(end).skip(off) {
            let y = inner.y + (i - off) as u16;
            for (k, cell) in graph::text_row(row, gw, head == Some(i)).into_iter().enumerate() {
                if let Some(c) = cell {
                    buf[(inner.x + k as u16, y)].set_char(c.ch).set_fg(Color::Rgb(c.rgb.0, c.rgb.1, c.rgb.2));
                }
            }
        }
    } else {
        app.graph_rect = Some(r);
    }
    if !app.text_graph
        && !overlay_open(app)
        && let Some((_, p)) = &app.graph_cache
    {
        f.render_widget(Image::new(p), r);
    }

    // ---- text ----
    // Fork-style columns on the right: Author │ hash │ date (only the hash when narrow)
    const AUTHOR_W: usize = 14;
    const DATE_W: usize = 18;
    let meta = inner.width >= 100;
    let right_w: u16 = if meta { (1 + 2 + AUTHOR_W + 2 + 7 + 2 + DATE_W + 1) as u16 } else { 8 };
    let filtering = app.filtering();
    for i in off..end {
        let y = inner.y + (i - off) as u16;
        let c = &app.data.commits[i];
        let dim = filtering && !app.is_match(i);
        let tx = inner.x + gw + 1;
        let avail = inner.width.saturating_sub(gw + 1 + right_w);
        let in_range = app.range_log.is_some_and(|a| (a.min(app.sel)..=a.max(app.sel)).contains(&i));
        // the image paints the selection in its own column; text cells need it here
        let hx = if app.text_graph { 0 } else { gw };
        if i == app.sel {
            f.buffer_mut().set_style(Rect { x: inner.x + hx, y, width: inner.width - hx, height: 1 }, sel_bg(lit));
        } else if in_range {
            f.buffer_mut().set_style(Rect { x: inner.x + hx, y, width: inner.width - hx, height: 1 }, sel_bg(false));
        }
        let mut segs: Vec<(String, Style)> = Vec::new();
        if app.compare_a == Some(i) {
            segs.push((" A ".into(), bold(INK).bg(MAGENTA)));
            segs.push((" ".into(), Style::default()));
        } else if app.compare_a.is_some() && i == app.sel {
            segs.push((" B ".into(), bold(INK).bg(MAGENTA)));
            segs.push((" ".into(), Style::default()));
        }
        if app.data.head_branch.is_none() && app.data.head_id == Some(c.id) {
            segs.push((" HEAD ".into(), bold(INK).bg(RED)));
            segs.push((" ".into(), Style::default()));
        }
        // labels are coloured text in [ ], no background: a filled cell always touches the
        // labels of the rows above / below, which reads as one blurred block. Fork's colours:
        // branches orange (the current one with ●), remote-only branches a faded orange, tags
        // lavender; a remote that a local branch here tracks is not shown again — its name is
        // added faint inside the branch's label instead (no remote name = not pushed).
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
            let (text, style) = match r.kind {
                RefKind::Local if is_head => (format!("● {}", r.name), bold(BRANCH)),
                RefKind::Local => (r.name.clone(), bold(BRANCH)),
                RefKind::Remote if tracked.contains(&r.name) || app.data.in_remote(r, &hidden) => continue,
                RefKind::Remote => (r.name.clone(), st(BRANCH_DIM)),
                RefKind::Tag => (r.name.clone(), bold(TAG)),
            };
            // [ ] in the label's colour frame it, so it never reads as part of the subject
            let fg = style.fg.unwrap_or(FG);
            // pushed and in step with its remote branch (which is then not shown on its own):
            // the remote's name, faint, inside the same label — `[develop · origin]`
            let folded = app
                .data
                .upstreams
                .get(&r.name)
                .filter(|u| r.kind == RefKind::Local && app.data.refs_at(&c.id).any(|o| o.kind == RefKind::Remote && o.name == u.short));
            // labels are coloured text, never filled (the row of the ref picked in the sidebar is lit)
            let (frame, faint) = (st(fg), st(BRANCH_DIM));
            segs.push(("[".into(), frame));
            segs.push((text, style));
            if let Some(u) = folded {
                let remote = u.short.split_once('/').map_or(u.short.as_str(), |(rm, _)| rm);
                segs.push((format!(" · {remote}"), faint));
            }
            segs.push(("]".into(), frame));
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
        let (ca, cd, cs) = if dim { (FAINT, FAINT, FAINT) } else { (TITLE, DIM, FAINT) };
        if meta {
            // author · hash · date; a small dot in the author's own colour stands in for
            // Fork's avatar, the name itself stays plain
            let dot = if dim { st(FAINT) } else { st(tint(author_rgb(&c.author), 0.9)) };
            let a = format!("{}  ", fit(&c.author, AUTHOR_W));
            let h = format!("{:<7}  ", c.short);
            let d = fit(&when(c.time), DATE_W);
            let ast = if i == app.sel { bold(BRIGHT) } else { st(ca) };
            put(f, mx, y, right_w, &[(" ", Style::default()), ("• ", dot), (&a, ast), (&h, st(cs)), (&d, st(cd))]);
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
        if app.history.is_none() && app.compare_a.is_none() && !app.search_in_header {
            app.hits.push((Rect { x: inner.x, y, width: inner.width, height: 1 }, Hit::SearchBox));
        }
    }
}

/// Status line at the bottom of the Commits panel (search input / filter / compare).
pub(crate) fn commit_bar(app: &App, show_search: bool) -> Option<Vec<(String, Style)>> {
    if let Some(s) = app.search.as_ref().filter(|_| show_search) {
        let mode = if s.mode == SearchMode::Text { "[message] " } else { "[code content -S] " };
        if s.typing {
            let mut v = vec![("/ ".into(), bold(YELLOW)), (mode.into(), st(MAGENTA)), (s.q.clone(), st(FG)), ("█".into(), st(FG))];
            if s.mode == SearchMode::Text && !s.q.is_empty() {
                // live: the list is already filtered while typing
                let n = app.match_count();
                v.push((format!("  {n} result{}", if n == 1 { "" } else { "s" }), st(DIM)));
            }
            return Some(v);
        }
        if !s.q.is_empty() {
            let n = app.match_count();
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
    // narrow terminal (no field in the top bar): the empty search box lives here
    show_search.then(|| vec![("/ ".into(), st(DIM)), ("Search commits — message, author, SHA".into(), st(FAINT))])
}

// ------------------------------------------------------------------ Files

pub(crate) fn file_status_color(s: char) -> Color {
    match s {
        'A' => ADD_FG,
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
            put(f, inner.x, y, w, &[(" A ", bold(INK).bg(MAGENTA)), (&format!(" {} ", a.short), st(YELLOW)), (&a.summary, st(FG))]);
        }
        y += 1;
        if y < hb {
            put(f, inner.x, y, w, &[(" B ", bold(INK).bg(MAGENTA)), (&format!(" {} ", c.short), st(YELLOW)), (&c.summary, st(FG))]);
        }
        y += 1;
        if y < hb {
            put(f, inner.x + 1, y, w - 1, &[("older → newer · if they diverged: B since the fork", st(FAINT))]);
        }
        y += 1;
    } else {
        // short and to the point: title (up to 2 rows), who / when, 2 rows of the message.
        // Everything else is one click (or I) away, in the commit info window.
        let top = y;
        let tw = (w as usize).saturating_sub(c.short.len() + 3).max(8);
        let mut title = wrap(&c.summary, tw);
        if title.len() > 2 {
            title.truncate(2);
            title[1] = fit(&format!("{}…", title[1]), tw);
        }
        for (k, t) in title.iter().enumerate() {
            if y < hb {
                let sha = if k == 0 { format!(" {} ", c.short) } else { " ".repeat(c.short.len() + 2) };
                put(f, inner.x, y, w, &[(&sha, bold(YELLOW)), (t, bold(FG))]);
            }
            y += 1;
        }
        if y < hb {
            let merge = if c.parents.len() > 1 { " · merge" } else { "" };
            put(f, inner.x, y, w, &[(&format!(" {}", c.author), st(CYAN)), (&format!(" · {}{merge}", full_date(c.time, c.tz)), st(DIM))]);
        }
        y += 1;
        let body = app.commit_body(&c);
        let mut rows: Vec<String> = Vec::new();
        for l in body.lines().filter(|l| !l.trim().is_empty()) {
            rows.extend(wrap(l, w.saturating_sub(2) as usize));
        }
        let room = if hb.saturating_sub(y) > 8 { 2 } else { 1 };
        for r in rows.iter().take(room) {
            if y < hb {
                put(f, inner.x + 1, y, w - 1, &[(r, st(DIM))]);
            }
            y += 1;
        }
        if rows.len() > room && y < hb {
            put(f, inner.x + 1, y, w - 1, &[("… more", st(FAINT))]);
            y += 1;
        }
        app.hits.push((Rect { x: inner.x, y: top, width: w, height: y.min(hb) - top }, Hit::CommitInfo));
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
    // folders like the Changes view (` switches tree / flat)
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let rows = crate::filetree::path_rows(&paths, &app.log_closed, app.ch_tree);
    let file_row_of = |i: usize| rows.iter().position(|r| matches!(r, crate::filetree::PRow::File { idx, .. } if *idx == i));
    if app.file_sel_seen == usize::MAX {
        // new commit: first file row (or the file someone asked for)
        let first = rows.iter().position(|r| matches!(r, crate::filetree::PRow::File { .. })).unwrap_or(0);
        app.file_row = if app.file_sel != 0 { file_row_of(app.file_sel).unwrap_or(first) } else { first };
        if let Some(crate::filetree::PRow::File { idx, .. }) = rows.get(app.file_row) {
            app.file_sel = *idx;
        }
        app.file_sel_seen = app.file_sel;
    } else if app.file_sel != app.file_sel_seen {
        // changed elsewhere (history, ] [, review): follow it
        if let Some(r) = file_row_of(app.file_sel) {
            app.file_row = r;
        }
        app.file_sel_seen = app.file_sel;
    }
    app.file_row = app.file_row.min(rows.len() - 1);
    if app.focus == Focus::Files || app.zoom == 1 {
        if app.file_row < app.file_off {
            app.file_off = app.file_row;
        }
        if ih > 0 && app.file_row >= app.file_off + ih {
            app.file_off = app.file_row + 1 - ih;
        }
    }
    app.file_off = app.file_off.min(rows.len().saturating_sub(ih.max(1)));
    let focused = app.focus == Focus::Files;
    for (row, ri) in (app.file_off..rows.len()).take(ih).enumerate() {
        let yy = list.y + row as u16;
        let (i, depth) = match &rows[ri] {
            crate::filetree::PRow::Dir { label, depth, closed, files: fs, .. } => {
                let (ad, dd): (usize, usize) = fs.iter().fold((0, 0), |(a, d), &k| (a + files[k].adds, d + files[k].dels));
                let x = list.x + 3 + *depth as u16 * 2;
                let _ = (ad, dd);
                let c = if *closed { format!("{} files", fs.len()) } else { String::new() };
                let room = (w as usize).saturating_sub((x - list.x) as usize + 3 + c.width() + 2);
                let shown = fit(&format!("{label}/"), room).trim_end().to_string();
                put(f, x, yy, w.saturating_sub(x - list.x), &[(if *closed { "▸ " } else { "▾ " }, st(DIM)), (&shown, bold(BLUE))]);
                if !c.is_empty() {
                    put(f, list.right().saturating_sub(c.width() as u16 + 1), yy, c.width() as u16, &[(&c, st(FAINT))]);
                }
                if ri == app.file_row {
                    f.buffer_mut().set_style(Rect { x: list.x, y: yy, width: w, height: 1 }, sel_bg(focused));
                }
                app.hits.push((Rect { x: list.x, y: yy, width: w, height: 1 }, Hit::File(ri)));
                continue;
            }
            crate::filetree::PRow::File { idx, depth, .. } => (*idx, *depth),
        };
        let fd = &files[i];
        let tree_x = if app.ch_tree { 2 + depth as u16 * 2 } else { 0 };
        let (a, d) = counts_of(fd);
        let cw = (a.width() + d.width()) as u16;
        let status = fd.status.to_string();
        let (dir, name) = match fd.path.rfind('/') {
            Some(p) => (&fd.path[..=p], &fd.path[p + 1..]),
            None => ("", fd.path.as_str()),
        };
        let name_style = match fd.status {
            'A' => st(ADD_FG),
            'D' => st(RED).add_modifier(Modifier::CROSSED_OUT),
            'R' => st(MAGENTA),
            _ => st(FG),
        };
        // long paths: shorten the folder part first, keep the file name readable
        let avail = (w as usize).saturating_sub(cw as usize + 5 + tree_x as usize);
        let (dir_s, name_s) = if app.ch_tree { (String::new(), fit_path("", name, avail).1) } else { fit_path(dir, name, avail) };
        put(f, list.x + 1, yy, 1, &[(&status, bold(file_status_color(fd.status)))]);
        put(f, list.x + 3 + tree_x, yy, w.saturating_sub(cw + 3 + tree_x), &[(&dir_s, st(DIM)), (&name_s, name_style)]);
        if cw > 0 {
            put(f, list.right() - cw - 1, yy, cw, &[(&a, st(if fd.binary { CYAN } else { ADD_FG })), (&d, st(RED))]);
        }
        if ri == app.file_row {
            f.buffer_mut().set_style(Rect { x: list.x, y: yy, width: w, height: 1 }, sel_bg(focused));
        }
        app.hits.push((Rect { x: list.x, y: yy, width: w, height: 1 }, Hit::File(ri)));
    }
    app.file_rows = rows;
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn put_code(f: &mut Frame, x: u16, y: u16, w: u16, l: &Line, partner: Option<&str>, hl: Option<&HLine>, skip: usize) {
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
    // display columns already drawn on earlier (wrapped) rows
    let mut col = 0usize;
    for (c, t) in runs {
        let fg = if c == Color::Reset { FG } else { c };
        for ch in t.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if col < skip {
                col += cw;
                ci += 1;
                continue;
            }
            col += cw;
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
pub(crate) fn draw_line(f: &mut Frame, x: u16, y: u16, w: u16, l: &Line, partner: Option<&str>, both_numbers: bool, hl: &Hl, part: usize) {
    let (sign, sign_style, bg) = match l.kind {
        LineKind::Add => ("+", bold(ADD_FG), Some(ADD_BG)),
        LineKind::Del => ("-", bold(RED), Some(DEL_BG)),
        LineKind::Context => (" ", st(DIM), None),
    };
    if let Some(bg) = bg {
        f.buffer_mut().set_style(Rect { x, y, width: w, height: 1 }, Style::default().bg(bg));
    }
    let gutter = line_gutter(both_numbers);
    let nums = if part > 0 {
        " ".repeat(gutter - 2)
    } else if both_numbers {
        format!("{}{} ", l.old.map(|n| format!("{n:>4}")).unwrap_or_else(|| "    ".into()), l.new.map(|n| format!(" {n:>4}")).unwrap_or_else(|| "     ".into()))
    } else {
        format!("{} ", l.new.or(l.old).map(|n| format!("{n:>4}")).unwrap_or_else(|| "    ".into()))
    };
    // continuation rows of a wrapped line get a faint arrow instead of the +/- sign
    let (sign, sign_style) = if part > 0 { ("↪", st(FAINT)) } else { (sign, sign_style) };
    let nx = put(f, x, y, w, &[(&nums, st(FAINT)), (sign, sign_style), (" ", Style::default())]);
    let h = hl.as_ref().and_then(|(b, i)| b.get(*i));
    let code_w = (w as usize).saturating_sub(gutter).max(1);
    note_code(x, y, w, nx, l.text.width().saturating_sub(part * code_w), part > 0);
    put_code(f, nx, y, w.saturating_sub(nx - x), l, partner, h, part * code_w);
    let last = part + 1 >= text_parts(&l.text, code_w);
    if l.no_eol && last {
        let used = l.text.width() - (part * code_w).min(l.text.width());
        let tx = nx + used as u16 + 1;
        if tx + 4 < x + w {
            put(f, tx, y, x + w - tx, &[("⊘ no newline at end of file", st(FAINT))]);
        }
    }
}

/// Remember where the code of this screen row is, so a mouse selection copies only code.
fn note_code(x: u16, y: u16, w: u16, code_x: u16, left: usize, cont: bool) {
    let end = (code_x as usize + left).min((x + w) as usize) as u16;
    crate::select::note_row(crate::select::CodeRow { y, pane: (x, w), code: (code_x, end), cont });
}

/// Width of the line-number + sign columns of a diff line.
pub(crate) fn line_gutter(both_numbers: bool) -> usize {
    if both_numbers { 12 } else { 7 }
}

/// How many screen rows a text needs at this width.
pub(crate) fn text_parts(t: &str, w: usize) -> usize {
    t.width().div_ceil(w.max(1)).max(1)
}

/// The two columns of the split view: (left x offset, left width), (right x offset, right width).
fn split_cols(w: u16) -> ((u16, u16), (u16, u16)) {
    let half = w.saturating_sub(1) / 2;
    ((0, half), (half + 1, w.saturating_sub(half + 1)))
}

/// Screen rows of a diff row when long lines wrap (notes never wrap). In the split view each
/// side wraps in its own column and the row is as tall as the taller side.
pub(crate) fn row_parts(row: &DRow, w: u16, wrap: bool) -> usize {
    if !wrap {
        return 1;
    }
    match row {
        DRow::Uni(l, _, _) => text_parts(&l.text, (w as usize).saturating_sub(line_gutter(true))),
        DRow::Text(_, t, _) => text_parts(t, (w as usize).saturating_sub(7)),
        DRow::Split(a, b) => {
            let ((_, lw), (_, rw)) = split_cols(w);
            let side = |s: &Option<(&Line, Option<&str>, Hl)>, sw: u16| {
                s.as_ref().map_or(1, |(l, _, _)| text_parts(&l.text, (sw as usize).saturating_sub(line_gutter(false))))
            };
            side(a, lw).max(side(b, rw))
        }
        _ => 1,
    }
}

/// Every screen row: (diff row, part of it).
pub(crate) fn visual_rows(rows: &[DRow], w: u16, wrap: bool) -> Vec<(usize, usize)> {
    let mut v = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        for p in 0..row_parts(r, w, wrap) {
            v.push((i, p));
        }
    }
    v
}


pub(crate) fn draw_drow_part(f: &mut Frame, x: u16, y: u16, w: u16, row: &DRow, part: usize) {
    match row {
        DRow::Sep => {
            put(f, x, y, w, &[(&"┄".repeat(w as usize), st(BORDER))]);
        }
        DRow::FileHead(fd, i, n) => {
            f.buffer_mut().set_style(Rect { x, y, width: w, height: 1 }, Style::default().bg(INPUT_BG));
            let tag = format!("file {}/{}", i + 1, n);
            let (a, d) = counts_of(fd);
            put(f, x, y, w.saturating_sub(tag.width() as u16 + 2), &[(&format!(" {} ", fd.status), bold(file_status_color(fd.status))), (&fd.path, bold(FG)), ("   ", Style::default()), (&a, st(ADD_FG)), (&d, st(RED))]);
            put(f, x + w - tag.width() as u16 - 1, y, tag.width() as u16, &[(&tag, st(FAINT))]);
        }
        DRow::Note(t, c) => {
            put(f, x + 1, y, w.saturating_sub(1), &[(t, st(*c))]);
        }
        DRow::Uni(l, p, h) => draw_line(f, x, y, w, l, *p, true, h, part),
        DRow::Split(a, b) => {
            let ((lx, lw), (rx, rw)) = split_cols(w);
            for (side, xx, ww) in [(a, x + lx, lw), (b, x + rx, rw)] {
                let fill = |f: &mut Frame, bg: Color| f.buffer_mut().set_style(Rect { x: xx, y, width: ww, height: 1 }, Style::default().bg(bg));
                match side {
                    // this side already ended on an earlier screen row: keep its colour, no text
                    Some((l, _, _)) if part >= text_parts(&l.text, (ww as usize).saturating_sub(line_gutter(false))) => match l.kind {
                        LineKind::Add => fill(f, ADD_BG),
                        LineKind::Del => fill(f, DEL_BG),
                        LineKind::Context => {}
                    },
                    Some((l, p, h)) => draw_line(f, xx, y, ww, l, *p, false, h, part),
                    None => fill(f, VOID),
                }
            }
            put(f, x + lx + lw, y, 1, &[("│", st(BORDER))]);
        }
        DRow::Text(n, t, h) => {
            let gut = if part == 0 { format!("{n:>5}  ") } else { "    ↪  ".to_string() };
            let nx = put(f, x, y, w, &[(&gut, st(FAINT))]);
            let code_w = (w as usize).saturating_sub(7).max(1);
            let skip = part * code_w;
            note_code(x, y, w, nx, t.width().saturating_sub(skip), part > 0);
            // reuse the code painter: a context line with this text
            let line = Line { kind: LineKind::Context, text: t.to_string(), raw: String::new(), no_eol: false, old: None, new: None };
            let hl = h.as_ref().and_then(|(b, i)| b.get(*i));
            put_code(f, nx, y, w.saturating_sub(nx - x), &line, None, hl, skip);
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
                let path = app.tree.as_ref().and_then(|t| t.content.as_ref().map(|c| c.0.clone())).unwrap_or_default();
                let texts: Vec<&str> = lines.iter().map(String::as_str).collect();
                let block = app.hl.block(&path, &texts);
                let rows: Vec<DRow> = lines.iter().enumerate().map(|(i, l)| DRow::Text(i as u32 + 1, l, block.as_ref().map(|b| (b.clone(), i)))).collect();
                let vr = visual_rows(&rows, inner.width, app.wrap);
                app.diff_off = app.diff_off.min(vr.len().saturating_sub(ih));
                for (k, &(ri, part)) in vr.iter().skip(app.diff_off).take(ih).enumerate() {
                    draw_drow_part(f, inner.x, inner.y + k as u16, inner.width, &rows[ri], part);
                }
            }
        }
        return;
    }
    let diff = app.selected_diff();
    // a folder selected in Files: what changed inside it
    if let Some(crate::filetree::PRow::Dir { path, files: fs, .. }) = app.file_on_dir().cloned()
        && let Some(Ok(all)) = diff.as_deref()
    {
        let inner = panel(f, app, area, Focus::Diff, &format!("Folder · {path}/"), &format!("{} files", fs.len()));
        let (ad, dd) = fs.iter().fold((0, 0), |(a, d), &k| (a + all[k].adds, d + all[k].dels));
        put(f, inner.x + 1, inner.y, inner.width.saturating_sub(1), &[(&format!("{} files changed  ", fs.len()), st(FG)), (&format!("+{ad}"), st(ADD_FG)), ("  ", Style::default()), (&format!("-{dd}"), st(RED))]);
        for (r, &k) in fs.iter().enumerate().take(inner.height.saturating_sub(2) as usize) {
            let fd = &all[k];
            let (a, d) = counts_of(fd);
            let rel = fd.path.strip_prefix(&format!("{path}/")).unwrap_or(&fd.path);
            put(f, inner.x + 1, inner.y + 2 + r as u16, inner.width.saturating_sub(2), &[(&format!("{} ", fd.status), bold(file_status_color(fd.status))), (rel, st(FG)), ("  ", Style::default()), (&a, st(ADD_FG)), (&d, st(RED))]);
        }
        return;
    }
    let file = match diff.as_deref() {
        Some(Ok(v)) => v.get(app.file_sel),
        _ => None,
    };
    let title = file.map(|fd| format!("Diff · {}", fd.path)).unwrap_or_else(|| "Diff".into());
    // a changed picture: Before | After instead of "binary file"
    let pictures = file.filter(|fd| fd.binary && crate::imgdiff::is_image(&fd.path)).and_then(|fd| app.commit_pictures(fd));
    let footer = if pictures.is_some() {
        "picture".to_string()
    } else if file.is_some() {
        format!("{}{}", if app.split { "split" } else { "unified" }, if app.ignore_ws { " · ignoring whitespace" } else { "" })
    } else {
        String::new()
    };
    let inner = panel(f, app, area, Focus::Diff, &title, &footer);
    if let Some((old, new)) = pictures {
        return crate::ui2::draw_pictures(f, app, inner, old, new);
    }
    let Some(fd) = file else { return };
    let mut rows = Vec::new();
    file_rows(fd, app.split, &mut app.hl, &mut rows);
    let ih = inner.height as usize;
    if app.focus == Focus::Diff {
        app.page = ih;
    }
    let vr = visual_rows(&rows, inner.width, app.wrap);
    app.diff_off = app.diff_off.min(vr.len().saturating_sub(ih));
    for (k, &(ri, part)) in vr.iter().skip(app.diff_off).take(ih).enumerate() {
        draw_drow_part(f, inner.x, inner.y + k as u16, inner.width, &rows[ri], part);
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
    let body = c.as_ref().map(|c| app.commit_body(c)).unwrap_or_default();
    if !comparing_here && !body.trim().is_empty() {
        for l in body.lines() {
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
    // long lines wrap: work in screen rows from here on
    let vr = visual_rows(&rows, area.width.saturating_sub(2), app.wrap);
    let heads: Vec<usize> = heads.iter().map(|&h| vr.iter().position(|&(r, _)| r == h).unwrap_or(0)).collect();
    // the last file may start near the end: let it scroll to the top anyway
    let max_off = vr.len().saturating_sub(ih).max(heads.last().copied().unwrap_or(0));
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
            put(f, inner.x, inner.y, inner.width, &[(" A ", bold(INK).bg(MAGENTA)), (&format!(" {ash} "), st(YELLOW)), (&asum, st(FG)), ("   →   ", st(DIM)), (" B ", bold(INK).bg(MAGENTA)), (&format!(" {} ", c.short), st(YELLOW)), (&c.summary, st(FG))]);
        } else {
            put(f, inner.x, inner.y, inner.width, &[(&format!(" {} ", c.short), bold(YELLOW)), (&c.summary, bold(FG)), (&format!("   {} · {}", c.author, full_date(c.time, c.tz)), st(DIM))]);
        }
    }
    if diff.is_none() {
        put(f, inner.x + 1, inner.y + 1, inner.width - 1, &[("…", st(FAINT))]);
    }
    for (k, &(ri, part)) in vr.iter().skip(app.rev_off).take(ih).enumerate() {
        draw_drow_part(f, inner.x, inner.y + 1 + k as u16, inner.width, &rows[ri], part);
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
    fn paths_keep_the_file_name() {
        assert_eq!(fit_path("a/b/", "c.txt", 20), ("a/b/".into(), "c.txt".into()));
        assert_eq!(fit_path("Practice/TuVung/audio/", "en-ava-accountant.mp3", 30), ("…/audio/".into(), "en-ava-accountant.mp3".into()));
        let (d, n) = fit_path("x/", "en-ava-accountant.mp3", 12);
        assert!(d.is_empty() && n.ends_with(".mp3") && n.contains('…'), "{n}");
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_000), (2024, 10, 4));
    }
}
