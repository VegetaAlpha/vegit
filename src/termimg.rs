//! How the commit graph is drawn in this terminal.
//!
//! ratatui-image asks the terminal what it supports and picks a protocol. Two of its choices
//! are wrong for vegit, so [`choose`] corrects them in one place:
//!
//! | terminal                                   | ratatui-image | vegit uses                  |
//! |--------------------------------------------|---------------|-----------------------------|
//! | iTerm2 (it also answers as kitty / Sixel)  | Kitty / Sixel | iTerm2 protocol, 2× picture |
//! | VS Code (also Cursor, Windsurf, VSCodium)  | anything      | characters                  |
//! | anything else                              | its choice    | its choice                  |
//!
//! Why: terminals report the cell size in points, so on a Retina screen a picture drawn at that
//! size is stretched ×2 and looks soft. Only the iTerm2 protocol here takes a 2× picture sized in
//! cells ([`iterm2_in_cells`]) — sharp, checked by eye. Kitty / Sixel elsewhere are unchanged.
//! VS Code shows pictures only with `terminal.integrated.enableImages` (off by default, applied
//! after a VS Code restart), answers kitty without kitty's Unicode placeholders (boxes), and on
//! Windows ConPTY answers the terminal questions on its behalf (an empty graph). So the graph is
//! drawn with characters there, like in macOS Terminal (the user's choice, 2026-12-13).

use image::DynamicImage;
use ratatui::layout::Size;
use ratatui_image::picker::ProtocolType;

/// What the terminal said about itself (environment + ratatui-image's answer).
pub struct Detected<'a> {
    pub protocol: ProtocolType,
    pub tmux: bool,
    pub term_program: Option<&'a str>,
    pub lc_terminal: Option<&'a str>,
}

impl Detected<'_> {
    fn iterm(&self) -> bool {
        self.term_program.is_some_and(|t| t.contains("iTerm")) || self.lc_terminal.is_some_and(|t| t.contains("iTerm"))
    }

    /// VS Code's terminal, and the editors built on it (they set the same TERM_PROGRAM).
    fn vscode(&self) -> bool {
        self.term_program == Some("vscode")
    }
}

/// The protocol vegit draws the graph with (`Halfblocks` = characters, see `App::text_graph`).
pub fn choose(d: &Detected) -> ProtocolType {
    // inside tmux pictures need ratatui-image's passthrough wrapping: keep its choice
    if d.iterm() && !d.tmux && matches!(d.protocol, ProtocolType::Kitty | ProtocolType::Sixel) {
        return ProtocolType::Iterm2;
    }
    if d.vscode() {
        return ProtocolType::Halfblocks;
    }
    d.protocol
}

/// The graph is drawn this many times larger than the reported cell (see the module docs).
pub fn graph_scale(protocol: ProtocolType, tmux: bool) -> f32 {
    if protocol == ProtocolType::Iterm2 && !tmux { 2.0 } else { 1.0 }
}

/// The iTerm2 inline-image sequence for `img`, sized in cells (`width=N;height=M`, not px), so a
/// 2× picture is shown at full screen resolution. Same framing as ratatui-image's own encoder:
/// clear the area, then the image, without moving the cursor.
pub fn iterm2_in_cells(img: &DynamicImage, size: Size) -> Option<String> {
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(iterm2_file(&png, size, false))
}

/// A photo as JPEG (quality 90: a fraction of the PNG's size), fitted into `size` cells by
/// iTerm2 itself, keeping its shape (`preserveAspectRatio=1`, centred in the cells).
pub fn iterm2_jpeg_in_cells(img: &image::RgbImage, size: Size) -> Option<String> {
    let mut jpg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 90).encode_image(img).ok()?;
    Some(iterm2_file(&jpg, size, true))
}

/// The iTerm2 sequence for an encoded picture file (PNG / JPEG) shown in `size` cells.
fn iterm2_file(file: &[u8], size: Size, keep_shape: bool) -> String {
    use std::fmt::Write as _;
    let (w, h) = (size.width, size.height);
    let mut seq = String::new();
    for _ in 0..h {
        let _ = write!(seq, "\x1b[{w}X\x1b[1B");
    }
    let _ = write!(seq, "\x1b[{h}A");
    let _ = write!(seq, "\x1b]1337;File=inline=1;size={};width={w};height={h};preserveAspectRatio={};doNotMoveCursor=1:", file.len(), u8::from(keep_shape));
    seq.push_str(&crate::sys::base64(file));
    seq.push('\x07');
    seq
}


#[cfg(test)]
mod tests {
    use super::*;
    use ProtocolType::*;

    fn pick(protocol: ProtocolType, tmux: bool, term_program: Option<&str>, lc: Option<&str>) -> ProtocolType {
        choose(&Detected { protocol, tmux, term_program, lc_terminal: lc })
    }

    #[test]
    fn iterm2_always_gets_its_own_protocol() {
        // the user's iTerm2 answered kitty; older ones answer Sixel
        assert_eq!(pick(Kitty, false, Some("iTerm.app"), Some("iTerm2")), Iterm2);
        assert_eq!(pick(Sixel, false, Some("iTerm.app"), None), Iterm2);
        // over ssh TERM_PROGRAM is often gone, LC_TERMINAL is forwarded
        assert_eq!(pick(Kitty, false, None, Some("iTerm2")), Iterm2);
        // inside tmux: leave it to ratatui-image
        assert_eq!(pick(Sixel, true, Some("iTerm.app"), None), Sixel);
        assert_eq!(graph_scale(Iterm2, false), 2.0);
        assert_eq!(graph_scale(Iterm2, true), 1.0);
    }

    #[test]
    fn vscode_always_draws_characters() {
        for p in [Iterm2, Kitty, Sixel, Halfblocks] {
            assert_eq!(pick(p, false, Some("vscode"), None), Halfblocks);
        }
    }

    #[test]
    fn other_terminals_keep_ratatui_images_choice() {
        assert_eq!(pick(Kitty, false, Some("ghostty"), None), Kitty); // Ghostty, kitty
        assert_eq!(pick(Sixel, false, None, None), Sixel); // Windows Terminal
        assert_eq!(pick(Iterm2, false, Some("WezTerm"), None), Iterm2);
        assert_eq!(pick(Halfblocks, false, Some("Apple_Terminal"), None), Halfblocks);
        assert_eq!(graph_scale(Kitty, false), 1.0);
        assert_eq!(graph_scale(Sixel, false), 1.0);
    }
}
