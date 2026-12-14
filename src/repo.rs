//! Reading repository data (refs + commit history) with `gix`.
//!
//! Refs are read up front; the history streams in from a background thread in batches so the
//! UI shows up immediately even on very large repositories. Reading uses the library for speed;
//! every write operation goes through the `git` CLI (see `CLAUDE.md`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use anyhow::{Context, Result};
use gix::ObjectId;

#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub id: ObjectId,
    pub short: String,
    pub parents: Vec<ObjectId>,
    pub summary: String,
    /// Empty for commits from the history list (loaded on demand, see `App::commit_body`);
    /// filled for stashes.
    pub body: String,
    /// Shared between commits of the same person (big histories repeat them a lot).
    pub author: Arc<str>,
    /// Seconds since the Unix epoch (committer time).
    pub time: i64,
    /// Committer timezone offset in seconds.
    pub tz: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Local,
    Remote,
    Tag,
}

#[derive(Debug, Clone)]
pub struct RefInfo {
    /// Short name, e.g. `main`, `origin/main`, `v1.0`.
    pub name: String,
    pub kind: RefKind,
    pub target: ObjectId,
}

#[derive(Debug, Default)]
pub struct RepoData {
    pub workdir: PathBuf,
    /// `.git` (or `.git/worktrees/<name>` for a linked worktree): MERGE_HEAD, rebase-merge… live here.
    pub git_dir: PathBuf,
    pub commits: Vec<CommitInfo>,
    pub index: HashMap<ObjectId, usize>,
    pub refs: Vec<RefInfo>,
    /// Checked-out branch name, `None` when HEAD is detached or unborn.
    pub head_branch: Option<String>,
    pub head_id: Option<ObjectId>,
    /// True when the history was cut at the commit limit.
    pub truncated: bool,
    /// True while the background loader is still sending commits.
    pub loading: bool,
    /// `(ahead, behind)` per local branch vs `origin/<branch>` (from `git rev-list`).
    pub ahead_behind: HashMap<String, (usize, usize)>,
    /// Local branches with no upstream (never pushed): how many of their commits are on no
    /// remote at all. Only filled when the repo has a remote.
    pub unpushed: HashMap<String, usize>,
    /// Configured upstream per local branch (`branch.<b>.remote` / `.merge`).
    pub upstreams: HashMap<String, Upstream>,
    /// This repo is a submodule: the working folder of the repo it belongs to.
    pub superproject: Option<PathBuf>,
    /// `remote.pushDefault`: the remote `P` pushes to (see `App::default_remote`).
    pub push_default: Option<String>,
    /// Git Credential Manager signs in over HTTPS (it opens a browser window by itself):
    /// `credential.helper` says "manager" — and on Windows, where Git for Windows sets it up.
    pub cred_manager: bool,
    /// The configured remotes (`remote.<name>.url`), sorted.
    pub remote_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    /// e.g. `origin/feature/login`
    pub short: String,
    pub remote: String,
    /// e.g. `refs/heads/feature/login`
    pub merge: String,
}

pub enum LoadMsg {
    Batch(Vec<CommitInfo>),
    Done { truncated: bool },
    AheadBehind(HashMap<String, (usize, usize)>, HashMap<String, usize>),
    Failed(String),
}

impl RepoData {
    pub fn refs_at(&self, id: &ObjectId) -> impl Iterator<Item = &RefInfo> {
        self.refs.iter().filter(move |r| &r.target == id)
    }

    pub fn has_upstream(&self, branch: &str) -> bool {
        self.upstreams.contains_key(branch)
    }

    /// `(ahead, behind)` of a local branch relative to `origin/<branch>`; `None` without upstream
    /// (or while it is still being computed).
    pub fn ahead_behind(&self, branch: &str) -> Option<(usize, usize)> {
        self.ahead_behind.get(branch).copied()
    }

    /// Where the graph starts: every ref and HEAD, except the branches of `hidden` remotes.
    pub fn tips(&self, hidden: &[String]) -> Vec<ObjectId> {
        let mut tips: Vec<ObjectId> = self.refs.iter().filter(|r| !self.in_remote(r, hidden)).map(|r| r.target).collect();
        tips.extend(self.head_id);
        tips.sort();
        tips.dedup();
        tips
    }

    /// The remote a remote branch belongs to (`origin` for `origin/feature/x`).
    pub fn remote_of<'a>(&self, r: &'a RefInfo) -> Option<&'a str> {
        if r.kind != RefKind::Remote {
            return None;
        }
        // the longest configured name that fits (a remote may be called `team/a`)
        let configured = self.remote_names.iter().filter(|n| r.name.len() > n.len() && r.name.starts_with(n.as_str()) && r.name.as_bytes()[n.len()] == b'/').max_by_key(|n| n.len());
        match configured {
            Some(n) => Some(&r.name[..n.len()]),
            None => r.name.split_once('/').map(|(n, _)| n),
        }
    }

    /// `r` is a branch of one of the `hidden` remotes.
    pub fn in_remote(&self, r: &RefInfo, hidden: &[String]) -> bool {
        self.remote_of(r).is_some_and(|n| hidden.iter().any(|h| h == n))
    }

    /// The remotes the graph leaves out. By default all but the default remote (the one `P`
    /// pushes to, as `App::default_remote` picks it); `shown` holds the user's own choices.
    /// With no default remote to go by, every remote is drawn.
    pub fn hidden_remotes(&self, shown: &HashMap<String, bool>) -> Vec<String> {
        let mut names = self.remote_names.clone();
        for r in &self.refs {
            if let Some(n) = self.remote_of(r)
                && !names.iter().any(|x| x == n)
            {
                names.push(n.to_string());
            }
        }
        let has = |n: &str| names.iter().any(|x| x == n);
        let default = match &self.push_default {
            Some(d) if has(d) => Some(d.clone()),
            _ if names.len() == 1 => names.first().cloned(),
            _ => has("origin").then(|| "origin".to_string()),
        };
        names.iter().filter(|n| !shown.get(*n).copied().unwrap_or(default.is_none() || default.as_ref() == Some(*n))).cloned().collect()
    }

    pub fn append(&mut self, batch: Vec<CommitInfo>) {
        for c in batch {
            self.index.insert(c.id, self.commits.len());
            self.commits.push(c);
        }
    }

    pub fn apply(&mut self, msg: LoadMsg) -> Option<Vec<CommitInfo>> {
        match msg {
            LoadMsg::Batch(b) => return Some(b),
            LoadMsg::Done { truncated } => {
                self.truncated = truncated;
                self.loading = false;
            }
            LoadMsg::AheadBehind(m, u) => {
                self.ahead_behind = m;
                self.unpushed = u;
            }
            LoadMsg::Failed(_) => self.loading = false,
        }
        None
    }
}

/// Natural order for names with numbers: `v7.0.2` < `v7.0.10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = x.peek().copied().filter(char::is_ascii_digit) {
                    na.push(c);
                    x.next();
                }
                let mut nb = String::new();
                while let Some(c) = y.peek().copied().filter(char::is_ascii_digit) {
                    nb.push(c);
                    y.next();
                }
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(p), Some(q)) => {
                let o = p.cmp(&q);
                if o != Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Open the repository and read refs (fast). The history is loaded with [`spawn_history`].
pub fn open(path: &Path) -> Result<RepoData> {
    let path = &std::fs::canonicalize(path).with_context(|| format!("no such folder: {}", path.display()))?;
    let repo = gix::discover(path).with_context(|| format!("not a git repository: {}", path.display()))?;
    let workdir = repo
        .workdir()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| repo.git_dir().to_path_buf());

    let mut refs = Vec::new();
    let platform = repo.references()?;
    let groups = [
        (RefKind::Local, platform.local_branches()?),
        (RefKind::Remote, platform.remote_branches()?),
        (RefKind::Tag, platform.tags()?),
    ];
    for (kind, iter) in groups {
        for mut r in iter.flatten() {
            let name = r.name().shorten().to_string();
            if kind == RefKind::Remote && name.ends_with("/HEAD") {
                continue;
            }
            if let Ok(id) = r.peel_to_id() {
                refs.push(RefInfo { name, kind, target: id.detach() });
            }
        }
    }
    let head_branch = repo.head_name().ok().flatten().map(|n| n.shorten().to_string());
    let head_id = repo.head_id().ok().map(|id| id.detach());
    let git_dir = std::fs::canonicalize(repo.git_dir()).unwrap_or_else(|_| repo.git_dir().to_path_buf());
    let upstreams = upstreams_gix(&repo, &refs).unwrap_or_else(|| read_upstreams(&workdir));
    let cfg = repo.config_snapshot();
    let push_default = cfg.string("remote.pushDefault").map(|s| s.to_string()).filter(|s| !s.is_empty());
    let remote_names = repo.remote_names().into_iter().map(|n| n.to_string()).collect();
    let cred_manager = cfg!(windows) || cfg.string("credential.helper").is_some_and(|h| h.to_string().contains("manager"));
    let superproject = superproject(&workdir, &git_dir);
    Ok(RepoData { workdir, git_dir, refs, head_branch, head_id, upstreams, push_default, cred_manager, superproject, remote_names, loading: true, ..Default::default() })
}

/// Upstream of each local branch from the config (`branch.<b>.remote` / `.merge` mapped through
/// the remote's fetch refspec — what `%(upstream:short)` prints), without a git process.
/// The repo this one is a submodule of, from the folders alone (no git process): a submodule's
/// git dir lives in `<parent git dir>/modules/…`. First the nearest folder above with a `.git`
/// (the direct parent, nested submodules too); else — a linked worktree of a submodule may sit
/// anywhere — the folder before `.git/modules` in the git dir's path.
fn superproject(workdir: &Path, git_dir: &Path) -> Option<PathBuf> {
    let gd = std::fs::canonicalize(git_dir).unwrap_or_else(|_| git_dir.to_path_buf());
    let mut up = workdir.parent();
    while let Some(dir) = up {
        let dot = dir.join(".git");
        let pgd = if dot.is_dir() {
            Some(dot)
        } else if dot.is_file() {
            // "gitdir: <path>" (a worktree or a submodule itself)
            std::fs::read_to_string(&dot).ok().and_then(|t| t.strip_prefix("gitdir:").map(|p| dir.join(p.trim())))
        } else {
            None
        };
        if let Some(pgd) = pgd {
            let pgd = std::fs::canonicalize(&pgd).unwrap_or(pgd);
            return gd.starts_with(pgd.join("modules")).then(|| dir.to_path_buf());
        }
        up = dir.parent();
    }
    let comps: Vec<_> = gd.components().collect();
    let i = comps.windows(2).position(|w| w[0].as_os_str() == ".git" && w[1].as_os_str() == "modules")?;
    let top: PathBuf = comps[..i].iter().collect();
    top.join(".git").is_dir().then_some(top)
}

/// `None` when gix cannot tell; then [`read_upstreams`] asks git.
fn upstreams_gix(repo: &gix::Repository, refs: &[RefInfo]) -> Option<HashMap<String, Upstream>> {
    use gix::remote::Direction::Fetch;
    let mut m = HashMap::new();
    for r in refs.iter().filter(|r| r.kind == RefKind::Local) {
        let full: gix::refs::FullName = format!("refs/heads/{}", r.name).try_into().ok()?;
        let Some(remote) = repo.branch_remote_name(r.name.as_str(), Fetch) else { continue };
        let remote = match remote {
            gix::remote::Name::Symbol(s) => s.to_string(),
            // a URL as the remote: rare, let git describe it
            gix::remote::Name::Url(_) => return None,
        };
        let merge = match repo.branch_remote_ref_name(full.as_ref(), Fetch) {
            Some(Ok(n)) => n.as_bstr().to_string(),
            Some(Err(_)) => return None,
            None => continue,
        };
        let short = match repo.branch_remote_tracking_ref_name(full.as_ref(), Fetch) {
            Some(Ok(n)) => n.as_ref().shorten().to_string(),
            Some(Err(_)) | None => return None,
        };
        m.insert(r.name.clone(), Upstream { short, remote, merge });
    }
    Some(m)
}

fn read_upstreams(workdir: &Path) -> HashMap<String, Upstream> {
    let out = Command::new("git")
        .current_dir(workdir)
        .args(["for-each-ref", "--format=%(refname:short)%1f%(upstream:short)%1f%(upstream:remotename)%1f%(upstream:remoteref)", "refs/heads"])
        .stdin(std::process::Stdio::null())
        .output();
    let mut m = HashMap::new();
    if let Ok(o) = out {
        for l in String::from_utf8_lossy(&o.stdout).lines() {
            let f: Vec<&str> = l.split('\u{1f}').collect();
            if f.len() == 4 && !f[1].is_empty() && !f[2].is_empty() {
                m.insert(f[0].to_string(), Upstream { short: f[1].to_string(), remote: f[2].to_string(), merge: f[3].to_string() });
            }
        }
    }
    m
}

/// `git rev-list --parents` output: commit → parents.
fn parse_parents(s: &str) -> HashMap<ObjectId, Vec<ObjectId>> {
    s.lines()
        .filter_map(|l| {
            let mut ids = l.split_whitespace().filter_map(|h| ObjectId::from_hex(h.as_bytes()).ok());
            Some((ids.next()?, ids.collect()))
        })
        .collect()
}

/// Commits reachable from `tip` inside `graph`. With `graph` = every local commit that no remote
/// has, that is exactly `git rev-list --count tip --not --remotes`: an ancestor outside it is on
/// a remote, and so is everything behind it.
fn count_from(graph: &HashMap<ObjectId, Vec<ObjectId>>, tip: ObjectId) -> usize {
    let mut seen = HashSet::new();
    let mut todo = vec![tip];
    while let Some(id) = todo.pop() {
        if let Some(parents) = graph.get(&id)
            && seen.insert(id)
        {
            todo.extend(parents.iter().copied());
        }
    }
    seen.len()
}

/// `%(upstream:track,nobracket)`: "ahead 2, behind 1", "ahead 2", "behind 1", "" (even),
/// "gone" (the upstream branch was deleted → no numbers, like `rev-list` failing before).
fn parse_track(t: &str) -> Option<(usize, usize)> {
    if t.trim() == "gone" {
        return None;
    }
    let (mut a, mut b) = (0, 0);
    for part in t.split(',') {
        let mut it = part.split_whitespace();
        match (it.next(), it.next().and_then(|n| n.parse::<usize>().ok())) {
            (Some("ahead"), Some(n)) => a = n,
            (Some("behind"), Some(n)) => b = n,
            _ => {}
        }
    }
    Some((a, b))
}

const BATCH: usize = 2000;

/// Walk the history newest-first on a background thread, sending batches of commits.
/// `all == false`: only the history of HEAD (the current branch). `hidden`: remotes left out.
pub fn spawn_history(data: &RepoData, limit: usize, all: bool, hidden: &[String]) -> Receiver<LoadMsg> {
    let (tx, rx) = mpsc::channel();
    let workdir = data.workdir.clone();
    let tips = if all { data.tips(hidden) } else { data.head_id.into_iter().collect() };
    // local branches that have an upstream: their ahead / behind is shown
    let branches: HashSet<String> =
        data.refs.iter().filter(|r| r.kind == RefKind::Local && data.upstreams.contains_key(&r.name)).map(|r| r.name.clone()).collect();
    // branches never pushed (no upstream) — only worth telling when there is a remote at all
    let has_remote = data.refs.iter().any(|r| r.kind == RefKind::Remote);
    let new_branches: Vec<(String, ObjectId)> = if has_remote {
        data.refs.iter().filter(|r| r.kind == RefKind::Local && !data.upstreams.contains_key(&r.name)).map(|r| (r.name.clone(), r.target)).collect()
    } else {
        vec![]
    };
    std::thread::spawn(move || {
        let ab_tx = tx.clone();
        let ab_dir = workdir.clone();
        // ahead/behind via git (uses commit-graph when present, independent of our limit)
        std::thread::spawn(move || {
            // one git for every branch (was one `rev-list` per branch: slow where starting a
            // process is slow, e.g. Windows with an antivirus)
            let mut m = HashMap::new();
            if !branches.is_empty()
                && let Ok(out) = Command::new("git")
                    .current_dir(&ab_dir)
                    .args(["for-each-ref", "--format=%(refname:short)%1f%(upstream:track,nobracket)", "refs/heads"])
                    .stdin(std::process::Stdio::null())
                    .output()
            {
                for l in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some((b, track)) = l.split_once('\u{1f}')
                        && branches.contains(b)
                        && let Some(ab) = parse_track(track)
                    {
                        m.insert(b.to_string(), ab);
                    }
                }
            }
            // commits of a never-pushed branch that no remote has yet: one git for all of them
            // (every local commit no remote has, with its parents), then counted per branch here
            let mut u = HashMap::new();
            if !new_branches.is_empty()
                && let Ok(out) = Command::new("git")
                    .current_dir(&ab_dir)
                    .args(["rev-list", "--parents", "--branches", "--not", "--remotes"])
                    .stdin(std::process::Stdio::null())
                    .output()
                    && out.status.success()
            {
                let graph = parse_parents(&String::from_utf8_lossy(&out.stdout));
                for (b, tip) in new_branches {
                    u.insert(b, count_from(&graph, tip));
                }
            }
            let _ = ab_tx.send(LoadMsg::AheadBehind(m, u));
        });
        if let Err(e) = walk(&workdir, tips, 0, limit, &tx) {
            let _ = tx.send(LoadMsg::Failed(e.to_string()));
        }
    });
    rx
}

/// The next page of history: `count` commits after the first `skip` (same order as the first
/// load, so the graph layout simply continues).
pub fn spawn_more(data: &RepoData, skip: usize, count: usize, all: bool, hidden: &[String]) -> Receiver<LoadMsg> {
    let (tx, rx) = mpsc::channel();
    let workdir = data.workdir.clone();
    let tips = if all { data.tips(hidden) } else { data.head_id.into_iter().collect() };
    std::thread::spawn(move || {
        if let Err(e) = walk(&workdir, tips, skip, count, &tx) {
            let _ = tx.send(LoadMsg::Failed(e.to_string()));
        }
    });
    rx
}

/// Stream the history with `git log --date-order`: newest first, but a commit always comes
/// before its parents (gix's time-sorted walk can misorder commits made in the same second, which
/// rebases and scripts do all the time). The tips go through stdin, so hundreds of tags don't hit
/// the Windows command-line limit.
fn walk(workdir: &Path, tips: Vec<ObjectId>, skip: usize, limit: usize, tx: &mpsc::Sender<LoadMsg>) -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    if tips.is_empty() {
        let _ = tx.send(LoadMsg::Done { truncated: false });
        return Ok(());
    }
    let mut child = Command::new("git")
        .current_dir(workdir)
        .args(["-c", "log.showSignature=false", "log", "--date-order", "--stdin", "--no-color", "--encoding=UTF-8"])
        .arg(format!("--skip={skip}"))
        .arg(format!("--max-count={limit}"))
        // no %b: commit bodies are read when one is shown (saves memory on big histories)
        .arg("--format=%H%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%ci%x1f%s%x1e")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("couldn't run git log")?;
    if let Some(mut stdin) = child.stdin.take() {
        let list: String = tips.iter().map(|t| format!("{t}\n")).collect();
        // write on a thread: a huge list must not block while git fills its stdout
        std::thread::spawn(move || {
            let _ = stdin.write_all(list.as_bytes());
        });
    }
    let stdout = child.stdout.take().context("no stdout")?;
    let mut r = BufReader::with_capacity(1 << 16, stdout);
    let mut batch = Vec::with_capacity(BATCH);
    let mut count = 0usize;
    let mut rec = Vec::new();
    let mut names: HashMap<String, Arc<str>> = HashMap::new();
    loop {
        rec.clear();
        if r.read_until(0x1e, &mut rec)? == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&rec);
        let text = text.trim_start_matches('\n').trim_end_matches('\u{1e}');
        if text.is_empty() {
            continue;
        }
        let Some(c) = parse_record(text, &mut names) else { continue };
        batch.push(c);
        count += 1;
        // first batch small so the screen fills instantly
        if batch.len() >= if count <= 300 { 300 } else { BATCH } && tx.send(LoadMsg::Batch(std::mem::take(&mut batch))).is_err() {
            let _ = child.kill();
            return Ok(()); // UI closed
        }
    }
    let _ = child.wait();
    if !batch.is_empty() {
        let _ = tx.send(LoadMsg::Batch(batch));
    }
    let _ = tx.send(LoadMsg::Done { truncated: count >= limit });
    Ok(())
}

/// One `git log` record: id, parents, author, email, time, tz, subject, body (0x1f separated).
fn parse_record(text: &str, names: &mut HashMap<String, Arc<str>>) -> Option<CommitInfo> {
    let mut intern = |s: &str| -> Arc<str> {
        if let Some(a) = names.get(s) {
            return a.clone();
        }
        let a: Arc<str> = s.into();
        names.insert(s.to_string(), a.clone());
        a
    };
    let f: Vec<&str> = text.splitn(8, '\u{1f}').collect();
    if f.len() < 7 {
        return None;
    }
    let id = ObjectId::from_hex(f[0].trim().as_bytes()).ok()?;
    let parents = f[1].split_whitespace().filter_map(|p| ObjectId::from_hex(p.as_bytes()).ok()).collect();
    let tz = {
        // %ci = "2026-01-01 10:00:00 +0700": the offset is the last word
        let z = f[5].split_whitespace().last().unwrap_or("");
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let d: String = z.chars().filter(char::is_ascii_digit).collect();
        let (h, m) = (d.get(..2).and_then(|x| x.parse::<i32>().ok()).unwrap_or(0), d.get(2..4).and_then(|x| x.parse::<i32>().ok()).unwrap_or(0));
        sign * (h * 3600 + m * 60)
    };
    Some(CommitInfo {
        short: id.to_hex_with_len(7).to_string(),
        id,
        parents,
        // a tab in a subject would vanish on screen: show it as a space
        summary: f[6].trim().replace('\t', " "),
        body: f.get(7).map(|b| b.trim().to_string()).unwrap_or_default(),
        author: intern(f[2]),
        time: f[4].trim().parse().unwrap_or(0),
        tz,
    })
}

/// Blocking load of everything (used by `--snapshot` and `--graph-png`).
pub fn load(path: &Path, limit: usize) -> Result<RepoData> {
    let mut data = open(path)?;
    let rx = spawn_history(&data, limit, true, &data.hidden_remotes(&crate::sys::graph_remotes(&data.workdir)));
    let mut got_ab = false;
    let mut done = false;
    while !(done && got_ab) {
        let Ok(msg) = rx.recv() else { break };
        match msg {
            LoadMsg::Done { .. } | LoadMsg::Failed(_) => done = true,
            LoadMsg::AheadBehind(..) => got_ab = true,
            _ => {}
        }
        if let Some(b) = data.apply(msg) {
            data.append(b);
        }
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::{RefInfo, RefKind, RepoData};
    use std::collections::HashMap;

    fn data(remotes: &[&str], refs: &[(&str, RefKind, u8)], push_default: Option<&str>) -> RepoData {
        let id = |n: u8| {
            let mut b = [0u8; 20];
            b[0] = n;
            gix::ObjectId::from_bytes_or_panic(&b)
        };
        RepoData {
            remote_names: remotes.iter().map(|s| s.to_string()).collect(),
            refs: refs.iter().map(|(n, k, t)| RefInfo { name: n.to_string(), kind: *k, target: id(*t) }).collect(),
            push_default: push_default.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn only_the_default_remote_is_drawn_at_first() {
        let refs = [("develop", RefKind::Local, 1), ("origin/develop", RefKind::Remote, 1), ("template/develop", RefKind::Remote, 2), ("template/fix/a", RefKind::Remote, 3)];
        let d = data(&["origin", "template"], &refs, None);
        let none = HashMap::new();
        assert_eq!(d.hidden_remotes(&none), vec!["template".to_string()]);
        // template's branches are not followed, origin's are
        assert_eq!(d.tips(&d.hidden_remotes(&none)).len(), 1);
        // the user turns template on, and origin off
        let mine = HashMap::from([("template".to_string(), true), ("origin".to_string(), false)]);
        assert_eq!(d.hidden_remotes(&mine), vec!["origin".to_string()]);
        // remote.pushDefault decides which one is the default
        assert_eq!(data(&["origin", "template"], &refs, Some("template")).hidden_remotes(&none), vec!["origin".to_string()]);
        // no default to go by: everything is drawn
        assert!(data(&["fork", "upstream"], &[("fork/x", RefKind::Remote, 1), ("upstream/x", RefKind::Remote, 2)], None).hidden_remotes(&none).is_empty());
        // one remote, whatever its name
        assert!(data(&["company"], &[("company/x", RefKind::Remote, 1)], None).hidden_remotes(&none).is_empty());
    }

    #[test]
    fn a_remote_name_with_a_slash_keeps_its_branches() {
        let d = data(&["origin", "team/a"], &[("team/a/feature/x", RefKind::Remote, 1)], None);
        assert_eq!(d.remote_of(&d.refs[0]), Some("team/a"));
        assert!(d.in_remote(&d.refs[0], &["team/a".to_string()]));
        assert!(!d.in_remote(&d.refs[0], &["team".to_string()]));
    }

    #[test]
    fn parses_upstream_track() {
        use super::parse_track;
        assert_eq!(parse_track("ahead 2, behind 1"), Some((2, 1)));
        assert_eq!(parse_track("ahead 3"), Some((3, 0)));
        assert_eq!(parse_track("behind 4"), Some((0, 4)));
        assert_eq!(parse_track(""), Some((0, 0)));
        assert_eq!(parse_track("gone"), None);
    }

    /// `VEGIT_CMP_REPO=/opt/homebrew cargo test -- --ignored upstreams_match_git`: gix vs git.
    #[test]
    #[ignore]
    fn upstreams_match_git() {
        let dir = std::path::PathBuf::from(std::env::var("VEGIT_CMP_REPO").unwrap_or_else(|_| ".".into()));
        let data = super::open(&dir).unwrap();
        let repo = gix::open(&dir).unwrap();
        let mine = super::upstreams_gix(&repo, &data.refs).expect("gix gave up");
        let git = super::read_upstreams(&data.workdir);
        assert_eq!(mine, git);
        eprintln!("{} upstreams identical", git.len());
    }

    #[test]
    fn counts_unpushed_commits_per_branch() {
        use super::{count_from, parse_parents};
        let h = |n: u8| format!("{n:040x}");
        // local-only commits: 3 -> 2 -> (1 is on the remote); 5 -> 4 -> 2 (shares 2 with branch a)
        let out = format!("{} {}\n{} {}\n{} {}\n{} {}\n", h(3), h(2), h(2), h(1), h(5), h(4), h(4), h(2));
        let g = parse_parents(&out);
        let id = |n: u8| gix::ObjectId::from_hex(h(n).as_bytes()).unwrap();
        assert_eq!(count_from(&g, id(3)), 2);
        assert_eq!(count_from(&g, id(5)), 3);
        assert_eq!(count_from(&g, id(1)), 0); // pushed: not in the graph
    }

    use super::natural_cmp;
    use std::cmp::Ordering::*;

    #[test]
    fn parses_log_records() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let mut names = Default::default();
        let c = super::parse_record(&format!("{a}\u{1f}{b}\u{1f}Ann\u{1f}ann@x\u{1f}100\u{1f}1970-01-01 00:01:40 -0130\u{1f}Subject"), &mut names).unwrap();
        assert_eq!((c.summary.as_str(), &*c.author, c.time, c.tz, c.parents.len()), ("Subject", "Ann", 100, -5400, 1));
        let d = super::parse_record(&format!("{b}\u{1f}\u{1f}Ann\u{1f}ann@x\u{1f}1\u{1f}x +0000\u{1f}S"), &mut names).unwrap();
        assert!(std::sync::Arc::ptr_eq(&c.author, &d.author)); // shared
        assert!(super::parse_record("junk", &mut names).is_none());
    }

    #[test]
    fn natural_order() {
        assert_eq!(natural_cmp("7.0.2", "7.0.21"), Less);
        assert_eq!(natural_cmp("7.0.21", "7.0.3"), Greater);
        assert_eq!(natural_cmp("v1.10", "v1.9"), Greater);
        assert_eq!(natural_cmp("a", "a"), Equal);
    }
}
