//! Small read-only helpers that ask the `git` CLI (exact git semantics, works the same on
//! macOS and Windows).

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Result};
use gix::ObjectId;

pub fn git(workdir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(workdir)
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()?;
    if !out.status.success() {
        bail!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// All file paths of the tree at `rev`.
pub fn ls_tree(workdir: &Path, rev: &ObjectId) -> Result<Vec<String>> {
    let s = git(workdir, &["ls-tree", "-r", "--name-only", &rev.to_string()])?;
    Ok(s.lines().map(str::to_string).collect())
}

/// Contents of `path` at `rev` (lossy UTF-8). `None` for binary files.
pub fn show_file(workdir: &Path, rev: &ObjectId, path: &str) -> Result<Option<Vec<String>>> {
    let out = Command::new("git")
        .current_dir(workdir)
        .args(["show", &format!("{rev}:{path}")])
        .output()?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    if out.stdout.iter().take(8000).any(|b| *b == 0) {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(Some(text.lines().map(|l| l.trim_end_matches('\r').replace('\t', "    ")).collect()))
}

/// Commit ids printed by `git log <args> --format=%H`.
pub fn log_ids(workdir: &Path, args: &[&str]) -> Result<HashSet<ObjectId>> {
    let mut a = vec!["log", "--format=%H"];
    a.extend_from_slice(args);
    let s = git(workdir, &a)?;
    Ok(s.lines().filter_map(|l| ObjectId::from_hex(l.trim().as_bytes()).ok()).collect())
}

#[derive(Debug, Clone)]
pub struct BlameLine {
    pub id: ObjectId,
    pub author: String,
    pub time: i64,
    pub line: u32,
    pub text: String,
}

/// `git blame --porcelain` for `path` at `rev`.
pub fn blame(workdir: &Path, rev: &ObjectId, path: &str) -> Result<Vec<BlameLine>> {
    let s = git(workdir, &["blame", "--porcelain", &rev.to_string(), "--", path])?;
    Ok(parse_blame(&s))
}

pub fn parse_blame(s: &str) -> Vec<BlameLine> {
    use std::collections::HashMap;
    let mut meta: HashMap<ObjectId, (String, i64)> = HashMap::new();
    let mut out = Vec::new();
    let mut cur: Option<(ObjectId, u32)> = None;
    for l in s.lines() {
        if let Some(text) = l.strip_prefix('\t') {
            if let Some((id, line)) = cur.take() {
                let (author, time) = meta.get(&id).cloned().unwrap_or_default();
                out.push(BlameLine { id, author, time, line, text: text.replace('\t', "    ") });
            }
            continue;
        }
        let mut parts = l.split(' ');
        let first = parts.next().unwrap_or("");
        if first.len() == 40 {
            if let Ok(id) = ObjectId::from_hex(first.as_bytes()) {
                let line = parts.nth(1).and_then(|n| n.parse().ok()).unwrap_or(0);
                cur = Some((id, line));
                meta.entry(id).or_default();
            }
        } else if let Some((id, _)) = cur {
            if let Some(a) = l.strip_prefix("author ") {
                meta.entry(id).or_default().0 = a.to_string();
            } else if let Some(t) = l.strip_prefix("author-time ") {
                meta.entry(id).or_default().1 = t.parse().unwrap_or(0);
            }
        }
    }
    out
}

// ---------------------------------------------------------------- stashes / worktrees / submodules

#[derive(Debug, Clone)]
pub struct StashInfo {
    pub index: usize,
    pub id: ObjectId,
    /// "On main: message" → "message"
    pub msg: String,
    pub branch: String,
    pub time: i64,
}

pub fn stashes(workdir: &Path) -> Vec<StashInfo> {
    let Ok(s) = git(workdir, &["stash", "list", "--format=%H%x00%gs%x00%ct"]) else { return vec![] };
    parse_stashes(&s)
}

pub fn parse_stashes(s: &str) -> Vec<StashInfo> {
    s.lines()
        .enumerate()
        .filter_map(|(index, l)| {
            let mut f = l.split('\0');
            let id = ObjectId::from_hex(f.next()?.trim().as_bytes()).ok()?;
            let gs = f.next().unwrap_or("");
            let time = f.next().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
            // "On main: msg" or "WIP on main: abc123 subject"
            let (branch, msg) = match gs.split_once(": ") {
                Some((head, rest)) => (head.trim_start_matches("WIP ").trim_start_matches("On ").trim_start_matches("on ").to_string(), rest.to_string()),
                None => (String::new(), gs.to_string()),
            };
            Some(StashInfo { index, id, msg, branch, time })
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct Worktree {
    pub path: std::path::PathBuf,
    pub branch: Option<String>,
    pub head: Option<ObjectId>,
    pub main: bool,
    pub current: bool,
}

pub fn worktrees(workdir: &Path) -> Vec<Worktree> {
    let Ok(s) = git(workdir, &["worktree", "list", "--porcelain"]) else { return vec![] };
    let cur = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    let mut out = parse_worktrees(&s);
    for w in &mut out {
        let p = std::fs::canonicalize(&w.path).unwrap_or_else(|_| w.path.clone());
        w.current = p == cur;
    }
    out
}

pub fn parse_worktrees(s: &str) -> Vec<Worktree> {
    let mut out: Vec<Worktree> = Vec::new();
    for l in s.lines() {
        if let Some(p) = l.strip_prefix("worktree ") {
            let main = out.is_empty();
            out.push(Worktree { path: p.into(), branch: None, head: None, main, current: false });
        } else if let Some(w) = out.last_mut() {
            if let Some(b) = l.strip_prefix("branch ") {
                w.branch = Some(b.trim_start_matches("refs/heads/").to_string());
            } else if let Some(h) = l.strip_prefix("HEAD ") {
                w.head = ObjectId::from_hex(h.trim().as_bytes()).ok();
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct Submodule {
    pub path: String,
    pub sha: String,
    /// ' ' up to date, '-' not initialised, '+' checked out commit differs, 'U' conflict
    pub state: char,
}

pub fn submodules(workdir: &Path) -> Vec<Submodule> {
    if !workdir.join(".gitmodules").exists() {
        return vec![];
    }
    let Ok(s) = git(workdir, &["submodule", "status"]) else { return vec![] };
    parse_submodules(&s)
}

pub fn parse_submodules(s: &str) -> Vec<Submodule> {
    s.lines()
        .filter(|l| l.len() > 42)
        .map(|l| {
            let state = l.chars().next().unwrap_or(' ');
            let rest = &l[1..];
            let mut it = rest.split_whitespace();
            let sha = it.next().unwrap_or("").chars().take(7).collect();
            let path = it.next().unwrap_or("").to_string();
            Submodule { path, sha, state }
        })
        .collect()
}

/// URL of a remote (`origin` by default).
pub fn remote_url(workdir: &Path, remote: &str) -> Option<String> {
    git(workdir, &["remote", "get-url", remote]).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_stash_worktree_submodule() {
        let a = "a".repeat(40);
        let st = super::parse_stashes(&format!("{a}\0On main: try thing\0100\n{a}\0WIP on dev: 123abc subj\0200\n"));
        assert_eq!((st[0].msg.as_str(), st[0].branch.as_str(), st[0].time), ("try thing", "main", 100));
        assert_eq!((st[1].index, st[1].branch.as_str(), st[1].msg.as_str()), (1, "dev", "123abc subj"));
        let wt = super::parse_worktrees(&format!("worktree /r\nHEAD {a}\nbranch refs/heads/main\n\nworktree /r-x\nHEAD {a}\ndetached\n"));
        assert_eq!(wt.len(), 2);
        assert!(wt[0].main && wt[0].branch.as_deref() == Some("main"));
        assert!(!wt[1].main && wt[1].branch.is_none());
        let sm = super::parse_submodules(&format!("-{a} vendor/lib\n+{a} ext/x (v1.0)\n"));
        assert_eq!((sm[0].state, sm[0].path.as_str()), ('-', "vendor/lib"));
        assert_eq!((sm[1].state, sm[1].sha.as_str()), ('+', "aaaaaaa"));
    }

    #[test]
    fn parses_porcelain_blame() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let s = format!(
            "{a} 1 1 2\nauthor Ann\nauthor-time 100\nsummary x\nfilename f\n\tfirst\n{a} 2 2\n\tsecond\n{b} 5 3 1\nauthor Bob\nauthor-time 200\nfilename f\n\tthird\n"
        );
        let v = super::parse_blame(&s);
        assert_eq!(v.len(), 3);
        assert_eq!((v[0].author.as_str(), v[0].line, v[0].text.as_str()), ("Ann", 1, "first"));
        assert_eq!((v[1].author.as_str(), v[1].line), ("Ann", 2));
        assert_eq!((v[2].author.as_str(), v[2].time, v[2].line), ("Bob", 200, 3));
    }
}
