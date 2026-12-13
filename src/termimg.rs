//! How the commit graph is drawn in this terminal.
//!
//! ratatui-image asks the terminal what it supports and picks a protocol. Two of its choices
//! are wrong for vegit, so [`choose`] corrects them in one place:
//!
//! | terminal                                        | ratatui-image | vegit uses                  |
//! |-------------------------------------------------|---------------|-----------------------------|
//! | iTerm2 (it also answers as kitty / Sixel)        | Kitty / Sixel | iTerm2 protocol, 2× picture |
//! | VS Code, images on (answers kitty)               | Kitty         | iTerm2 protocol, 2× picture |
//! | VS Code, images off (default; Windows: Sixel*)   | iTerm2/Sixel  | characters                  |
//! | anything else                                   | its choice    | its choice                  |
//!
//! Why: terminals report the cell size in points, so on a Retina screen a picture drawn at that
//! size is stretched ×2 and looks soft. Only the iTerm2 protocol here takes a 2× picture sized in
//! cells ([`iterm2_in_cells`]) — sharp, checked by eye. Kitty / Sixel elsewhere are unchanged.
//! VS Code shows pictures only with `terminal.integrated.enableImages`; when it did not confirm an
//! image protocol, pictures would vanish (an empty graph column), so characters are drawn. With
//! pictures on it answers kitty, but not kitty's Unicode placeholders (they showed as boxes); its
//! xterm.js speaks the iTerm2 protocol, so that one is used. (*) On Windows, ConPTY answers the
//! Sixel question for VS Code, so only VS Code's own kitty answer tells pictures are on.

use image::DynamicImage;
use ratatui::layout::Size;
use ratatui_image::picker::{Capability, ProtocolType};

/// What the terminal said about itself (environment + ratatui-image's answer).
pub struct Detected<'a> {
    pub protocol: ProtocolType,
    pub capabilities: &'a [Capability],
    pub tmux: bool,
    pub term_program: Option<&'a str>,
    pub lc_terminal: Option<&'a str>,
}

impl Detected<'_> {
    fn iterm(&self) -> bool {
        self.term_program.is_some_and(|t| t.contains("iTerm")) || self.lc_terminal.is_some_and(|t| t.contains("iTerm"))
    }

    fn vscode(&self) -> bool {
        self.term_program == Some("vscode")
    }

    /// VS Code with pictures on. Only its kitty answer counts: on Windows, ConPTY (between VS Code
    /// and vegit) answers the Sixel question itself — "yes" on recent Windows — even with VS
    /// Code's pictures off (the graph column stayed empty). Only VS Code answers kitty, and only
    /// with pictures on.
    fn vscode_images_on(&self) -> bool {
        self.vscode() && self.capabilities.contains(&Capability::Kitty)
    }

    /// VS Code's terminal with pictures off.
    pub fn vscode_without_images(&self) -> bool {
        self.vscode() && !self.vscode_images_on()
    }
}

/// The protocol vegit draws the graph with (`Halfblocks` = characters, see `App::text_graph`).
pub fn choose(d: &Detected) -> ProtocolType {
    // inside tmux pictures need ratatui-image's passthrough wrapping: keep its choice
    let speaks_iterm2 = d.iterm() || d.vscode_images_on();
    if speaks_iterm2 && !d.tmux && matches!(d.protocol, ProtocolType::Kitty | ProtocolType::Sixel) {
        return ProtocolType::Iterm2;
    }
    if d.vscode_without_images() {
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
    use std::fmt::Write as _;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    let (w, h) = (size.width, size.height);
    let mut seq = String::new();
    for _ in 0..h {
        let _ = write!(seq, "\x1b[{w}X\x1b[1B");
    }
    let _ = write!(seq, "\x1b[{h}A");
    let _ = write!(seq, "\x1b]1337;File=inline=1;size={};width={w};height={h};preserveAspectRatio=0;doNotMoveCursor=1:", png.len());
    seq.push_str(&crate::sys::base64(&png));
    seq.push('\x07');
    Some(seq)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProtocolType::*;

    fn pick(protocol: ProtocolType, caps: &[Capability], tmux: bool, term_program: Option<&str>, lc: Option<&str>) -> ProtocolType {
        choose(&Detected { protocol, capabilities: caps, tmux, term_program, lc_terminal: lc })
    }

    #[test]
    fn iterm2_always_gets_its_own_protocol() {
        // the user's iTerm2 answered kitty; older ones answer Sixel
        assert_eq!(pick(Kitty, &[Capability::Kitty], false, Some("iTerm.app"), Some("iTerm2")), Iterm2);
        assert_eq!(pick(Sixel, &[Capability::Sixel], false, Some("iTerm.app"), None), Iterm2);
        // over ssh TERM_PROGRAM is often gone, LC_TERMINAL is forwarded
        assert_eq!(pick(Kitty, &[Capability::Kitty], false, None, Some("iTerm2")), Iterm2);
        // inside tmux: leave it to ratatui-image
        assert_eq!(pick(Sixel, &[Capability::Sixel], true, Some("iTerm.app"), None), Sixel);
        assert_eq!(graph_scale(Iterm2, false), 2.0);
        assert_eq!(graph_scale(Iterm2, true), 1.0);
    }

    #[test]
    fn vscode_draws_characters_unless_images_are_on() {
        assert_eq!(pick(Iterm2, &[], false, Some("vscode"), None), Halfblocks);
        // images on: it answers kitty (placeholders would show as boxes) → iTerm2 protocol
        assert_eq!(pick(Kitty, &[Capability::Kitty, Capability::Sixel], false, Some("vscode"), None), Iterm2);
        // Windows, images off: ConPTY says "Sixel" on VS Code's behalf → still characters
        assert_eq!(pick(Sixel, &[Capability::Sixel], false, Some("vscode"), None), Halfblocks);
    }

    #[test]
    fn other_terminals_keep_ratatui_images_choice() {
        assert_eq!(pick(Kitty, &[Capability::Kitty], false, Some("ghostty"), None), Kitty); // Ghostty, kitty
        assert_eq!(pick(Sixel, &[Capability::Sixel], false, None, None), Sixel); // Windows Terminal
        assert_eq!(pick(Iterm2, &[], false, Some("WezTerm"), None), Iterm2);
        assert_eq!(pick(Halfblocks, &[], false, Some("Apple_Terminal"), None), Halfblocks);
        assert_eq!(graph_scale(Kitty, false), 1.0);
        assert_eq!(graph_scale(Sixel, false), 1.0);
    }
}
