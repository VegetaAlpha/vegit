//! Small read-only helpers that ask the `git` CLI (exact git semantics, works the same on
//! macOS and Windows).

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Result};
use gix::bstr::ByteSlice;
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

/// The message body of a commit (`git log -1 --format=%b`, trimmed), read with gix: it is asked
/// for on every move in the commit list, and a git process per move adds up on Windows.
pub fn commit_body(workdir: &Path, id: &ObjectId) -> String {
    let from_gix = || -> Option<String> {
        let repo = gix::open(workdir).ok()?;
        let commit = repo.find_commit(*id).ok()?;
        let msg = commit.message().ok()?;
        Some(msg.body.map(|b| b.to_str_lossy().trim().to_string()).unwrap_or_default())
    };
    from_gix().unwrap_or_else(|| git(workdir, &["log", "-1", "--format=%b", &id.to_string()]).map(|s| s.trim().to_string()).unwrap_or_default())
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
            Some(stash_info(index, id, gs, time))
        })
        .collect()
}

/// `gs` is the reflog subject: "On main: msg" or "WIP on main: abc123 subject".
fn stash_info(index: usize, id: ObjectId, gs: &str, time: i64) -> StashInfo {
    let (branch, msg) = match gs.split_once(": ") {
        Some((head, rest)) => (head.trim_start_matches("WIP ").trim_start_matches("On ").trim_start_matches("on ").to_string(), rest.to_string()),
        None => (String::new(), gs.to_string()),
    };
    StashInfo { index, id, msg, branch, time }
}

/// Stashes, worktrees and remotes for the sidebar.
pub struct Extras {
    pub stashes: Vec<StashInfo>,
    pub worktrees: Vec<Worktree>,
    /// `(name, fetch url)`, `origin` first.
    pub remotes: Vec<(String, String)>,
}

/// Read [`Extras`] with gix: no git process (each one costs ~100 ms on a Windows machine with
/// an antivirus). Falls back to the git commands when gix cannot open the repository.
pub fn extras(workdir: &Path) -> Extras {
    let mut x = match gix::open(workdir) {
        Ok(repo) => Extras { stashes: stashes_gix(&repo), worktrees: worktrees_gix(&repo, workdir), remotes: remotes_gix(&repo) },
        Err(_) => Extras { stashes: stashes(workdir), worktrees: worktrees(workdir), remotes: remotes(workdir) },
    };
    x.remotes.sort_by_key(|(n, _)| (n != "origin", n.clone()));
    x
}

/// `git stash list` = the reflog of `refs/stash`, newest first (`stash@{0}`).
fn stashes_gix(repo: &gix::Repository) -> Vec<StashInfo> {
    let Ok(r) = repo.find_reference("refs/stash") else { return vec![] };
    let mut platform = r.log_iter();
    let Ok(Some(lines)) = platform.rev() else { return vec![] };
    lines
        .flatten()
        .enumerate()
        .map(|(i, l)| stash_info(i, l.new_oid, &l.message.to_string(), l.signature.time.seconds))
        .collect()
}

fn worktrees_gix(repo: &gix::Repository, workdir: &Path) -> Vec<Worktree> {
    let cur = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    let Ok(all) = repo.worktrees_including_main() else { return vec![] };
    let mut out: Vec<Worktree> = Vec::new();
    for r in all.flatten() {
        let path = r.workdir().map(Path::to_path_buf).unwrap_or_else(|| r.git_dir().to_path_buf());
        let p = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        out.push(Worktree {
            branch: r.head_name().ok().flatten().map(|n| n.shorten().to_string()),
            head: r.head_id().ok().map(|id| id.detach()),
            main: out.is_empty(),
            current: p == cur,
            path,
        });
    }
    // like `git worktree list`: the main one first, then the linked ones by path
    if out.len() > 2 {
        out[1..].sort_by(|a, b| a.path.cmp(&b.path));
    }
    out
}

fn remotes_gix(repo: &gix::Repository) -> Vec<(String, String)> {
    repo.remote_names()
        .iter()
        .filter_map(|n| {
            let r = repo.find_remote(n.as_bstr()).ok()?;
            let url = r.url(gix::remote::Direction::Fetch)?.to_bstring().to_string();
            Some((n.to_string(), url))
        })
        .collect()
}

/// `(name, fetch url)` from `git remote -v`.
fn remotes(workdir: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for l in git(workdir, &["remote", "-v"]).unwrap_or_default().lines() {
        let mut it = l.split_whitespace();
        if let (Some(n), Some(u)) = (it.next(), it.next())
            && !out.iter().any(|(x, _)| x == n)
        {
            out.push((n.to_string(), u.to_string()));
        }
    }
    out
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
    if let Some(v) = submodules_gix(workdir) {
        return v;
    }
    let Ok(s) = git(workdir, &["submodule", "status"]) else { return vec![] };
    parse_submodules(&s)
}

/// What `git submodule status` prints, read with gix. On Windows that command is a shell script
/// that starts ~10 processes (2.7 s on a machine with an antivirus); this starts none.
/// The index records the commit each submodule should be at (a "gitlink" entry); the
/// submodule's own HEAD is what is checked out.
fn submodules_gix(workdir: &Path) -> Option<Vec<Submodule>> {
    use gix::index::entry::{Mode, Stage};
    let repo = gix::open(workdir).ok()?;
    let index = repo.index_or_empty().ok()?;
    // path → (recorded commit, conflicted)
    let mut links: Vec<(String, ObjectId, bool)> = Vec::new();
    for e in index.entries().iter().filter(|e| e.mode == Mode::COMMIT) {
        let path = e.path(&index).to_string();
        let conflict = e.stage() != Stage::Unconflicted;
        match links.last_mut() {
            // a conflict has several stages of the same path, one after another
            Some(last) if last.0 == path => last.2 |= conflict,
            _ => links.push((path, e.id, conflict)),
        }
    }
    Some(
        links
            .into_iter()
            .map(|(path, recorded, conflict)| {
                let checked_out = gix::open(workdir.join(&path)).ok().and_then(|r| r.head_id().ok().map(|id| id.detach()));
                let state = match checked_out {
                    _ if conflict => 'U',
                    None => '-',
                    Some(id) if id != recorded => '+',
                    Some(_) => ' ',
                };
                let sha = checked_out.unwrap_or(recorded).to_hex_with_len(7).to_string();
                Submodule { path, sha, state }
            })
            .collect(),
    )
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

#[cfg(test)]
mod tests {
    /// `VEGIT_CMP_REPO=/opt/homebrew cargo test -- --ignored body_matches_git`: gix bodies vs git.
    #[test]
    #[ignore]
    fn body_matches_git() {
        let repo = std::path::PathBuf::from(std::env::var("VEGIT_CMP_REPO").unwrap_or_else(|_| ".".into()));
        let ids = super::git(&repo, &["log", "--all", "--format=%H", "-n", "3000"]).unwrap();
        let mut n = 0;
        for h in ids.lines() {
            let id = gix::ObjectId::from_hex(h.as_bytes()).unwrap();
            let want = super::git(&repo, &["log", "-1", "--format=%b", h]).unwrap().trim().to_string();
            assert_eq!(super::commit_body(&repo, &id), want, "commit {h}");
            n += 1;
        }
        eprintln!("{n} commit bodies identical");
    }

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
