//! Working tree status (`git status --porcelain=v2 -z`) and in-progress operations
//! (merge / rebase / cherry-pick / revert / bisect) read from the git dir.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver};

use gix::bstr::ByteSlice;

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
    /// Counted for these paths only: the others keep their numbers.
    pub only: Option<Vec<String>>,
}

/// Count the changed lines on a thread. `git diff --numstat` reads every changed file and is
/// the slow part of a status (most of a second on a big working tree), so the list shows first.
/// `only`: count just these paths (after vegit staged them, the rest did not change).
pub fn spawn_counts(workdir: &Path, untracked: Vec<String>, only: Option<Vec<String>>) -> Receiver<Counts> {
    let (tx, rx) = mpsc::channel();
    let workdir = workdir.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(counts(&workdir, &untracked, only));
    });
    rx
}

fn counts(workdir: &Path, untracked: &[String], only: Option<Vec<String>>) -> Counts {
    // `diff-files`, not `diff`: `git diff` refreshes and rewrites the index (even with
    // GIT_OPTIONAL_LOCKS=0), which would fight a stage running at the same time over index.lock
    let mut u_args = vec!["diff-files", "--numstat", "-z", "--no-ext-diff"];
    let mut s_args = vec!["diff", "--cached", "--numstat", "-z", "-M", "--no-ext-diff"];
    if let Some(paths) = &only {
        for a in [&mut u_args, &mut s_args] {
            a.push("--");
            a.extend(paths.iter().map(String::as_str));
        }
    }
    let (u, s) = std::thread::scope(|sc| {
        let u = sc.spawn(|| git::run(workdir, &u_args));
        let s = sc.spawn(|| git::run(workdir, &s_args));
        let done = |h: std::thread::ScopedJoinHandle<'_, git::Out>| h.join().unwrap_or_default();
        (done(u), done(s))
    });
    let mut c = Counts { unstaged: parse_numstat(&u.stdout), staged: parse_numstat(&s.stdout), only };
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

/// Read the status without the line counts: in vegit itself (no git process, which costs
/// ~100 ms each on Windows), with `git status` when that fails.
pub fn load(workdir: &Path, git_dir: &Path) -> Status {
    match load_in_process(workdir) {
        Ok(mut st) => {
            finish(&mut st, workdir, git_dir);
            st
        }
        Err(_) => load_cli(workdir, git_dir),
    }
}

/// The same as `git status --porcelain=v2 -z --untracked-files=all`, read with gix.
fn load_in_process(workdir: &Path) -> anyhow::Result<Status> {
    use gix::diff::index::ChangeRef;
    use gix::status::index_worktree::Item as Worktree;
    use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};

    let repo = gix::open(workdir)?;
    let blank = |path: String| Entry { path, orig: None, x: '.', y: '.', untracked: false, conflict: false };
    let mut tracked: std::collections::BTreeMap<String, Entry> = Default::default();
    let mut untracked: Vec<Entry> = Vec::new();
    let mut conflicts: Vec<(String, char, char)> = Vec::new();
    let items = repo
        .status(gix::progress::Discard)?
        .untracked_files(gix::status::UntrackedFiles::Files)
        .index_worktree_rewrites(None)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
        .into_iter(None)?;
    for item in items {
        match item? {
            gix::status::Item::TreeIndex(c) => {
                let (path, x, orig) = match &c {
                    ChangeRef::Addition { location, .. } => (location, 'A', None),
                    ChangeRef::Deletion { location, .. } => (location, 'D', None),
                    ChangeRef::Modification { location, previous_entry_mode, entry_mode, .. } => {
                        (location, if mode_kind(*previous_entry_mode) == mode_kind(*entry_mode) { 'M' } else { 'T' }, None)
                    }
                    ChangeRef::Rewrite { source_location, location, copy, .. } => (location, if *copy { 'C' } else { 'R' }, Some(source_location.to_str_lossy().into_owned())),
                };
                let path = path.to_str_lossy().into_owned();
                let e = tracked.entry(path.clone()).or_insert_with(|| blank(path));
                e.x = x;
                e.orig = orig;
            }
            gix::status::Item::IndexWorktree(Worktree::Modification { rela_path, status, .. }) => {
                let path = rela_path.to_str_lossy().into_owned();
                let y = match status {
                    EntryStatus::Conflict { summary, .. } => {
                        let (x, y) = conflict_letters(summary);
                        conflicts.push((path, x, y));
                        continue;
                    }
                    EntryStatus::Change(Change::Removed) => 'D',
                    EntryStatus::Change(Change::Type { .. }) => 'T',
                    EntryStatus::Change(Change::Modification { .. }) => 'M',
                    EntryStatus::Change(Change::SubmoduleModification(s)) => {
                        if s.is_dirty() == Some(false) {
                            continue;
                        }
                        'M'
                    }
                    EntryStatus::NeedsUpdate(_) => continue,
                    EntryStatus::IntentToAdd => 'A',
                };
                tracked.entry(path.clone()).or_insert_with(|| blank(path)).y = y;
            }
            gix::status::Item::IndexWorktree(Worktree::DirectoryContents { entry, .. }) => {
                if entry.status != gix::dir::entry::Status::Untracked {
                    continue;
                }
                let mut path = entry.rela_path.to_str_lossy().into_owned();
                if matches!(entry.disk_kind, Some(gix::dir::entry::Kind::Directory | gix::dir::entry::Kind::Repository)) {
                    path.push('/');
                }
                untracked.push(Entry { path, orig: None, x: '?', y: '?', untracked: true, conflict: false });
            }
            gix::status::Item::IndexWorktree(Worktree::Rewrite { .. }) => {}
        }
    }
    for (path, x, y) in conflicts {
        let e = tracked.entry(path.clone()).or_insert_with(|| blank(path));
        (e.x, e.y, e.orig, e.conflict) = (x, y, None, true);
    }
    // intent-to-add files are "not staged" for git, though the index holds them (a "both added"
    // conflict is `AA` too: it stays)
    for e in tracked.values_mut() {
        if e.y == 'A' && e.x == 'A' && !e.conflict {
            e.x = '.';
        }
    }
    let mut st = Status { workdir: workdir.to_path_buf(), ..Default::default() };
    st.entries = tracked.into_values().collect();
    st.entries.extend(untracked);
    st.entries.sort_by(|a, b| a.path.cmp(&b.path));
    if st.entries.iter().any(|e| e.untracked) {
        st.untracked_dirs = untracked_dirs(&repo, &st.entries)?;
    }
    if st.entries.iter().any(|e| e.x == 'A' || e.x == 'D') {
        st.head_dirs = head_dirs(&repo)?;
    }
    Ok(st)
}

fn mode_kind(m: gix::index::entry::Mode) -> u8 {
    if m == gix::index::entry::Mode::SYMLINK {
        1
    } else if m == gix::index::entry::Mode::COMMIT {
        2
    } else {
        0
    }
}

/// The letters git prints for an unmerged path.
fn conflict_letters(c: gix::status::plumbing::index_as_worktree::Conflict) -> (char, char) {
    use gix::status::plumbing::index_as_worktree::Conflict::*;
    match c {
        BothDeleted => ('D', 'D'),
        AddedByUs => ('A', 'U'),
        DeletedByThem => ('U', 'D'),
        AddedByThem => ('U', 'A'),
        DeletedByUs => ('D', 'U'),
        BothAdded => ('A', 'A'),
        BothModified => ('U', 'U'),
    }
}

/// Folders that are new as a whole (`git status --untracked-files=normal` lists them as
/// `dir/`): the outermost folder of an untracked file that holds no tracked file; an untracked
/// entry that is itself a folder (a repository inside this one: `inner/`) counts too.
fn untracked_dirs(repo: &gix::Repository, entries: &[Entry]) -> anyhow::Result<HashSet<String>> {
    let index = repo.index_or_empty()?;
    let mut tracked_dirs: HashSet<&str> = HashSet::new();
    for e in index.entries() {
        let Ok(p) = e.path(&index).to_str() else { continue };
        let mut p = p;
        while let Some(i) = p.rfind('/') {
            p = &p[..i];
            if !tracked_dirs.insert(p) {
                break;
            }
        }
    }
    let mut out = HashSet::new();
    for e in entries.iter().filter(|e| e.untracked) {
        let path = e.path.trim_end_matches('/');
        // the folders above it, outermost first, then the entry itself when it is a folder
        let mut dirs: Vec<&str> = path.match_indices('/').map(|(i, _)| &path[..i]).collect();
        if e.path.ends_with('/') {
            dirs.push(path);
        }
        if let Some(d) = dirs.into_iter().find(|d| !tracked_dirs.contains(d)) {
            out.insert(d.to_string());
        }
    }
    Ok(out)
}

/// Folders in the last commit (`git ls-tree -r -d HEAD`), kept while HEAD's tree stays the same.
fn head_dirs(repo: &gix::Repository) -> anyhow::Result<HashSet<String>> {
    static CACHE: Mutex<Option<(PathBuf, gix::ObjectId, HashSet<String>)>> = Mutex::new(None);
    let Ok(tree) = repo.head_tree() else { return Ok(HashSet::new()) };
    let key = (repo.git_dir().to_path_buf(), tree.id);
    if let Ok(c) = CACHE.lock()
        && let Some((g, id, dirs)) = c.as_ref()
        && (g, id) == (&key.0, &key.1)
    {
        return Ok(dirs.clone());
    }
    let mut rec = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut rec)?;
    // a submodule is listed too, as `git ls-tree -r -d` does
    let dirs: HashSet<String> = rec.records.iter().filter(|r| r.mode.is_tree() || r.mode.is_commit()).map(|r| r.filepath.to_str_lossy().into_owned()).collect();
    if let Ok(mut c) = CACHE.lock() {
        *c = Some((key.0, key.1, dirs.clone()));
    }
    Ok(dirs)
}

/// What git itself prints (the fallback, and what the in-process read is checked against).
pub fn load_cli(workdir: &Path, git_dir: &Path) -> Status {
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
    finish(&mut st, workdir, git_dir);
    st
}

/// The operation in progress (merge, rebase…), read from the git dir.
fn finish(st: &mut Status, workdir: &Path, git_dir: &Path) {
    st.op = detect_op(workdir, git_dir);
    if st.op.is_none() && (st.conflicts() > 0 || st.entries.iter().any(|e| e.in_staged())) && git_dir.join("SQUASH_MSG").exists() {
        st.op = Some(Op { kind: OpKind::SquashMerge, step: None, head_name: String::new(), onto: String::new() });
    }
    st.bisecting = git_dir.join("BISECT_LOG").exists();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What both reads must agree on.
    fn view(st: &Status) -> (Vec<(String, Option<String>, char, char, bool, bool)>, Vec<String>, Vec<String>) {
        let entries = st.entries.iter().map(|e| (e.path.clone(), e.orig.clone(), e.x, e.y, e.untracked, e.conflict)).collect();
        let mut ud: Vec<String> = st.untracked_dirs.iter().cloned().collect();
        let mut hd: Vec<String> = st.head_dirs.iter().cloned().collect();
        ud.sort();
        hd.sort();
        (entries, ud, hd)
    }

    fn assert_same(dir: &Path) {
        let git_dir = dir.join(".git");
        let fast = load_in_process(dir).unwrap();
        let slow = load_cli(dir, &git_dir);
        assert!(slow.error.is_none(), "{:?}", slow.error);
        let (f, s) = (view(&fast), view(&slow));
        let only_fast: Vec<_> = f.0.iter().filter(|e| !s.0.contains(e)).collect();
        let only_git: Vec<_> = s.0.iter().filter(|e| !f.0.contains(e)).collect();
        assert!(only_fast.is_empty() && only_git.is_empty(), "gix only: {only_fast:#?}\ngit only: {only_git:#?}");
        assert_eq!(f.1, s.1, "untracked folders");
        if s.0.iter().any(|e| e.2 == 'A' || e.2 == 'D') {
            assert_eq!(f.2, s.2, "folders in HEAD");
        }
    }

    #[test]
    fn in_process_status_matches_git() {
        let dir = std::env::temp_dir().join(format!("vegit-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("old/deep")).unwrap();
        let git = |args: &[&str]| {
            let o = std::process::Command::new("git").current_dir(&dir).args(args).output().unwrap();
            assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        };
        let write = |p: &str, s: &str| {
            let f = dir.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "t"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "core.autocrlf", "false"]);
        let body: String = (0..40).map(|i| format!("line {i} of a file that is long enough to be renamed\n")).collect();
        for f in ["keep.txt", "mod.txt", "staged.txt", "both.txt", "gone.txt", "rm-staged.txt", "old/deep/a.txt", "conf.txt"] {
            write(f, &format!("{f}\n{body}"));
        }
        git(&["add", "."]);
        // a submodule that was never checked out: an empty folder, its commit in the tree
        std::fs::create_dir_all(dir.join("libs/sub")).unwrap();
        git(&["update-index", "--add", "--cacheinfo", "160000,1111111111111111111111111111111111111111,libs/sub"]);
        git(&["commit", "-qm", "init"]);
        git(&["checkout", "-q", "-b", "other"]);
        write("conf.txt", "theirs\n");
        git(&["commit", "-qam", "theirs"]);
        git(&["checkout", "-q", "main"]);
        write("conf.txt", "ours\n");
        git(&["commit", "-qam", "ours"]);
        // both branches add the same new file: a "both added" (AA) conflict
        git(&["checkout", "-q", "other"]);
        write("added-both.txt", "theirs\n");
        git(&["add", "added-both.txt"]);
        git(&["commit", "-qm", "theirs adds"]);
        git(&["checkout", "-q", "main"]);
        write("added-both.txt", "ours\n");
        git(&["add", "added-both.txt"]);
        git(&["commit", "-qm", "ours adds"]);
        let _ = std::process::Command::new("git").current_dir(&dir).args(["merge", "-q", "other"]).output();
        write("mod.txt", "changed\n");
        write("staged.txt", "staged\n");
        git(&["add", "staged.txt"]);
        write("both.txt", "first\n");
        git(&["add", "both.txt"]);
        write("both.txt", "second\n");
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        git(&["rm", "-q", "rm-staged.txt"]);
        git(&["mv", "old/deep/a.txt", "moved.txt"]);
        write("new.txt", "n\n");
        git(&["add", "new.txt"]);
        write("ita.txt", "i\n");
        git(&["add", "-N", "ita.txt"]);
        write("untracked.txt", "u\n");
        write("fresh/dir/x.txt", "x\n");
        write("old/y.txt", "y\n");
        // an untracked repository inside: `? inner/`, a new folder
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        let o = std::process::Command::new("git").current_dir(dir.join("inner")).args(["init", "-q"]).output().unwrap();
        assert!(o.status.success());
        let got = view(&load_cli(&dir, &dir.join(".git"))).0;
        let has = |p: &str, x: char, y: char| got.iter().any(|e| e.0 == p && e.2 == x && e.3 == y);
        assert!(has("conf.txt", 'U', 'U') && has("moved.txt", 'R', '.') && has("ita.txt", '.', 'A') && has("both.txt", 'M', 'M'), "{got:#?}");
        assert!(has("added-both.txt", 'A', 'A') && has("inner/", '?', '?'), "{got:#?}");
        assert!(has("gone.txt", '.', 'D') && has("rm-staged.txt", 'D', '.') && has("fresh/dir/x.txt", '?', '?'), "{got:#?}");
        assert_same(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `VEGIT_CMP_REPO=<repo> cargo test -- --ignored status_matches_git_on` checks a real repo.
    #[test]
    #[ignore]
    fn status_matches_git_on_a_real_repo() {
        let Some(dir) = std::env::var_os("VEGIT_CMP_REPO") else { return };
        let dir = PathBuf::from(dir);
        let t = std::time::Instant::now();
        let _ = load_in_process(&dir).unwrap();
        let fast = t.elapsed();
        let t = std::time::Instant::now();
        let _ = load_cli(&dir, &dir.join(".git"));
        println!("gix {fast:?} | git {:?}", t.elapsed());
        assert_same(&dir);
    }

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
