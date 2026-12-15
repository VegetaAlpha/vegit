//! The Changes view: unstaged / staged lists as folder trees, staging files, folders, hunks and
//! single lines, discarding, and the conflict resolver.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::app::{App, Focus};
use crate::diff::{self, FileDiff, LineKind};
use crate::git;
use crate::ops::After;
use crate::patch;
use crate::popup::{Act, confirm};
use crate::status::{Entry, Status};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Side {
    Unstaged,
    Staged,
}

impl Side {
    pub fn staged(self) -> bool {
        self == Side::Staged
    }
    pub fn focus(self) -> Focus {
        if self.staged() { Focus::Staged } else { Focus::Unstaged }
    }
}

#[derive(Clone, Debug)]
pub enum CItem {
    /// `path` without the trailing slash; `files` are indexes into `Status::entries`.
    Dir { key: String, path: String, label: String, depth: usize, closed: bool, files: Vec<usize> },
    File { key: String, entry: usize, depth: usize, label: String },
}

impl CItem {
    pub fn key(&self) -> &str {
        match self {
            CItem::Dir { key, .. } | CItem::File { key, .. } => key,
        }
    }
    pub fn is_dir(&self) -> bool {
        matches!(self, CItem::Dir { .. })
    }
    /// Paths of the files the row stands for.
    pub fn paths(&self, st: &Status) -> Vec<String> {
        match self {
            CItem::Dir { files, .. } => files.iter().map(|&i| st.entries[i].path.clone()).collect(),
            CItem::File { entry, .. } => vec![st.entries[*entry].path.clone()],
        }
    }
}

/// Build the rows for one side: folders first, single-child chains compacted (`src/ui/`).
pub fn build_items(st: &Status, side: Side, tree: bool, closed: &HashSet<String>) -> Vec<CItem> {
    let idx: Vec<usize> = (0..st.entries.len())
        .filter(|&i| if side.staged() { st.entries[i].in_staged() } else { st.entries[i].in_unstaged() })
        .collect();
    if !tree {
        return idx.iter().map(|&i| CItem::File { key: st.entries[i].path.clone(), entry: i, depth: 0, label: st.entries[i].path.clone() }).collect();
    }
    #[derive(Default)]
    struct Node {
        dirs: std::collections::BTreeMap<String, Node>,
        files: Vec<usize>,
    }
    fn collect(n: &Node, out: &mut Vec<usize>) {
        for c in n.dirs.values() {
            collect(c, out);
        }
        out.extend(&n.files);
    }
    let mut root = Node::default();
    for &i in &idx {
        let p = &st.entries[i].path;
        let mut n = &mut root;
        let parts: Vec<&str> = p.trim_end_matches('/').split('/').collect();
        for d in &parts[..parts.len() - 1] {
            n = n.dirs.entry(d.to_string()).or_default();
        }
        n.files.push(i);
    }
    fn walk(n: &Node, prefix: &str, depth: usize, st: &Status, closed: &HashSet<String>, side: Side, out: &mut Vec<CItem>) {
        for (name, child) in &n.dirs {
            let (mut label, mut path, mut cur) = (name.clone(), format!("{prefix}{name}"), child);
            while cur.files.is_empty() && cur.dirs.len() == 1 {
                let (nm, c) = cur.dirs.iter().next().expect("one");
                label = format!("{label}/{nm}");
                path = format!("{path}/{nm}");
                cur = c;
            }
            let key = format!("dir:{path}");
            let is_closed = closed.contains(&format!("{}:{key}", if side.staged() { 's' } else { 'u' }));
            let mut files = Vec::new();
            collect(cur, &mut files);
            out.push(CItem::Dir { key, path: path.clone(), label, depth, closed: is_closed, files });
            if !is_closed {
                walk(cur, &format!("{path}/"), depth + 1, st, closed, side, out);
            }
        }
        let mut fs = n.files.clone();
        fs.sort_by(|a, b| st.entries[*a].path.cmp(&st.entries[*b].path));
        for i in fs {
            let p = &st.entries[i].path;
            let label = p.trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_string();
            out.push(CItem::File { key: p.clone(), entry: i, depth, label });
        }
    }
    let mut out = Vec::new();
    walk(&root, "", 0, st, closed, side, &mut out);
    out
}

/// Status letter + explanation for a folder row (only when the folder itself is new / deleted).
/// A folder only gets a letter when the folder itself is new / deleted — not when it merely
/// contains new / deleted files next to tracked ones.
pub fn dir_status(st: &Status, path: &str, files: &[usize], side: Side) -> (char, &'static str) {
    let letters: Vec<char> = files.iter().map(|&i| st.entries[i].letter(side.staged())).collect();
    let all = |c: char| !letters.is_empty() && letters.iter().all(|x| *x == c);
    if all('?') && st.is_untracked_dir(path) {
        ('?', "new folder · untracked")
    } else if all('A') && !st.head_dirs.contains(path) {
        ('A', "new folder (staged)")
    } else if all('D') && !st.workdir.join(path).exists() {
        ('D', "whole folder deleted")
    } else if letters.contains(&'U') {
        (' ', "contains conflicted files")
    } else {
        (' ', "contains changed files")
    }
}

pub fn status_label(c: char) -> &'static str {
    match c {
        '?' => "new file · untracked",
        'A' => "new file (staged)",
        'M' => "modified",
        'D' => "deleted",
        'R' => "renamed",
        'U' => "conflicted",
        _ => "changed",
    }
}

// ---------------------------------------------------------------- conflicts

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Ours,
    Theirs,
    Both,
    BothTheirsFirst,
}

impl Choice {
    pub fn label(self) -> &'static str {
        match self {
            Choice::Ours => "Ours",
            Choice::Theirs => "Theirs",
            Choice::Both => "Both (ours first)",
            Choice::BothTheirsFirst => "Both (theirs first)",
        }
    }
}

#[derive(Clone, Debug)]
pub enum CSeg {
    Ctx(Vec<String>),
    /// `base_label` is Some when the file uses the diff3 style (`||||||| base`).
    Block { ours: Vec<String>, base: Vec<String>, base_label: Option<String>, theirs: Vec<String>, ours_label: String, theirs_label: String, choice: Option<Choice> },
}

impl CSeg {
    pub fn result(&self) -> Vec<String> {
        match self {
            CSeg::Ctx(l) => l.clone(),
            CSeg::Block { ours, theirs, choice, .. } => match choice {
                Some(Choice::Ours) => ours.clone(),
                Some(Choice::Theirs) => theirs.clone(),
                Some(Choice::Both) => [ours.clone(), theirs.clone()].concat(),
                Some(Choice::BothTheirsFirst) => [theirs.clone(), ours.clone()].concat(),
                None => vec![],
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConflictView {
    pub path: String,
    pub segs: Vec<CSeg>,
    /// Index into the blocks (not segs).
    pub cur: usize,
    pub off: usize,
    pub eol: String,
    pub final_eol: bool,
    /// The file is missing on one side (modify/delete conflict).
    pub deleted_note: Option<String>,
}

impl ConflictView {
    pub fn blocks(&self) -> Vec<usize> {
        (0..self.segs.len()).filter(|&i| matches!(self.segs[i], CSeg::Block { .. })).collect()
    }
    pub fn unresolved(&self) -> usize {
        self.segs.iter().filter(|s| matches!(s, CSeg::Block { choice: None, .. })).count()
    }
    pub fn render(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for s in &self.segs {
            match s {
                CSeg::Ctx(l) => lines.extend(l.iter().cloned()),
                CSeg::Block { choice: Some(_), .. } => lines.extend(s.result()),
                CSeg::Block { ours, base, base_label, theirs, ours_label, theirs_label, choice: None } => {
                    lines.push(format!("<<<<<<< {ours_label}").trim_end().to_string());
                    lines.extend(ours.iter().cloned());
                    if let Some(bl) = base_label {
                        lines.push(format!("||||||| {bl}").trim_end().to_string());
                        lines.extend(base.iter().cloned());
                    }
                    lines.push("=======".into());
                    lines.extend(theirs.iter().cloned());
                    lines.push(format!(">>>>>>> {theirs_label}").trim_end().to_string());
                }
            }
        }
        let mut s = lines.join(&self.eol);
        if self.final_eol && !lines.is_empty() {
            s.push_str(&self.eol);
        }
        s
    }
}

pub fn parse_conflict(path: &str, text: &str) -> ConflictView {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" }.to_string();
    let final_eol = text.ends_with('\n');
    let body = text.strip_suffix(&eol).unwrap_or(text);
    let mut segs: Vec<CSeg> = Vec::new();
    let mut ctx: Vec<String> = Vec::new();
    // 0 = outside, 1 = ours, 2 = base, 3 = theirs
    let mut state = 0;
    let (mut ours, mut base, mut theirs) = (vec![], vec![], vec![]);
    let mut ours_label = String::new();
    let mut base_label: Option<String> = None;
    for l in body.split(eol.as_str()) {
        if state == 0 && l.starts_with("<<<<<<<") {
            if !ctx.is_empty() {
                segs.push(CSeg::Ctx(std::mem::take(&mut ctx)));
            }
            ours_label = l.trim_start_matches('<').trim().to_string();
            state = 1;
        } else if state == 1 && l.starts_with("|||||||") {
            base_label = Some(l.trim_start_matches('|').trim().to_string());
            state = 2;
        } else if (state == 1 || state == 2) && l.starts_with("=======") {
            state = 3;
        } else if state == 3 && l.starts_with(">>>>>>>") {
            segs.push(CSeg::Block {
                ours: std::mem::take(&mut ours),
                base: std::mem::take(&mut base),
                base_label: base_label.take(),
                theirs: std::mem::take(&mut theirs),
                ours_label: std::mem::take(&mut ours_label),
                theirs_label: l.trim_start_matches('>').trim().to_string(),
                choice: None,
            });
            state = 0;
        } else {
            match state {
                1 => ours.push(l.to_string()),
                2 => base.push(l.to_string()),
                3 => theirs.push(l.to_string()),
                _ => ctx.push(l.to_string()),
            }
        }
    }
    if !ctx.is_empty() {
        segs.push(CSeg::Ctx(ctx));
    }
    ConflictView { path: path.into(), segs, cur: 0, off: 0, eol, final_eol, deleted_note: None }
}

// ---------------------------------------------------------------- App: Changes view

pub type WorkDiff = Rc<std::result::Result<Option<FileDiff>, String>>;

/// Files the worker reads in one git call.
pub const DIFF_BATCH: usize = 20;

/// A file to read: a staged rename's old path, a new file read from disk.
pub struct DiffFile {
    path: String,
    orig: Option<String>,
    untracked: bool,
}

/// Diffs to read on the worker thread; `generation` drops the answers of a working tree since changed.
pub struct DiffReq {
    generation: u64,
    side: Side,
    workdir: std::path::PathBuf,
    files: Vec<DiffFile>,
}

pub struct DiffDone {
    generation: u64,
    side: Side,
    path: String,
    diff: std::result::Result<Option<FileDiff>, String>,
}

/// Read the asked diffs, the newest request first: it is the file the cursor is on now.
fn diff_worker(rx: Receiver<DiffReq>, tx: Sender<DiffDone>) {
    while let Ok(first) = rx.recv() {
        let mut queue = vec![first];
        queue.extend(rx.try_iter());
        while let Some(req) = queue.pop() {
            for d in read_diffs(req) {
                if tx.send(d).is_err() {
                    return;
                }
            }
            queue.extend(rx.try_iter());
        }
    }
}

fn read_diffs(req: DiffReq) -> Vec<DiffDone> {
    let staged = req.side.staged();
    let mut out = Vec::new();
    let mut spec = Vec::new();
    let mut tracked = Vec::new();
    for f in req.files {
        if f.untracked {
            let d = diff::untracked_diff(&req.workdir, &f.path);
            out.push(DiffDone { generation: req.generation, side: req.side, path: f.path, diff: Ok(Some(d)) });
        } else {
            spec.extend(f.orig);
            spec.push(f.path.clone());
            tracked.push(f.path);
        }
    }
    if tracked.is_empty() {
        return out;
    }
    match diff::work_diffs(&req.workdir, &spec, staged) {
        Ok(list) => {
            let mut by_path: HashMap<String, FileDiff> = list.into_iter().map(|f| (f.path.clone(), f)).collect();
            for path in tracked {
                let diff = Ok(by_path.remove(&path));
                out.push(DiffDone { generation: req.generation, side: req.side, path, diff });
            }
        }
        Err(err) => {
            for path in tracked {
                out.push(DiffDone { generation: req.generation, side: req.side, path, diff: Err(err.to_string()) });
            }
        }
    }
    out
}

impl App {
    pub fn items(&mut self, side: Side) -> Rc<Vec<CItem>> {
        let key = (self.status_gen, self.ch_ver, self.ch_tree);
        if self.ch_cache.as_ref().map(|c| c.0) != Some(key) {
            let u = Rc::new(build_items(&self.status, Side::Unstaged, self.ch_tree, &self.ch_closed));
            let s = Rc::new(build_items(&self.status, Side::Staged, self.ch_tree, &self.ch_closed));
            self.ch_cache = Some((key, u, s));
        }
        let c = self.ch_cache.as_ref().expect("cache");
        if side.staged() { c.2.clone() } else { c.1.clone() }
    }

    /// Index of the selected row (fixing it up when the list changed).
    pub fn sel_index(&mut self, side: Side) -> Option<usize> {
        let items = self.items(side);
        if items.is_empty() {
            return None;
        }
        let (key, idx) = if side.staged() { (&self.sel_s, self.idx_s) } else { (&self.sel_u, self.idx_u) };
        let i = items.iter().position(|it| it.key() == key).unwrap_or(idx.min(items.len() - 1));
        let k = items[i].key().to_string();
        if side.staged() {
            self.sel_s = k;
            self.idx_s = i;
        } else {
            self.sel_u = k;
            self.idx_u = i;
        }
        Some(i)
    }

    pub fn cur_item(&mut self, side: Side) -> Option<CItem> {
        let i = self.sel_index(side)?;
        self.items(side).get(i).cloned()
    }

    pub fn select_item(&mut self, side: Side, i: usize) {
        let items = self.items(side);
        let Some(it) = items.get(i) else { return };
        if side.staged() {
            self.sel_s = it.key().to_string();
            self.idx_s = i;
        } else {
            self.sel_u = it.key().to_string();
            self.idx_u = i;
        }
        self.last_side = side;
        self.ch_follow = true;
    }

    pub fn toggle_dir(&mut self, side: Side, key: &str) {
        let k = format!("{}:{key}", if side.staged() { 's' } else { 'u' });
        if !self.ch_closed.remove(&k) {
            self.ch_closed.insert(k);
        }
        self.ch_ver += 1;
    }

    /// Rows of a multi-selection (`v`), or just the current row.
    pub fn range_paths(&mut self, side: Side) -> Vec<String> {
        let items = self.items(side);
        let Some(cur) = self.sel_index(side) else { return vec![] };
        let (a, b) = match &self.range_f {
            Some((s, k)) if *s == side => {
                let a = items.iter().position(|it| it.key() == k).unwrap_or(cur);
                (a.min(cur), a.max(cur))
            }
            _ => (cur, cur),
        };
        let mut out: Vec<String> = Vec::new();
        for it in &items[a..=b] {
            for p in it.paths(&self.status) {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        out
    }

    /// The two copies of a changed picture: staged = last commit → index, unstaged = index →
    /// disk, a new file = the disk only (`None`: that side has no copy).
    pub fn change_pictures(&self, side: Side, e: &Entry) -> (Option<crate::imgdiff::Src>, Option<crate::imgdiff::Src>) {
        use crate::imgdiff::Src;
        let wd = &self.data.workdir;
        if side.staged() {
            let old = if e.x == 'A' { None } else { self.data.head_id.map(|h| Src::Rev(h, e.orig.clone().unwrap_or_else(|| e.path.clone()))) };
            let new = (e.x != 'D').then(|| Src::Index(e.path.clone(), self.status_gen));
            (old, new)
        } else if e.untracked {
            (None, Some(Src::work(wd, &e.path)))
        } else {
            // intent-to-add (`add -N`): the index holds an empty file, nothing to show
            let old = (e.y != 'A').then(|| Src::Index(e.path.clone(), self.status_gen));
            let new = (e.y != 'D').then(|| Src::work(wd, &e.path));
            (old, new)
        }
    }

    pub fn work_diff(&mut self, side: Side, path: &str) -> WorkDiff {
        let key = (side, path.to_string());
        if let Some(d) = self.work_diffs.get(&key) {
            return d.clone();
        }
        let e = self.status.get(path).cloned();
        let d = match e {
            Some(e) if e.untracked && !side.staged() => Ok(Some(diff::untracked_diff(&self.data.workdir, path))),
            Some(e) => diff::work_diff(&self.data.workdir, path, if side.staged() { e.orig.as_deref() } else { None }, side.staged()).map_err(|e| e.to_string()),
            None => Ok(None),
        };
        let d = Rc::new(d);
        self.work_diffs.insert(key, d.clone());
        d
    }

    /// The diff of a file as far as it is known, never running git: the one read, else the one
    /// from before the last refresh (shown until the new one arrives, so the panel doesn't flash).
    pub fn known_diff(&self, side: Side, path: &str) -> Option<WorkDiff> {
        let key = (side, path.to_string());
        self.work_diffs.get(&key).or_else(|| self.work_diffs_old.get(&key)).cloned()
    }

    /// The diff to draw for a file: the known one; when it is not read yet, the worker reads it
    /// together with the files around it in one git call. Never waits for git. `allow_old`:
    /// false while lines are being picked, which must be the lines staging will see.
    pub fn diff_to_show(&mut self, side: Side, path: &str, allow_old: bool) -> Option<WorkDiff> {
        if !self.diff_asked(side, path) {
            let mut want = vec![path.to_string()];
            want.extend(self.paths_near(side, path).into_iter().filter(|p| p != path));
            self.request_diffs(side, &want);
        }
        if allow_old { self.known_diff(side, path) } else { self.work_diffs.get(&(side, path.to_string())).cloned() }
    }

    /// Read already, or on its way: asking again would send a git call for the files around it.
    pub fn diff_asked(&self, side: Side, path: &str) -> bool {
        let key = (side, path.to_string());
        self.work_diffs.contains_key(&key) || self.diff_wanted.contains(&key)
    }

    /// The files around `path` in its list, in the order shown: read with it, moving the
    /// cursor on finds them ready.
    fn paths_near(&mut self, side: Side, path: &str) -> Vec<String> {
        let files: Vec<String> = self
            .items(side)
            .iter()
            .filter_map(|it| match it {
                CItem::File { entry, .. } => self.status.entries.get(*entry).map(|e| e.path.clone()),
                CItem::Dir { .. } => None,
            })
            .collect();
        let at = files.iter().position(|p| p == path).unwrap_or(0);
        files[at.saturating_sub(5)..(at + DIFF_BATCH).min(files.len())].to_vec()
    }

    /// Ask the worker thread for the diffs not read or asked for yet.
    pub fn request_diffs(&mut self, side: Side, paths: &[String]) {
        let mut files = Vec::new();
        for p in paths {
            let key = (side, p.clone());
            if self.work_diffs.contains_key(&key) || self.diff_wanted.contains(&key) {
                continue;
            }
            match self.status.get(p) {
                None => {
                    self.work_diffs.insert(key, Rc::new(Ok(None)));
                }
                Some(e) => {
                    files.push(DiffFile { path: p.clone(), orig: if side.staged() { e.orig.clone() } else { None }, untracked: e.untracked && !side.staged() });
                    self.diff_wanted.insert(key);
                }
            }
        }
        if files.is_empty() {
            return;
        }
        if self.diff_req.is_none() {
            let (req_tx, req_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            std::thread::spawn(move || diff_worker(req_rx, done_tx));
            self.diff_req = Some(req_tx);
            self.diff_done = Some(done_rx);
        }
        let req = DiffReq { generation: self.diff_gen, side, workdir: self.data.workdir.clone(), files };
        if let Some(tx) = &self.diff_req {
            let _ = tx.send(req);
        }
    }

    /// Take the diffs the worker has read (of the current working tree only).
    pub fn drain_diffs(&mut self) {
        let Some(rx) = &self.diff_done else { return };
        let mut done: Vec<DiffDone> = rx.try_iter().collect();
        let dead = match rx.try_recv() {
            Ok(d) => {
                done.push(d);
                false
            }
            Err(e) => e == mpsc::TryRecvError::Disconnected,
        };
        for d in done {
            if d.generation != self.diff_gen {
                continue;
            }
            let key = (d.side, d.path);
            self.diff_wanted.remove(&key);
            self.work_diffs.entry(key).or_insert_with(|| Rc::new(d.diff));
            self.diff_ver += 1;
        }
        if dead {
            // the worker died: what it was asked fails (no retry loop); a new one starts on demand
            self.diff_req = None;
            self.diff_done = None;
            for key in std::mem::take(&mut self.diff_wanted) {
                self.work_diffs.insert(key, Rc::new(Err("couldn't read the diff".into())));
            }
            self.diff_ver += 1;
        }
    }

    /// The working tree changed: the diffs read so far are out of date. They stay on screen
    /// until the new ones are read.
    pub fn clear_work_diffs(&mut self) {
        let old = std::mem::take(&mut self.work_diffs);
        if !old.is_empty() {
            self.work_diffs_old = old;
        }
        self.diff_wanted.clear();
        self.diff_gen += 1;
    }

    /// Drop the diffs of these paths only: the others did not change.
    pub fn forget_diffs(&mut self, paths: &HashSet<String>) {
        for p in paths {
            for side in [Side::Unstaged, Side::Staged] {
                let key = (side, p.clone());
                self.work_diffs.remove(&key);
                self.work_diffs_old.remove(&key);
            }
        }
        // one still being read may be from before the change
        if self.diff_wanted.iter().any(|(_, p)| paths.contains(p)) {
            self.diff_wanted.clear();
            self.diff_gen += 1;
        }
    }

    /// Lines that can be picked in the current file diff: (hunk, line).
    pub fn picks(fd: &FileDiff) -> Vec<(usize, usize)> {
        let mut v = Vec::new();
        for (hi, h) in fd.hunks.iter().enumerate() {
            for (li, l) in h.lines.iter().enumerate() {
                if l.kind != LineKind::Context {
                    v.push((hi, li));
                }
            }
        }
        v
    }

    /// The file shown in the Changes diff panel: (side, entry).
    pub fn cdiff_file(&mut self) -> Option<(Side, Entry)> {
        let side = self.last_side;
        match self.cur_item(side)? {
            CItem::File { entry, .. } => Some((side, self.status.entries.get(entry)?.clone())),
            CItem::Dir { .. } => None,
        }
    }

    // ---------------------------------------------------------------- staging

    pub fn stage_paths(&mut self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        let mut args: Vec<String> = vec!["add".into(), "-A".into(), "--".into()];
        args.extend(paths.iter().cloned());
        self.queue_local(args, "staging…", After::Local { ok_msg: Some(format!("Staged {}", describe(paths))) }, Some(paths));
        self.show_staged_now(paths, true);
        self.range_f = None;
    }

    pub fn unstage_paths(&mut self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        // include the old name of staged renames, so both halves are unstaged
        let mut all: Vec<String> = paths.to_vec();
        for p in paths {
            if let Some(o) = self.status.get(p).and_then(|e| e.orig.clone())
                && !all.contains(&o)
            {
                all.push(o);
            }
        }
        let head: &[&str] = if self.data.head_id.is_some() { &["restore", "--staged", "--"] } else { &["rm", "--cached", "-r", "-q", "--"] };
        let mut args: Vec<String> = head.iter().map(|a| a.to_string()).collect();
        args.extend(all.iter().cloned());
        self.queue_local(args, "unstaging…", After::Local { ok_msg: Some(format!("Unstaged {}", describe(paths))) }, Some(&all));
        self.show_staged_now(paths, false);
        self.range_f = None;
    }

    /// Move the rows to the other list at once, before git is done (as VS Code does): the
    /// status read after the command replaces this guess, so a wrong one shows only a moment.
    /// Conflicts, renames and a path listed twice wait for git.
    pub fn show_staged_now(&mut self, paths: &[String], stage: bool) {
        let want: HashSet<&str> = paths.iter().map(String::as_str).collect();
        let mut seen: HashSet<&str> = HashSet::new();
        let twice: HashSet<String> = self.status.entries.iter().filter(|e| !seen.insert(e.path.as_str())).map(|e| e.path.clone()).collect();
        let mut gone: HashSet<String> = HashSet::new();
        let mut moved = false;
        for e in &mut self.status.entries {
            if !want.contains(e.path.as_str()) || e.conflict || e.orig.is_some() || twice.contains(&e.path) {
                continue;
            }
            let guess = if stage { after_stage(e) } else { after_unstage(e) };
            let Some(next) = guess else { continue };
            let (from, to) = if stage { (&mut self.status.counts_u, &mut self.status.counts_s) } else { (&mut self.status.counts_s, &mut self.status.counts_u) };
            // counts of a file changed on both sides don't simply move: wait for the real ones
            let whole = if stage { e.x == '.' || e.untracked } else { e.y == '.' };
            match from.remove(&e.path) {
                Some(c) if whole => {
                    to.insert(e.path.clone(), c);
                }
                _ => {
                    to.remove(&e.path);
                }
            }
            match next {
                Some((x, y, untracked)) => {
                    e.x = x;
                    e.y = y;
                    e.untracked = untracked;
                }
                None => {
                    gone.insert(e.path.clone());
                }
            }
            moved = true;
        }
        if !moved {
            return;
        }
        self.status.entries.retain(|e| !gone.contains(&e.path));
        for p in paths {
            for side in [Side::Unstaged, Side::Staged] {
                let key = (side, p.clone());
                self.work_diffs.remove(&key);
                self.work_diffs_old.remove(&key);
            }
        }
        self.status_gen += 1;
    }

    /// Space on a row of the Unstaged / Staged list.
    pub fn toggle_stage(&mut self, side: Side) {
        let paths = self.range_paths(side);
        if paths.iter().any(|p| self.status.get(p).is_some_and(|e| e.conflict)) && !side.staged() {
            let conflicted: Vec<String> = paths.iter().filter(|p| self.status.get(p).is_some_and(|e| e.conflict)).cloned().collect();
            if conflicted.len() == paths.len() {
                if self.still_writing() {
                    return;
                }
                return self.mark_resolved(&conflicted[0]);
            }
        }
        if side.staged() { self.unstage_paths(&paths) } else { self.stage_paths(&paths) }
    }

    /// Selected (hunk, line) pairs in the diff panel.
    fn picked(&self, picks: &[(usize, usize)]) -> HashSet<(usize, usize)> {
        if picks.is_empty() {
            return HashSet::new();
        }
        let cur = self.dcur.min(picks.len() - 1);
        let (a, b) = match self.vstart {
            Some(v) => (v.min(cur), v.max(cur).min(picks.len() - 1)),
            None => (cur, cur),
        };
        picks[a..=b].iter().copied().collect()
    }

    /// `d` in the Changes diff: ask, then discard the picked lines.
    pub fn ask_discard_lines(&mut self) {
        let Some((side, e)) = self.cdiff_file() else { return };
        if side.staged() {
            return self.toast("Discard works on unstaged changes — unstage first");
        }
        if e.y == 'D' {
            return self.toast("The file is deleted — restore it as a whole from the list");
        }
        let n = match self.vstart {
            Some(v) => v.abs_diff(self.dcur) + 1,
            None => 1,
        };
        self.exec(confirm(
            "Discard lines?",
            vec![format!("{n} changed line(s) in {} will be thrown away.", e.path), "This can't be undone.".into()],
            "Discard",
            true,
            Act::DiscardLines,
        ));
    }

    /// Space / `a` / `d` in the Changes diff: stage, unstage or discard the picked lines.
    pub fn apply_lines(&mut self, whole_hunk: bool, discard: bool) {
        // the lines picked on screen may move once a queued stage is done
        if self.still_writing() {
            return;
        }
        let Some((side, e)) = self.cdiff_file() else { return };
        if e.conflict {
            return;
        }
        if discard && side.staged() {
            return self.toast("Discard works on unstaged changes — unstage first");
        }
        if side.staged() && e.x == 'D' {
            return self.toast("Unstage a deleted file as a whole, from the Staged list");
        }
        let d = self.work_diff(side, &e.path);
        let Ok(Some(fd)) = d.as_ref() else { return };
        if fd.binary {
            return self.whole_file(side, &e.path, discard);
        }
        let picks = Self::picks(fd);
        if picks.is_empty() {
            // mode-only change / pure rename: nothing line-wise, act on the file
            return self.whole_file(side, &e.path, discard);
        }
        let mut sel = self.picked(&picks);
        if whole_hunk {
            let h = picks[self.dcur.min(picks.len() - 1)].0;
            sel = picks.iter().copied().filter(|p| p.0 == h).collect();
        }
        // every changed line picked: act on the whole file (also keeps adds / deletes / renames
        // whole instead of leaving empty files behind)
        // (not for a staged rename: unstaging all its lines must keep the rename itself)
        if sel.len() == picks.len() && !(side.staged() && e.orig.is_some()) {
            let paths = vec![e.path.clone()];
            return if discard {
                self.discard_paths(&paths)
            } else if side.staged() {
                self.unstage_paths(&paths)
            } else {
                self.stage_paths(&paths)
            };
        }
        if !side.staged() && e.y == 'D' {
            return self.toast("The file is deleted — stage or restore it as a whole");
        }
        if side.staged() && e.x == 'A' && e.y == 'D' {
            return self.toast("The file is deleted in the working tree — unstage it as a whole");
        }
        if e.untracked {
            if discard {
                return self.discard_untracked_lines(&e.path, fd, &sel);
            }
            // make git track it (empty) so the lines can be staged as a patch
            if self.git_logged(&["add", "-N", "--", &e.path]).is_none() {
                return;
            }
            self.clear_work_diffs();
        }
        let fd = if e.untracked {
            match diff::work_diff(&self.data.workdir, &e.path, None, false) {
                Ok(Some(f)) => f,
                _ => return self.toast("Couldn't read the diff after git add -N"),
            }
        } else {
            fd.clone()
        };
        let reverse = side.staged() || discard;
        let Some(p) = patch::build(&fd, &|h, l| sel.contains(&(h, l)), reverse) else { return };
        self.run_patch(&p, side, discard, sel.len());
    }

    pub fn run_patch(&mut self, p: &str, side: Side, discard: bool, n: usize) {
        let mut args = vec!["apply", "--recount", "--whitespace=nowarn"];
        if !discard {
            args.push("--cached");
        }
        if side.staged() || discard {
            args.push("--reverse");
        }
        args.push("-");
        let mut c = git::command(&self.data.workdir, &args);
        c.env("GIT_OPTIONAL_LOCKS", "0");
        let out = git::run_with(c, Some(p));
        self.log_cmd(&format!("git {}", args.join(" ")), &out);
        if out.ok {
            let verb = if discard { "Discarded" } else if side.staged() { "Unstaged" } else { "Staged" };
            self.toast(format!("{verb} {n} line{}", if n == 1 { "" } else { "s" }));
            self.vstart = None;
        } else {
            self.toast(format!("git apply failed: {}", out.error_line()));
        }
        self.refresh_status();
    }

    fn discard_untracked_lines(&mut self, path: &str, fd: &FileDiff, sel: &HashSet<(usize, usize)>) {
        let full = self.data.workdir.join(path);
        let Ok(text) = std::fs::read_to_string(&full) else { return };
        let drop: HashSet<u32> = sel.iter().filter_map(|&(h, l)| fd.hunks.get(h)?.lines.get(l)?.new).collect();
        let kept: String = text.split_inclusive('\n').enumerate().filter(|(i, _)| !drop.contains(&(*i as u32 + 1))).map(|(_, l)| l).collect();
        if std::fs::write(&full, kept).is_ok() {
            self.toast(format!("Removed {} line(s) from {path}", drop.len()));
        }
        self.refresh_status();
    }

    pub fn discard_paths(&mut self, paths: &[String]) {
        let mut cmds: Vec<Vec<String>> = Vec::new();
        let mut tracked: Vec<String> = Vec::new();
        let mut untracked: Vec<String> = Vec::new();
        for p in paths {
            match self.status.get(p) {
                Some(e) if e.untracked => untracked.push(p.clone()),
                Some(e) if e.y == 'A' => {
                    // intent-to-add: drop from the index, then remove the file
                    cmds.push(["rm", "--cached", "-q", "--", p].iter().map(|a| a.to_string()).collect());
                    untracked.push(p.clone());
                }
                Some(e) if e.in_unstaged() && !e.conflict => tracked.push(p.clone()),
                _ => {}
            }
        }
        if !tracked.is_empty() {
            cmds.push(["checkout".to_string(), "--".into()].into_iter().chain(tracked).collect());
        }
        if !untracked.is_empty() {
            cmds.push(["clean", "-f", "-d", "-q", "--"].iter().map(|a| a.to_string()).chain(untracked).collect());
        }
        self.range_f = None;
        let msg = format!("Discarded {}", describe(paths));
        let n = cmds.len();
        if n == 0 {
            return self.toast(msg);
        }
        for (i, a) in cmds.into_iter().enumerate() {
            let ok_msg = (i + 1 == n).then(|| msg.clone());
            self.queue_local(a, "discarding…", After::Local { ok_msg }, Some(paths));
        }
    }

    pub fn ignore_path(&mut self, p: &str) {
        let gi = self.data.workdir.join(".gitignore");
        let mut s = std::fs::read_to_string(&gi).unwrap_or_default();
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        let mut esc = String::new();
        let name = p.trim_start_matches('/');
        let trail = name.len() - name.trim_end_matches(' ').len();
        for (i, c) in name.chars().enumerate() {
            // git drops trailing spaces unless escaped
            if c == ' ' && i >= name.chars().count() - trail {
                esc.push('\\');
            }
            if matches!(c, '[' | ']' | '*' | '?' | '\\') || (i == 0 && matches!(c, '#' | '!')) {
                esc.push('\\');
            }
            esc.push(c);
        }
        s.push_str(&format!("/{esc}\n"));
        match std::fs::write(&gi, s) {
            Ok(()) => self.toast(format!("Added {p} to .gitignore")),
            Err(e) => self.toast(format!("Couldn't write .gitignore: {e}")),
        }
        self.refresh_status();
    }

    // ---------------------------------------------------------------- conflicts

    pub fn conflict_view(&mut self, path: &str) -> Option<&mut ConflictView> {
        let full = self.data.workdir.join(path);
        let text = std::fs::read(&full).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
        // re-read when the file changed elsewhere (editor, another tool) — never write back a
        // stale copy over someone's edits
        let stale = match (&self.conflict, &text) {
            (Some(c), Some(t)) => c.path != path || c.render() != *t,
            (Some(c), None) => c.path != path,
            (None, _) => true,
        };
        if stale {
            let xy = self.status.get(path).map(|e| (e.x, e.y));
            let mut cv = parse_conflict(path, text.as_deref().unwrap_or(""));
            cv.deleted_note = match xy {
                Some(('D', 'U')) => Some("Deleted on your side (ours), changed on theirs.".into()),
                Some(('U', 'D')) => Some("Changed on your side (ours), deleted on theirs.".into()),
                Some(('D', 'D')) => Some("Deleted on both sides.".into()),
                _ if text.is_none() => Some("The file was deleted on one side and changed on the other.".into()),
                _ => None,
            };
            self.conflict = Some(cv);
        }
        self.conflict.as_mut()
    }

    pub fn pick_block(&mut self, choice: Option<Choice>) {
        let Some((_, e)) = self.cdiff_file() else { return };
        if !e.conflict {
            return;
        }
        let workdir = self.data.workdir.clone();
        let Some(cv) = self.conflict_view(&e.path) else { return };
        let blocks = cv.blocks();
        let Some(&si) = blocks.get(cv.cur.min(blocks.len().saturating_sub(1))) else { return };
        if let CSeg::Block { choice: c, .. } = &mut cv.segs[si] {
            *c = choice;
        }
        if choice.is_some()
            && let Some(next) = blocks.iter().position(|&b| matches!(cv.segs[b], CSeg::Block { choice: None, .. }))
        {
            cv.cur = next;
        }
        let text = cv.render();
        let left = cv.unresolved();
        let path = cv.path.clone();
        if let Err(err) = std::fs::write(workdir.join(&path), text) {
            return self.toast(format!("Couldn't write {path}: {err}"));
        }
        self.clear_work_diffs();
        if choice.is_some() {
            self.toast(if left == 0 { "All blocks resolved — mark the file resolved".to_string() } else { format!("{left} block(s) left") });
        }
    }

    pub fn mark_resolved(&mut self, path: &str) {
        if let Some(cv) = self.conflict_view(path)
            && cv.deleted_note.is_none()
        {
            let left = cv.unresolved();
            if left > 0 {
                return self.toast(format!("Still {left} block(s) unresolved — pick Ours / Theirs / Both"));
            }
        }
        if self.git_logged(&["add", "--", path]).is_some() {
            let more = self.status.conflicts().saturating_sub(1);
            let no_op = self.status.op.is_none();
            self.toast(if more > 0 {
                format!("Resolved {path} · {more} conflicted file(s) left")
            } else if no_op {
                "All conflicts resolved — the stash is still kept in Stashes; drop it when you're done".to_string()
            } else {
                "All conflicts resolved — continue / commit now".to_string()
            });
        }
        self.conflict = None;
        self.refresh_status();
    }

    /// Take a whole side for the file (`git checkout --ours/--theirs`).
    fn whole_file(&mut self, side: Side, path: &str, discard: bool) {
        let paths = vec![path.to_string()];
        if discard {
            self.discard_paths(&paths)
        } else if side.staged() {
            self.unstage_paths(&paths)
        } else {
            self.stage_paths(&paths)
        }
    }

    pub fn resolve_whole(&mut self, path: &str, ours: bool) {
        // modify/delete conflicts: "ours" / "theirs" means keeping or deleting the file
        if let Some(e) = self.status.get(path) {
            let deleted_side = match (e.x, e.y) {
                ('D', _) => Some(true),  // deleted by us
                (_, 'D') => Some(false), // deleted by them
                _ => None,
            };
            if let Some(us) = deleted_side {
                let keep = ours != us;
                return self.keep_deleted(path, keep);
            }
        }
        let side = if ours { "--ours" } else { "--theirs" };
        if self.git_logged(&["checkout", side, "--", path]).is_some() {
            self.conflict = None;
            self.mark_resolved(path);
        }
    }

    /// Modify/delete conflict: keep the file (`git add`) or delete it (`git rm`).
    pub fn keep_deleted(&mut self, path: &str, keep: bool) {
        let ok = if keep { self.git_logged(&["add", "--", path]) } else { self.git_logged(&["rm", "-q", "--", path]) };
        if ok.is_some() {
            self.toast(if keep { format!("Kept {path}") } else { format!("Deleted {path}") });
        }
        self.conflict = None;
        self.refresh_status();
    }
}

/// What `git add` makes of an entry: (x, y, untracked), `Some(None)` when no change is left,
/// `None` when it can't be told without git.
fn after_stage(e: &Entry) -> Option<Option<(char, char, bool)>> {
    if e.untracked {
        return Some(Some(('A', '.', false)));
    }
    match (e.x, e.y) {
        ('A', 'D') => Some(None),
        ('.' | 'M', 'D') => Some(Some(('D', '.', false))),
        ('.' | 'M', 'M' | 'T') => Some(Some(('M', '.', false))),
        ('A', 'M' | 'T') | ('.', 'A') => Some(Some(('A', '.', false))),
        _ => None,
    }
}

/// What unstaging makes of an entry (see `after_stage`).
fn after_unstage(e: &Entry) -> Option<Option<(char, char, bool)>> {
    if e.untracked {
        return None;
    }
    match (e.x, e.y) {
        ('A', '.' | 'M') => Some(Some(('?', '?', true))),
        ('A', 'D') => Some(None),
        ('M', '.') => Some(Some(('.', 'M', false))),
        ('M', y @ ('M' | 'D' | 'T')) => Some(Some(('.', y, false))),
        ('D', '.') => Some(Some(('.', 'D', false))),
        _ => None,
    }
}

fn describe(paths: &[String]) -> String {
    match paths {
        [one] => one.clone(),
        many => format!("{} files", many.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::parse_porcelain;

    #[test]
    fn tree_rows_compact_and_close() {
        let mut st = Status::default();
        st.entries = parse_porcelain("? a/b/c.txt\0? a/b/d.txt\0? top.txt\01 .M N... 100644 100644 100644 a b src/x.rs\0");
        st.untracked_dirs.insert("a".into());
        let rows = build_items(&st, Side::Unstaged, true, &HashSet::new());
        let labels: Vec<String> = rows
            .iter()
            .map(|r| match r {
                CItem::Dir { label, depth, .. } => format!("{depth}:{label}/"),
                CItem::File { label, depth, .. } => format!("{depth}:{label}"),
            })
            .collect();
        assert_eq!(labels, ["0:a/b/", "1:c.txt", "1:d.txt", "0:src/", "1:x.rs", "0:top.txt"]);
        if let CItem::Dir { files, .. } = &rows[0] {
            assert_eq!(dir_status(&st, "a/b", files, Side::Unstaged).0, '?');
        }
        let mut closed = HashSet::new();
        closed.insert("u:dir:a/b".to_string());
        assert_eq!(build_items(&st, Side::Unstaged, true, &closed).len(), 4);
        assert!(build_items(&st, Side::Staged, true, &closed).is_empty());
    }

    #[test]
    fn conflict_parse_and_render() {
        let text = "a\n<<<<<<< HEAD\nours1\n=======\ntheirs1\n>>>>>>> feature\nz\n";
        let mut cv = parse_conflict("f", text);
        assert_eq!(cv.blocks().len(), 1);
        assert_eq!(cv.render(), text);
        if let CSeg::Block { choice, .. } = &mut cv.segs[1] {
            *choice = Some(Choice::BothTheirsFirst);
        }
        assert_eq!(cv.render(), "a\ntheirs1\nours1\nz\n");
        assert_eq!(cv.unresolved(), 0);
        let crlf = parse_conflict("g", "x\r\n<<<<<<< ours\r\no\r\n||||||| base\r\nb\r\n=======\r\nt\r\n>>>>>>> theirs\r\n");
        assert_eq!(crlf.eol, "\r\n");
        assert!(crlf.render().contains("||||||| base\r\nb\r\n"));
        let d3 = "<<<<<<< ours\no\n||||||| merged common ancestors\n=======\nt\n>>>>>>> theirs\n";
        assert_eq!(parse_conflict("h", d3).render(), d3);
    }

    #[test]
    fn guesses_what_staging_does() {
        let e = |x, y, untracked| Entry { path: "f".into(), orig: None, x, y, untracked, conflict: false };
        assert_eq!(after_stage(&e('?', '?', true)), Some(Some(('A', '.', false))));
        assert_eq!(after_stage(&e('.', 'M', false)), Some(Some(('M', '.', false))));
        assert_eq!(after_stage(&e('A', 'D', false)), Some(None));
        assert_eq!(after_stage(&e('M', '.', false)), None);
        assert_eq!(after_unstage(&e('M', 'M', false)), Some(Some(('.', 'M', false))));
        assert_eq!(after_unstage(&e('A', '.', false)), Some(Some(('?', '?', true))));
        assert_eq!(after_unstage(&e('D', '.', false)), Some(Some(('.', 'D', false))));
        assert_eq!(after_unstage(&e('.', 'M', false)), None);
    }

    #[test]
    fn worker_reads_a_batch_in_one_go() {
        let dir = std::env::temp_dir().join(format!("vegit-diff-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").current_dir(&dir).args(args).output().unwrap().status.success());
        git(&["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        std::fs::write(dir.join("b.txt"), "two\n").unwrap();
        git(&["add", "."]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
        std::fs::write(dir.join("a.txt"), "one\nmore\n").unwrap();
        std::fs::write(dir.join("new.txt"), "x\ny\n").unwrap();
        let file = |p: &str, untracked| DiffFile { path: p.into(), orig: None, untracked };
        let (req_tx, req_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || diff_worker(req_rx, done_tx));
        let files = vec![file("a.txt", false), file("b.txt", false), file("new.txt", true)];
        req_tx.send(DiffReq { generation: 7, side: Side::Unstaged, workdir: dir.clone(), files }).unwrap();
        let mut got: HashMap<String, Option<FileDiff>> = HashMap::new();
        for _ in 0..3 {
            let d = done_rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
            assert_eq!(d.generation, 7);
            got.insert(d.path, d.diff.unwrap());
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got["a.txt"].as_ref().map(|f| f.adds), Some(1));
        assert!(got["b.txt"].is_none()); // unchanged: no diff
        assert_eq!(got["new.txt"].as_ref().map(|f| f.hunks[0].lines.len()), Some(2));
    }
}
