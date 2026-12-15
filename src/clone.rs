//! Cloning: the folder name a URL gives, `~` in typed paths. `App::clone_*` in `ops.rs` runs
//! `git clone` (in the background, sign-in through the usual askpass popups) and opens the repo.

use std::path::{Path, PathBuf};

/// The folder git would make for a URL: its last part without `.git`
/// (`https://github.com/o/app.git` → `app`, `git@host:team/app` → `app`, `C:\src\app` → `app`).
pub fn repo_name(url: &str) -> Option<String> {
    let u = url.trim().trim_end_matches(['/', '\\']);
    // a URL with no path after the host (`https://github.com/`) names no repo
    if let Some((_, rest)) = u.split_once("://")
        && !rest.contains('/')
    {
        return None;
    }
    let last = u.rsplit(['/', '\\', ':']).next()?;
    let last = last.strip_suffix(".git").unwrap_or(last);
    (!last.is_empty() && !last.contains('@') && last != "." && last != "..").then(|| last.to_string())
}

/// `~` / `~/x` → the home folder (typed paths); anything else as it is.
pub fn expand_home(p: &str) -> PathBuf {
    let p = p.trim();
    let home = || std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    if p == "~" {
        return home().unwrap_or_else(|| PathBuf::from(p));
    }
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\"))
        && let Some(h) = home()
    {
        return h.join(rest);
    }
    PathBuf::from(p)
}

/// A path typed or pasted into a form: quotes around it dropped (Windows Terminal adds them to a
/// dragged folder), `\ ` → ` ` (iTerm2 / Terminal.app escape spaces in a dragged path; not on
/// Windows, where `\` separates folders), `~` expanded.
pub fn typed_path(p: &str) -> PathBuf {
    let mut p = p.trim();
    for q in ['"', '\''] {
        if p.len() >= 2 && p.starts_with(q) && p.ends_with(q) {
            p = &p[1..p.len() - 1];
        }
    }
    let p = if cfg!(windows) { p.to_string() } else { p.replace("\\ ", " ") };
    expand_home(&p)
}

/// A folder git can clone into: missing, or empty.
pub fn free(dest: &Path) -> bool {
    match std::fs::read_dir(dest) {
        Ok(mut it) => it.next().is_none(),
        Err(_) => !dest.exists(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_paths() {
        assert_eq!(typed_path("  '/tmp/a b'  "), PathBuf::from("/tmp/a b"));
        assert_eq!(typed_path("\"/tmp/a b\""), PathBuf::from("/tmp/a b"));
        if !cfg!(windows) {
            assert_eq!(typed_path("/Users/me/My\\ Repo"), PathBuf::from("/Users/me/My Repo"));
        }
        assert_eq!(typed_path("/x/y"), PathBuf::from("/x/y"));
    }

    #[test]
    fn names_from_urls() {
        assert_eq!(repo_name("https://github.com/VegetaAlpha/vegit.git").as_deref(), Some("vegit"));
        assert_eq!(repo_name("https://git.corp.lan:3000/team/my-app/").as_deref(), Some("my-app"));
        assert_eq!(repo_name("git@github.com:VegetaAlpha/vegit-playground.git").as_deref(), Some("vegit-playground"));
        assert_eq!(repo_name("git@host:app").as_deref(), Some("app"));
        assert_eq!(repo_name("ssh://git@host:22/team/app.git").as_deref(), Some("app"));
        assert_eq!(repo_name(r"C:\src\app").as_deref(), Some("app"));
        assert_eq!(repo_name("https://github.com/"), None);
        assert_eq!(repo_name(""), None);
    }

    #[test]
    fn home_in_paths() {
        let h = expand_home("~/Projects");
        assert!(h.ends_with("Projects") && !h.starts_with("~"), "{h:?}");
        assert_eq!(expand_home("/tmp/x"), PathBuf::from("/tmp/x"));
    }
}
