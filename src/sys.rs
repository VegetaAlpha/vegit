//! Small OS helpers that must work the same on macOS and Windows: clipboard, opening a URL,
//! the config folder (recent repos, command history).

use std::path::{Path, PathBuf};

/// `~/.config/vegit` (macOS / Linux) or `%APPDATA%\vegit` (Windows).
pub fn config_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }?;
    Some(base.join("vegit"))
}

fn read_list(name: &str) -> Vec<String> {
    config_dir()
        .and_then(|d| std::fs::read_to_string(d.join(name)).ok())
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

fn write_list(name: &str, items: &[String]) {
    if let Some(d) = config_dir() {
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(d.join(name), items.join("\n") + "\n");
    }
}

/// The sidebar groups the user opened / closed in a repo, compared with the defaults
/// (`sidebar.json` in the config folder: `{ "<repo path>": { "open": [...], "closed": [...] } }`).
pub fn sidebar_folds(repo: &Path) -> (Vec<String>, Vec<String>) {
    let all = read_folds();
    let get = |k: &str| -> Vec<String> {
        all.get(repo.display().to_string())
            .and_then(|r| r.get(k))
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    };
    (get("open"), get("closed"))
}

pub fn save_sidebar_folds(repo: &Path, open: &[String], closed: &[String]) {
    let Some(d) = config_dir() else { return };
    let mut all = read_folds();
    let Some(map) = all.as_object_mut() else { return };
    let key = repo.display().to_string();
    if open.is_empty() && closed.is_empty() {
        map.remove(&key);
    } else {
        map.insert(key, serde_json::json!({ "open": open, "closed": closed }));
    }
    let _ = std::fs::create_dir_all(&d);
    let _ = std::fs::write(d.join("sidebar.json"), serde_json::to_string_pretty(&all).unwrap_or_default());
}

/// The remotes the user turned on / off in this repo's graph (only what differs from the
/// default, see `RepoData::hidden_remotes`).
pub fn graph_remotes(repo: &Path) -> std::collections::HashMap<String, bool> {
    read_json("graph-remotes.json")
        .get(repo.display().to_string())
        .and_then(|v| v.as_object())
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_bool()?))).collect())
        .unwrap_or_default()
}

pub fn save_graph_remotes(repo: &Path, shown: &std::collections::HashMap<String, bool>) {
    let Some(d) = config_dir() else { return };
    let mut all = read_json("graph-remotes.json");
    let Some(map) = all.as_object_mut() else { return };
    let key = repo.display().to_string();
    if shown.is_empty() {
        map.remove(&key);
    } else {
        map.insert(key, serde_json::json!(shown));
    }
    let _ = std::fs::create_dir_all(&d);
    let _ = std::fs::write(d.join("graph-remotes.json"), serde_json::to_string_pretty(&all).unwrap_or_default());
}

fn read_json(file: &str) -> serde_json::Value {
    config_dir()
        .and_then(|d| std::fs::read_to_string(d.join(file)).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

fn read_folds() -> serde_json::Value {
    config_dir()
        .and_then(|d| std::fs::read_to_string(d.join("sidebar.json")).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

pub fn recent_repos() -> Vec<PathBuf> {
    read_list("recent-repos").into_iter().map(PathBuf::from).filter(|p| p.exists()).collect()
}

pub fn remember_repo(p: &Path) {
    let s = p.display().to_string();
    let mut v = read_list("recent-repos");
    v.retain(|x| *x != s);
    v.insert(0, s);
    v.truncate(20);
    write_list("recent-repos", &v);
}

pub fn command_history() -> Vec<String> {
    read_list("command-history")
}

pub fn save_command_history(v: &[String]) {
    write_list("command-history", v);
}

/// Copy text; falls back to the OSC 52 escape (works over SSH in iTerm2 / Windows Terminal).
pub fn copy(text: &str) -> bool {
    if let Ok(mut c) = arboard::Clipboard::new()
        && c.set_text(text.to_string()).is_ok()
    {
        return true;
    }
    use std::io::Write;
    let b64 = base64(text.as_bytes());
    let mut out = std::io::stdout();
    write!(out, "\x1b]52;c;{b64}\x07").is_ok() && out.flush().is_ok()
}

pub(crate) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// Open a URL in the default browser.
pub fn open_url(url: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let mut c = if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        // `start` would need cmd quoting for & in URLs; this handler takes the URL as is
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ())
}

/// Is a program available on PATH?
pub fn has_program(name: &str) -> bool {
    find_program(name).is_some()
}

/// Full path of a program on PATH.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|d| exts.iter().map(|e| d.join(format!("{name}{e}"))).find(|p| p.is_file()))
}

/// The editor vegit opens files in.
#[derive(Clone, Debug)]
pub struct Editor {
    pub prog: String,
    pub args: Vec<String>,
    /// what the user sees: "VS Code", "nano", …
    pub name: String,
    /// a window of its own: opened next to vegit instead of taking over the terminal
    pub gui: bool,
}

const GUI_EDITORS: &[(&str, &str)] = &[("code", "VS Code"), ("cursor", "Cursor"), ("windsurf", "Windsurf"), ("zed", "Zed"), ("subl", "Sublime Text")];

fn editor_from(cmd: &str) -> Option<Editor> {
    let mut parts = cmd.split_whitespace().map(str::to_string);
    let prog = parts.next()?;
    let base = Path::new(&prog).file_stem().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    let gui_name = GUI_EDITORS.iter().find(|(b, _)| *b == base).map(|(_, n)| n.to_string());
    let gui = gui_name.is_some() || base == "notepad";
    let name = gui_name.unwrap_or_else(|| match base.as_str() {
        "vi" | "vim" => "vim".into(),
        "nvim" => "Neovim".into(),
        "hx" => "Helix".into(),
        "notepad" => "Notepad".into(),
        _ => base.clone(),
    });
    // a window of its own never needs vegit to wait for it
    let args = parts.filter(|a| !(gui && (a == "--wait" || a == "-w"))).collect();
    Some(Editor { prog, args, name, gui })
}

/// `$VISUAL`, `$EDITOR` or git's `core.editor` when set; otherwise the first friendly editor
/// installed (VS Code, Cursor, Zed, Sublime Text), then nano, then vi / Notepad.
pub fn editor() -> Editor {
    static ED: std::sync::OnceLock<Editor> = std::sync::OnceLock::new();
    ED.get_or_init(|| {
        let set = ["VISUAL", "EDITOR"].iter().filter_map(|v| std::env::var(v).ok()).find(|s| !s.trim().is_empty()).or_else(|| {
            let o = std::process::Command::new("git").args(["config", "--get", "core.editor"]).output().ok()?;
            Some(String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
        });
        if let Some(e) = set.as_deref().and_then(editor_from) {
            return e;
        }
        for (b, n) in GUI_EDITORS {
            if let Some(p) = find_program(b) {
                return Editor { prog: p.to_string_lossy().into(), args: vec![], name: n.to_string(), gui: true };
            }
        }
        // VS Code installed but its `code` command not added to PATH
        let mac_code = "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code";
        if cfg!(target_os = "macos") && Path::new(mac_code).is_file() {
            return Editor { prog: mac_code.into(), args: vec![], name: "VS Code".into(), gui: true };
        }
        let fallback = if cfg!(windows) { "notepad" } else if has_program("nano") { "nano" } else { "vi" };
        editor_from(fallback).unwrap_or(Editor { prog: "vi".into(), args: vec![], name: "vim".into(), gui: false })
    })
    .clone()
}

#[cfg(test)]
mod tests {
    #[test]
    fn editor_names() {
        let e = super::editor_from("code --wait").unwrap();
        assert_eq!((e.name.as_str(), e.gui, e.args.len()), ("VS Code", true, 0));
        let e = super::editor_from("/usr/bin/vim").unwrap();
        assert_eq!((e.name.as_str(), e.gui), ("vim", false));
        let e = super::editor_from("nano -l").unwrap();
        assert_eq!((e.name, e.gui, e.args), ("nano".to_string(), false, vec!["-l".to_string()]));
    }

    #[test]
    fn base64_encodes() {
        assert_eq!(super::base64(b"hi"), "aGk=");
        assert_eq!(super::base64(b"abc"), "YWJj");
        assert_eq!(super::base64(b"a"), "YQ==");
    }
}
