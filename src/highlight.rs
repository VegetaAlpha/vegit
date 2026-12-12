//! Syntax highlighting (syntect, pure Rust — no C regex library, so it builds on Windows too).
//! Highlighting is done per block of lines (a hunk / a file) and cached.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::OnceLock;

use ratatui::style::Color;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::SyntaxSet;

/// One highlighted line: (colour, text) runs.
pub type HLine = Vec<(Color, String)>;

struct Assets {
    ps: SyntaxSet,
    theme: Theme,
}

static ASSETS: OnceLock<Assets> = OnceLock::new();

fn assets() -> &'static Assets {
    ASSETS.get_or_init(|| {
        let ps = SyntaxSet::load_defaults_newlines();
        let mut ts = ThemeSet::load_defaults();
        let theme = ts.themes.remove("base16-ocean.dark").or_else(|| ts.themes.into_values().next()).unwrap_or_default();
        Assets { ps, theme }
    })
}

/// Load the syntax definitions in the background at start-up (they take a few ms).
pub fn warm_up() {
    std::thread::spawn(|| {
        let _ = assets();
    });
}

#[derive(Default)]
pub struct Highlighter {
    cache: HashMap<u64, Rc<Vec<HLine>>>,
}

const MAX_LINES: usize = 5000;
const MAX_LINE_LEN: usize = 2000;

impl Highlighter {
    /// Highlight `lines` (one block, highlighted in order) as the language of `path`.
    /// `None` when the language is unknown (plain text) or the block is too big.
    pub fn block(&mut self, path: &str, lines: &[&str]) -> Option<Rc<Vec<HLine>>> {
        if lines.len() > MAX_LINES {
            return None;
        }
        let mut h = DefaultHasher::new();
        path.hash(&mut h);
        lines.hash(&mut h);
        let key = h.finish();
        if let Some(v) = self.cache.get(&key) {
            return Some(v.clone());
        }
        let a = assets();
        let ext = path.rsplit('.').next().unwrap_or("");
        let name = path.rsplit('/').next().unwrap_or(path);
        let syntax = a
            .ps
            .find_syntax_by_extension(ext)
            .or_else(|| a.ps.find_syntax_by_extension(name))
            .or_else(|| match name {
                "Makefile" | "makefile" | "GNUmakefile" => a.ps.find_syntax_by_name("Makefile"),
                "Dockerfile" => a.ps.find_syntax_by_name("Dockerfile"),
                "Gemfile" | "Rakefile" | "Brewfile" | "Podfile" => a.ps.find_syntax_by_name("Ruby"),
                _ => None,
            })
            .or_else(|| match ext {
                "tsx" | "ts" | "mts" | "cts" => a.ps.find_syntax_by_extension("js"),
                "toml" => a.ps.find_syntax_by_name("TOML").or_else(|| a.ps.find_syntax_by_extension("ini")),
                "kt" | "kts" => a.ps.find_syntax_by_extension("java"),
                "swift" => a.ps.find_syntax_by_extension("rs"),
                "zsh" | "fish" => a.ps.find_syntax_by_extension("sh"),
                "vue" | "svelte" => a.ps.find_syntax_by_extension("html"),
                _ => None,
            })?;
        if syntax.name == "Plain Text" {
            return None;
        }
        let mut hl = HighlightLines::new(syntax, &a.theme);
        let mut out = Vec::with_capacity(lines.len());
        for l in lines {
            if l.len() > MAX_LINE_LEN {
                out.push(vec![(Color::Reset, l.to_string())]);
                continue;
            }
            let line = format!("{l}\n");
            match hl.highlight_line(&line, &a.ps) {
                Ok(ranges) => out.push(
                    ranges
                        .into_iter()
                        .map(|(s, t)| (Color::Rgb(s.foreground.r, s.foreground.g, s.foreground.b), t.trim_end_matches('\n').to_string()))
                        .filter(|(_, t)| !t.is_empty())
                        .collect(),
                ),
                Err(_) => out.push(vec![(Color::Reset, l.to_string())]),
            }
        }
        if self.cache.len() > 400 {
            self.cache.clear();
        }
        let v = Rc::new(out);
        self.cache.insert(key, v.clone());
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_and_skips_plain_text() {
        let mut h = Highlighter::default();
        let v = h.block("src/main.rs", &["fn main() {", "    let x = 1; // hi", "}"]).unwrap();
        assert_eq!(v.len(), 3);
        let joined: String = v[1].iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(joined, "    let x = 1; // hi");
        assert!(v[1].len() > 2, "expected several colour runs");
        assert!(h.block("notes.unknownext", &["hello"]).is_none());
    }
}
