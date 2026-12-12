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

fn base64(data: &[u8]) -> String {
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
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|d| exts.iter().any(|e| d.join(format!("{name}{e}")).is_file())))
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_encodes() {
        assert_eq!(super::base64(b"hi"), "aGk=");
        assert_eq!(super::base64(b"abc"), "YWJj");
        assert_eq!(super::base64(b"a"), "YQ==");
    }
}
