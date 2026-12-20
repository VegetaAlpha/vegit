//! Executing actions: every git write operation, background network jobs, undo / redo.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gix::ObjectId;

use crate::app::{App, Focus, View};
use crate::changes::Side;
use crate::forge;
use crate::git::{self, Out};
use crate::popup::*;
use crate::repo::RefKind;
use crate::sys;

/// What to do when a background job finishes.
#[derive(Clone, Debug)]
pub enum After {
    Fetch,
    Pull { then_push: Option<(String, bool, bool)>, snap: Box<Snap> },
    /// One push to `remote`; then the same branch goes on to the `rest` (pushing to several remotes).
    Push { branch: String, remote: String, rest: Vec<String>, done: Vec<String>, tags: bool, force: bool, open_pr: bool },
    Simple { ok_msg: String },
    SubUpdate,
    /// `git clone` into `dest`: open it when done.
    Clone { dest: PathBuf },
    /// Commits found by `git log --grep` / `-S` for the search `q` (run in the background: on a
    /// big repo `-S` takes many seconds and used to freeze the screen).
    Search { q: String, mode: crate::app::SearchMode },
    /// A queued command that changes files or the index (stage, unstage, discard, stash).
    Local { ok_msg: Option<String> },
    /// `git stash push`: git says so when there was nothing to stash.
    StashPush,
    /// `git stash pop/apply stash@{i}`; `index`: with --index (a plain apply when git can't);
    /// `note`: said instead of "Stash popped" when it worked.
    StashApply { i: usize, pop: bool, index: bool, conflicts_before: usize, note: Option<String> },
    /// The quick way back for a stash with staged changes (see `stash_apply`): `step` 0 puts the
    /// files back, 1 the staged part, 2 drops the stash (pop). `only`: a file listing the paths
    /// to restage (NUL-separated) when something else was staged; `kept`: paths the stash
    /// staged that keep the user's staged version.
    StashQuick { i: usize, id: String, pop: bool, step: u8, only: Option<PathBuf>, kept: Vec<String> },
}

impl After {
    pub fn is_local(&self) -> bool {
        matches!(self, After::Local { .. } | After::StashPush | After::StashApply { .. } | After::StashQuick { .. })
    }
}

/// Branch positions, for undo / redo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snap {
    /// How to move HEAD back: `--soft` when the action only moved HEAD (commit / amend / reword /
    /// reset --soft: the committed changes come back staged), `--mixed` for `reset --mixed`,
    /// `--keep` when the action changed files (merge, rebase, pull…).
    pub mode: &'static str,
    /// Staged changes to put back after undoing (amend into an older commit).
    pub restage: Option<String>,
    /// Upstream of each branch, so a deleted branch comes back tracking it.
    pub upstreams: HashMap<String, String>,
    pub head_branch: Option<String>,
    pub head_id: Option<ObjectId>,
    pub branches: HashMap<String, ObjectId>,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct PrInfo {
    pub number: u64,
    pub draft: bool,
    /// 'ok' / 'fail' / 'run' / ''
    pub ci: &'static str,
}

/// A row of the start screen.
#[derive(Clone, Debug, PartialEq)]
pub enum StartItem {
    /// Open a repository already on this computer (type / drag its folder).
    Open,
    Clone,
    Recent(PathBuf),
}

impl App {
    // ---------------------------------------------------------------- running git

    pub fn log_cmd(&mut self, cmdline: &str, out: &Out) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        self.cmd_log.push((t, cmdline.to_string(), out.text(), out.ok));
        if self.cmd_log.len() > 300 {
            self.cmd_log.remove(0);
        }
    }

    /// Run git, log it, toast the error. `Some(stdout)` on success.
    pub fn git_logged(&mut self, args: &[&str]) -> Option<String> {
        let out = git::run(&self.data.workdir, args);
        self.log_cmd(&format!("git {}", args.join(" ")), &out);
        if out.ok {
            Some(out.stdout)
        } else {
            self.toast(out.error_line());
            None
        }
    }

    /// Run git, log it, give back the whole output (for callers that inspect failures).
    pub fn git_out(&mut self, args: &[&str]) -> Out {
        let out = git::run(&self.data.workdir, args);
        self.log_cmd(&format!("git {}", args.join(" ")), &out);
        out
    }

    pub fn spawn_job(&mut self, args: Vec<String>, busy: &str, after: After) {
        self.job_seq += 1;
        let id = self.job_seq;
        self.job_after.insert(id, after);
        self.job_args.insert(id, args.clone());
        if self.busy.is_empty() {
            self.busy_since = Some(std::time::Instant::now());
        }
        self.busy.push(busy.to_string());
        git::spawn(&self.data.workdir, args, id, self.job_tx.clone());
    }

    /// Run a command that changes files or the index in the background (git can take a long
    /// while on a folder of big images). Queued ones run one after another, in order; the
    /// status is read again when the queue is empty.
    /// `paths`: the only paths the command changes (`None`: can't tell, e.g. a stash).
    pub fn queue_local(&mut self, args: Vec<String>, busy: &str, after: After, paths: Option<&[String]>) {
        if !self.local_busy() {
            self.begin_local_scope();
        }
        match (paths, self.local_scope.as_mut()) {
            (Some(p), Some(scope)) => scope.extend(p.iter().cloned()),
            _ => self.local_scope = None,
        }
        self.local_status = true;
        self.local_q.push_back((args, busy.to_string(), after));
        self.next_local();
    }

    pub fn queue_git(&mut self, args: &[&str], busy: &str, ok_msg: Option<&str>) {
        let args = args.iter().map(|a| a.to_string()).collect();
        self.queue_local(args, busy, After::Local { ok_msg: ok_msg.map(str::to_string) }, None);
    }

    pub fn local_busy(&self) -> bool {
        self.local_running || !self.local_q.is_empty()
    }

    /// Edits that depend on what is on screen wait until the queued commands are done.
    pub fn still_writing(&mut self) -> bool {
        if self.local_busy() {
            self.toast("Still applying the last change — try again in a moment");
        }
        self.local_busy()
    }

    fn next_local(&mut self) {
        if self.local_running {
            return;
        }
        if let Some((args, busy, after)) = self.local_q.pop_front() {
            self.local_running = true;
            return self.spawn_job(args, &busy, after);
        }
        let scope = self.local_scope.take();
        if std::mem::take(&mut self.local_reload) {
            self.local_status = false;
            self.reload_with(true);
        } else if std::mem::take(&mut self.local_status) {
            self.refresh_status_bg_for(scope);
        }
    }

    pub fn job_done(&mut self, done: git::JobDone) {
        self.log_cmd(&done.cmdline, &done.out);
        if !self.busy.is_empty() {
            self.busy.remove(0);
        }
        self.busy_since = (!self.busy.is_empty()).then(std::time::Instant::now);
        let args = self.job_args.remove(&done.id);
        let Some(after) = self.job_after.remove(&done.id) else { return };
        let out = done.out;
        // the remote was just switched to SSH to sign in: run the command again
        if !out.ok
            && self.auth_retry
            && !after.is_local()
            && let Some(mut a) = args
        {
            self.auth_retry = false;
            // a clone switched to its SSH address: the URL argument changes
            if let (After::Clone { .. }, Some(u)) = (&after, self.clone_url_swap.take())
                && let Some(i) = a.iter().position(|x| Some(x) == self.cloning.as_ref())
            {
                a[i] = u.clone();
                self.cloning = Some(u);
            }
            return self.spawn_job(a, "trying again over SSH…", after);
        }
        match after {
            After::Fetch => {
                if out.ok {
                    let news = out.stderr.lines().filter(|l| l.contains("->")).count();
                    self.toast(if news == 0 { "Fetched — nothing new".to_string() } else { format!("Fetched — {news} ref(s) updated") });
                } else {
                    self.toast(fail("Fetch failed", &out));
                }
                self.reload();
            }
            After::Pull { then_push, snap } => {
                self.reload();
                if out.ok {
                    self.push_undo(*snap, "pull");
                    let t = out.text();
                    self.toast(if t.contains("Already up to date") { "Already up to date".to_string() } else { "Pulled".to_string() });
                    if let Some((b, force, tags)) = then_push {
                        self.push_branch(&b, force, tags, false);
                    }
                } else if self.status.op.is_some() {
                    self.toast("Pull stopped on conflicts — resolve them, then continue");
                    self.goto_conflicts();
                } else {
                    self.toast(fail("Pull failed", &out));
                }
            }
            After::Push { branch, remote, rest, mut done, tags, force, open_pr } => {
                let text = out.text();
                let several = !rest.is_empty() || !done.is_empty();
                // already there before? (said only for a single push)
                let same = text.contains("Everything up-to-date");
                if out.ok {
                    done.push(remote.clone());
                    if !rest.is_empty() {
                        return self.push_job(&branch, rest, done, force, tags, open_pr, false);
                    }
                    let tracked = self.data.upstreams.get(&branch).is_some_and(|u| u.remote == remote);
                    self.toast(if several {
                        format!("Pushed {branch} → {}", done.join(", "))
                    } else if same {
                        format!("Everything up-to-date{}", if tracked || self.remotes.len() < 2 { String::new() } else { format!(" on {remote}") })
                    } else if tracked || self.remotes.len() < 2 {
                        format!("Pushed {branch}")
                    } else {
                        format!("Pushed {branch} → {remote}")
                    });
                    self.reload();
                    if open_pr {
                        self.open_pr(Some(branch));
                    }
                    return;
                }
                let before = if done.is_empty() { String::new() } else { format!(" (pushed to {} already)", done.join(", ")) };
                if text.contains("[rejected]") || text.contains("non-fast-forward") || text.contains("fetch first") {
                    // pulling only makes sense from the remote the branch tracks
                    let tracked = self.data.upstreams.get(&branch).is_none_or(|u| u.remote == remote);
                    let mut items = Vec::new();
                    if tracked {
                        items.push(item("p", "Pull (merge), then push", Act::PullThenPush { rebase: false, branch: branch.clone(), tags }));
                        items.push(item("r", "Pull --rebase, then push", Act::PullThenPush { rebase: true, branch: branch.clone(), tags }));
                    }
                    items.push(danger("f", format!("Force with lease (overwrite {remote} — only after a rebase)"), Act::PushTo { branch: branch.clone(), remotes: vec![remote.clone()], force: true }));
                    items.push(SEP);
                    items.push(item("Esc", "Cancel", Act::None));
                    self.reload();
                    self.popups.push(Popup::Menu(Menu::new(format!("Push rejected — {remote} has commits you don't have{before}"), items)));
                } else {
                    self.toast(format!("{}{before}", fail(&format!("Push to {remote} failed"), &out)));
                    self.reload();
                }
            }
            After::Simple { ok_msg } => {
                if out.ok {
                    self.toast(ok_msg);
                } else {
                    self.toast(crate::auth::explain(&out.text()).unwrap_or_else(|| out.error_line()));
                }
                self.reload();
            }
            After::Clone { dest } => {
                self.cloning = None;
                if out.ok {
                    self.switch_repo(dest.clone());
                    self.toast(format!("Cloned into {}", crate::ui::home_path(&dest)));
                } else {
                    self.toast(fail("Clone failed", &out));
                }
            }
            After::SubUpdate => {
                self.toast(if out.ok { "Submodules updated".to_string() } else { out.error_line() });
                self.reload();
            }
            After::Search { q, mode } => self.search_hits(&q, mode, &out),
            After::Local { ok_msg } => {
                self.local_running = false;
                if !out.ok {
                    self.toast(out.error_line());
                } else if let Some(m) = ok_msg {
                    self.toast(m);
                }
                self.next_local();
            }
            After::StashPush => {
                self.local_running = false;
                if !out.ok {
                    self.toast(out.error_line());
                } else if out.stdout.contains("No local changes to save") {
                    self.toast("Nothing to stash with these options");
                } else {
                    self.toast("Stashed — see Stashes in the sidebar");
                }
                self.next_local();
            }
            After::StashQuick { i, id, pop, step, only, kept } => {
                self.local_running = false;
                if out.ok {
                    let next: Option<Vec<String>> = match (step, &only) {
                        (0, None) => Some(vec!["reset".into(), "-q".into(), format!("{id}^2"), "--".into(), ".".into()]),
                        // only the paths nothing else was staged for (names read from a file:
                        // a long list would pass Windows' command-line limit)
                        (0, Some(f)) => Some(vec![
                            "--literal-pathspecs".into(),
                            "reset".into(),
                            "-q".into(),
                            format!("--pathspec-from-file={}", git::arg_path(f).display()),
                            "--pathspec-file-nul".into(),
                            format!("{id}^2"),
                        ]),
                        (1, _) if pop => Some(vec!["stash".into(), "drop".into(), "-q".into(), format!("stash@{{{i}}}")]),
                        _ => None,
                    };
                    if let Some(args) = next {
                        self.local_q.push_front((args, "applying stash…".into(), After::StashQuick { i, id, pop, step: step + 1, only, kept }));
                        return self.next_local();
                    }
                }
                if let Some(f) = &only {
                    let _ = std::fs::remove_file(f);
                }
                if self.local_q.is_empty() {
                    self.local_status = false;
                    self.local_reload = false;
                }
                self.reload();
                let done = if pop { "Stash popped" } else { "Stash applied (kept in Stashes)" };
                let msg = match (out.ok, step) {
                    (true, _) if kept.is_empty() => done.to_string(),
                    (true, _) => format!("{done} — {} keep{} what you had staged; the stash's staged part is in the file, unstaged", list_names(&kept), if kept.len() == 1 { "s" } else { "" }),
                    (false, 0) if self.status.conflicts() > 0 => {
                        self.goto_conflicts();
                        "The stash conflicts with your changes — resolve, then mark resolved".to_string()
                    }
                    (false, 0) => out.error_line(),
                    (false, 1) => format!("Files are back, the staged part isn't: {}", out.error_line()),
                    (false, _) => format!("Stash applied, but not dropped: {}", out.error_line()),
                };
                self.toast(msg);
                self.next_local();
            }
            After::StashApply { i, pop, index, conflicts_before, note } => {
                self.local_running = false;
                // --index brings staged changes back staged; if git can't, fall back to a plain apply
                if !out.ok && index && conflicts_before == 0 && !out.text().contains("CONFLICT") {
                    let args = vec!["stash".into(), if pop { "pop" } else { "apply" }.into(), format!("stash@{{{i}}}")];
                    let note = Some(format!("{} — its staged part came back unstaged", if pop { "Stash popped" } else { "Stash applied (kept in Stashes)" }));
                    self.local_q.push_front((args, "applying stash…".into(), After::StashApply { i, pop, index: false, conflicts_before, note }));
                    return self.next_local();
                }
                // the message depends on the new status (conflicts?)
                if self.local_q.is_empty() {
                    self.local_status = false;
                    self.local_reload = false;
                }
                self.reload();
                if out.ok {
                    self.toast(note.unwrap_or_else(|| if pop { "Stash popped" } else { "Stash applied (kept in Stashes)" }.to_string()));
                } else if self.status.conflicts() > 0 {
                    self.toast("The stash conflicts with your changes — resolve, then mark resolved");
                    self.goto_conflicts();
                } else {
                    self.toast(out.error_line());
                }
                self.next_local();
            }
        }
    }

    // ---------------------------------------------------------------- undo / redo

    pub fn snap(&self, label: &str) -> Snap {
        let w = &self.data.workdir;
        let head_branch = git::ok(w, &["symbolic-ref", "-q", "--short", "HEAD"]).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let head_id = git::ok(w, &["rev-parse", "-q", "--verify", "HEAD"]).ok().and_then(|s| ObjectId::from_hex(s.trim().as_bytes()).ok());
        let mut branches = HashMap::new();
        if let Ok(s) = git::ok(w, &["for-each-ref", "refs/heads", "--format=%(objectname) %(refname:short)"]) {
            for l in s.lines() {
                if let Some((id, name)) = l.split_once(' ')
                    && let Ok(id) = ObjectId::from_hex(id.as_bytes())
                {
                    branches.insert(name.to_string(), id);
                }
            }
        }
        let upstreams = self.data.upstreams.iter().map(|(b, u)| (b.clone(), u.short.clone())).collect();
        Snap { mode: "--keep", restage: None, upstreams, head_branch, head_id, branches, label: label.into() }
    }

    pub fn push_undo(&mut self, mut before: Snap, label: &str) {
        let now = self.snap(label);
        if now.head_branch == before.head_branch && now.head_id == before.head_id && now.branches == before.branches {
            return;
        }
        before.label = label.into();
        before.mode = undo_mode(label);
        self.undo.push(before);
        self.redo.clear();
    }

    /// Run `f` and record an undo step if branches moved.
    pub fn undoable(&mut self, label: &str, f: impl FnOnce(&mut App)) {
        let before = self.snap(label);
        f(self);
        self.push_undo(before, label);
    }

    fn restore(&mut self, target: &Snap, mode: &str) -> bool {
        let cur = self.snap("");
        let track = |a: &mut App, b: &str| {
            if let Some(up) = target.upstreams.get(b) {
                a.git_out(&["branch", "--set-upstream-to", up, b]);
            }
        };
        // 1. every branch except the checked-out one goes back to its old position
        for (b, id) in &target.branches {
            if cur.head_branch.as_deref() == Some(b.as_str()) || cur.branches.get(b) == Some(id) {
                continue;
            }
            let ids = id.to_string();
            if self.git_logged(&["branch", "-f", b, &ids]).is_none() {
                return false;
            }
            if !cur.branches.contains_key(b) {
                track(self, b);
            }
        }
        // 2. HEAD
        match (&target.head_branch, target.head_id) {
            (Some(b), Some(id)) if cur.head_branch.as_deref() == Some(b.as_str()) => {
                if cur.head_id != Some(id) && self.git_logged(&["reset", mode, &id.to_string()]).is_none() {
                    return false;
                }
            }
            // undoing the very first commit: the branch didn't exist yet
            (Some(b), None) if cur.head_branch.as_deref() == Some(b.as_str()) => {
                if cur.head_id.is_some() && self.git_logged(&["update-ref", "-d", &format!("refs/heads/{b}")]).is_none() {
                    return false;
                }
            }
            (Some(b), _) => {
                // carry local changes over (they may come from a stash that was popped)
                let out = self.git_out(&["checkout", b]);
                if !out.ok {
                    let out2 = self.git_out(&["checkout", "-m", b]);
                    if !out2.ok {
                        self.toast(out.error_line());
                        return false;
                    }
                }
            }
            (None, Some(id)) => {
                if self.git_logged(&["checkout", "--detach", &id.to_string()]).is_none() {
                    return false;
                }
            }
            (None, None) => {}
        }
        // 3. the branch we left: back to its old position, or gone if it didn't exist
        if let Some(old) = &cur.head_branch
            && target.head_branch.as_deref() != Some(old.as_str())
        {
            match target.branches.get(old) {
                Some(id) if cur.branches.get(old) != Some(id) => {
                    let ids = id.to_string();
                    self.git_logged(&["branch", "-f", old, &ids]);
                }
                None => {
                    self.git_logged(&["branch", "-D", old]);
                }
                _ => {}
            }
        }
        // 4. staged changes that went into a rewritten commit (`--mixed` left the files as they
        // are, so only the index gets them back)
        if let Some(p) = &target.restage {
            let to = if mode == "--mixed" { "--cached" } else { "--index" };
            let mut c = git::command(&self.data.workdir, &["apply", to, "--binary", "--whitespace=nowarn", "-"]);
            c.env("GIT_OPTIONAL_LOCKS", "0");
            let out = git::run_with(c, Some(p));
            self.log_cmd(&format!("git apply {to} (restore staged changes)"), &out);
        }
        // 5. branches created since
        for b in cur.branches.keys() {
            if !target.branches.contains_key(b) && cur.head_branch.as_deref() != Some(b.as_str()) && target.head_branch.as_deref() != Some(b.as_str()) {
                self.git_logged(&["branch", "-D", b]);
            }
        }
        true
    }

    pub fn do_undo(&mut self) {
        if self.status.op.is_some() {
            return self.toast("Finish or abort the merge / rebase first");
        }
        let Some(target) = self.undo.pop() else {
            // nothing from this session: offer the last reflog step
            let r = git::ok(&self.data.workdir, &["reflog", "-n", "1", "--format=%gs"]).unwrap_or_default();
            let r = r.trim().to_string();
            if r.is_empty() {
                return self.toast("Nothing to undo");
            }
            // only simple, whole steps can be undone from the reflog (not the middle of a rebase)
            if r.starts_with("rebase") || r.starts_with("cherry-pick") || r.starts_with("bisect") {
                return self.toast("Nothing to undo in this session — the last git step was part of a rebase; see :reflog");
            }
            return self.exec(confirm(
                "Undo the last git action?",
                vec![format!("Last action (reflog): {r}"), "This moves HEAD back with git reset --keep HEAD@{1}.".into()],
                "Undo",
                false,
                Act::Reset(ObjectId::null(gix::hash::Kind::Sha1), "undo-reflog".into()),
            ));
        };
        let label = target.label.clone();
        let mut now = self.snap(&label);
        now.label = label.clone();
        now.mode = target.mode;
        // a step that changes nothing any more (e.g. its rebase was aborted): skip it
        if now.head_branch == target.head_branch && now.head_id == target.head_id && now.branches == target.branches && target.restage.is_none() {
            self.reload();
            return self.do_undo();
        }
        if self.restore(&target, target.mode) {
            self.redo.push(now);
            self.toast(format!("Undid: {label}"));
        } else {
            self.undo.push(target);
        }
        self.reload();
    }

    pub fn do_redo(&mut self) {
        let Some(target) = self.redo.pop() else { return self.toast("Nothing to redo") };
        let label = target.label.clone();
        let mut now = self.snap(&label);
        now.label = label.clone();
        now.mode = target.mode;
        let mut t = target.clone();
        t.restage = None;
        if self.restore(&t, target.mode) {
            self.undo.push(now);
            self.toast(format!("Redid: {label}"));
        } else {
            self.redo.push(target);
        }
        self.reload();
    }

    // ---------------------------------------------------------------- helpers

    pub fn head_name(&self) -> String {
        match (&self.data.head_branch, self.data.head_id) {
            (Some(b), _) => b.clone(),
            (None, Some(id)) => format!("HEAD@{}", id.to_hex_with_len(7)),
            _ => "HEAD".into(),
        }
    }

    fn remote_for(&self, branch: &str) -> String {
        self.data
            .upstreams
            .get(branch)
            .map(|u| u.remote.clone())
            .or_else(|| {
                let rs = git::ok(&self.data.workdir, &["remote"]).ok()?;
                let rs: Vec<String> = rs.lines().map(str::to_string).collect();
                if rs.iter().any(|r| r == "origin") { Some("origin".into()) } else { rs.first().cloned() }
            })
            .unwrap_or_else(|| "origin".into())
    }

    fn has_upstream(&self, branch: &str) -> bool {
        self.data.upstreams.contains_key(branch) || git::run(&self.data.workdir, &["rev-parse", "--abbrev-ref", &format!("{branch}@{{upstream}}")]).ok
    }

    pub fn goto_conflicts(&mut self) {
        self.view = View::Changes;
        self.last_side = Side::Unstaged;
        if let Some(e) = self.status.entries.iter().find(|e| e.conflict) {
            self.sel_u = e.path.clone();
            self.ch_follow = true;
            self.focus = Focus::CDiff;
        } else {
            self.focus = Focus::Unstaged;
        }
    }

    /// After a merge / rebase / cherry-pick / revert: conflicts → Changes view.
    fn after_op(&mut self, out: &Out, ok_msg: &str) {
        self.reload();
        if out.ok {
            self.toast(ok_msg.to_string());
        } else if self.status.op.is_some() || self.status.conflicts() > 0 {
            let n = self.status.conflicts();
            self.toast(if n > 0 { format!("Stopped on {n} conflicted file(s) — pick Ours / Theirs, then mark resolved") } else { "Stopped — continue or abort from the banner menu".to_string() });
            self.goto_conflicts();
        } else {
            self.toast(out.error_line());
        }
    }

    fn short(id: &ObjectId) -> String {
        id.to_hex_with_len(7).to_string()
    }

    fn commit_of(&self, id: &ObjectId) -> Option<crate::repo::CommitInfo> {
        if let Some(&i) = self.data.index.get(id) {
            return self.data.commits.get(i).cloned();
        }
        None
    }

    fn parent_of(&self, id: &ObjectId) -> Option<ObjectId> {
        if let Some(c) = self.commit_of(id) {
            return c.parents.first().copied();
        }
        git::ok(&self.data.workdir, &["rev-parse", "-q", "--verify", &format!("{id}^")]).ok().and_then(|s| ObjectId::from_hex(s.trim().as_bytes()).ok())
    }

    fn is_merge(&self, id: &ObjectId) -> bool {
        self.commit_of(id).is_some_and(|c| c.parents.len() > 1)
    }

    fn on_head_chain(&self, id: &ObjectId) -> bool {
        git::run(&self.data.workdir, &["merge-base", "--is-ancestor", &id.to_string(), "HEAD"]).ok
    }

    // ---------------------------------------------------------------- history rewriting

    /// Commits `base..HEAD`, oldest first (`base == None`: the whole branch).
    fn chain(&self, base: Option<ObjectId>) -> Vec<ObjectId> {
        let range = match base {
            Some(b) => format!("{b}..HEAD"),
            None => "HEAD".into(),
        };
        git::ok(&self.data.workdir, &["rev-list", "--reverse", &range])
            .map(|s| s.lines().filter_map(|l| ObjectId::from_hex(l.trim().as_bytes()).ok()).collect())
            .unwrap_or_default()
    }

    /// Run `git rebase -i` with our plan (action per commit, oldest first).
    fn rewrite(&mut self, label: &str, base: Option<ObjectId>, plan: Vec<(RAction, ObjectId)>, msgs: Vec<(ObjectId, String)>, autosquash: bool) {
        if !autosquash && let Some(why) = self.rewrite_blocker(base, None) {
            return self.toast(why);
        }
        let plan_text: String = plan.iter().map(|(a, id)| format!("{} {id}\n", a.word())).collect();
        let msgs_text: String = msgs.iter().map(|(id, m)| format!("{id}\0{m}\0")).collect();
        // the messages live in the git dir: still there if vegit restarts while the rebase is stopped
        let mf_path = self.data.git_dir.join("vegit-rebase-msgs");
        let mf_ok = std::fs::write(&mf_path, &msgs_text).map(|_| mf_path);
        let (Ok(pf), Ok(mf)) = (git::temp_file("plan", &plan_text), mf_ok) else {
            return self.toast("Couldn't write a temp file");
        };
        let base_s = base.map(|b| b.to_string());
        // cleanup=whitespace + our editor removing only git's own template lines: commit messages
        // keep lines that start with '#' (issue refs like "#42")
        let mut args = vec!["-c", "commit.cleanup=whitespace", "rebase", "-i", "--autostash"];
        if autosquash {
            args.push("--autosquash");
        }
        match &base_s {
            Some(b) => args.push(b),
            None => args.push("--root"),
        }
        let mut c = git::command(&self.data.workdir, &args);
        c.env("GIT_SEQUENCE_EDITOR", format!("{} --sequence-editor", git::self_cmd()));
        if !autosquash || !plan.is_empty() {
            c.env("VEGIT_PLAN", &pf);
        }
        c.env("VEGIT_MSGS", &mf).env("VEGIT_GIT_DIR", &self.data.git_dir).env("VEGIT_STRIP_TEMPLATE", "1");
        let before = self.snap(label);
        let out = git::run_with(c, None);
        let _ = std::fs::remove_file(pf);
        // stopped on a conflict: the reword messages are still needed when it continues
        if self.data.git_dir.join("rebase-merge").exists() {
            self.rebase_msgs = Some(mf);
        } else {
            let _ = std::fs::remove_file(mf);
        }
        if out.text().contains("Applying autostash resulted in conflicts") {
            self.log_cmd(&format!("git {}", args.join(" ")), &out);
            self.push_undo(before, label);
            self.reload();
            self.toast("Done, but your local changes conflicted when put back — they are kept in Stashes");
            return;
        }
        self.log_cmd(&format!("git {}", args.join(" ")), &out);
        self.push_undo(before, label);
        let pushed = self.data.head_branch.as_ref().is_some_and(|b| self.data.has_upstream(b));
        let msg = format!("{label}{}", if pushed { " · already pushed? push with force-with-lease" } else { "" });
        self.after_op(&out, &msg);
        if out.ok {
            self.select_head();
        }
    }

    fn rewrite_one(&mut self, id: ObjectId, label: &str, f: impl Fn(&mut Vec<(RAction, ObjectId)>, usize) -> bool, msgs: Vec<(ObjectId, String)>, base_of: Option<ObjectId>) {
        if self.status.op.is_some() {
            return self.toast("A merge / rebase is in progress — finish or abort it first");
        }
        if !self.on_head_chain(&id) {
            return self.toast("That commit isn't on the current branch");
        }
        let base = base_of;
        let mut plan: Vec<(RAction, ObjectId)> = self.chain(base).into_iter().map(|c| (RAction::Pick, c)).collect();
        let Some(i) = plan.iter().position(|(_, c)| *c == id) else { return self.toast("Commit not found in the branch") };
        if !f(&mut plan, i) {
            return;
        }
        self.rewrite(label, base, plan, msgs, false);
    }

    pub fn do_squash(&mut self, id: ObjectId, fixup: bool) {
        let Some(p) = self.parent_of(&id) else { return self.toast("No commit below to squash into") };
        if self.is_merge(&id) || self.is_merge(&p) {
            return self.toast("Can't squash with a merge commit");
        }
        let base = self.parent_of(&p);
        let a = if fixup { RAction::Fixup } else { RAction::Squash };
        self.rewrite_one(id, if fixup { "Fixup into the commit below" } else { "Squashed into the commit below" }, move |plan, i| {
            plan[i].0 = a;
            i > 0
        }, vec![], base);
    }

    pub fn do_drop(&mut self, id: ObjectId) {
        if self.is_merge(&id) {
            return self.toast("Can't drop a merge commit");
        }
        let base = self.parent_of(&id);
        self.rewrite_one(id, "Dropped commit", |plan, i| {
            plan[i].0 = RAction::Drop;
            true
        }, vec![], base);
    }

    pub fn do_move(&mut self, id: ObjectId, dir: isize) {
        if self.is_merge(&id) {
            return self.toast("Can't move a merge commit");
        }
        if dir < 0 && Some(id) == self.data.head_id {
            return self.toast("Already the newest commit");
        }
        // keep the selection on the moved commit
        let pos = (self.sel as isize + dir).max(0) as usize;
        self.do_move_inner(id, dir);
        if self.status.op.is_none() {
            self.select_commit_idx(pos);
        }
    }

    fn do_move_inner(&mut self, id: ObjectId, dir: isize) {
        if dir > 0 {
            // down = swap with its parent
            let Some(p) = self.parent_of(&id) else { return self.toast("Already the first commit") };
            let base = self.parent_of(&p);
            self.rewrite_one(id, "Moved commit down", |plan, i| {
                if i == 0 {
                    return false;
                }
                plan.swap(i, i - 1);
                true
            }, vec![], base);
        } else {
            let base = self.parent_of(&id);
            self.rewrite_one(id, "Moved commit up", |plan, i| {
                if i + 1 >= plan.len() {
                    return false;
                }
                plan.swap(i, i + 1);
                true
            }, vec![], base);
        }
    }

    pub fn do_reword(&mut self, id: ObjectId, msg: String) {
        if Some(id) == self.data.head_id {
            let Ok(f) = git::temp_file("msg", &msg) else { return };
            let fs = f.display().to_string();
            self.undoable("reword", |a| {
                if a.git_logged(&["commit", "--amend", "--only", "--allow-empty", "-F", &fs]).is_some() {
                    a.toast("Message updated");
                }
            });
            let _ = std::fs::remove_file(f);
            self.reload();
            self.select_head();
            return;
        }
        let base = self.parent_of(&id);
        self.rewrite_one(id, "Message updated", |plan, i| {
            plan[i].0 = RAction::Reword;
            true
        }, vec![(id, msg)], base);
    }

    pub fn do_amend_into(&mut self, id: ObjectId) {
        if self.status.staged().next().is_none() {
            return self.toast("Nothing staged to amend into this commit");
        }
        if Some(id) == self.data.head_id {
            self.undoable("amend", |a| {
                if a.git_logged(&["commit", "--amend", "--no-edit"]).is_some() {
                    a.toast("Amended the last commit");
                }
            });
            self.reload();
            return;
        }
        let base = self.parent_of(&id);
        // check everything *before* making the fixup commit
        if let Some(why) = self.rewrite_blocker(base, Some(id)) {
            return self.toast(why);
        }
        let staged = git::run(&self.data.workdir, &["diff", "--cached", "--binary"]).stdout;
        let mut before = self.snap("amend into commit");
        before.restage = Some(staged);
        if self.git_logged(&["commit", "--no-verify", &format!("--fixup={id}")]).is_none() {
            return;
        }
        let n = self.undo.len();
        self.rewrite("Amended staged changes into the commit", base, vec![], vec![], true);
        // one undo step for both commands, which also puts the staged changes back
        self.undo.truncate(n);
        before.mode = "--keep";
        self.undo.push(before);
        self.redo.clear();
        if self.status.op.is_some() {
            self.toast("Stopped on a conflict — resolve and continue; aborting puts your staged changes back");
        }
    }

    /// Split a commit: a rebase stops on it and its changes come back unstaged in Changes (new
    /// files too, as intent-to-add). Each part is committed as usual; Continue commits what is
    /// left with the original message and replays the newer commits on top.
    pub fn do_split(&mut self, id: ObjectId) {
        if self.is_merge(&id) {
            return self.toast("Can't split a merge commit");
        }
        let Some(parent) = self.parent_of(&id) else { return self.toast("Can't split the very first commit of the repo") };
        self.rewrite_one(id, "Split commit", |plan, i| {
            plan[i].0 = RAction::Edit;
            true
        }, vec![], Some(parent));
        // stopped on the commit (with no change: the same id)?
        let w = self.data.workdir.clone();
        let ids = id.to_string();
        let at = git::ok(&w, &["rev-parse", "HEAD"]).is_ok_and(|s| s.trim() == ids);
        if self.status.op.is_none() || !at {
            return;
        }
        if self.git_logged(&["reset", "-q", "HEAD~"]).is_none() {
            return;
        }
        // files the commit added: tracked again (intent-to-add) so they show as new and get committed
        let added = git::ok(&w, &["diff-tree", "--no-commit-id", "--name-only", "-r", "-z", "--diff-filter=A", &ids]).unwrap_or_default();
        if !added.trim_matches('\0').is_empty() {
            let mut c = git::command(&w, &["add", "-N", "--pathspec-from-file=-", "--pathspec-file-nul"]);
            c.env("GIT_OPTIONAL_LOCKS", "0");
            let out = git::run_with(c, Some(&added));
            self.log_cmd("git add -N (files the commit added)", &out);
        }
        let _ = std::fs::write(self.data.git_dir.join("vegit-split"), &ids);
        self.splitting = Some(id);
        self.draft_msg = (String::new(), String::new());
        self.reload();
        self.view = View::Changes;
        self.last_side = Side::Unstaged;
        self.focus = Focus::Unstaged;
        self.toast(format!("Splitting {}: stage a part and commit it, as many times as needed — Continue commits the rest with the original message", Self::short(&id)));
    }

    /// Continue a split: what is left goes into one last commit with the original message,
    /// author and date. False when that commit failed.
    fn finish_split(&mut self, id: ObjectId) -> bool {
        if self.status.entries.iter().all(|e| e.untracked) {
            return true;
        }
        if self.git_logged(&["add", "-u"]).is_none() {
            return false;
        }
        self.git_logged(&["commit", "-C", &id.to_string()]).is_some()
    }

    /// Absorb: each staged change goes into the commit of this branch that wrote the lines it
    /// touches (blame), as fixup commits replayed right after their targets. Changes that don't
    /// clearly belong to one commit stay staged. One undo step puts everything back.
    pub fn do_absorb(&mut self) {
        use crate::absorb;
        if self.status.staged().next().is_none() {
            return self.toast("Stage the fixes first — absorb moves staged changes into the commits that wrote those lines");
        }
        if self.status.op.is_some() {
            return self.toast("A merge / rebase is in progress — finish or abort it first");
        }
        let (Some(branch), Some(head0)) = (self.data.head_branch.clone(), self.data.head_id) else {
            return self.toast("Check out a branch first (HEAD is detached)");
        };
        let w = self.data.workdir.clone();
        // the branch's own commits, newest first: not on another local branch, a tag or a remote
        // (its own upstream excepted: those can be pushed again with force-with-lease); stop at a merge
        let excl_cur = format!("--exclude={branch}");
        let excl_up = self.data.upstreams.get(&branch).map(|u| format!("--exclude={}", u.short));
        let mut args = vec!["rev-list", "--parents", "--max-count=50", "HEAD", "--not", &excl_cur, "--branches"];
        if let Some(e) = &excl_up {
            args.push(e);
        }
        args.extend(["--remotes", "--tags"]);
        let mut own: Vec<ObjectId> = Vec::new();
        let mut oldest_parent: Option<String> = None;
        for l in git::ok(&w, &args).unwrap_or_default().lines() {
            let ids: Vec<&str> = l.split_whitespace().collect();
            if ids.len() > 2 {
                break;
            }
            let Some(id) = ids.first().and_then(|s| ObjectId::from_hex(s.as_bytes()).ok()) else { break };
            own.push(id);
            oldest_parent = ids.get(1).map(|s| s.to_string());
        }
        if own.is_empty() {
            return self.toast("No commits of this branch to absorb into (its commits are all on another branch or a remote)");
        }
        let rank: HashMap<String, usize> = own.iter().enumerate().map(|(i, id)| (id.to_string(), i)).collect();

        let diff = git::ok(&w, &["diff", "--cached", "-U0", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/"]).unwrap_or_default();
        let (files, mut left) = absorb::parse_diff(&diff);
        // blame every file at once (one git process each, in parallel), only back to the branch's start
        let range = match &oldest_parent {
            Some(p) => format!("{p}..HEAD"),
            None => "HEAD".into(),
        };
        let blames: Vec<Vec<String>> = std::thread::scope(|s| {
            let hs: Vec<_> = files
                .iter()
                .map(|f| {
                    let (w, range, path) = (&w, &range, &f.path);
                    s.spawn(move || git::ok(w, &["blame", "--porcelain", range, "--", path]).map(|o| absorb::parse_blame(&o)).unwrap_or_default())
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap_or_default()).collect()
        });
        // target rank → (file, hunk) pairs
        let mut groups: std::collections::BTreeMap<usize, Vec<(usize, usize)>> = Default::default();
        for (fi, f) in files.iter().enumerate() {
            for (hi, h) in f.hunks.iter().enumerate() {
                match absorb::owner(h, &blames[fi], &rank) {
                    Some(r) => groups.entry(r).or_default().push((fi, hi)),
                    None => left += 1,
                }
            }
        }
        if groups.is_empty() {
            return self.toast("Nothing absorbed: no staged change clearly belongs to one commit of this branch (new lines, or lines from several commits)");
        }

        // build one fixup commit per target on top of HEAD, in a temporary index: nothing in the
        // repo changes if a step fails
        let tmp_index = self.data.git_dir.join("vegit-absorb-index");
        let tmp = |args: &[&str], input: Option<&str>| {
            let mut c = git::command(&w, args);
            c.env("GIT_INDEX_FILE", git::arg_path(&tmp_index));
            git::run_with(c, input)
        };
        let mut cur = head0;
        let mut applied: HashMap<usize, Vec<(usize, isize)>> = HashMap::new();
        let mut fixups: Vec<(ObjectId, ObjectId)> = Vec::new(); // (fixup, target)
        let mut failed: Option<String> = None;
        for (&r, hunks) in groups.iter().rev() {
            let target = own[r];
            let mut patch = String::new();
            let mut by_file: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
            for &(fi, hi) in hunks {
                by_file.entry(fi).or_default().push(hi);
            }
            for (fi, his) in &by_file {
                patch.push_str(&absorb::file_patch(&files[*fi], his, applied.get(fi).map(Vec::as_slice).unwrap_or(&[])));
            }
            let cs = cur.to_string();
            let out = tmp(&["read-tree", &cs], None);
            let out = if out.ok { tmp(&["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn", "-"], Some(&patch)) } else { out };
            let tree = if out.ok { tmp(&["write-tree"], None) } else { out };
            if !tree.ok {
                failed = Some(tree.error_line());
                break;
            }
            let subject = self.commit_of(&target).map(|c| c.summary).or_else(|| git::ok(&w, &["log", "-1", "--format=%s", &target.to_string()]).ok().map(|s| s.trim().to_string())).unwrap_or_default();
            let msg = format!("fixup! {subject}");
            let made = git::ok(&w, &["commit-tree", tree.stdout.trim(), "-p", &cs, "-m", &msg]);
            let Some(id) = made.ok().and_then(|s| ObjectId::from_hex(s.trim().as_bytes()).ok()) else {
                failed = Some("couldn't create the fixup commit".into());
                break;
            };
            fixups.push((id, target));
            cur = id;
            for (fi, his) in by_file {
                let a = applied.entry(fi).or_default();
                a.extend(his.iter().map(|&hi| (hi, files[fi].hunks[hi].new_len as isize - files[fi].hunks[hi].old_len as isize)));
            }
        }
        let _ = std::fs::remove_file(&tmp_index);
        if let Some(e) = failed {
            return self.toast(format!("Absorb failed, nothing changed: {e}"));
        }
        let oldest_target = own[*groups.keys().next_back().unwrap_or(&0)];
        let base = self.parent_of(&oldest_target);
        let pushed = self.data.upstreams.get(&branch).is_some_and(|u| git::run(&w, &["merge-base", "--is-ancestor", &oldest_target.to_string(), &u.short]).ok);
        if let Some(why) = self.rewrite_blocker(base, None) {
            return self.toast(why);
        }
        // what stays staged afterwards (HEAD with the fixups → the index as it is now)
        let cs = cur.to_string();
        let index_tree = git::ok(&w, &["write-tree"]).unwrap_or_default();
        let rest = git::run(&w, &["diff", "--binary", "--no-color", "--no-ext-diff", "--no-textconv", &cs, index_tree.trim()]).stdout;
        let mut before = self.snap("absorb");
        // undo: HEAD back with --mixed (files untouched), then the staged changes on the index again
        before.restage = Some(git::run(&w, &["diff", "--cached", "--binary", "--no-color", "--no-ext-diff", "--no-textconv"]).stdout);
        before.mode = "--mixed";
        let h0 = head0.to_string();
        if self.git_logged(&["update-ref", "-m", "vegit: absorb", "HEAD", &cs, &h0]).is_none() {
            return;
        }
        // replay: each fixup right after the commit it fixes
        let mut plan: Vec<(RAction, ObjectId)> = Vec::new();
        for c in self.chain(base) {
            if fixups.iter().any(|(f, _)| *f == c) {
                continue;
            }
            plan.push((RAction::Pick, c));
            plan.extend(fixups.iter().filter(|(_, t)| *t == c).map(|(f, _)| (RAction::Fixup, *f)));
        }
        let n = self.undo.len();
        self.rewrite("Absorbed", base, plan, vec![], false);
        self.undo.truncate(n);
        self.undo.push(before);
        self.redo.clear();
        if self.status.op.is_some() {
            return self.toast("Stopped on a conflict — resolve and continue, or abort to put everything back");
        }
        if git::ok(&w, &["rev-parse", "HEAD"]).is_ok_and(|s| s.trim() == cs) {
            // the rebase didn't run: take the fixup commits away again
            self.do_undo();
            return;
        }
        // the rebase's autostash gave the staged changes back unstaged: stage the rest again
        let same = git::ok(&w, &["rev-parse", "HEAD^{tree}", &format!("{cs}^{{tree}}")]).is_ok_and(|s| {
            let v: Vec<&str> = s.lines().collect();
            v.len() == 2 && v[0] == v[1]
        });
        if !rest.trim().is_empty() && same {
            self.git_logged(&["reset", "-q"]);
            let mut c = git::command(&w, &["apply", "--cached", "--binary", "--whitespace=nowarn", "-"]);
            c.env("GIT_OPTIONAL_LOCKS", "0");
            let out = git::run_with(c, Some(&rest));
            self.log_cmd("git apply --cached (stage the changes absorb left)", &out);
        }
        self.reload();
        let moved = groups.values().map(Vec::len).sum::<usize>();
        let s = |n: usize| if n == 1 { "" } else { "s" };
        let mut msg = format!("Absorbed {moved} change{} into {} commit{}", s(moved), groups.len(), s(groups.len()));
        if left > 0 {
            msg.push_str(&format!(" · {left} left staged (no single commit owns those lines)"));
        }
        if pushed {
            msg.push_str(" · rewrote pushed commits: push with force-with-lease");
        }
        self.toast(msg);
        self.select_head();
    }

    /// Why history from `base` to HEAD can't be rewritten (or None).
    fn rewrite_blocker(&self, base: Option<ObjectId>, target: Option<ObjectId>) -> Option<String> {
        if self.status.op.is_some() {
            return Some("A merge / rebase is in progress — finish or abort it first".into());
        }
        if self.data.head_branch.is_none() {
            return Some("Check out a branch first (HEAD is detached)".into());
        }
        if let Some(t) = target
            && !self.on_head_chain(&t)
        {
            return Some("That commit isn't on the current branch".into());
        }
        let range = match base {
            Some(b) => format!("{b}..HEAD"),
            None => "HEAD".into(),
        };
        let merges = git::ok(&self.data.workdir, &["rev-list", "--merges", &range]).unwrap_or_default();
        if !merges.trim().is_empty() {
            return Some("There are merge commits in between — vegit only rewrites straight history".into());
        }
        // the oldest rewritten commit must not be shared with another local branch
        let first = git::ok(&self.data.workdir, &["rev-list", "--reverse", &range]).unwrap_or_default();
        if let Some(c) = first.lines().next() {
            let others = git::ok(&self.data.workdir, &["for-each-ref", "--contains", c, "--format=%(refname:short)", "refs/heads"]).unwrap_or_default();
            let cur = self.data.head_branch.clone().unwrap_or_default();
            if let Some(o) = others.lines().find(|b| *b != cur) {
                return Some(format!("Those commits are also on '{o}' — rewriting them here would duplicate them"));
            }
        }
        None
    }

    pub fn open_irebase(&mut self, base: ObjectId) {
        if self.data.head_branch.is_none() {
            return self.toast("Check out a branch first");
        }
        let chain = self.chain(Some(base));
        if chain.is_empty() {
            return self.toast("No commits after this one on the current branch");
        }
        let items = chain
            .iter()
            .rev()
            .map(|id| IRItem {
                id: *id,
                summary: self.commit_of(id).map(|c| c.summary).unwrap_or_else(|| Self::short(id)),
                action: RAction::Pick,
                msg: None,
            })
            .collect();
        self.popups.push(Popup::IRebase(IRebase { base, label: Self::short(&base), items, sel: 0 }));
    }

    pub fn run_irebase(&mut self, ir: IRebase) {
        let plan: Vec<(RAction, ObjectId)> = ir.items.iter().rev().map(|i| (i.action, i.id)).collect();
        let msgs: Vec<(ObjectId, String)> = ir.items.iter().filter_map(|i| i.msg.clone().map(|m| (i.id, m))).collect();
        // squash / fixup need a kept commit before them (dropped ones don't count)
        let mut kept = false;
        for (a, _) in &plan {
            match a {
                RAction::Squash | RAction::Fixup if !kept => return self.toast("squash / fixup needs a kept (picked) commit below it"),
                RAction::Drop => {}
                _ => kept = true,
            }
        }
        self.rewrite("Interactive rebase done", Some(ir.base), plan, msgs, false);
    }

    // ---------------------------------------------------------------- remote

    pub fn fetch(&mut self) {
        self.spawn_job(vec!["fetch".into(), "--all".into(), "--prune".into()], "fetching…", After::Fetch);
    }

    pub fn pull(&mut self, rebase: bool, then_push: Option<(String, bool, bool)>) {
        let Some(b) = self.data.head_branch.clone() else { return self.toast("Detached HEAD — check out a branch first") };
        if !self.has_upstream(&b) {
            return self.toast(format!("'{b}' has no upstream yet — push it first"));
        }
        let snap = self.snap("pull");
        let mode = if rebase { "--rebase" } else { "--no-rebase" };
        self.spawn_job(vec!["pull".into(), mode.into(), "--autostash".into()], "pulling…", After::Pull { then_push, snap: Box::new(snap) });
    }

    /// `P`: the branch goes to the default remote (`default_remote`). Several remotes and no
    /// way to tell which one: ask once and remember it (`remote.pushDefault`).
    pub fn push_branch(&mut self, branch: &str, force: bool, tags: bool, open_pr: bool) {
        if self.remotes.is_empty() {
            return self.toast("No remote yet — add one: Remotes in the sidebar → n");
        }
        let Some(remote) = self.default_remote() else {
            let items = self.remotes.iter().take(9).enumerate().map(|(i, (n, u))| item(&(i + 1).to_string(), format!("{n}   {u}"), Act::SetPushDefault(n.clone(), Some(branch.to_string())))).collect();
            return self.popups.push(Popup::Menu(Menu::new("Push to which remote by default?", items)));
        };
        let first_push = !self.has_upstream(branch);
        self.push_job(branch, vec![remote], vec![], force, tags, open_pr, first_push);
    }

    /// The remote `P` pushes to: `remote.pushDefault` (set from the sidebar), else the only
    /// remote, else origin. None: several remotes and none of those.
    pub fn default_remote(&self) -> Option<String> {
        let has = |n: &str| self.remotes.iter().any(|(r, _)| r == n);
        if let Some(d) = &self.data.push_default
            && has(d)
        {
            return Some(d.clone());
        }
        if self.remotes.len() == 1 {
            return self.remotes.first().map(|(n, _)| n.clone());
        }
        has("origin").then(|| "origin".to_string())
    }

    /// Make `remote` the one `P` pushes to (git's own `remote.pushDefault`, so a plain
    /// `git push` agrees), then push `then_push` there.
    pub fn set_push_default(&mut self, remote: &str, then_push: Option<String>) {
        if self.git_logged(&["config", "remote.pushDefault", remote]).is_none() {
            return;
        }
        self.data.push_default = Some(remote.to_string());
        self.rebuild_side();
        self.toast(format!("P now pushes to {remote}"));
        if let Some(b) = then_push {
            self.push_branch(&b, false, false, false);
        }
    }

    /// Push `branch` to the first of `remotes`; the job goes on with the rest when it succeeds.
    /// `set_up`: the first one becomes the branch's upstream (`-u`).
    #[allow(clippy::too_many_arguments)]
    pub fn push_job(&mut self, branch: &str, mut remotes: Vec<String>, done: Vec<String>, force: bool, tags: bool, open_pr: bool, set_up: bool) {
        if remotes.is_empty() {
            return;
        }
        let remote = remotes.remove(0);
        let mut args: Vec<String> = vec!["push".into()];
        if force {
            args.push("--force-with-lease".into());
        }
        if set_up {
            args.push("-u".into());
        }
        if tags {
            args.push("--tags".into());
        }
        args.push(remote.clone());
        // to the tracked remote: the configured upstream branch (it may have another name)
        match self.data.upstreams.get(branch) {
            Some(u) if !u.merge.is_empty() && u.remote == remote && !set_up => args.push(format!("refs/heads/{branch}:{}", u.merge)),
            _ => args.push(branch.into()),
        }
        let several = !remotes.is_empty() || !done.is_empty() || self.remotes.len() > 1;
        let busy = if several { format!("pushing {branch} → {remote}…") } else { format!("pushing {branch}…") };
        self.spawn_job(args, &busy, After::Push { branch: branch.into(), remote, rest: remotes, done, tags, force, open_pr });
    }

    /// "Push to…": tick any of the remotes (the default one is ticked), push once. Doesn't
    /// change the default.
    pub fn push_to_form(&mut self, branch: Option<String>) {
        const KEYS: [&str; 12] = ["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11"];
        let Some(branch) = branch.or_else(|| self.data.head_branch.clone()) else { return self.toast("Detached HEAD — check out a branch first") };
        if self.remotes.is_empty() {
            return self.toast("No remote yet — add one: Remotes in the sidebar → n");
        }
        let def = self.default_remote();
        let remotes: Vec<(String, String)> = self.remotes.iter().take(KEYS.len()).cloned().collect();
        let mut fields: Vec<Field> = remotes
            .iter()
            .zip(KEYS)
            .map(|((n, u), k)| {
                let is_def = def.as_deref() == Some(n.as_str());
                check(k, n, is_def, &if is_def { format!("default · {u}") } else { u.clone() })
            })
            .collect();
        fields.push(check("f", "Force with lease", false, "overwrite, only after rewriting pushed commits"));
        let mut f = Form::new(format!("Push '{branch}' to"), fields, "Push", FormKind::PushTo { branch, remotes: remotes.into_iter().map(|(n, _)| n).collect() });
        f.desc = vec!["Once — P keeps pushing to the default remote".into()];
        f.width = 74;
        self.popups.push(Popup::Form(f));
    }

    /// The remotes ticked in "Push to…" (the default one first: a first push tracks it).
    pub fn push_to_submit(&mut self, branch: &str, picked: Vec<String>, force: bool) {
        if picked.is_empty() {
            return self.toast("Tick at least one remote");
        }
        let mut picked = picked;
        if let Some(d) = self.default_remote()
            && let Some(i) = picked.iter().position(|n| *n == d)
        {
            let n = picked.remove(i);
            picked.insert(0, n);
        }
        let first_push = !self.has_upstream(branch);
        self.push_job(branch, picked, vec![], force, false, false, first_push);
    }

    pub fn open_pr(&mut self, branch: Option<String>) {
        let Some(b) = branch.or_else(|| self.data.head_branch.clone()) else { return self.toast("No branch to open a pull request for") };
        let Some(f) = self.forge.clone() else { return self.toast("No GitHub / GitLab / Gitea / Bitbucket remote found") };
        if let Some(pr) = self.prs.get(&b) {
            let url = f.pr_url(pr.number);
            return self.open_url(&url);
        }
        let remote = self.remote_for(&b);
        // the branch name on the remote (upstream may differ)
        let remote_b = self.data.upstreams.get(&b).map(|u| u.merge.trim_start_matches("refs/heads/").to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| b.clone());
        if !self.data.refs.iter().any(|r| r.kind == RefKind::Remote && r.name == format!("{remote}/{remote_b}")) {
            self.toast(format!("Pushing {b} first…"));
            return self.push_branch(&b, false, false, true);
        }
        let target = git::ok(&self.data.workdir, &["symbolic-ref", "--short", &format!("refs/remotes/{remote}/HEAD")])
            .ok()
            .map(|s| s.trim().trim_start_matches(&format!("{remote}/")).to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| if self.data.refs.iter().any(|r| r.name == "main") { "main".into() } else { "master".into() });
        if remote_b == target {
            return self.toast(format!("'{b}' is the target branch — open a {} from a feature branch", f.abbr()));
        }
        let url = f.new_pr_url(&remote_b, &target);
        self.open_url(&url);
    }

    pub fn open_url(&mut self, url: &str) {
        // tests: show the URL instead of opening a browser
        if std::env::var_os("VEGIT_NO_BROWSER").is_some() {
            return self.toast(format!("Would open {url}"));
        }
        match sys::open_url(url) {
            Ok(()) => self.toast(format!("Opened {}", url.trim_start_matches("https://"))),
            Err(e) => self.toast(format!("Couldn't open the browser: {e}")),
        }
    }

    // ---------------------------------------------------------------- clone / start screen

    /// Rows of the start screen: "Open a repository on this computer…", "Clone a repository…",
    /// then the recent repos.
    pub fn start_items(&self) -> Vec<StartItem> {
        let mut v = vec![StartItem::Open, StartItem::Clone];
        v.extend(sys::recent_repos().into_iter().take(15).map(StartItem::Recent));
        v
    }

    pub fn key_start(&mut self, k: ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        let n = self.start_items().len();
        match k.code {
            KeyCode::Up => self.start_sel = self.start_sel.saturating_sub(1),
            KeyCode::Down => self.start_sel = (self.start_sel + 1).min(n.saturating_sub(1)),
            KeyCode::Home => self.start_sel = 0,
            KeyCode::End => self.start_sel = n.saturating_sub(1),
            KeyCode::Enter | KeyCode::Char(' ') => self.start_open(),
            KeyCode::Char('c' | 'n') => self.clone_form(""),
            KeyCode::Char('o') => self.open_form(""),
            KeyCode::Char('q' | 'Q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('?') => self.exec(Act::Help),
            KeyCode::Char('x') => {
                let mut items = Vec::new();
                if let Some(StartItem::Recent(p)) = self.start_items().get(self.start_sel) {
                    items.push(item("Enter", format!("Open {}", crate::ui::home_path(p)), Act::Key(KeyCode::Enter)));
                }
                items.extend([item("o", "Open a repository on this computer…", Act::OpenForm(String::new())), item("c", "Clone a repository…", Act::CloneForm(String::new())), SEP, item("?", "Every key", Act::Help), item("q", "Quit vegit", Act::Quit)]);
                self.popups.push(Popup::Menu(Menu::new("vegit", items)));
            }
            _ => {}
        }
    }

    /// Enter on a start-screen row: the open / clone form, or that recent repo.
    pub fn start_open(&mut self) {
        match self.start_items().get(self.start_sel).cloned() {
            Some(StartItem::Open) => self.open_form(""),
            Some(StartItem::Clone) => self.clone_form(""),
            Some(StartItem::Recent(p)) => self.switch_repo(p),
            None => {}
        }
    }

    /// The "open a repository on this computer" form: one folder field (a folder dragged onto the
    /// terminal pastes its path).
    pub fn open_form(&mut self, path: &str) {
        let base = crate::ui::home_path(&self.clone_parent());
        let mut f = Form::new(
            "Open a local repository",
            vec![text("p", "Folder", path, "~/path/to/repo  ·  or drag the folder here")],
            "Open",
            FormKind::Open,
        );
        f.desc = vec!["Any folder inside a git repository works".into(), format!("A relative path starts from {base}")];
        f.width = 80;
        self.popups.push(Popup::Form(f));
    }

    /// The open form was sent (or `:open <path>`): open that repo (Err: the message, the form stays).
    pub fn open_submit(&mut self, path: &str) -> Result<(), String> {
        if path.trim().is_empty() {
            return Err("Type the folder of a repository".into());
        }
        let p = crate::clone::typed_path(path);
        let p = if p.is_relative() { self.clone_parent().join(p) } else { p };
        if !p.is_dir() {
            return Err(format!("No such folder: {}", crate::ui::home_path(&p)));
        }
        match crate::repo::open(&p) {
            Ok(data) => {
                self.open_data(data);
                Ok(())
            }
            Err(_) => Err(format!("Not a git repository (nor a folder inside one): {}", crate::ui::home_path(&p))),
        }
    }

    /// Where a clone goes by default: next to the open repo, or into the folder vegit started in.
    fn clone_parent(&self) -> PathBuf {
        let w = &self.data.workdir;
        if self.start { w.clone() } else { w.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| w.clone()) }
    }

    pub fn clone_form(&mut self, url: &str) {
        let parent = crate::ui::home_path(&self.clone_parent());
        let mut f = Form::new(
            "Clone a repository",
            vec![
                text("u", "URL", url, "https://github.com/owner/repo.git  ·  git@github.com:owner/repo.git"),
                text("p", "Into folder", &parent, ""),
                text("n", "Folder name (optional)", "", "taken from the URL"),
            ],
            "Clone",
            FormKind::Clone,
        );
        f.desc = vec!["The repo goes into <folder>/<name>, then vegit opens it".into()];
        f.width = 80;
        self.popups.push(Popup::Form(f));
    }

    /// The clone form was sent: check it, then clone (Err: the message, the form stays).
    pub fn clone_submit(&mut self, url: &str, parent: &str, name: &str) -> Result<(), String> {
        let url = url.trim();
        if url.is_empty() {
            return Err("Paste the repository URL".into());
        }
        let name = match name.trim() {
            "" => crate::clone::repo_name(url).ok_or("Can't tell a folder name from this URL — type one")?,
            n => n.to_string(),
        };
        let parent = crate::clone::expand_home(if parent.trim().is_empty() { "." } else { parent });
        if !parent.is_dir() {
            return Err(format!("No such folder: {}", parent.display()));
        }
        let dest = parent.join(&name);
        if !crate::clone::free(&dest) {
            return Err(format!("'{name}' already exists in that folder — type another folder name"));
        }
        self.start_clone(url, dest);
        Ok(())
    }

    /// `git clone` in the background; the repo opens when it is done.
    pub fn start_clone(&mut self, url: &str, dest: PathBuf) {
        let name = dest.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        self.cloning = Some(url.to_string());
        self.clone_url_swap = None;
        self.spawn_job(vec!["clone".into(), url.into(), dest.display().to_string()], &format!("cloning {name}…"), After::Clone { dest });
    }

    // ---------------------------------------------------------------- signing in (HTTPS)

    /// git (or ssh) asks something through askpass. A "Username for 'https://host'" prompt first
    /// offers ways to sign in; the password prompt after "use your gh sign-in" is answered here.
    pub fn on_ask(&mut self, a: crate::askpass::Ask) {
        use crate::auth;
        let p = auth::parse_prompt(&a.prompt);
        if p.as_ref().is_some_and(|p| self.auth_cancelled.as_deref() == Some(p.host.as_str())) {
            let _ = a.reply.send(None);
            return;
        }
        if let Some(p) = &p
            && p.password
            && let Some((host, token)) = self.gh_secret.take()
            && host == p.host
        {
            let _ = a.reply.send(Some(token));
            return;
        }
        let lower = a.prompt.to_lowercase();
        let mut input = TextInput::new("");
        input.masked = lower.contains("pass") || lower.contains("token") || lower.contains("pin");
        let mut note = String::new();
        let mut choices = Vec::new();
        if let Some(p) = &p {
            if p.password {
                if let Some((_, browser)) = self.token_next.take_if(|(host, _)| *host == p.host) {
                    note = if browser { "Make the token in the browser, then paste it here" } else { "Paste the token here — no user name needed" }.into();
                } else if matches!(p.host.as_str(), "github.com" | "gitlab.com" | "bitbucket.org") {
                    note = format!("Paste a token here — {} doesn't take your account password", p.host);
                }
            } else {
                choices = self.sign_in_choices(p);
            }
        }
        self.popups.push(Popup::Ask(AskPass { prompt: a.prompt, input, reply: a.reply, choices, sel: 0, note }));
    }

    fn sign_in_choices(&self, p: &crate::auth::Prompt) -> Vec<SignIn> {
        use crate::auth;
        let mine: Vec<(String, String)> = self.remotes.iter().filter(|(_, u)| auth::https_host(u).as_deref() == Some(p.host.as_str())).cloned().collect();
        let mut v = Vec::new();
        let gh = if p.host == "github.com" { gh_login() } else { None };
        if let Some((login, token)) = &gh {
            v.push(SignIn::Gh { login: login.clone(), token: token.clone() });
        }
        for (n, u) in mine.iter().take(3) {
            if let Some(url) = auth::ssh_url(u) {
                v.push(SignIn::Ssh { remote: Some(n.clone()), url });
            }
        }
        let cloning = self.cloning.clone().filter(|u| auth::https_host(u).as_deref() == Some(p.host.as_str()));
        if let Some(url) = cloning.as_deref().and_then(auth::ssh_url) {
            v.push(SignIn::Ssh { remote: None, url });
        }
        let kind = mine.first().and_then(|(_, u)| forge::detect(u)).map(|f| f.kind);
        let page = auth::token_page(&p.host, &p.base, kind);
        if page.is_none() && v.is_empty() {
            return v; // nothing to offer: just the user name box
        }
        // GitHub, GitLab and Gitea read only the token: vegit answers the user name itself
        // (it can't be empty). Bitbucket needs the real one, so it is typed.
        let token_only = matches!(kind, Some(forge::Kind::GitHub | forge::Kind::GitLab | forge::Kind::Gitea)) || matches!(p.host.as_str(), "github.com" | "gitlab.com" | "codeberg.org");
        let user = token_only.then(|| gh.map_or_else(|| "token".to_string(), |(login, _)| login));
        v.push(SignIn::Token { page: None, user: user.clone() });
        if page.is_some() {
            v.push(SignIn::Token { page, user });
        }
        // the big hosts take only tokens; a self-hosted server may take the account password
        if !matches!(p.host.as_str(), "github.com" | "gitlab.com" | "bitbucket.org") {
            v.push(SignIn::Password);
        }
        v
    }

    /// One of the ways to sign in was picked in the askpass popup.
    pub fn sign_in(&mut self, mut a: AskPass, i: usize) {
        let Some(c) = a.choices.get(i).cloned() else { return };
        let host = crate::auth::parse_prompt(&a.prompt).map(|p| p.host).unwrap_or_default();
        match c {
            SignIn::Gh { login, token } => {
                self.gh_secret = Some((host, token));
                let _ = a.reply.send(Some(login));
            }
            SignIn::Ssh { remote: None, url } => {
                // the clone stops (no user name) and runs again with the SSH address
                let _ = a.reply.send(None);
                self.auth_retry = true;
                self.clone_url_swap = Some(url.clone());
                self.toast(format!("Cloning with {url} instead"));
            }
            SignIn::Ssh { remote: Some(remote), url } => {
                // git stops (no user name); the command runs again with the SSH address
                let _ = a.reply.send(None);
                if self.git_logged(&["remote", "set-url", &remote, &url]).is_some() {
                    self.auth_retry = true;
                    self.remotes_changed(None);
                    self.toast(format!("'{remote}' now uses SSH ({url}) — trying again"));
                }
            }
            SignIn::Token { page, user: Some(user) } => {
                // git asks for the password next: that box takes the token
                if let Some(p) = &page {
                    self.open_url(p);
                }
                self.token_next = Some((host, page.is_some()));
                let _ = a.reply.send(Some(user));
            }
            SignIn::Token { page, user: None } => {
                a.note = match page {
                    Some(p) => {
                        self.open_url(&p);
                        "Make the token in the browser, Send your user name here, then paste the token as the password".into()
                    }
                    None => "Type your user name, Send, then paste the token as the password".into(),
                };
                a.choices.clear();
                self.popups.push(Popup::Ask(a));
            }
            SignIn::Password => {
                a.note = "Type your user name, Send, then your password".into();
                a.choices.clear();
                self.popups.push(Popup::Ask(a));
            }
        }
    }

    /// Esc on git's question. A sign-in stays cancelled for that server until no fetch / pull /
    /// push runs: `git fetch --all` would ask again for every remote.
    pub fn cancel_ask(&mut self, a: AskPass) {
        if let Some(p) = crate::auth::parse_prompt(&a.prompt) {
            self.auth_cancelled = Some(p.host);
        }
        let _ = a.reply.send(None);
    }

    /// Forget the user name / password / token git's credential helper keeps for a remote's
    /// host (Keychain, Git Credential Manager…): git asks again next time.
    pub fn sign_out(&mut self, remote: &str) {
        let url = self.remote_url(remote).unwrap_or_default();
        if crate::auth::https_host(&url).is_none() {
            return self.toast(format!("'{remote}' doesn't use https:// — nothing saved to forget (SSH signs in with your key)"));
        }
        let Some(after) = url.split_once("://") else { return };
        let hostport = after.1.split('/').next().unwrap_or("");
        let hostport = hostport.rsplit_once('@').map(|(_, h)| h).unwrap_or(hostport);
        let input = format!("protocol={}\nhost={hostport}\n\n", after.0);
        let mut c = git::command(&self.data.workdir, &["credential", "reject"]);
        c.env("GIT_TERMINAL_PROMPT", "0");
        let out = git::run_with(c, Some(&input));
        self.log_cmd(&format!("git credential reject (host={hostport})"), &out);
        self.toast(if out.ok { format!("Signed out of {hostport} — git asks how to sign in next time") } else { out.error_line() });
    }

    // ---------------------------------------------------------------- remotes

    /// Fetch URL of a configured remote.
    pub fn remote_url(&self, name: &str) -> Option<String> {
        self.remotes.iter().find(|(n, _)| n == name).map(|(_, u)| u.clone())
    }

    /// The web page for a remote / branch / tag, or why there is none.
    pub fn web_url(&self, w: &Web) -> Result<(String, &'static str), String> {
        let forge_of = |remote: &str| -> Result<forge::Forge, String> {
            let url = self.remote_url(remote).ok_or_else(|| format!("No remote named '{remote}'"))?;
            forge::detect(&url).ok_or_else(|| format!("'{remote}' is not on GitHub / GitLab / Gitea / Bitbucket"))
        };
        // `origin/feature/x` → ("origin", "feature/x"); the longest remote name wins
        let split_remote = |n: &str| -> Option<(String, String)> {
            self.remotes.iter().filter_map(|(r, _)| n.strip_prefix(&format!("{r}/")).map(|b| (r.clone(), b.to_string()))).min_by_key(|(_, b)| b.len())
        };
        let (f, url) = match w {
            Web::Remote(r) => {
                let f = forge_of(r)?;
                let u = f.base.clone();
                (f, u)
            }
            Web::Ref(n, RefKind::Remote) => {
                let (r, b) = split_remote(n).ok_or_else(|| format!("No remote for {n}"))?;
                let f = forge_of(&r)?;
                let u = f.branch_url(&b);
                (f, u)
            }
            Web::Ref(n, RefKind::Local) => {
                let up = self.data.upstreams.get(n).ok_or_else(|| format!("'{n}' isn't on a remote yet — push it first"))?;
                let b = up.merge.strip_prefix("refs/heads/").unwrap_or(&up.merge).to_string();
                let f = forge_of(&up.remote)?;
                let u = f.branch_url(&b);
                (f, u)
            }
            Web::Ref(n, RefKind::Tag) => {
                let f = self.forge.clone().ok_or_else(|| "No GitHub / GitLab / Gitea / Bitbucket remote".to_string())?;
                let u = f.tag_url(n);
                (f, u)
            }
        };
        Ok((url, f.name()))
    }

    pub fn open_web(&mut self, w: &Web) {
        match self.web_url(w) {
            Ok((url, _)) => self.open_url(&url),
            Err(e) => self.toast(e),
        }
    }

    /// Re-read refs + remotes after a remote changed, keep the cursor on `select` (a sidebar key).
    fn remotes_changed(&mut self, select: Option<String>) {
        self.reload();
        self.forge = self.remotes.first().and_then(|(_, u)| forge::detect(u));
        if let Some(k) = select
            && let Some(i) = self.side.iter().position(|s| s.key() == k)
        {
            self.side_sel = i;
        }
    }

    pub fn remote_form(&mut self, edit: Option<String>) {
        let f = match edit {
            None => {
                let name = if self.remotes.iter().any(|(n, _)| n == "origin") { "upstream" } else { "origin" };
                let mut f = Form::new(
                    "Add remote",
                    vec![text("n", "Name", name, "origin"), text("u", "URL", "", "git@github.com:owner/repo.git"), check("f", "Fetch it now", true, "git fetch")],
                    "Add",
                    FormKind::RemoteAdd,
                );
                f.desc = vec!["Another copy of the repo (GitHub, GitLab, a fork…) to fetch / push.".into()];
                // the name is filled in: start in the URL field
                f.fi = 1;
                f
            }
            Some(n) => {
                let url = self.remote_url(&n).unwrap_or_default();
                Form::new(
                    format!("Edit remote {n}"),
                    vec![text("n", "Name", &n, ""), text("u", "URL", &url, ""), note("Local branches keep tracking it after a rename.")],
                    "Save",
                    FormKind::RemoteEdit { old: n },
                )
            }
        };
        self.popups.push(Popup::Form(f));
    }

    /// Submit of the add / edit remote form. `Err` = show the form again with this message.
    pub fn remote_submit(&mut self, kind: &FormKind, name: &str, url: &str, fetch: bool) -> Result<(), (String, Option<FormKind>)> {
        let (n, u) = (name.trim(), url.trim());
        if n.is_empty() {
            return Err(("Enter a name".into(), None));
        }
        if u.is_empty() {
            return Err(("Enter the URL".into(), None));
        }
        match kind {
            FormKind::RemoteAdd => {
                let out = self.git_out(&["remote", "add", n, u]);
                if !out.ok {
                    return Err((out.error_line(), None));
                }
                // folded like every remote at start (Fork); its branch count shows on the row
                self.collapsed.insert(format!("remote:{n}"));
                self.remotes_changed(Some(format!("remote:{n}")));
                if fetch {
                    self.spawn_job(vec!["fetch".into(), "--prune".into(), n.into()], &format!("fetching {n}…"), After::Fetch);
                } else {
                    self.toast(format!("Added remote {n}"));
                }
            }
            FormKind::RemoteEdit { old } => {
                let old_url = self.remote_url(old).unwrap_or_default();
                if n == old && u == old_url {
                    self.toast("Nothing changed");
                    return Ok(());
                }
                if n != old {
                    let out = self.git_out(&["remote", "rename", old, n]);
                    if !out.ok {
                        return Err((out.error_line(), None));
                    }
                    if self.collapsed.remove(&format!("remote:{old}")) {
                        self.collapsed.insert(format!("remote:{n}"));
                    }
                }
                if u != old_url {
                    let out = self.git_out(&["remote", "set-url", n, u]);
                    if !out.ok {
                        // the rename went through: the form now edits the new name
                        self.remotes_changed(Some(format!("remote:{n}")));
                        return Err((out.error_line(), Some(FormKind::RemoteEdit { old: n.to_string() })));
                    }
                }
                self.remotes_changed(Some(format!("remote:{n}")));
                self.toast(format!("Saved remote {n}"));
            }
            _ => {}
        }
        Ok(())
    }

    /// Ask before removing a remote: say what goes away (nothing on the server).
    pub fn remote_remove_ask(&mut self, n: String) {
        let tracking = self.data.upstreams.values().filter(|u| u.remote == n).count();
        let mut lines = vec![
            format!("git remote remove {n}"),
            format!("Its branches ({n}/…) disappear from this computer. Nothing changes on the server."),
        ];
        if tracking > 0 {
            lines.push(if tracking == 1 {
                "1 local branch stops tracking it (its commits stay).".to_string()
            } else {
                format!("{tracking} local branches stop tracking it (their commits stay).")
            });
        }
        lines.push("Add it again with the same URL + fetch to get its branches back.".into());
        self.exec(confirm(format!("Remove remote {n}?"), lines, "Remove", true, Act::RemoteRemoveNow(n)));
    }

    pub fn remote_remove(&mut self, n: &str) {
        if self.git_logged(&["remote", "remove", n]).is_some() {
            self.collapsed.remove(&format!("remote:{n}"));
            self.toast(format!("Removed remote {n}"));
        }
        self.remotes_changed(Some("sec:remotes".into()));
    }

    /// GitHub: open PRs per branch via the `gh` CLI, in the background.
    pub fn load_prs(&mut self) {
        let Some(f) = &self.forge else { return };
        if f.kind != forge::Kind::GitHub || !sys::has_program("gh") {
            return;
        }
        let tx = self.pr_tx.clone();
        let dir = self.data.workdir.clone();
        std::thread::spawn(move || {
            let out = std::process::Command::new("gh")
                .current_dir(dir)
                .args(["pr", "list", "--state", "open", "--limit", "100", "--json", "number,headRefName,isDraft,statusCheckRollup"])
                .stdin(std::process::Stdio::null())
                .output();
            if let Ok(o) = out
                && o.status.success()
            {
                let _ = tx.send(parse_prs(&String::from_utf8_lossy(&o.stdout)));
            }
        });
    }

    // ---------------------------------------------------------------- refs

    pub fn checkout(&mut self, name: &str) {
        let is_local = self.data.refs.iter().any(|r| r.kind == RefKind::Local && r.name == name);
        let is_tag = self.data.refs.iter().any(|r| r.kind == RefKind::Tag && r.name == name);
        // switching to an existing local branch through its remote: it may lag behind that remote
        let mut behind = 0usize;
        let args: Vec<String> = if is_local {
            vec!["checkout".into(), name.into()]
        } else if let Some(r) = self.data.refs.iter().find(|r| r.kind == RefKind::Remote && r.name == name) {
            let local = r.name.split_once('/').map(|(_, b)| b.to_string()).unwrap_or_else(|| r.name.clone());
            if self.data.refs.iter().any(|x| x.kind == RefKind::Local && x.name == local) {
                // known already when the local branch tracks that very remote branch (the ↓ in the
                // sidebar): no git process — only another remote branch needs counting
                behind = match (self.data.upstreams.get(&local), self.data.ahead_behind(&local)) {
                    (Some(u), Some((_, b))) if u.short == name => b,
                    _ => git::run(&self.data.workdir, &["rev-list", "--count", &format!("{local}..{name}")]).stdout.trim().parse().unwrap_or(0),
                };
                vec!["checkout".into(), local]
            } else {
                vec!["checkout".into(), "--track".into(), name.into()]
            }
        } else if is_tag {
            vec!["checkout".into(), "--detach".into(), name.into()]
        } else {
            vec!["checkout".into(), name.into()]
        };
        let before = self.snap("checkout");
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.git_out(&a);
        if out.ok {
            self.push_undo(before, &format!("checkout {name}"));
            let shown = args.last().map(|a| a.trim_start_matches("origin/").to_string()).unwrap_or_else(|| name.to_string());
            if behind > 0 {
                self.toast(format!("Switched to {shown}, {behind} behind {name}: pull to update"));
            } else {
                self.toast(format!("Switched to {shown}"));
            }
            self.reload();
            self.select_head();
        } else if out.text().contains("would be overwritten") {
            self.popups.push(Popup::Menu(Menu::new(
                "Your local changes would be overwritten by checkout",
                vec![item("s", "Stash changes, checkout, then bring them back", Act::StashAndCheckout(name.into())), SEP, item("Esc", "Cancel", Act::None)],
            )));
        } else {
            self.toast(out.error_line());
        }
    }

    pub fn stash_and_checkout(&mut self, name: &str) {
        if self.git_logged(&["stash", "push", "-u", "-m", &format!("vegit: auto-stash before checkout {name}")]).is_none() {
            return;
        }
        let target = name.to_string();
        self.checkout(&target);
        let out = self.git_out(&["stash", "pop"]);
        if !out.ok {
            self.toast("Checked out, but the stash didn't apply cleanly — it's kept in Stashes");
        }
        self.reload();
    }

    pub fn checkout_commit(&mut self, id: ObjectId, label: &str) {
        let before = self.snap("checkout");
        if self.git_logged(&["checkout", "--detach", &id.to_string()]).is_some() {
            self.push_undo(before, &format!("checkout {label}"));
            self.toast(format!("Detached HEAD at {label} — create a branch (b) to commit here"));
        }
        self.reload();
        self.select_head();
    }

    pub fn delete_branch(&mut self, name: &str, force: bool) {
        let before = self.snap("delete branch");
        let out = self.git_out(&["branch", if force { "-D" } else { "-d" }, name]);
        if out.ok {
            self.push_undo(before, &format!("delete branch {name}"));
            self.toast(format!("Deleted {name}"));
            self.reload();
        } else if out.text().contains("not fully merged") {
            self.exec(confirm(
                format!("'{name}' is not fully merged"),
                vec!["Its commits aren't in any other branch.".into(), "Delete anyway? (z can bring it back while vegit is open)".into()],
                "Delete",
                true,
                Act::ForceDeleteBranch(name.into()),
            ));
        } else {
            self.toast(out.error_line());
        }
    }

    pub fn merge(&mut self, name: &str, mode: MergeMode) {
        if self.status.op.is_some() {
            return self.toast("A merge / rebase is in progress — finish or abort it first");
        }
        let mut args = vec!["merge"];
        match mode {
            MergeMode::NoFf => args.push("--no-ff"),
            MergeMode::Squash => args.push("--squash"),
            MergeMode::FastForward => {}
        }
        args.push(name);
        let before = self.snap("merge");
        let out = self.git_out(&args);
        self.push_undo(before, &format!("merge {name}"));
        if out.ok && mode == MergeMode::Squash {
            self.reload();
            self.toast(format!("Squashed {name} — now commit it"));
            return self.open_commit(false);
        }
        let msg = if out.text().contains("Already up to date") { "Already up to date".to_string() } else { format!("Merged {name} into {}", self.head_name()) };
        self.after_op(&out, &msg);
    }

    pub fn rebase_onto(&mut self, name: &str) {
        if self.status.op.is_some() {
            return self.toast("A merge / rebase is in progress — finish or abort it first");
        }
        if self.data.head_branch.is_none() {
            return self.toast("Check out a branch before rebasing");
        }
        let before = self.snap("rebase");
        let out = self.git_out(&["rebase", "--autostash", name]);
        self.push_undo(before, &format!("rebase onto {name}"));
        let msg = if out.text().contains("is up to date") { "Already on top of it".to_string() } else { format!("Rebased {} onto {name}", self.head_name()) };
        self.after_op(&out, &msg);
        self.select_head();
    }

    pub fn op_cmd(&mut self, what: &str) {
        let Some(op) = self.status.op.clone() else { return self.toast("Nothing in progress") };
        use crate::status::OpKind::*;
        let verb = match op.kind {
            Merge | SquashMerge => "merge",
            Rebase => "rebase",
            CherryPick => "cherry-pick",
            Revert => "revert",
        };
        if what == "--continue" {
            if self.status.conflicts() > 0 {
                return self.toast("Resolve the conflicted files first");
            }
            if op.kind == Merge {
                let out = self.git_out(&["commit", "--no-edit"]);
                return self.after_op(&out, "Merge committed");
            }
        }
        if what == "--skip" && matches!(op.kind, Merge | SquashMerge) {
            return self.toast("A merge can't skip — abort it instead");
        }
        let split = self.splitting.is_some();
        if what == "--skip" && split {
            return self.toast("Skipping would throw this commit's changes away — Continue, or Abort to cancel the split");
        }
        if what == "--continue"
            && let Some(id) = self.splitting
            && !self.finish_split(id)
        {
            return self.reload();
        }
        if op.kind == SquashMerge {
            if what == "--continue" {
                return self.open_commit(false);
            }
            let out = self.git_out(&["reset", "--merge"]);
            let _ = std::fs::remove_file(self.data.git_dir.join("SQUASH_MSG"));
            return self.after_op(&out, "Squash merge aborted");
        }
        let out = if op.kind == Rebase && what != "--abort" {
            let mut c = git::command(&self.data.workdir, &["-c", "commit.cleanup=whitespace", "rebase", what]);
            c.env("VEGIT_GIT_DIR", &self.data.git_dir).env("VEGIT_STRIP_TEMPLATE", "1");
            if let Some(m) = &self.rebase_msgs {
                c.env("VEGIT_MSGS", m);
            }
            let o = git::run_with(c, None);
            self.log_cmd(&format!("git rebase {what}"), &o);
            o
        } else {
            self.git_out(&[verb, what])
        };
        if !self.data.git_dir.join("rebase-merge").exists()
            && let Some(m) = self.rebase_msgs.take()
        {
            let _ = std::fs::remove_file(m);
        }
        // an empty cherry-pick (already on the branch): skip it instead of getting stuck
        if op.kind == CherryPick && what == "--continue" && out.text().contains("now empty") {
            let o = self.git_out(&["cherry-pick", "--skip"]);
            return self.after_op(&o, "That commit was already on the branch — skipped");
        }
        // aborting the rebase of "amend into commit": also drop the fixup commit it made
        if what == "--abort"
            && out.ok
            && self.undo.last().is_some_and(|u| u.label == "amend into commit" || u.label == "absorb")
            && git::ok(&self.data.workdir, &["log", "-1", "--format=%s"]).is_ok_and(|s| s.starts_with("fixup! "))
        {
            self.reload();
            self.do_undo();
            self.toast("Amend aborted — your staged changes are back");
            self.view = View::Changes;
            self.focus = Focus::Staged;
            return;
        }
        let msg = match what {
            "--abort" if split => "Split aborted — the commit is back as it was".to_string(),
            "--abort" => format!("{verb} aborted — back to before it started"),
            "--skip" => "Skipped that commit".to_string(),
            _ if split => "Split finished".to_string(),
            _ => format!("{verb} continued"),
        };
        self.after_op(&out, &msg);
        if self.status.op.is_none() {
            self.view = View::Log;
            self.focus = Focus::Commits;
            self.select_head();
        }
    }

    pub fn cherry_pick(&mut self, ids: Vec<ObjectId>) {
        let mut list: Vec<ObjectId> = ids.into_iter().filter(|id| !self.is_merge(id) && Some(*id) != self.data.head_id).collect();
        if list.is_empty() {
            return self.toast("Nothing to cherry-pick (it is already here, or a merge commit)");
        }
        // oldest first
        list.sort_by_key(|id| std::cmp::Reverse(self.data.index.get(id).copied().unwrap_or(0)));
        let mut args: Vec<String> = vec!["cherry-pick".into()];
        args.extend(list.iter().map(|i| i.to_string()));
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let before = self.snap("cherry-pick");
        let mut out = self.git_out(&a);
        // commits that are already on the branch become empty: drop them and go on
        while !out.ok && out.text().contains("now empty") {
            out = self.git_out(&["cherry-pick", "--skip"]);
        }
let before_head = before.head_id;
        self.push_undo(before, "cherry-pick");
        let moved = self.snap("").head_id != before_head;
        let msg = if moved { format!("Cherry-picked {} commit(s) into {}", list.len(), self.head_name()) } else { "Nothing new — those changes are already on the branch".to_string() };
        self.after_op(&out, &msg);
        self.range_log = None;
        self.select_head();
    }

    pub fn revert(&mut self, ids: Vec<ObjectId>) {
        let before = self.snap("revert");
        if !ids.iter().any(|i| self.is_merge(i)) {
            // newest first, as one sequence: after a conflict, continue reverts the rest
            let mut list = ids.clone();
            list.sort_by_key(|id| self.data.index.get(id).copied().unwrap_or(0));
            let mut args: Vec<String> = vec!["revert".into(), "--no-edit".into()];
            args.extend(list.iter().map(|i| i.to_string()));
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = self.git_out(&a);
            self.push_undo(before, "revert");
            self.range_log = None;
            self.after_op(&out, &format!("Created {} revert commit(s)", list.len()));
            self.select_head();
            return;
        }
        let mut n = 0;
        for id in ids {
            let ids = id.to_string();
            let args: Vec<&str> = if self.is_merge(&id) { vec!["revert", "--no-edit", "-m", "1", &ids] } else { vec!["revert", "--no-edit", &ids] };
            let out = self.git_out(&args);
            if !out.ok {
                self.push_undo(before, "revert");
                return self.after_op(&out, "");
            }
            n += 1;
        }
        self.push_undo(before, "revert");
        self.range_log = None;
        self.reload();
        self.toast(format!("Created {n} revert commit(s)"));
        self.select_head();
    }

    pub fn reset(&mut self, id: ObjectId, mode: &str) {
        if mode == "undo-reflog" {
            let r = git::ok(&self.data.workdir, &["reflog", "-n", "1", "--format=%gs"]).unwrap_or_default();
            if let Some(rest) = r.trim().strip_prefix("checkout: moving from ")
                && let Some((from, _)) = rest.split_once(" to ")
            {
                let from = from.to_string();
                self.git_logged(&["checkout", &from]);
            } else {
                self.git_logged(&["reset", "--keep", "HEAD@{1}"]);
            }
            self.reload();
            return;
        }
        let before = self.snap("reset");
        if self.git_logged(&["reset", &format!("--{mode}"), &id.to_string()]).is_some() {
            self.push_undo(before, &format!("reset --{mode}"));
            self.toast(format!("Reset ({mode}) → {}", Self::short(&id)));
        }
        self.reload();
        self.select_head();
    }

    // ---------------------------------------------------------------- bisect

    pub fn bisect_start(&mut self, bad: ObjectId) {
        if self.status.bisecting {
            return self.bisect_mark(false);
        }
        if self.git_logged(&["bisect", "start"]).is_none() {
            return;
        }
        self.git_logged(&["bisect", "bad", &bad.to_string()]);
        self.reload();
        self.toast("Bisect started — now mark a commit that works as good");
    }

    pub fn bisect_mark(&mut self, good: bool) {
        if !self.status.bisecting {
            return self.toast("Start a bisect first (B on a broken commit)");
        }
        let Some(c) = self.data.commits.get(self.sel).map(|c| c.id) else { return };
        let out = self.git_out(&["bisect", if good { "good" } else { "bad" }, &c.to_string()]);
        let text = out.text();
        self.reload();
        if let Some(line) = text.lines().find(|l| l.contains("is the first bad commit")) {
            let sha = line.split_whitespace().next().unwrap_or("").to_string();
            let mut lines = vec![vec![(format!("{sha} is the first bad commit"), Tone::Bad)], vec![]];
            lines.extend(text.lines().skip_while(|l| !l.contains("is the first bad commit")).skip(1).take(12).map(|l| vec![(l.to_string(), Tone::Normal)]));
            lines.push(vec![]);
            lines.push(vec![("Run :bisect reset (or x → Exit bisect) to go back.".into(), Tone::Dim)]);
            self.popups.push(Popup::Info(Info { title: "Bisect found it".into(), lines, off: 0, width: 90 }));
            if let Ok(id) = ObjectId::from_hex(sha.as_bytes())
                && let Some(&i) = self.data.index.get(&id)
            {
                self.select_commit_idx(i);
            }
        } else if out.ok {
            let steps = text.lines().find(|l| l.starts_with("Bisecting:")).unwrap_or("").to_string();
            self.toast(if steps.is_empty() { "Marked".to_string() } else { steps });
            self.select_head();
        } else {
            self.toast(out.error_line());
        }
    }

    // ---------------------------------------------------------------- stash

    pub fn stash_push(&mut self, msg: &str, untracked: bool, keep_index: bool, staged: bool) {
        let mut args = vec!["stash", "push"];
        if staged {
            args.push("--staged");
        } else if untracked {
            args.push("-u");
        }
        if keep_index {
            args.push("--keep-index");
        }
        let m = if msg.trim().is_empty() { None } else { Some(msg.trim().to_string()) };
        if let Some(m) = &m {
            args.extend(["-m", m]);
        }
        self.local_reload = true;
        self.queue_local(args.iter().map(|a| a.to_string()).collect(), "stashing…", After::StashPush, None);
    }

    pub fn stash_files(&mut self, paths: &[String]) {
        let mut args = vec!["stash", "push", "-u", "-m"];
        let msg = format!("{} file(s)", paths.len());
        args.push(&msg);
        args.push("--");
        args.extend(paths.iter().map(String::as_str));
        let ok_msg = format!("Stashed {}", if paths.len() == 1 { paths[0].clone() } else { msg.clone() });
        self.local_reload = true;
        self.queue_local(args.iter().map(|a| a.to_string()).collect(), "stashing…", After::Local { ok_msg: Some(ok_msg) }, None);
        self.range_f = None;
    }

    pub fn stash_apply(&mut self, i: usize, pop: bool) {
        // the stash numbers on screen change when a queued stash is done
        if self.still_writing() {
            return;
        }
        let Some(id) = self.stashes.get(i).map(|s| s.id) else {
            return self.toast("No stash");
        };
        // `--index` builds a binary patch of every staged file (minutes for a folder of images).
        // Made on this commit, the index simply takes the stash's staged files: a plain apply,
        // then `reset <stash>^2` for them.
        self.refresh_status();
        let apply = vec!["stash".into(), "apply".into(), format!("stash@{{{i}}}")];
        let staged: HashSet<String> = self.status.staged().flat_map(|e| std::iter::once(e.path.clone()).chain(e.orig.clone())).collect();
        let clean = self.status.conflicts() == 0 && self.status.op.is_none();
        if clean && quick_stash_fits(&self.data.workdir, id, self.data.head_id) {
            if staged.is_empty() {
                return self.queue_local(apply, "applying stash…", After::StashQuick { i, id: id.to_string(), pop, step: 0, only: None, kept: vec![] }, None);
            }
            // something else is staged: git's --index refuses and unstages it. Restage only the
            // files nothing else was staged for; the others keep what the user staged.
            let (restage, kept): (Vec<String>, Vec<String>) = stash_staged_paths(&self.data.workdir, id).into_iter().partition(|p| !staged.contains(p));
            if !restage.is_empty() {
                let file = self.data.git_dir.join("vegit-restage");
                let list: String = restage.iter().map(|p| format!("{p}\0")).collect();
                if std::fs::write(&file, list).is_ok() {
                    return self.queue_local(apply, "applying stash…", After::StashQuick { i, id: id.to_string(), pop, step: 0, only: Some(file), kept }, None);
                }
            }
        }
        let conflicts_before = self.status.conflicts();
        if clean && !staged.is_empty() {
            // a plain apply: it keeps what is staged (--index would unstage it and give up)
            let args = vec!["stash".into(), if pop { "pop" } else { "apply" }.into(), format!("stash@{{{i}}}")];
            let note = stash_has_staged_part(&self.data.workdir, id)
                .then(|| format!("{} — its staged part came back unstaged (you had staged other changes)", if pop { "Stash popped" } else { "Stash applied (kept in Stashes)" }));
            return self.queue_local(args, "applying stash…", After::StashApply { i, pop, index: false, conflicts_before, note }, None);
        }
        let args = vec!["stash".into(), if pop { "pop" } else { "apply" }.into(), "--index".into(), format!("stash@{{{i}}}")];
        self.queue_local(args, "applying stash…", After::StashApply { i, pop, index: true, conflicts_before, note: None }, None);
    }

    /// git has no "rename stash": drop stash@{0..=i} and store them back in the same order, the
    /// renamed one with its new message (keeping the "On <branch>:" prefix).
    pub fn stash_rename(&mut self, i: usize, msg: &str) {
        let list: Vec<(String, String)> = self.stashes.iter().take(i + 1).map(|s| (s.id.to_string(), s.branch.clone())).collect();
        if list.len() != i + 1 {
            return self.toast("No such stash");
        }
        let full = |s: &crate::gitcli::StashInfo| {
            let raw = git::ok(&self.data.workdir, &["log", "-1", "--format=%gs", "-g", &format!("stash@{{{}}}", s.index)]).unwrap_or_default();
            raw.trim().to_string()
        };
        let msgs: Vec<String> = self.stashes.iter().take(i + 1).map(full).collect();
        for _ in 0..=i {
            if self.git_logged(&["stash", "drop", "-q", "stash@{0}"]).is_none() {
                return self.reload();
            }
        }
        for k in (0..=i).rev() {
            let m = if k == i {
                let b = &list[k].1;
                if b.is_empty() { msg.to_string() } else { format!("On {b}: {msg}") }
            } else {
                msgs[k].clone()
            };
            self.git_logged(&["stash", "store", "-m", &m, &list[k].0]);
        }
        self.toast("Stash renamed");
        self.reload();
    }

    // ---------------------------------------------------------------- worktrees / submodules / repos

    /// From a submodule back to the repo it belongs to, with the submodule selected there.
    pub fn open_parent(&mut self) {
        let Some(parent) = self.data.superproject.clone() else { return self.toast("This repo isn't a submodule") };
        let child = self.data.workdir.clone();
        self.switch_repo(parent);
        let rel = child.strip_prefix(&self.data.workdir).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        if let Some(i) = self.submodules.iter().position(|s| s.path == rel)
            && let Some(row) = self.side.iter().position(|it| matches!(it, crate::app::SideItem::Submodule(j) if *j == i))
        {
            self.focus = Focus::Refs;
            self.side_sel = row;
        }
    }

    pub fn switch_repo(&mut self, path: PathBuf) {
        match crate::repo::open(&path) {
            Ok(data) => self.open_data(data),
            Err(e) => self.toast(format!("Couldn't open: {e}")),
        }
    }

    /// Show a freshly opened repo (it joins the recent repos).
    fn open_data(&mut self, data: crate::repo::RepoData) {
        sys::remember_repo(&data.workdir);
        let shown = crate::ui::home_path(&data.workdir);
        self.reset_with(data);
        self.toast(format!("Opened {shown}"));
    }

    // ---------------------------------------------------------------- commit

    pub fn open_commit(&mut self, amend: bool) {
        // what is staged decides the form: wait for queued stage / unstage commands
        self.finish_local();
        if amend && self.data.head_id.is_none() {
            return self.toast("Nothing to amend yet — make the first commit");
        }
        if let Some(op) = &self.status.op
            && op.kind == crate::status::OpKind::Rebase
            && self.splitting.is_none()
        {
            return self.op_cmd("--continue");
        }
        if amend
            && let Some(s) = self.splitting
            && self.data.head_id == self.parent_of(&s)
        {
            return self.toast("Commit a first part before amending — that commit isn't part of the split");
        }
        if self.status.conflicts() > 0 {
            return self.toast("Resolve the conflicted files first");
        }
        let staged = self.status.staged().count();
        let merging = self.status.op.as_ref().is_some_and(|o| o.kind == crate::status::OpKind::Merge);
        if staged == 0 && !amend && !merging {
            if self.status.entries.is_empty() {
                return self.toast("Nothing to commit");
            }
            return self.exec(confirm("Nothing staged", vec!["Stage everything and commit?".into()], "Stage all", false, Act::CommitStageAll(false)));
        }
        let (subj, body) = if amend {
            let c = self.data.head_id.and_then(|h| self.commit_of(&h));
            match c {
                Some(c) => {
                    let b = self.commit_body(&c).to_string();
                    (c.summary, b)
                }
                None => Default::default(),
            }
        } else if merging || staged > 0 {
            let m = std::fs::read_to_string(self.data.git_dir.join(if merging { "MERGE_MSG" } else { "SQUASH_MSG" })).unwrap_or_default();
            let m: Vec<&str> = m.lines().filter(|l| !l.starts_with('#')).collect();
            let s = m.first().map(|s| s.to_string()).unwrap_or_default();
            let b = m.get(1..).map(|r| r.join("\n").trim().to_string()).unwrap_or_default();
            if s.is_empty() { (self.draft_msg.0.clone(), self.draft_msg.1.clone()) } else { (s, b) }
        } else {
            (self.draft_msg.0.clone(), self.draft_msg.1.clone())
        };
        let title = if merging {
            "Commit merge".to_string()
        } else if amend {
            format!("Amend commit {}", self.data.head_id.map(|h| Self::short(&h)).unwrap_or_default())
        } else {
            format!("Commit to {}", self.head_name())
        };
        let mut f = Form::new(
            title,
            vec![
                text("s", "Summary (subject)", &subj, "e.g. Add line-by-line staging"),
                area("d", "Description (optional)", &body),
                check("p", "Push right after committing", false, ""),
            ],
            if amend { "Amend" } else { "Commit" },
            FormKind::Commit { amend },
        );
        f.desc = vec![format!("{staged} file(s) staged")];
        if let Some(s) = self.splitting {
            let subj = self.commit_of(&s).map(|c| c.summary).unwrap_or_default();
            f.desc.push(format!("One part of {} “{subj}” — what you leave out stays for the next part", Self::short(&s)));
        }
        self.popups.push(Popup::Form(f));
    }

    pub fn commit(&mut self, subject: &str, body: &str, amend: bool, push: bool) {
        // commit what the queued stage / unstage commands leave staged
        self.finish_local();
        // keep the description's own indentation (only blank lines around it go)
        let body = body.trim_end().trim_start_matches(['\n', '\r']);
        let msg = if body.trim().is_empty() { subject.trim().to_string() } else { format!("{}\n\n{body}", subject.trim()) };
        let Ok(f) = git::temp_file("commit", &msg) else { return self.toast("Couldn't write a temp file") };
        let fs = f.display().to_string();
        let mut args = vec!["commit", "-F", &fs];
        if amend {
            args.push("--amend");
        }
        let merging = self.status.op.as_ref().is_some_and(|o| o.kind == crate::status::OpKind::Merge);
        let before = self.snap("commit");
        let out = self.git_out(&args);
        let _ = std::fs::remove_file(&f);
        if out.ok {
            // undoing a merge commit goes back to before the merge (not to "changes staged");
            // a part of a split is no step of its own (undo takes back the whole split)
            if self.splitting.is_none() {
                self.push_undo(before, if amend { "amend" } else if merging { "merge" } else { "commit" });
            }
            self.draft_msg = (String::new(), String::new());
            let first = out.stdout.lines().next().unwrap_or("").to_string();
            self.toast(if first.is_empty() { "Committed".to_string() } else { first });
            self.reload();
            self.select_head();
            if push && let Some(b) = self.data.head_branch.clone() {
                self.push_branch(&b, false, false, false);
            }
        } else {
            // keep what was typed for the next try
            self.draft_msg = (subject.into(), body.into());
            let e = out.error_line();
            self.toast(if e.contains("gpg") || e.contains("sign") { format!("Signing failed: {e}") } else { e });
            self.reload();
        }
    }
}

/// A failed network command for a toast: sign-in problems in plain words.
fn fail(what: &str, out: &Out) -> String {
    crate::auth::explain(&out.text()).unwrap_or_else(|| format!("{what}: {}", out.error_line()))
}

/// The GitHub CLI's account and token for github.com, when it is signed in (two quick local
/// calls, run side by side; no network).
fn gh_login() -> Option<(String, String)> {
    let run = |args: &'static [&'static str]| {
        std::thread::spawn(move || {
            std::process::Command::new("gh")
                .args(args)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
    };
    let (t, l) = (run(&["auth", "token", "-h", "github.com"]), run(&["config", "get", "user", "-h", "github.com"]));
    let token = t.join().ok().flatten()?;
    let login = l.join().ok().flatten()?;
    Some((login, token))
}

/// How undo moves HEAD back for an action (see `Snap::mode`).
fn undo_mode(label: &str) -> &'static str {
    match label {
        "commit" | "amend" | "reword" | "reset --soft" => "--soft",
        "reset --mixed" => "--mixed",
        _ => "--keep",
    }
}

pub fn parse_prs(json: &str) -> HashMap<String, PrInfo> {
    let mut m = HashMap::new();
    let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(json) else { return m };
    for pr in arr {
        let (Some(n), Some(b)) = (pr.get("number").and_then(|v| v.as_u64()), pr.get("headRefName").and_then(|v| v.as_str())) else { continue };
        let draft = pr.get("isDraft").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut ci = "";
        if let Some(checks) = pr.get("statusCheckRollup").and_then(|v| v.as_array())
            && !checks.is_empty()
        {
            let word = |c: &serde_json::Value, k: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or("").to_uppercase();
            let failed = checks.iter().any(|c| matches!(word(c, "conclusion").as_str(), "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED") || matches!(word(c, "state").as_str(), "FAILURE" | "ERROR"));
            let running = checks.iter().any(|c| {
                let st = word(c, "status");
                let s2 = word(c, "state");
                (!st.is_empty() && st != "COMPLETED") || s2 == "PENDING" || s2 == "EXPECTED"
            });
            ci = if failed { "fail" } else if running { "run" } else { "ok" };
        }
        m.insert(b.to_string(), PrInfo { number: n, draft, ci });
    }
    m
}

/// The stash `id` was made on `head` and has staged changes: then `stash@{i}^2` is exactly
/// what the index must hold afterwards.
/// The stash holds staged changes: its index commit's tree differs from its base's.
fn stash_has_staged_part(workdir: &Path, id: ObjectId) -> bool {
    let Ok(repo) = gix::open(workdir) else { return false };
    let tree = |id: ObjectId| repo.find_commit(id).ok().and_then(|c| c.tree_id().ok()).map(|t| t.detach());
    let Ok(stash) = repo.find_commit(id) else { return false };
    let parents: Vec<ObjectId> = stash.parent_ids().map(|p| p.detach()).collect();
    matches!((parents.first(), parents.get(1)), (Some(&b), Some(&i)) if tree(b) != tree(i))
}

/// Paths the stash staged (its base → index commit, renames as their two paths).
fn stash_staged_paths(workdir: &Path, id: ObjectId) -> Vec<String> {
    let out = git::ok(workdir, &["diff-tree", "-r", "-z", "--name-only", "--no-renames", &format!("{id}^1"), &format!("{id}^2")]).unwrap_or_default();
    out.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect()
}

/// "a.txt", "a.txt and b.txt", "a.txt and 3 more".
fn list_names(paths: &[String]) -> String {
    match paths {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, rest @ ..] => format!("{a} and {} more", rest.len()),
    }
}

fn quick_stash_fits(workdir: &Path, id: ObjectId, head: Option<ObjectId>) -> bool {
    let Ok(repo) = gix::open(workdir) else { return false };
    let tree = |id: ObjectId| repo.find_commit(id).ok().and_then(|c| c.tree_id().ok()).map(|t| t.detach());
    let Ok(stash) = repo.find_commit(id) else { return false };
    let parents: Vec<ObjectId> = stash.parent_ids().map(|p| p.detach()).collect();
    let (Some(&base), Some(&index)) = (parents.first(), parents.get(1)) else { return false };
    Some(base) == head && tree(base).is_some_and(|b| tree(index).is_some_and(|i| i != b))
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_gh_pr_list() {
        let j = r#"[{"number":12,"headRefName":"feature/x","isDraft":false,"statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}]},
                   {"number":13,"headRefName":"wip","isDraft":true,"statusCheckRollup":[{"status":"IN_PROGRESS","conclusion":""}]},
                   {"number":14,"headRefName":"bad","isDraft":false,"statusCheckRollup":[{"state":"FAILURE"}]}]"#;
        let m = super::parse_prs(j);
        assert_eq!((m["feature/x"].number, m["feature/x"].ci), (12, "ok"));
        assert!(m["wip"].draft && m["wip"].ci == "run");
        assert_eq!(m["bad"].ci, "fail");
    }

    fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git").current_dir(dir).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    /// A repo with every kind of change stashed: staged edit / add / delete / rename, a file
    /// staged and then changed again, an unstaged edit and (with `untracked`) new files.
    fn stashed_repo(name: &str, untracked: bool) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("vegit-stash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |p: &str, s: &str| {
            let f = dir.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        git_in(&dir, &["init", "-q", "-b", "main"]);
        for (k, v) in [("user.name", "t"), ("user.email", "t@t"), ("core.autocrlf", "false")] {
            git_in(&dir, &["config", k, v]);
        }
        let body: String = (0..40).map(|i| format!("line {i} of a file long enough to be renamed\n")).collect();
        for f in ["a.txt", "d.txt", "r.txt", "p.txt", "u.txt", "keep.txt"] {
            write(f, &format!("{f}\n{body}"));
        }
        git_in(&dir, &["add", "."]);
        git_in(&dir, &["commit", "-qm", "base"]);
        write("a.txt", "staged edit\n");
        write("n.txt", "staged new\n");
        write("p.txt", "staged first\n");
        git_in(&dir, &["add", "a.txt", "n.txt", "p.txt"]);
        git_in(&dir, &["rm", "-q", "d.txt"]);
        git_in(&dir, &["mv", "r.txt", "r2.txt"]);
        write("p.txt", "then changed again\n");
        write("u.txt", "unstaged edit\n");
        if untracked {
            write("x.txt", "new\n");
            write("dir/y.txt", "new too\n");
        }
        git_in(&dir, &if untracked { vec!["stash", "push", "-u", "-q"] } else { vec!["stash", "push", "-q"] });
        dir
    }

    /// Index, status, stash list and every file of the working tree.
    fn repo_state(dir: &std::path::Path) -> (String, String, String, Vec<(String, Vec<u8>)>) {
        fn walk(root: &std::path::Path, d: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.file_name().is_some_and(|n| n == ".git") {
                    continue;
                }
                if p.is_dir() {
                    walk(root, &p, out);
                } else {
                    out.push((p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(&p).unwrap()));
                }
            }
        }
        let mut files = Vec::new();
        walk(dir, dir, &mut files);
        files.sort();
        let stashes = git_in(dir, &["stash", "list", "--format=%s"]);
        (git_in(dir, &["write-tree"]), git_in(dir, &["status", "--porcelain=v2", "--untracked-files=all"]), stashes, files)
    }

    #[test]
    fn quick_stash_pop_leaves_what_git_does() {
        crate::git::init_env(None);
        for (untracked, pop) in [(false, true), (true, false), (true, true)] {
            let tag = format!("{}{}", u8::from(untracked), u8::from(pop));
            let by_git = stashed_repo(&format!("git{tag}"), untracked);
            let by_vegit = stashed_repo(&format!("vegit{tag}"), untracked);
            git_in(&by_git, &["stash", if pop { "pop" } else { "apply" }, "--index", "-q"]);
            let data = crate::repo::load(&by_vegit, 100).unwrap();
            let mut app = crate::app::App::new(data, ratatui_image::picker::Picker::halfblocks(), None);
            app.stash_apply(0, pop);
            assert!(app.job_after.values().any(|a| matches!(a, super::After::StashQuick { .. })), "took the quick way");
            app.wait_jobs(std::time::Duration::from_secs(30));
            let (want, got) = (repo_state(&by_git), repo_state(&by_vegit));
            let has = |xy: &str, path: &str| want.1.lines().any(|l| l.split(' ').nth(1) == Some(xy) && l.ends_with(path));
            assert!(has("M.", "a.txt") && has("A.", "n.txt") && has("D.", "d.txt") && has("R.", "r.txt") && has("MM", "p.txt") && has(".M", "u.txt"), "{}", want.1);
            let _ = std::fs::remove_dir_all(&by_git);
            let _ = std::fs::remove_dir_all(&by_vegit);
            assert_eq!(got.0, want.0, "index ({tag})");
            assert_eq!(got.1, want.1, "status ({tag})");
            assert_eq!(got.2.lines().count(), want.2.lines().count(), "stashes ({tag})");
            assert_eq!(got.3, want.3, "files ({tag})");
        }
    }

    /// Something else staged before the pop: git's --index gives up and unstages it. vegit
    /// keeps it staged and brings the stash's staged part back staged — the same as popping
    /// on a clean index and staging that file afterwards.
    #[test]
    fn stash_pop_with_something_else_staged_keeps_both() {
        crate::git::init_env(None);
        for (untracked, pop) in [(false, true), (true, false)] {
            let tag = format!("{}{}", u8::from(untracked), u8::from(pop));
            let by_git = stashed_repo(&format!("sgit{tag}"), untracked);
            let by_vegit = stashed_repo(&format!("svegit{tag}"), untracked);
            git_in(&by_git, &["stash", if pop { "pop" } else { "apply" }, "--index", "-q"]);
            for d in [&by_git, &by_vegit] {
                std::fs::write(d.join("keep.txt"), "staged after the stash\n").unwrap();
                std::fs::write(d.join("later.txt"), "a new file staged after the stash\n").unwrap();
                git_in(d, &["add", "keep.txt", "later.txt"]);
            }
            let data = crate::repo::load(&by_vegit, 100).unwrap();
            let mut app = crate::app::App::new(data, ratatui_image::picker::Picker::halfblocks(), None);
            app.stash_apply(0, pop);
            assert!(app.job_after.values().any(|a| matches!(a, super::After::StashQuick { only: Some(_), .. })), "restages only the stash's files");
            app.wait_jobs(std::time::Duration::from_secs(30));
            let (want, got) = (repo_state(&by_git), repo_state(&by_vegit));
            let has = |xy: &str, path: &str| got.1.lines().any(|l| l.split(' ').nth(1) == Some(xy) && l.ends_with(path));
            let staged_kept = has("M.", "keep.txt") && has("A.", "later.txt");
            let _ = std::fs::remove_dir_all(&by_git);
            let _ = std::fs::remove_dir_all(&by_vegit);
            assert!(staged_kept, "what was staged stays staged: {}", got.1);
            assert_eq!(got.0, want.0, "index ({tag})");
            assert_eq!(got.1, want.1, "status ({tag})");
            assert_eq!(got.2.lines().count(), want.2.lines().count(), "stashes ({tag})");
            assert_eq!(got.3, want.3, "files ({tag})");
            assert!(!by_vegit.join(".git/vegit-restage").exists());
        }
    }

    /// A stash made on another commit, something staged now: a plain apply (never --index,
    /// which would unstage it); the stash's changes come back unstaged.
    #[test]
    fn stash_pop_on_another_commit_keeps_what_is_staged() {
        crate::git::init_env(None);
        let dir = stashed_repo("moved", false);
        std::fs::write(dir.join("other.txt"), "x\n").unwrap();
        git_in(&dir, &["add", "other.txt"]);
        git_in(&dir, &["commit", "-qm", "moved on"]);
        std::fs::write(dir.join("keep.txt"), "staged after the stash\n").unwrap();
        git_in(&dir, &["add", "keep.txt"]);
        let data = crate::repo::load(&dir, 100).unwrap();
        let mut app = crate::app::App::new(data, ratatui_image::picker::Picker::halfblocks(), None);
        app.stash_apply(0, true);
        assert!(app.job_after.values().any(|a| matches!(a, super::After::StashApply { index: false, .. })));
        app.wait_jobs(std::time::Duration::from_secs(30));
        let st = git_in(&dir, &["status", "--porcelain=v2"]);
        let stashes = git_in(&dir, &["stash", "list"]);
        let _ = std::fs::remove_dir_all(&dir);
        let has = |xy: &str, path: &str| st.lines().any(|l| l.split(' ').nth(1) == Some(xy) && l.ends_with(path));
        assert!(has("M.", "keep.txt"), "{st}");
        assert!(has(".M", "a.txt") && has(".M", "u.txt") && has("A.", "n.txt"), "{st}");
        assert!(stashes.is_empty(), "popped");
    }

    #[test]
    fn queued_commands_run_in_order_in_the_background() {
        let dir = std::env::temp_dir().join(format!("vegit-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").current_dir(&dir).args(args).output().unwrap().status.success());
        git(&["init", "-q"]);
        for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(dir.join(f), "one\n").unwrap();
        }
        git(&["add", "."]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
        for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(dir.join(f), "two\n").unwrap();
        }
        std::fs::write(dir.join("new.txt"), "x\n").unwrap();
        crate::git::init_env(None);
        let data = crate::repo::load(&dir, 100).unwrap();
        let mut app = crate::app::App::new(data, ratatui_image::picker::Picker::halfblocks(), None);
        app.refresh_status();
        app.wait_reads(std::time::Duration::from_secs(30));
        assert_eq!(app.status.counts_u.get("d.txt"), Some(&(1, 1)));
        app.stage_paths(&["a.txt".into()]);
        app.stage_paths(&["b.txt".into()]);
        app.discard_paths(&["c.txt".into(), "new.txt".into()]);
        // nothing waited for git, yet the staged rows moved at once
        assert!(app.local_busy());
        let staged: Vec<&str> = app.status.staged().map(|e| e.path.as_str()).collect();
        assert_eq!(staged, ["a.txt", "b.txt"]);
        app.wait_jobs(std::time::Duration::from_secs(30));
        app.wait_reads(std::time::Duration::from_secs(30));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!app.local_busy() && !app.status_reading());
        // counted again for the staged files; the untouched one keeps its numbers
        assert_eq!(app.status.counts_s.get("a.txt"), Some(&(1, 1)));
        assert_eq!(app.status.counts_u.get("a.txt"), None);
        assert_eq!(app.status.counts_u.get("d.txt"), Some(&(1, 1)));
        assert_eq!(app.status.counts_u.get("c.txt"), None);
        assert_eq!(app.status.counts_u.get("new.txt"), None);
        let staged: Vec<&str> = app.status.staged().map(|e| e.path.as_str()).collect();
        assert_eq!(staged, ["a.txt", "b.txt"]);
        assert!(app.status.get("c.txt").is_none() && app.status.get("new.txt").is_none());
    }
}
