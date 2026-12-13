//! How the commit graph is drawn in this terminal.
//!
//! ratatui-image asks the terminal what it supports and picks a protocol. Two of its choices
//! are wrong for vegit, so [`choose`] corrects them in one place:
//!
//! | terminal                                        | ratatui-image | vegit uses                  |
//! |-------------------------------------------------|---------------|-----------------------------|
//! | iTerm2 (it also answers as kitty / Sixel)        | Kitty / Sixel | iTerm2 protocol, 2× picture |
//! | VS Code, images on (kitty answer; Windows: the setting*) | Kitty  | iTerm2 protocol, 2× picture |
//! | VS Code, images off                              | iTerm2/Sixel  | characters                  |
//! | anything else                                   | its choice    | its choice                  |
//!
//! Why: terminals report the cell size in points, so on a Retina screen a picture drawn at that
//! size is stretched ×2 and looks soft. Only the iTerm2 protocol here takes a 2× picture sized in
//! cells ([`iterm2_in_cells`]) — sharp, checked by eye. Kitty / Sixel elsewhere are unchanged.
//! VS Code shows pictures only with `terminal.integrated.enableImages`; when it did not confirm an
//! image protocol, pictures would vanish (an empty graph column), so characters are drawn. With
//! pictures on it answers kitty, but not kitty's Unicode placeholders (they showed as boxes); its
//! xterm.js speaks the iTerm2 protocol, so that one is used. (*) On Windows, ConPTY (between VS
//! Code and vegit) answers the Sixel question itself and swallows VS Code's kitty answer, so the
//! setting in VS Code's settings.json is read instead.
//!
//! When the setting is not there at all (VS Code's default: off), vegit adds
//! `"terminal.integrated.enableImages": true` to the user settings by itself (the user's choice,
//! 2026-12-13) and says so once; an explicit `false` is left alone. See [`vscode`].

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
    /// `terminal.integrated.enableImages` in VS Code's settings.json (`None`: not set / no file).
    pub vscode_setting: Option<bool>,
    /// Running on Windows (ConPTY in between): trust the setting, not the terminal's answers.
    pub windows: bool,
}

impl Detected<'_> {
    fn iterm(&self) -> bool {
        self.term_program.is_some_and(|t| t.contains("iTerm")) || self.lc_terminal.is_some_and(|t| t.contains("iTerm"))
    }

    pub fn vscode(&self) -> bool {
        self.term_program == Some("vscode")
    }

    /// VS Code with pictures on. On macOS / Linux its own kitty answer tells (it answers only with
    /// pictures on). On Windows ConPTY answers "Sixel: yes" on VS Code's behalf even with pictures
    /// off (the graph column stayed empty) and swallows the kitty answer: read the setting.
    fn vscode_images_on(&self) -> bool {
        self.vscode() && if self.windows { self.vscode_setting == Some(true) } else { self.capabilities.contains(&Capability::Kitty) }
    }
}

/// The protocol vegit draws the graph with (`Halfblocks` = characters, see `App::text_graph`).
pub fn choose(d: &Detected) -> ProtocolType {
    // inside tmux pictures need ratatui-image's passthrough wrapping: keep its choice
    let speaks_iterm2 = d.iterm() || d.vscode_images_on();
    if speaks_iterm2 && !d.tmux && matches!(d.protocol, ProtocolType::Kitty | ProtocolType::Sixel) {
        return ProtocolType::Iterm2;
    }
    if d.vscode() && !d.vscode_images_on() {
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


/// VS Code's `settings.json` (also Cursor, Windsurf, VSCodium, VS Code Insiders, portable mode).
/// It is JSON with comments, so it is read and edited by hand, keeping everything else as is.
pub mod vscode {
    use std::path::{Path, PathBuf};

    pub const KEY: &str = "terminal.integrated.enableImages";

    /// The settings file of the editor vegit runs in, if that editor keeps its data on this machine
    /// (in a remote session — SSH, WSL, containers — the folder is not here: `None`).
    pub fn settings_path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("VSCODE_PORTABLE") {
            return Some(PathBuf::from(p).join("user-data").join("User").join("settings.json"));
        }
        let base = if cfg!(windows) {
            PathBuf::from(std::env::var_os("APPDATA")?)
        } else if cfg!(target_os = "macos") {
            PathBuf::from(std::env::var_os("HOME")?).join("Library").join("Application Support")
        } else {
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?
        };
        let dir = base.join(product());
        dir.is_dir().then(|| dir.join("User").join("settings.json"))
    }

    /// The editor's data folder name, from the paths VS Code puts in the terminal's environment.
    fn product() -> &'static str {
        let hints: String = ["VSCODE_GIT_ASKPASS_NODE", "VSCODE_GIT_ASKPASS_MAIN", "TERM_PROGRAM_VERSION"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if hints.contains("cursor") {
            "Cursor"
        } else if hints.contains("windsurf") {
            "Windsurf"
        } else if hints.contains("codium") {
            "VSCodium"
        } else if hints.contains("insider") {
            "Code - Insiders"
        } else {
            "Code"
        }
    }

    /// `text` with comments blanked out (same byte offsets), strings kept.
    fn code_only(text: &str) -> Vec<u8> {
        let b = text.as_bytes();
        let mut out = b.to_vec();
        let (mut i, mut in_str) = (0, false);
        while i < b.len() {
            if in_str {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                in_str = b[i] != b'"';
                i += 1;
            } else if b[i] == b'"' {
                in_str = true;
                i += 1;
            } else if b[i..].starts_with(b"//") {
                while i < b.len() && b[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            } else if b[i..].starts_with(b"/*") {
                let end = text[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
                out[i..end].fill(b' ');
                i = end;
            } else {
                i += 1;
            }
        }
        out
    }

    /// The value of [`KEY`] in a settings text, `None` when it is not set.
    pub fn read(text: &str) -> Option<bool> {
        let code = code_only(text);
        let key = format!("\"{KEY}\"");
        let at = code.windows(key.len()).position(|w| w == key.as_bytes())?;
        let rest = String::from_utf8_lossy(&code[at + key.len()..]).into_owned();
        let rest = rest.trim_start().strip_prefix(':')?.trim_start();
        if rest.starts_with("true") {
            Some(true)
        } else if rest.starts_with("false") {
            Some(false)
        } else {
            None
        }
    }

    /// `text` with `"KEY": true` added as the first setting. `None` when it is already set (either
    /// way: an explicit `false` is the user's choice) or the text is not a settings object.
    pub fn with_images_on(text: &str) -> Option<String> {
        if read(text).is_some() {
            return None;
        }
        let code = code_only(text);
        if code.iter().all(u8::is_ascii_whitespace) {
            return Some(format!("{{\n    \"{KEY}\": true\n}}\n"));
        }
        let open = code.iter().position(|c| !c.is_ascii_whitespace()).filter(|&i| code[i] == b'{')?;
        let next = code[open + 1..].iter().find(|c| !c.is_ascii_whitespace())?;
        let comma = if *next == b'}' { "" } else { "," };
        Some(format!("{}\n    \"{KEY}\": true{comma}{}", &text[..=open], &text[open + 1..]))
    }

    /// Add `"KEY": true` to the settings file when it is not set. True when the file changed.
    pub fn turn_on(path: &Path) -> bool {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let Some(new) = with_images_on(&text) else { return false };
        let tmp = path.with_extension("json.vegit-tmp");
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).is_ok()
            && std::fs::write(&tmp, new).is_ok()
            && std::fs::rename(&tmp, path).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProtocolType::*;

    fn pick(protocol: ProtocolType, caps: &[Capability], tmux: bool, term_program: Option<&str>, lc: Option<&str>) -> ProtocolType {
        choose(&Detected { protocol, capabilities: caps, tmux, term_program, lc_terminal: lc, vscode_setting: None, windows: false })
    }

    fn pick_windows_vscode(protocol: ProtocolType, caps: &[Capability], setting: Option<bool>) -> ProtocolType {
        let d = Detected { protocol, capabilities: caps, tmux: false, term_program: Some("vscode"), lc_terminal: None, vscode_setting: setting, windows: true };
        choose(&d)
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
        assert_eq!(pick(Sixel, &[Capability::Sixel], false, Some("vscode"), None), Halfblocks);
        // Windows: ConPTY says "Sixel" whatever VS Code does and swallows kitty → the setting decides
        assert_eq!(pick_windows_vscode(Sixel, &[Capability::Sixel], None), Halfblocks);
        assert_eq!(pick_windows_vscode(Sixel, &[Capability::Sixel], Some(false)), Halfblocks);
        assert_eq!(pick_windows_vscode(Sixel, &[Capability::Sixel], Some(true)), Iterm2);
    }

    #[test]
    fn vscode_settings_are_read_and_edited_keeping_the_rest() {
        use super::vscode::{read, with_images_on};
        let k = "\"terminal.integrated.enableImages\"";
        assert_eq!(read(&format!("{{ {k}: true }}")), Some(true));
        assert_eq!(read(&format!("{{\n  // {k}: true\n  {k}: false\n}}")), Some(false)); // commented one ignored
        assert_eq!(read(&format!("{{ /* {k}: true */ }}")), None);
        assert_eq!(read("{ \"x\": \"http://example.com\" }"), None); // // inside a string is no comment
        // added as the first setting, everything else kept byte for byte
        let before = "// my settings\n{\n    \"editor.fontSize\": 14, // big\n}\n";
        let after = with_images_on(before).unwrap();
        assert_eq!(after, format!("// my settings\n{{\n    {k}: true,\n    \"editor.fontSize\": 14, // big\n}}\n"));
        assert_eq!(read(&after), Some(true));
        assert_eq!(with_images_on("{}"), Some(format!("{{\n    {k}: true}}")));
        assert_eq!(with_images_on(""), Some(format!("{{\n    {k}: true\n}}\n")));
        // set already (an explicit false is the user's choice), or not an object: left alone
        assert_eq!(with_images_on(&format!("{{ {k}: false }}")), None);
        assert_eq!(with_images_on("[1, 2]"), None);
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
