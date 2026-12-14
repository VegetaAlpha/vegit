//! Working tree status (`git status --porcelain=v2 -z`) and in-progress operations
//! (merge / rebase / cherry-pick / revert / bisect) read from the git dir.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};

use crate::git;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    /// Old path of a staged rename.
    pub orig: Option<String>,
    /// Index status (`.` = unchanged), e.g. 'M' 'A' 'D' 'R'.
    pub x: char,
    /// Worktree status.
    pub y: char,
    pub untracked: bool,
    pub conflict: bool,
}

impl Entry {
    pub fn in_unstaged(&self) -> bool {
        self.untracked || self.conflict || self.y != '.'
    }
    pub fn in_staged(&self) -> bool {
        !self.untracked && !self.conflict && self.x != '.'
    }
    /// Status letter shown in the gutter for one side: `? A M D R U`.
    pub fn letter(&self, staged: bool) -> char {
        if self.conflict {
            return 'U';
        }
        if self.untracked {
            return '?';
        }
        let c = if staged { self.x } else { self.y };
        match c {
            'C' => 'A',
            'T' => 'M',
            // `git add -N` (intent to add) shows as A in the worktree column
            c => c,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Merge,
    /// `git merge --squash` that stopped on conflicts (no MERGE_HEAD, only SQUASH_MSG).
    SquashMerge,
    Rebase,
    CherryPick,
    Revert,
}

#[derive(Debug, Clone)]
pub struct Op {
    pub kind: OpKind,
    /// Rebase: step `done` of `total`.
    pub step: Option<(usize, usize)>,
    /// Rebase: the branch being rebased / onto (short names when available).
    pub head_name: String,
    pub onto: String,
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub entries: Vec<Entry>,
    /// `(adds, dels)` per path, unstaged / staged side.
    pub counts_u: HashMap<String, (usize, usize)>,
    pub counts_s: HashMap<String, (usize, usize)>,
    pub op: Option<Op>,
    pub bisecting: bool,
    pub error: Option<String>,
    /// Folders git reports as wholly untracked (`?? dir/`).
    pub untracked_dirs: std::collections::HashSet<String>,
    /// Folders that exist in HEAD.
    pub head_dirs: std::collections::HashSet<String>,
    pub workdir: std::path::PathBuf,
}

impl Status {
    pub fn unstaged(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.in_unstaged())
    }
    pub fn staged(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.in_staged())
    }
    pub fn change_count(&self) -> usize {
        self.entries.len()
    }
    pub fn conflicts(&self) -> usize {
        self.entries.iter().filter(|e| e.conflict).count()
    }
    /// The folder (or one of its parents) is untracked as a whole.
    pub fn is_untracked_dir(&self, path: &str) -> bool {
        let mut p = path;
        loop {
            if self.untracked_dirs.contains(p) {
                return true;
            }
            match p.rfind('/') {
                Some(i) => p = &p[..i],
                None => return false,
            }
        }
    }

    pub fn get(&self, path: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.path == path)
    }
}

pub fn parse_porcelain(z: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut it = z.split('\0').peekable();
    while let Some(rec) = it.next() {
        if rec.is_empty() {
            continue;
        }
        let kind = rec.as_bytes()[0];
        match kind {
            b'1' | b'2' | b'u' => {
                // fields are space separated; the path is the rest after a fixed count
                let n_fields = match kind {
                    b'1' => 8,
                    b'2' => 9,
                    _ => 10,
                };
                let parts: Vec<&str> = rec.splitn(n_fields + 1, ' ').collect();
                if parts.len() < n_fields + 1 {
                    continue;
                }
                let xy: Vec<char> = parts[1].chars().collect();
                let path = parts[n_fields].to_string();
                let orig = if kind == b'2' { it.next().map(str::to_string) } else { None };
                out.push(Entry {
                    path,
                    orig,
                    x: xy.first().copied().unwrap_or('.'),
                    y: xy.get(1).copied().unwrap_or('.'),
                    untracked: false,
                    conflict: kind == b'u',
                });
            }
            b'?' => out.push(Entry { path: rec[2..].to_string(), orig: None, x: '?', y: '?', untracked: true, conflict: false }),
            _ => {}
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn parse_numstat(z: &str) -> HashMap<String, (usize, usize)> {
    let mut m = HashMap::new();
    let mut it = z.split('\0');
    while let Some(rec) = it.next() {
        if rec.is_empty() {
            continue;
        }
        let mut f = rec.splitn(3, '\t');
        let a = f.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        let d = f.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        let p = f.next().unwrap_or("");
        let path = if p.is_empty() {
            // rename: "\0old\0new"
            let _old = it.next();
            it.next().unwrap_or("").to_string()
        } else {
            p.to_string()
        };
        m.insert(path, (a, d));
    }
    m
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn short_ref(s: &str) -> String {
    s.trim_start_matches("refs/heads/").to_string()
}

pub fn detect_op(workdir: &Path, git_dir: &Path) -> Option<Op> {
    let rm = git_dir.join("rebase-merge");
    let ra = git_dir.join("rebase-apply");
    if rm.is_dir() || ra.is_dir() {
        let d = if rm.is_dir() { rm } else { ra };
        let num = |f: &str| read(&d.join(f)).parse::<usize>().ok();
        let step = match (num("msgnum").or(num("next")), num("end").or(num("last"))) {
            (Some(a), Some(b)) => Some((a, b)),
            _ => None,
        };
        let onto_id = read(&d.join("onto"));
        let onto = git::ok(workdir, &["name-rev", "--name-only", "--exclude=refs/tags/*", &onto_id])
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty() && s != "undefined")
            .unwrap_or_else(|| onto_id.chars().take(7).collect());
        return Some(Op { kind: OpKind::Rebase, step, head_name: short_ref(&read(&d.join("head-name"))), onto });
    }
    let kind = if git_dir.join("MERGE_HEAD").exists() {
        OpKind::Merge
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        OpKind::CherryPick
    } else if git_dir.join("REVERT_HEAD").exists() {
        OpKind::Revert
    } else {
        return None;
    };
    Some(Op { kind, step: None, head_name: String::new(), onto: String::new() })
}

/// `(adds, dels)` per path of both sides, read apart from the status (see `spawn_counts`).
#[derive(Debug, Default)]
pub struct Counts {
    pub unstaged: HashMap<String, (usize, usize)>,
    pub staged: HashMap<String, (usize, usize)>,
}

/// Count the changed lines on a thread. `git diff --numstat` reads every changed file and is
/// the slow part of a status (most of a second on a big working tree), so the list shows first.
pub fn spawn_counts(workdir: &Path, untracked: Vec<String>) -> Receiver<Counts> {
    let (tx, rx) = mpsc::channel();
    let workdir = workdir.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(counts(&workdir, &untracked));
    });
    rx
}

fn counts(workdir: &Path, untracked: &[String]) -> Counts {
    // `diff-files`, not `diff`: `git diff` refreshes and rewrites the index (even with
    // GIT_OPTIONAL_LOCKS=0), which would fight a stage running at the same time over index.lock
    let (u, s) = std::thread::scope(|sc| {
        let u = sc.spawn(|| git::run(workdir, &["diff-files", "--numstat", "-z", "--no-ext-diff"]));
        let s = sc.spawn(|| git::run(workdir, &["diff", "--cached", "--numstat", "-z", "-M", "--no-ext-diff"]));
        let done = |h: std::thread::ScopedJoinHandle<'_, git::Out>| h.join().unwrap_or_default();
        (done(u), done(s))
    });
    let mut c = Counts { unstaged: parse_numstat(&u.stdout), staged: parse_numstat(&s.stdout) };
    for path in untracked {
        let p = workdir.join(path);
        if let Ok(meta) = std::fs::metadata(&p)
            && meta.len() < 2_000_000
            && let Ok(b) = std::fs::read(&p)
            && !b.iter().take(8000).any(|c| *c == 0)
        {
            let n = b.iter().filter(|c| **c == b'\n').count() + usize::from(!b.is_empty() && !b.ends_with(b"\n"));
            c.unstaged.insert(path.clone(), (n, 0));
        }
    }
    c
}

/// Read the status without the line counts (runs a few fast git commands).
pub fn load(workdir: &Path, git_dir: &Path) -> Status {
    let mut st = Status { workdir: workdir.to_path_buf(), ..Default::default() };
    let mut c = git::command(workdir, &["status", "--porcelain=v2", "-z", "--untracked-files=all"]);
    // don't fight other git processes over index.lock just to read
    c.env("GIT_OPTIONAL_LOCKS", "0");
    let o = git::run_with(c, None);
    if !o.ok {
        st.error = Some(o.error_line());
        return st;
    }
    st.entries = parse_porcelain(&o.stdout);
    if !st.entries.is_empty() {
        // the follow-up reads do not depend on each other: run them at once (each git costs
        // ~100 ms on a Windows machine with an antivirus — in a row they added up)
        let untracked = st.entries.iter().any(|e| e.untracked);
        let added = st.entries.iter().any(|e| e.x == 'A' || e.x == 'D');
        let (dirs, head_dirs) = std::thread::scope(|sc| {
            // folders that are new as a whole ("normal" lists them as `dir/`)
            let dirs = untracked.then(|| {
                sc.spawn(|| {
                    let mut c = git::command(workdir, &["status", "--porcelain=v2", "-z", "--untracked-files=normal"]);
                    c.env("GIT_OPTIONAL_LOCKS", "0");
                    git::run_with(c, None)
                })
            });
            let head_dirs = added.then(|| sc.spawn(|| git::run(workdir, &["ls-tree", "-r", "-d", "--name-only", "HEAD"])));
            let done = |h: std::thread::ScopedJoinHandle<'_, git::Out>| h.join().unwrap_or_default();
            (dirs.map(done), head_dirs.map(done))
        });
        if let Some(o) = dirs {
            for rec in o.stdout.split('\0') {
                if let Some(d) = rec.strip_prefix("? ").and_then(|p| p.strip_suffix('/')) {
                    st.untracked_dirs.insert(d.to_string());
                }
            }
        }
        if let Some(o) = head_dirs {
            st.head_dirs = o.stdout.lines().map(str::to_string).collect();
        }
    }
    st.op = detect_op(workdir, git_dir);
    if st.op.is_none() && (st.conflicts() > 0 || st.entries.iter().any(|e| e.in_staged())) && git_dir.join("SQUASH_MSG").exists() {
        st.op = Some(Op { kind: OpKind::SquashMerge, step: None, head_name: String::new(), onto: String::new() });
    }
    st.bisecting = git_dir.join("BISECT_LOG").exists();
    st
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_v2() {
        let z = "1 .M N... 100644 100644 100644 aaa bbb src/a b.rs\0\
2 R. N... 100644 100644 100644 aaa bbb R100 new.rs\0old.rs\0\
u UU N... 100644 100644 100644 100644 a b c conf.rs\0\
? new dir/x.txt\0\
1 A. N... 000000 100644 100644 000 bbb added.rs\0";
        let e = parse_porcelain(z);
        assert_eq!(e.len(), 5);
        let a = e.iter().find(|x| x.path == "src/a b.rs").unwrap();
        assert!(a.in_unstaged() && !a.in_staged() && a.letter(false) == 'M');
        let r = e.iter().find(|x| x.path == "new.rs").unwrap();
        assert_eq!((r.orig.as_deref(), r.letter(true), r.in_unstaged()), (Some("old.rs"), 'R', false));
        let c = e.iter().find(|x| x.path == "conf.rs").unwrap();
        assert!(c.conflict && c.in_unstaged() && !c.in_staged() && c.letter(false) == 'U');
        let u = e.iter().find(|x| x.path == "new dir/x.txt").unwrap();
        assert!(u.untracked && u.letter(false) == '?');
        assert_eq!(e.iter().find(|x| x.path == "added.rs").unwrap().letter(true), 'A');
    }

    #[test]
    fn numstat_with_rename() {
        let m = parse_numstat("3\t1\ta.rs\0-\t-\timg.png\00\t0\t\0old.rs\0new.rs\0");
        assert_eq!(m.get("a.rs"), Some(&(3, 1)));
        assert_eq!(m.get("img.png"), Some(&(0, 0)));
        assert_eq!(m.get("new.rs"), Some(&(0, 0)));
    }
}
