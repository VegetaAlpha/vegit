//! `--snapshot WxH --html FILE`: write the frame as an HTML page (colours kept) plus the graph
//! as a PNG next to it — for README screenshots (open in a browser, capture with headless Chrome).

use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use crate::app::{App, Focus};
use crate::graph::{self, RenderOpts};
use crate::ui;

/// CSS pixels per cell; the graph PNG is drawn at 2× for sharp text on retina captures.
const CW: f32 = 9.0;
const CH: f32 = 19.0;
const BG: &str = "#1b1d22";

fn rgb(c: Color, default: &str) -> String {
    let named = |i: u8| -> &'static str {
        [
            "#1b1d22", "#e06c75", "#7ec699", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#aeb3bd", "#5f6673", "#e06c75", "#7ec699",
            "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#f2f4f8",
        ][i as usize]
    };
    match c {
        Color::Reset => default.to_string(),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Black => named(0).into(),
        Color::Red => named(1).into(),
        Color::Green => named(2).into(),
        Color::Yellow => named(3).into(),
        Color::Blue => named(4).into(),
        Color::Magenta => named(5).into(),
        Color::Cyan => named(6).into(),
        Color::Gray => named(7).into(),
        Color::DarkGray => named(8).into(),
        Color::LightRed => named(9).into(),
        Color::LightGreen => named(10).into(),
        Color::LightYellow => named(11).into(),
        Color::LightBlue => named(12).into(),
        Color::LightMagenta => named(13).into(),
        Color::LightCyan => named(14).into(),
        Color::White => named(15).into(),
        Color::Indexed(i) if i < 16 => named(i).into(),
        Color::Indexed(_) => default.to_string(),
    }
}

/// Box-drawing glyphs drawn as CSS lines: a font leaves gaps between rows, a terminal does not.
fn box_parts(sym: &str) -> Option<&'static str> {
    Some(match sym {
        "─" => r#"<i class="l"></i><i class="rt"></i>"#,
        "│" => r#"<i class="u"></i><i class="d"></i>"#,
        "┄" => r#"<i class="dash"></i>"#,
        "├" => r#"<i class="u"></i><i class="d"></i><i class="rt"></i>"#,
        "┤" => r#"<i class="u"></i><i class="d"></i><i class="l"></i>"#,
        "┬" => r#"<i class="l"></i><i class="rt"></i><i class="d"></i>"#,
        "┴" => r#"<i class="l"></i><i class="rt"></i><i class="u"></i>"#,
        "┼" => r#"<i class="l"></i><i class="rt"></i><i class="u"></i><i class="d"></i>"#,
        "╭" => r#"<i class="c" style="left:4px;top:9px;border-left:1px solid;border-top:1px solid;border-top-left-radius:5px"></i>"#,
        "╮" => r#"<i class="c" style="left:0;top:9px;border-right:1px solid;border-top:1px solid;border-top-right-radius:5px"></i>"#,
        "╰" => r#"<i class="c" style="left:4px;top:0;border-left:1px solid;border-bottom:1px solid;border-bottom-left-radius:5px"></i>"#,
        "╯" => r#"<i class="c" style="left:0;top:0;border-right:1px solid;border-bottom:1px solid;border-bottom-right-radius:5px"></i>"#,
        _ => return None,
    })
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn write(app: &App, buf: &Buffer, file: &Path) -> Result<()> {
    let (w, h) = (buf.area.width, buf.area.height);
    let graph = app.graph_rect;
    let png = file.with_extension("graph.png");
    if let Some(r) = graph {
        let off = app.off;
        let end = off + r.height as usize;
        let focused = app.focus == Focus::Commits;
        let head = app.data.head_id.and_then(|h| app.data.index.get(&h).copied()).filter(|&i| i >= off && i < end).map(|i| i - off);
        let sel = (app.sel >= off && app.sel < end).then(|| app.sel - off);
        let img = graph::render(
            &app.rows[off..end],
            r.width,
            &RenderOpts { cell_w: CW * 2.0, cell_h: CH * 2.0, selected: sel, selected_rgb: if focused { ui::SEL } else { ui::SEL_DIM }, head },
        );
        img.save(&png)?;
    }
    // The real app hides the graph image while a popup is open (a terminal image cannot be
    // partly covered). A page can: the graph goes under the text, and only cells the popup
    // left empty let it show through.
    let covered = ui::overlay_open(app);
    let in_graph = |x: u16, y: u16| {
        graph.is_some_and(|r| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
            && (!covered || (buf[(x, y)].symbol() == " " && buf[(x, y)].bg == Color::Reset))
    };

    let mut html = String::new();
    let _ = write!(
        html,
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><style>
html,body{{margin:0;background:{BG}}}
#t{{position:relative;width:{tw}px;height:{th}px;font:15px/{CH}px "SF Mono",Menlo,monospace;color:#d4d7dd;background:{BG}}}
.r{{position:absolute;z-index:1;left:0;height:{CH}px;white-space:pre}}
.r span{{display:inline-block;vertical-align:top;width:{CW}px;height:{CH}px;overflow:visible;text-align:left}}
.g{{position:absolute;z-index:0;image-rendering:auto}}
.r span.b{{position:relative}}
.b i{{position:absolute;box-sizing:border-box;border-color:inherit}}
.u{{left:4px;top:0;height:10px;border-left:1px solid}}
.d{{left:4px;top:9px;bottom:0;border-left:1px solid}}
.l{{left:0;width:5px;top:9px;border-top:1px solid}}
.rt{{left:4px;right:0;top:9px;border-top:1px solid}}
.dash{{left:0;right:0;top:9px;border-top:1px dashed}}
.c{{width:5px;height:10px}}
</style></head><body><div id="t">
"#,
        tw = w as f32 * CW,
        th = h as f32 * CH,
    );
    for y in 0..h {
        let _ = write!(html, r#"<div class="r" style="top:{}px">"#, y as f32 * CH);
        let mut skip = 0;
        for x in 0..w {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let c = &buf[(x, y)];
            let sym = c.symbol();
            let cw = unicode_width::UnicodeWidthStr::width(sym).max(1);
            skip = cw - 1;
            let mut fg = rgb(c.fg, "#d4d7dd");
            let mut bg = rgb(c.bg, BG);
            let m = c.modifier;
            if m.contains(Modifier::REVERSED) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let mut style = format!("color:{fg};background:{bg}");
            if cw > 1 {
                let _ = write!(style, ";width:{}px", cw as f32 * CW);
            }
            if m.contains(Modifier::BOLD) {
                style.push_str(";font-weight:bold");
            }
            if m.contains(Modifier::ITALIC) {
                style.push_str(";font-style:italic");
            }
            if m.contains(Modifier::DIM) {
                style.push_str(";opacity:.6");
            }
            if m.contains(Modifier::UNDERLINED) {
                style.push_str(";text-decoration:underline");
            }
            let graph_cell = in_graph(x, y);
            if graph_cell {
                style = "background:transparent".to_string();
            }
            if !graph_cell && let Some(parts) = box_parts(sym) {
                let _ = write!(html, r#"<span class="b" style="{style};border-color:{fg}">{parts}</span>"#);
                continue;
            }
            let text = if graph_cell { " ".to_string() } else { esc(sym) };
            let _ = write!(html, r#"<span style="{style}">{text}</span>"#);
        }
        html.push_str("</div>\n");
    }
    if let Some(r) = graph {
        let name = png.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let _ = write!(
            html,
            r#"<img class="g" src="{name}" style="left:{}px;top:{}px;width:{}px;height:{}px">"#,
            r.x as f32 * CW,
            r.y as f32 * CH,
            r.width as f32 * CW,
            r.height as f32 * CH
        );
    }
    html.push_str("</div></body></html>\n");
    std::fs::write(file, html)?;
    Ok(())
}

/// The frame with ANSI colours (`vegit --snapshot WxH --ansi`): `cat` it in any terminal.
pub fn ansi(buf: &Buffer) -> String {
    let mut out = String::new();
    let sgr = |c: Color, fg: bool| match c {
        Color::Rgb(r, g, b) => format!("{};2;{r};{g};{b}", if fg { 38 } else { 48 }),
        _ => (if fg { "39" } else { "49" }).to_string(),
    };
    for y in 0..buf.area.height {
        let mut skip = 0;
        for x in 0..buf.area.width {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let c = &buf[(x, y)];
            skip = unicode_width::UnicodeWidthStr::width(c.symbol()).saturating_sub(1);
            let bold = if c.modifier.contains(Modifier::BOLD) { ";1" } else { "" };
            let _ = write!(out, "\x1b[0;{};{}{bold}m{}", sgr(c.fg, true), sgr(c.bg, false), c.symbol());
        }
        out.push_str("\x1b[0m\n");
    }
    out
}
