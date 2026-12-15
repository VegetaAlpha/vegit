//! Executing actions, popup keys, the `:` command bar, the `x` menus and the help page.

use std::collections::HashMap;

use gix::ObjectId;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, Focus, Search, SearchMode, SideItem, View};
use crate::changes::{CItem, Side};
use crate::git;
use crate::palette::{self, Cmd, Row};
use crate::popup::*;
use crate::repo::RefKind;
use crate::sys;

pub struct PaletteState {
    pub input: TextInput,
    pub sel: Option<usize>,
    /// Input before Tab started cycling through candidates.
    pub base: Option<String>,
    pub off: usize,
}

/// The selected sidebar ref: (name, kind).
pub type SelRef = (String, RefKind);

impl App {
    // ---------------------------------------------------------------- context

    /// The commit the user is pointing at in the Log view.
    pub fn sel_commit(&self) -> Option<ObjectId> {
        if self.view != View::Log || self.stash_commit.is_some() {
            return None;
        }
        self.data.commits.get(self.sel).map(|c| c.id)
    }

    pub fn sel_ref(&self) -> Option<SelRef> {
        if self.focus != Focus::Refs {
            return None;
        }
        match self.side.get(self.side_sel)? {
            SideItem::Ref { idx, .. } => self.data.refs.get(*idx).map(|r| (r.name.clone(), r.kind)),
            _ => None,
        }
    }

    fn branch_names(&self, kinds: &[RefKind]) -> Vec<(String, String)> {
        let cur = self.data.head_branch.clone().unwrap_or_default();
        self.data
            .refs
            .iter()
            .filter(|r| kinds.contains(&r.kind))
            .map(|r| {
                let d = match r.kind {
                    RefKind::Local if r.name == cur => "current branch",
                    RefKind::Local => "branch",
                    RefKind::Remote => "remote branch",
                    RefKind::Tag => "tag",
                };
                (r.name.clone(), d.to_string())
            })
            .collect()
    }

    // ---------------------------------------------------------------- exec

    pub fn exec(&mut self, act: Act) {
        match act {
            Act::None => {}
            Act::Confirm(c) => self.popups.push(Popup::Confirm(*c)),
            Act::Key(code) => self.on_key(KeyEvent::new(code, KeyModifiers::NONE)),
            Act::ViewLog => {
                self.view = View::Log;
                self.focus = if self.commits_folded { Focus::Files } else { Focus::Commits };
            }
            Act::ViewChanges => {
                self.view = View::Changes;
                if !self.status_fresh() && !self.status_reading() && !self.local_busy() {
                    self.refresh_status_bg();
                }
                self.focus = if self.status.conflicts() > 0 { Focus::CDiff } else { Focus::Unstaged };
                if self.status.conflicts() > 0 {
                    self.goto_conflicts();
                }
            }
            Act::Zoom(z) => self.set_zoom(z),
            Act::SetSplit(b) => self.split = b,
            Act::ToggleWs => {
                self.ignore_ws = !self.ignore_ws;
                self.toast(if self.ignore_ws { "Diff: ignoring whitespace" } else { "Diff: showing whitespace" });
            }
            Act::ToggleWrap => {
                self.wrap = !self.wrap;
                self.toast(if self.wrap { "Long lines wrap" } else { "Long lines are cut at the edge" });
            }
            Act::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
                if !self.sidebar_visible && self.focus == Focus::Refs {
                    self.focus = if self.view == View::Log { Focus::Commits } else { Focus::Unstaged };
                }
            }
            Act::ToggleCmdLog => self.show_cmd_log = !self.show_cmd_log,
            Act::Fold => self.toggle_fold(),
            Act::ResetLayout => {
                self.sidebar_visible = true;
                self.show_cmd_log = false;
                self.commits_folded = false;
                self.staged_fold = None;
                self.set_zoom(0);
                // the sidebar's open / closed groups stay: they are remembered per repo
                self.toast("Layout reset");
            }
            Act::ToggleScope => {
                self.scope_all = !self.scope_all;
                self.toast(if self.scope_all { "Showing all branches" } else { "Current branch only" });
                self.reload();
            }
            Act::ToggleChangesTree => {
                self.ch_tree = !self.ch_tree;
                self.ch_ver += 1;
                self.toast(if self.ch_tree { "Changes: tree view" } else { "Changes: flat list" });
            }
            Act::Help => self.popups.push(Popup::Info(help())),
            Act::Quit => self.quit = true,
            Act::Palette => self.open_palette(),
            Act::Search(q) => {
                self.view = View::Log;
                self.focus = Focus::Commits;
                self.search = Some(Search { q, typing: true, mode: SearchMode::Text, content_hits: None, jumped: None });
                self.finish_search();
            }
            Act::Grep(q) => {
                self.view = View::Log;
                self.focus = Focus::Commits;
                self.search = Some(Search { q, typing: true, mode: SearchMode::Content, content_hits: None, jumped: None });
                self.finish_search();
            }
            Act::CompareWith(name) => {
                let target = self.data.refs.iter().find(|r| r.name == name).map(|r| r.target);
                let head = self.data.head_id.and_then(|h| self.data.index.get(&h).copied());
                match (target.and_then(|t| self.data.index.get(&t).copied()), head) {
                    (Some(t), Some(h)) => {
                        self.view = View::Log;
                        self.compare_a = Some(h);
                        self.select_commit_idx(t);
                        self.focus = Focus::Files;
                        self.toast(format!("Compare {} → {name}", self.head_name()));
                    }
                    _ => self.toast("That ref is older than the loaded history"),
                }
            }
            Act::ToggleCompare => {
                if self.compare_a.take().is_none() {
                    self.compare_a = Some(self.sel);
                    self.toast("A marked — now pick commit B");
                } else {
                    self.toast("Exited compare");
                }
            }
            Act::RangeLog => {
                self.range_log = if self.range_log.is_some() { None } else { Some(self.sel) };
            }
            Act::FileTree => self.toggle_tree(),
            Act::Blame => self.open_blame(),
            Act::History => self.open_history(),
            Act::OpenEditor(p, l) => self.open_editor = Some((p, l)),
            // ---- remote
            Act::Fetch => self.fetch(),
            Act::Pull { rebase } => self.pull(rebase, None),
            Act::PullThenPush { rebase, branch, tags } => self.pull(rebase, Some((branch, false, tags))),
            Act::PullForm => self.pull_form(),
            Act::Push { branch, force, tags } => match branch.or_else(|| self.data.head_branch.clone()) {
                Some(b) => self.push_branch(&b, force, tags, false),
                None => self.toast("Detached HEAD — check out a branch first"),
            },
            Act::PushForm(b) => self.push_form(b),
            Act::PushToForm(b) => self.push_to_form(b),
            Act::PushTo { branch, remotes, force } => self.push_job(&branch, remotes, vec![], force, false, false, false),
            Act::SignOut(url) => self.sign_out(&url),
            Act::CloneForm(u) => self.clone_form(&u),
            Act::OpenForm(p) if p.trim().is_empty() => self.open_form(""),
            Act::OpenForm(p) => {
                if let Err(msg) = self.open_submit(&p) {
                    self.open_form(&p);
                    self.toast(msg);
                }
            }
            Act::OpenParent => self.open_parent(),
            Act::MoreMenu => self.more_menu(),
            Act::SetPushDefault(r, then) => self.set_push_default(&r, then),
            Act::PushAllBranches(r) => self.spawn_job(vec!["push".into(), r.clone(), "--all".into()], &format!("pushing every branch → {r}…"), crate::ops::After::Simple { ok_msg: format!("Pushed every local branch to {r}") }),
            Act::OpenPr(b) => self.open_pr(b),
            Act::OpenWeb(w) => self.open_web(&w),
            Act::RemoteAddForm => self.remote_form(None),
            Act::RemoteEditForm(n) => self.remote_form(Some(n)),
            Act::RemoteRemove(n) => self.remote_remove_ask(n),
            Act::RemoteRemoveNow(n) => self.remote_remove(&n),
            Act::ToggleRemoteGraph(name) => {
                let show = self.hidden_remotes().contains(&name);
                // keep only what differs from the default
                let shown_by_default = !self.data.hidden_remotes(&HashMap::new()).contains(&name);
                if show == shown_by_default {
                    self.remote_shown.remove(&name);
                } else {
                    self.remote_shown.insert(name.clone(), show);
                }
                sys::save_graph_remotes(&self.data.workdir, &self.remote_shown);
                self.toast(if show { format!("{name} is drawn in the graph") } else { format!("{name} is hidden from the graph · h shows it again") });
                self.reload();
            }
            Act::RemoteFetch(n) => self.spawn_job(vec!["fetch".into(), "--prune".into(), n.clone()], &format!("fetching {n}…"), crate::ops::After::Fetch),
            Act::OpenCommitWeb(id) => match self.forge.clone() {
                Some(f) => self.open_url(&f.commit_url(&id.to_string())),
                None => self.toast("No GitHub / GitLab / Gitea / Bitbucket remote"),
            },
            // ---- refs
            Act::Checkout(n) => self.checkout(&n),
            Act::CheckoutCommit(id, label) => self.checkout_commit(id, &label),
            Act::StashAndCheckout(n) => self.stash_and_checkout(&n),
            Act::NewBranchForm(at) => self.new_branch_form(at),
            Act::RenameBranchForm(n) => {
                let f = Form::new(format!("Rename branch {n}"), vec![text("v", "New name", &n, "")], "Rename", FormKind::RenameBranch { old: n });
                self.popups.push(Popup::Form(f));
            }
            Act::DeleteBranch(n) => {
                if self.data.head_branch.as_deref() == Some(n.as_str()) {
                    return self.toast("Can't delete the checked-out branch");
                }
                // always ask first (one question, even for an unmerged branch): say whether its
                // commits live on elsewhere and whether the remote still has a copy
                let wd = self.data.workdir.clone();
                let in_head = crate::git::ok(&wd, &["merge-base", "--is-ancestor", &n, "HEAD"]).is_ok();
                let up = self.data.upstreams.get(&n).map(|u| u.short.clone());
                let in_up = up.as_ref().is_some_and(|u| crate::git::ok(&wd, &["merge-base", "--is-ancestor", &n, u]).is_ok());
                let mut lines = vec![if in_head || in_up {
                    "Its commits are already merged — nothing is lost.".to_string()
                } else {
                    "Not merged: its commits aren't in your current branch.".to_string()
                }];
                if let Some(u) = &up {
                    lines.push(format!("The remote copy {u} stays (only this computer's branch goes)."));
                }
                lines.push("z brings it back while vegit is open.".into());
                self.exec(confirm(format!("Delete branch {n}?"), lines, "Delete", true, Act::ForceDeleteBranch(n)))
            }
            Act::ForceDeleteBranch(n) => self.delete_branch(&n, true),
            Act::DeleteRemoteBranch(n) => {
                let (remote, b) = n.split_once('/').map(|(r, b)| (r.to_string(), b.to_string())).unwrap_or(("origin".into(), n.clone()));
                self.spawn_job(vec!["push".into(), remote, "--delete".into(), b], "deleting remote branch…", crate::ops::After::Simple { ok_msg: format!("Deleted {n}") });
            }
            Act::TagForm(at) => {
                let mut f = Form::new(
                    format!("New tag at {}", at.to_hex_with_len(7)),
                    vec![text("n", "Tag name", "", "v0.3.0"), text("m", "Message (empty = lightweight tag)", "", ""), check("p", "Push tag to origin", false, "")],
                    "Create",
                    FormKind::Tag { at },
                );
                f.width = 64;
                self.popups.push(Popup::Form(f));
            }
            Act::DeleteTag(n) => {
                if self.git_logged(&["tag", "-d", &n]).is_some() {
                    self.toast(format!("Deleted tag {n}"));
                }
                self.reload();
            }
            Act::PushTag(n) => self.spawn_job(vec!["push".into(), "origin".into(), n.clone()], "pushing tag…", crate::ops::After::Simple { ok_msg: format!("Pushed tag {n}") }),
            Act::MergeForm(pre) => self.merge_form(pre),
            Act::RebaseForm(pre) => self.rebase_form(pre),
            Act::RebaseOnto(n) => self.rebase_onto(&n),
            Act::IRebase(base) => self.open_irebase(base),
            Act::OpMenu => self.op_menu(),
            Act::OpContinue => self.op_cmd("--continue"),
            Act::OpSkip => self.op_cmd("--skip"),
            Act::OpAbort => self.op_cmd("--abort"),
            // ---- commits
            Act::Reword(id) => {
                let c = self.data.index.get(&id).and_then(|&i| self.data.commits.get(i)).cloned();
                let (s, b) = match c {
                    Some(c) => {
                        let b = self.commit_body(&c).to_string();
                        (c.summary, b)
                    }
                    None => Default::default(),
                };
                let f = Form::new(format!("Edit message · {}", id.to_hex_with_len(7)), vec![text("s", "Commit message", &s, ""), area("d", "Description", &b)], "Save", FormKind::Reword { id });
                self.popups.push(Popup::Form(f));
            }
            Act::Squash(id, fixup) => self.do_squash(id, fixup),
            Act::Drop(id) => self.do_drop(id),
            Act::MoveCommit(id, d) => self.do_move(id, d),
            Act::AmendInto(id) => self.do_amend_into(id),
            Act::Split(id) => self.do_split(id),
            Act::Absorb => self.do_absorb(),
            Act::CherryPick(ids) => self.cherry_pick(ids),
            Act::Revert(ids) => self.revert(ids),
            Act::ResetForm(id) => {
                let c = self.data.index.get(&id).and_then(|&i| self.data.commits.get(i)).map(|c| c.summary.clone()).unwrap_or_default();
                let mut f = Form::new(
                    format!("Reset {} to {}", self.head_name(), id.to_hex_with_len(7)),
                    vec![radio(
                        "m",
                        "Mode",
                        vec![
                            ("soft".into(), "Soft".into(), "keep changes, staged".into()),
                            ("mixed".into(), "Mixed".into(), "keep changes, unstaged (default)".into()),
                            ("hard".into(), "Hard".into(), "WIPE uncommitted changes — they can't be brought back".into()),
                        ],
                        1,
                    )],
                    "Reset",
                    FormKind::Reset { id },
                );
                f.desc = vec![c];
                self.popups.push(Popup::Form(f));
            }
            Act::Reset(id, m) => self.reset(id, &m),
            Act::BisectStart(id) => self.bisect_start(id),
            Act::BisectMark(good) => self.bisect_mark(good),
            Act::BisectReset => {
                if self.git_logged(&["bisect", "reset"]).is_some() {
                    self.toast("Exited bisect — HEAD is back where it was");
                }
                self.reload();
                self.select_head();
            }
            Act::Copy(t) => {
                let ok = sys::copy(&t);
                self.toast(if ok { format!("Copied: {}", t.chars().take(60).collect::<String>()) } else { "Couldn't reach the clipboard".to_string() });
            }
            Act::RestoreFile(p, id) => {
                if self.git_logged(&["checkout", &id.to_string(), "--", &p]).is_some() {
                    self.toast(format!("Restored {p} from {}", id.to_hex_with_len(7)));
                }
                self.refresh_status();
            }
            // ---- changes
            Act::Stage(p) => self.stage_paths(&p),
            Act::Unstage(p) => self.unstage_paths(&p),
            Act::StageAll => {
                self.queue_git(&["add", "-A"], "staging…", Some("Staged everything"));
                let all: Vec<String> = self.status.entries.iter().map(|e| e.path.clone()).collect();
                self.show_staged_now(&all, true);
            }
            Act::UnstageAll => {
                let args: &[&str] = if self.data.head_id.is_some() { &["reset", "-q"] } else { &["rm", "--cached", "-r", "-q", "."] };
                self.queue_git(args, "unstaging…", Some("Unstaged everything"));
                let all: Vec<String> = self.status.entries.iter().map(|e| e.path.clone()).collect();
                self.show_staged_now(&all, false);
            }
            Act::Discard(p) => self.discard_paths(&p),
            Act::DiscardMenu => self.discard_menu(),
            Act::DiscardAllUnstaged => self.queue_git(&["checkout", "--", "."], "discarding…", Some("Discarded all unstaged changes to tracked files")),
            Act::DiscardUntracked => self.queue_git(&["clean", "-f", "-d", "-q"], "deleting…", Some("Deleted untracked files")),
            Act::DiscardEverything => {
                self.queue_git(&["reset", "--hard", "-q"], "discarding…", None);
                self.queue_git(&["clean", "-f", "-d", "-q"], "discarding…", Some("Working tree is clean"));
            }
            Act::Ignore(p) => self.ignore_path(&p),
            Act::CommitForm(amend) => self.open_commit(amend),
            Act::CommitStageAll(amend) => {
                self.git_logged(&["add", "-A"]);
                self.refresh_status();
                self.open_commit(amend);
            }
            Act::QuickCommit(m) => {
                if self.local_busy() {
                    self.finish_local();
                } else {
                    self.refresh_status();
                }
                if self.status.staged().next().is_none() && self.status.op.is_none() {
                    if self.status.entries.is_empty() {
                        return self.toast("Nothing to commit");
                    }
                    return self.exec(confirm("Nothing staged", vec!["Stage everything and commit?".into()], "Stage all", false, Act::QuickCommitAll(m)));
                }
                self.commit(&m, "", false, false);
            }
            Act::StageLines => self.apply_lines(false, false),
            Act::StageHunk => self.apply_lines(true, false),
            Act::DiscardLines => self.apply_lines(false, true),
            Act::LineRange => self.vstart = if self.vstart.is_some() { None } else { Some(self.dcur) },
            Act::ChangesRange => {
                let side = self.last_side;
                let cur = self.cur_item(side);
                self.range_f = match (&self.range_f, cur) {
                    (Some((s, _)), _) if *s == side => None,
                    (_, Some(it)) => Some((side, it.key().to_string())),
                    _ => None,
                };
            }
            Act::StashForm => self.stash_form(),
            Act::StashPush { msg, untracked, keep_index, staged } => self.stash_push(&msg, untracked, keep_index, staged),
            Act::StashFiles(p) => self.stash_files(&p),
            Act::StashApply(i, pop) => self.stash_apply(i, pop),
            Act::StashDrop(i) => {
                if self.git_logged(&["stash", "drop", &format!("stash@{{{i}}}")]).is_some() {
                    self.toast("Stash dropped");
                }
                self.stash_commit = None;
                self.reload();
            }
            Act::StashRenameForm(i) => {
                let m = self.stashes.get(i).map(|s| s.msg.clone()).unwrap_or_default();
                let f = Form::new(format!("Rename stash@{{{i}}}"), vec![text("m", "Message", &m, "")], "Rename", FormKind::StashRename { index: i });
                self.popups.push(Popup::Form(f));
            }
            Act::StashView(i) => self.view_stash(i),
            Act::Resolve(p, ours) => self.resolve_whole(&p, ours),
            Act::MarkResolved(p) => self.mark_resolved(&p),
            Act::KeepDeleted(p, keep) => self.keep_deleted(&p, keep),
            // ---- repo
            Act::Undo => self.do_undo(),
            Act::Redo => self.do_redo(),
            Act::Reflog => self.reflog_info(),
            Act::CommitInfo(id) => self.commit_info(id),
            Act::RecentRepos => self.recent_menu(),
            Act::OpenRepo(p) => self.switch_repo(p),
            Act::WorktreeForm => self.worktree_form(),
            Act::WorktreeOpen(p) => self.switch_repo(p),
            Act::WorktreeRemove(p, force) => {
                let ps = p.display().to_string();
                let out = if force { self.git_out(&["worktree", "remove", "--force", &ps]) } else { self.git_out(&["worktree", "remove", &ps]) };
                if out.ok {
                    self.toast(format!("Removed worktree {ps}"));
                } else if out.text().contains("modified or untracked") || out.text().contains("--force") {
                    self.exec(confirm("Worktree has changes", vec![format!("{ps} has uncommitted changes."), "Remove it anyway (they are lost)?".into()], "Remove", true, Act::WorktreeRemove(p, true)));
                } else {
                    self.toast(out.error_line());
                }
                self.reload();
            }
            Act::SubUpdate(p) => {
                let mut args: Vec<String> = vec!["submodule".into(), "update".into(), "--init".into(), "--recursive".into()];
                if let Some(p) = p {
                    args.push("--".into());
                    args.push(p);
                }
                self.spawn_job(args, "updating submodules…", crate::ops::After::SubUpdate);
            }
            Act::SubAddForm => {
                let f = Form::new("Add submodule", vec![text("u", "Repository URL", "", "https://github.com/owner/repo.git"), text("p", "Put in folder", "", "vendor/repo")], "Add", FormKind::SubmoduleAdd);
                self.popups.push(Popup::Form(f));
            }
            Act::SubRemove(p) => {
                if self.git_logged(&["rm", "-f", "--", &p]).is_some() {
                    // also forget it locally, so it can be added again
                    self.git_out(&["config", "--remove-section", &format!("submodule.{p}")]);
                    let _ = std::fs::remove_dir_all(self.data.git_dir.join("modules").join(&p));
                    self.toast(format!("Removed submodule {p} — commit to finish"));
                }
                self.reload();
            }
            Act::DeleteRemoteTag(n) => self.spawn_job(vec!["push".into(), "origin".into(), "--delete".into(), format!("refs/tags/{n}")], "deleting remote tag…", crate::ops::After::Simple { ok_msg: format!("Deleted tag {n} on origin") }),
            Act::QuickCommitAll(m) => {
                self.git_logged(&["add", "-A"]);
                self.refresh_status();
                self.commit(&m, "", false, false);
            }
            Act::SubOpen(p) => {
                let full = self.data.workdir.join(&p);
                self.switch_repo(full);
            }
        }
    }

    fn view_stash(&mut self, i: usize) {
        let Some(st) = self.stashes.get(i).cloned() else { return };
        let fmt = "--format=%H%x00%P%x00%an%x00%ae%x00%ct%x00%s%x00%b";
        let Ok(s) = git::ok(&self.data.workdir, &["log", "-1", fmt, &st.id.to_string()]) else { return };
        let f: Vec<&str> = s.splitn(7, '\0').collect();
        if f.len() < 7 {
            return;
        }
        let all: Vec<ObjectId> = f[1].split_whitespace().filter_map(|p| ObjectId::from_hex(p.as_bytes()).ok()).collect();
        // `stash -u` keeps untracked files in a third parent
        self.stash_untracked = all.get(2).copied();
        let parents: Vec<ObjectId> = all.into_iter().take(1).collect();
        self.stash_commit = Some(crate::repo::CommitInfo {
            id: st.id,
            short: format!("stash@{{{i}}}"),
            parents,
            summary: st.msg.clone(),
            body: f[6].trim().to_string(),
            author: f[2].into(),
            time: f[4].trim().parse().unwrap_or(0),
            tz: 0,
        });
        self.view = View::Log;
        self.focus = Focus::Files;
        self.file_sel = 0;
        self.diff_off = 0;
    }

    // ---------------------------------------------------------------- forms

    pub fn new_branch_form(&mut self, at: Option<ObjectId>) {
        // from a branch selected in the sidebar: start at it and say so
        let from_ref = match (self.focus, at, self.side.get(self.side_sel)) {
            (Focus::Refs, None, Some(SideItem::Ref { idx, .. })) => self.data.refs.get(*idx).map(|r| (r.target, r.name.clone())),
            _ => None,
        };
        let at = at.or(from_ref.as_ref().map(|r| r.0)).or_else(|| self.sel_commit()).or(self.data.head_id);
        let label = match &from_ref {
            Some((_, name)) => format!("from {name}"),
            None => format!("at {}", at.map(|a| a.to_hex_with_len(7).to_string()).unwrap_or_else(|| "HEAD".into())),
        };
        let mut f = Form::new(format!("New branch {label}"), vec![text("n", "Branch name", "", "feature/login"), check("c", "Switch to it", true, "")], "Create", FormKind::NewBranch { at });
        f.width = 60;
        self.popups.push(Popup::Form(f));
    }

    fn ref_options(&self, pre: Option<String>, tags: bool) -> (Vec<(String, String, String)>, usize) {
        let mut kinds = vec![RefKind::Local, RefKind::Remote];
        if tags {
            kinds.push(RefKind::Tag);
        }
        let cur = self.data.head_branch.clone().unwrap_or_default();
        let mut opts: Vec<(String, String, String)> = self.branch_names(&kinds).into_iter().filter(|(n, _)| *n != cur).map(|(n, d)| (n.clone(), n, d)).collect();
        if let Some(p) = &pre
            && !opts.iter().any(|o| o.0 == *p)
        {
            opts.insert(0, (p.clone(), p.chars().take(12).collect(), "commit".into()));
        }
        let sel = pre
            .as_ref()
            .and_then(|p| opts.iter().position(|o| o.0 == *p))
            .or_else(|| opts.iter().position(|o| o.0 == "main" || o.0 == "master"))
            .unwrap_or(0);
        (opts, sel)
    }

    fn merge_form(&mut self, pre: Option<String>) {
        let (opts, sel) = self.ref_options(pre, false);
        if opts.is_empty() {
            return self.toast("No other branch to merge");
        }
        let head = self.head_name();
        let mut f = Form::new(
            format!("Merge into {head}"),
            vec![
                radio("b", "Merge branch", opts, sel),
                radio(
                    "m",
                    "Merge mode",
                    vec![
                        // the usual choice first (GitHub's "Create a merge commit")
                        ("noff".into(), "Create a merge commit".into(), "--no-ff, keeps the branch visible".into()),
                        ("ff".into(), "Fast-forward if possible".into(), "no merge commit when not needed".into()),
                        ("squash".into(), "Squash".into(), "--squash, combine into 1 commit".into()),
                    ],
                    0,
                ),
            ],
            "Merge",
            FormKind::Merge,
        );
        f.width = 74;
        self.popups.push(Popup::Form(f));
    }

    fn rebase_form(&mut self, pre: Option<String>) {
        if self.data.head_branch.is_none() {
            return self.toast("Check out a branch before rebasing");
        }
        let (opts, sel) = self.ref_options(pre, false);
        if opts.is_empty() {
            return self.toast("No other branch to rebase onto");
        }
        let mut f = Form::new(
            format!("Rebase {}", self.head_name()),
            vec![radio("o", "Rebase onto", opts, sel), check("i", "Interactive (pick / squash / reword / drop…)", false, "")],
            "Continue",
            FormKind::Rebase,
        );
        f.desc = vec!["Replays your commits on top of the target (rewrites history).".into(), "If the branch was pushed, push with force-with-lease afterwards.".into()];
        f.width = 74;
        self.popups.push(Popup::Form(f));
    }

    fn pull_form(&mut self) {
        let Some(b) = self.data.head_branch.clone() else { return self.toast("Detached HEAD — check out a branch first") };
        let f = Form::new(format!("Pull into {b}"), vec![check("rb", "Rebase instead of merge", false, "--rebase"), note("Local changes are stashed and re-applied automatically (--autostash).")], "Pull", FormKind::Pull);
        self.popups.push(Popup::Form(f));
    }

    fn push_form(&mut self, pre: Option<String>) {
        let cur = pre.or_else(|| self.data.head_branch.clone());
        let opts: Vec<(String, String, String)> = self
            .data
            .refs
            .iter()
            .filter(|r| r.kind == RefKind::Local)
            .map(|r| {
                let d = match self.data.ahead_behind(&r.name) {
                    None if !self.data.has_upstream(&r.name) => "(no upstream yet → -u)".to_string(),
                    Some((a, b)) => format!("↑{a} ↓{b}"),
                    None => String::new(),
                };
                (r.name.clone(), r.name.clone(), d)
            })
            .collect();
        if opts.is_empty() {
            return self.toast("No local branch");
        }
        let sel = cur.and_then(|c| opts.iter().position(|o| o.0 == c)).unwrap_or(0);
        let mut f = Form::new(
            "Push",
            vec![radio("b", "Local branch → remote", opts, sel), check("f", "Force with lease", false, "--force-with-lease (after a rebase)"), check("t", "Push tags too", false, "--tags")],
            "Push",
            FormKind::Push,
        );
        f.width = 74;
        self.popups.push(Popup::Form(f));
    }

    fn stash_form(&mut self) {
        if self.status.entries.is_empty() {
            return self.toast("No changes to stash");
        }
        let mut f = Form::new(
            "Stash changes",
            vec![
                text("m", "Message", "", &format!("WIP on {}", self.head_name())),
                check("u", "Include untracked files", true, "-u"),
                check("k", "Keep staged changes", false, "--keep-index"),
                check("st", "Stash staged changes only", false, "--staged"),
            ],
            "Stash",
            FormKind::Stash,
        );
        f.desc = vec!["Put changes aside to do something else (switch branch, pull…).".into()];
        self.popups.push(Popup::Form(f));
    }

    fn worktree_form(&mut self) {
        let repo = self.data.workdir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into());
        let f = Form::new(
            "New worktree",
            vec![
                text("b", "Branch (existing, or a new name)", "", "feature/x"),
                text("p", "Folder", "", &format!("../{repo}-<branch>")),
                note("A worktree is a second folder with another branch checked out — no stash needed."),
            ],
            "Create",
            FormKind::WorktreeNew,
        );
        self.popups.push(Popup::Form(f));
    }

    pub fn submit_form(&mut self, f: Form) {
        let reopen = |a: &mut App, f: Form, msg: &str| {
            a.toast(msg.to_string());
            a.popups.push(Popup::Form(f));
        };
        match f.kind.clone() {
            FormKind::Commit { amend } => {
                let s = f.get("s");
                if s.trim().is_empty() {
                    return reopen(self, f, "Enter a commit message");
                }
                self.commit(&s, &f.get("d"), amend, f.flag("p"));
            }
            FormKind::NewBranch { at } => {
                let n = f.get("n").trim().to_string();
                if n.is_empty() || !git::run(&self.data.workdir, &["check-ref-format", "--branch", &n]).ok {
                    return reopen(self, f, "Not a valid branch name");
                }
                if self.data.refs.iter().any(|r| r.kind == RefKind::Local && r.name == n) {
                    return reopen(self, f, "That branch already exists");
                }
                let at_s = at.map(|a| a.to_string());
                let switch = f.flag("c");
                let mut failed: Option<String> = None;
                self.undoable(&format!("new branch {n}"), |a| {
                    let mut args = if switch { vec!["checkout", "-b", &n] } else { vec!["branch", &n] };
                    if let Some(x) = &at_s {
                        args.push(x);
                    }
                    let out = a.git_out(&args);
                    if out.ok {
                        a.toast(format!("Created {n}{}", if switch { " and switched to it" } else { "" }));
                    } else {
                        failed = Some(out.error_line());
                    }
                });
                if let Some(e) = failed {
                    // e.g. "feature" exists and "feature/x" can't (or the other way round)
                    return reopen(self, f, &e);
                }
                self.reload();
                if switch {
                    self.select_head();
                }
            }
            FormKind::RenameBranch { old } => {
                let n = f.get("v").trim().to_string();
                if n.is_empty() || n == old {
                    return;
                }
                if !git::run(&self.data.workdir, &["check-ref-format", "--branch", &n]).ok {
                    return reopen(self, f, "Not a valid branch name");
                }
                self.undoable("rename branch", |a| {
                    if a.git_logged(&["branch", "-m", &old, &n]).is_some() {
                        a.toast(format!("Renamed {old} → {n}"));
                    }
                });
                self.reload();
            }
            FormKind::Tag { at } => {
                let n = f.get("n").trim().to_string();
                if n.is_empty() || !git::run(&self.data.workdir, &["check-ref-format", &format!("refs/tags/{n}")]).ok {
                    return reopen(self, f, "Not a valid tag name");
                }
                if self.data.refs.iter().any(|r| r.kind == RefKind::Tag && r.name == n) {
                    return reopen(self, f, "That tag already exists");
                }
                let m = f.get("m");
                let ats = at.to_string();
                let ok = if m.trim().is_empty() { self.git_logged(&["tag", &n, &ats]) } else { self.git_logged(&["tag", "-a", &n, "-m", &m, &ats]) };
                if ok.is_some() {
                    self.toast(format!("Created tag {n}"));
                    if f.flag("p") {
                        self.exec(Act::PushTag(n));
                    }
                }
                self.reload();
            }
            FormKind::Merge => {
                let mode = match f.get("m").as_str() {
                    "noff" => MergeMode::NoFf,
                    "squash" => MergeMode::Squash,
                    _ => MergeMode::FastForward,
                };
                self.merge(&f.get("b"), mode);
            }
            FormKind::Rebase => {
                let o = f.get("o");
                if f.flag("i") {
                    let id = git::ok(&self.data.workdir, &["rev-parse", &o]).ok().and_then(|s| ObjectId::from_hex(s.trim().as_bytes()).ok());
                    match id {
                        Some(id) => self.open_irebase(id),
                        None => self.toast("Unknown target"),
                    }
                } else {
                    self.rebase_onto(&o);
                }
            }
            FormKind::Reset { id } => self.reset(id, &f.get("m")),
            FormKind::Reword { id } => {
                let s = f.get("s");
                if s.trim().is_empty() {
                    return reopen(self, f, "The message can't be empty");
                }
                let d = f.get("d");
                let msg = if d.trim().is_empty() { s.trim().to_string() } else { format!("{}\n\n{}", s.trim(), d.trim()) };
                self.do_reword(id, msg);
            }
            FormKind::Stash => {
                if f.flag("k") && f.flag("st") {
                    return reopen(self, f, "Pick either \"keep staged\" or \"staged only\"");
                }
                self.stash_push(&f.get("m"), f.flag("u"), f.flag("k"), f.flag("st"))
            }
            FormKind::StashRename { index } => self.stash_rename(index, &f.get("m")),
            FormKind::Pull => self.pull(f.flag("rb"), None),
            FormKind::Push => self.push_branch(&f.get("b"), f.flag("f"), f.flag("t"), false),
            FormKind::PushTo { branch, remotes } => {
                let picked = remotes.iter().enumerate().filter(|(i, _)| f.flag(&format!("r{i}"))).map(|(_, n)| n.clone()).collect();
                self.push_to_submit(&branch, picked, f.flag("f"));
            }
            FormKind::WorktreeNew => {
                let b = f.get("b").trim().to_string();
                if b.is_empty() {
                    return reopen(self, f, "Enter a branch name");
                }
                let mut p = f.get("p").trim().to_string();
                if p.is_empty() {
                    let repo = self.data.workdir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    p = format!("../{repo}-{}", b.replace('/', "-"));
                }
                let exists = self.data.refs.iter().any(|r| r.kind == RefKind::Local && r.name == b);
                // a remote branch: "origin/x" typed, or only origin/x exists → tracking branch x
                let remote = self
                    .data
                    .refs
                    .iter()
                    .find(|r| r.kind == RefKind::Remote && (r.name == b || r.name.split_once('/').is_some_and(|(_, n)| n == b)))
                    .map(|r| r.name.clone());
                let ok = if exists {
                    self.git_logged(&["worktree", "add", &p, &b])
                } else if let Some(rb) = remote {
                    let local = if rb == b { rb.split_once('/').map(|(_, n)| n.to_string()).unwrap_or(b.clone()) } else { b.clone() };
                    if self.data.refs.iter().any(|r| r.kind == RefKind::Local && r.name == local) {
                        self.git_logged(&["worktree", "add", &p, &local])
                    } else {
                        self.git_logged(&["worktree", "add", "--track", "-b", &local, &p, &rb])
                    }
                } else {
                    self.git_logged(&["worktree", "add", "-b", &b, &p])
                };
                if ok.is_some() {
                    self.toast(format!("Created worktree {p} — open it from Worktrees in the sidebar"));
                }
                self.reload();
            }
            FormKind::RemoteAdd | FormKind::RemoteEdit { .. } => {
                if let Err((msg, kind)) = self.remote_submit(&f.kind, &f.get("n"), &f.get("u"), f.flag("f")) {
                    let mut f = f;
                    if let Some(k) = kind {
                        f.kind = k;
                    }
                    reopen(self, f, &msg);
                }
            }
            FormKind::Clone => {
                if let Err(msg) = self.clone_submit(&f.get("u"), &f.get("p"), &f.get("n")) {
                    reopen(self, f, &msg);
                }
            }
            FormKind::Open => {
                if let Err(msg) = self.open_submit(&f.get("p")) {
                    reopen(self, f, &msg);
                }
            }
            FormKind::SubmoduleAdd => {
                let (u, p) = (f.get("u").trim().to_string(), f.get("p").trim().to_string());
                if u.is_empty() {
                    return reopen(self, f, "Enter the repository URL");
                }
                // a local path / file:// URL needs file transport allowed (git blocks it by default)
                let local = u.starts_with("file:") || u.starts_with('/') || u.starts_with('.') || u.starts_with('~') || u.as_bytes().get(1) == Some(&b':');
                let mut args: Vec<String> = if local { vec!["-c".into(), "protocol.file.allow=always".into()] } else { vec![] };
                args.extend(["submodule".to_string(), "add".into(), u]);
                if !p.is_empty() {
                    args.push(p);
                }
                self.spawn_job(args, "adding submodule…", crate::ops::After::Simple { ok_msg: "Submodule added — commit to finish".into() });
            }
            FormKind::IRebaseReword { index } => {
                let d = f.get("d");
                let m = if d.trim().is_empty() { f.get("m") } else { format!("{}\n\n{}", f.get("m").trim(), d.trim_end()) };
                if let Some(Popup::IRebase(ir)) = self.popups.iter_mut().rev().find(|p| matches!(p, Popup::IRebase(_)))
                    && let Some(it) = ir.items.get_mut(index)
                    && !m.trim().is_empty()
                {
                    it.action = RAction::Reword;
                    it.msg = Some(m.trim().to_string());
                }
            }
        }
    }

    // ---------------------------------------------------------------- popup keys

    pub fn popup_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let Some(top) = self.popups.pop() else { return };
        match top {
            Popup::Menu(mut m) => match k.code {
                KeyCode::Down => {
                    m.step(1);
                    self.popups.push(Popup::Menu(m));
                }
                KeyCode::Up => {
                    m.step(-1);
                    self.popups.push(Popup::Menu(m));
                }
                KeyCode::Esc | KeyCode::Char('q' | 'Q') => {}
                KeyCode::Enter => {
                    if let Some(Some(it)) = m.items.get(m.sel) {
                        if let Some(d) = &it.dis {
                            self.toast(d.clone());
                            self.popups.push(Popup::Menu(m));
                        } else {
                            self.exec(it.act.clone());
                        }
                    }
                }
                _ => {
                    let name = match k.code {
                        KeyCode::Char(' ') => "Space".to_string(),
                        KeyCode::Char(c) => c.to_string(),
                        _ => String::new(),
                    };
                    let hit = m.items.iter().flatten().find(|it| !name.is_empty() && it.key == name).cloned();
                    match hit {
                        Some(it) if it.dis.is_none() => self.exec(it.act),
                        Some(it) => {
                            self.toast(it.dis.unwrap_or_default());
                            self.popups.push(Popup::Menu(m));
                        }
                        None => self.popups.push(Popup::Menu(m)),
                    }
                }
            },
            Popup::Confirm(c) => match k.code {
                KeyCode::Char('y') | KeyCode::Enter => self.exec(c.act),
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q' | 'Q') => {}
                _ => self.popups.push(Popup::Confirm(c)),
            },
            Popup::Info(mut i) => {
                let max = i.lines.len().saturating_sub(self.info_vis.max(1));
                i.off = i.off.min(max);
                match k.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | 'Q') | KeyCode::Char('?') => {}
                KeyCode::Down => {
                    i.off += 1;
                    self.popups.push(Popup::Info(i));
                }
                KeyCode::Up => {
                    i.off = i.off.saturating_sub(1);
                    self.popups.push(Popup::Info(i));
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    i.off = 0;
                    self.popups.push(Popup::Info(i));
                }
                KeyCode::End | KeyCode::Char('G') => {
                    i.off = i.lines.len();
                    self.popups.push(Popup::Info(i));
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    i.off += 10;
                    self.popups.push(Popup::Info(i));
                }
                KeyCode::Char('d') if ctrl => {
                    i.off += 10;
                    self.popups.push(Popup::Info(i));
                }
                KeyCode::PageUp => {
                    i.off = i.off.saturating_sub(10);
                    self.popups.push(Popup::Info(i));
                }
                KeyCode::Char('u') if ctrl => {
                    i.off = i.off.saturating_sub(10);
                    self.popups.push(Popup::Info(i));
                }
                _ => self.popups.push(Popup::Info(i)),
                }
                if let Some(Popup::Info(x)) = self.popups.last_mut() {
                    x.off = x.off.min(max);
                }
            }
            // ways to sign in (HTTPS): pick one
            Popup::Ask(mut a) if !a.choices.is_empty() => match k.code {
                KeyCode::Esc => {
                    let _ = a.reply.send(None);
                }
                KeyCode::Enter => {
                    let i = a.sel;
                    self.sign_in(a, i);
                }
                KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < a.choices.len() => self.sign_in(a, c as usize - '1' as usize),
                KeyCode::Up => {
                    a.sel = a.sel.saturating_sub(1);
                    self.popups.push(Popup::Ask(a));
                }
                KeyCode::Down => {
                    a.sel = (a.sel + 1).min(a.choices.len() - 1);
                    self.popups.push(Popup::Ask(a));
                }
                _ => self.popups.push(Popup::Ask(a)),
            },
            Popup::Ask(mut a) => match k.code {
                KeyCode::Esc => {
                    let _ = a.reply.send(None);
                }
                KeyCode::Enter => {
                    let _ = a.reply.send(Some(a.input.value()));
                }
                _ => {
                    a.input.key(&k);
                    self.popups.push(Popup::Ask(a));
                }
            },
            Popup::IRebase(mut ir) => {
                let n = ir.items.len();
                match k.code {
                    KeyCode::Esc => return,
                    KeyCode::Enter => return self.run_irebase(ir),
                    KeyCode::Down => ir.sel = (ir.sel + 1).min(n.saturating_sub(1)),
                    KeyCode::Up => ir.sel = ir.sel.saturating_sub(1),
                    KeyCode::Char('J') => {
                        if ir.sel + 1 < n {
                            ir.items.swap(ir.sel, ir.sel + 1);
                            ir.sel += 1;
                        }
                    }
                    KeyCode::Char('K') => {
                        if ir.sel > 0 {
                            ir.items.swap(ir.sel, ir.sel - 1);
                            ir.sel -= 1;
                        }
                    }
                    KeyCode::Char('p') => ir.items[ir.sel].action = RAction::Pick,
                    KeyCode::Char('s') => ir.items[ir.sel].action = RAction::Squash,
                    KeyCode::Char('f') => ir.items[ir.sel].action = RAction::Fixup,
                    KeyCode::Char('d') => ir.items[ir.sel].action = RAction::Drop,
                    KeyCode::Char('r') => {
                        let it = &ir.items[ir.sel];
                        // the whole message: subject + description
                        let full = it.msg.clone().unwrap_or_else(|| {
                            git::ok(&self.data.workdir, &["log", "-1", "--format=%B", &it.id.to_string()]).map(|s| s.trim_end().to_string()).unwrap_or_else(|_| it.summary.clone())
                        });
                        let (subj, body) = match full.split_once('\n') {
                            Some((a, b)) => (a.to_string(), b.trim_start_matches('\n').to_string()),
                            None => (full.clone(), String::new()),
                        };
                        let index = ir.sel;
                        self.popups.push(Popup::IRebase(ir));
                        let f = Form::new("Reword", vec![text("m", "Commit message", &subj, ""), area("d", "Description", &body)], "OK", FormKind::IRebaseReword { index });
                        self.popups.push(Popup::Form(f));
                        return;
                    }
                    _ => {}
                }
                self.popups.push(Popup::IRebase(ir));
            }
            Popup::Form(mut f) => {
                let submit = (k.code == KeyCode::Char('s') && ctrl) || (k.code == KeyCode::Enter && alt);
                if k.code == KeyCode::Esc {
                    // keep a half-written commit message
                    if let FormKind::Commit { amend: false } = f.kind {
                        self.draft_msg = (f.get("s"), f.get("d"));
                    }
                    return;
                }
                if submit {
                    return self.submit_form(f);
                }
                let fi = f.fi;
                let is_area = matches!(f.fields.get(fi).map(|x| &x.kind), Some(FieldKind::Area(_)));
                let used = match f.fields.get_mut(fi).map(|x| &mut x.kind) {
                    Some(FieldKind::Text(t)) => !matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab | KeyCode::Enter) && t.key(&k),
                    Some(FieldKind::Area(t)) => !matches!(k.code, KeyCode::Tab | KeyCode::BackTab) && t.key(&k),
                    Some(FieldKind::Check(b)) => {
                        if k.code == KeyCode::Char(' ') {
                            *b = !*b;
                            true
                        } else {
                            false
                        }
                    }
                    Some(FieldKind::Radio(o, i)) => {
                        let len = o.len().max(1);
                        match k.code {
                            KeyCode::Down | KeyCode::Right | KeyCode::Char(' ') => {
                                *i = (*i + 1) % len;
                                true
                            }
                            KeyCode::Up | KeyCode::Left => {
                                *i = (*i + len - 1) % len;
                                true
                            }
                            _ => false,
                        }
                    }
                    _ => false,
                };
                if !used {
                    match k.code {
                        KeyCode::Tab | KeyCode::Down => f.step(1),
                        KeyCode::BackTab | KeyCode::Up => f.step(-1),
                        KeyCode::Enter if !is_area => return self.submit_form(f),
                        _ => {}
                    }
                }
                self.popups.push(Popup::Form(f));
            }
        }
    }

    pub fn paste(&mut self, s: &str) {
        if let Some(p) = &mut self.palette {
            p.input.insert_str(s);
            p.base = None;
            p.sel = None;
            return;
        }
        match self.popups.last_mut() {
            Some(Popup::Form(f)) => {
                if let Some(FieldKind::Text(t) | FieldKind::Area(t)) = f.fields.get_mut(f.fi).map(|x| &mut x.kind) {
                    t.insert_str(s);
                }
            }
            Some(Popup::Ask(a)) => a.input.insert_str(s),
            // a folder dragged onto the start screen: the open form, with its path
            None if self.start => self.open_form(s.trim()),
            _ => {
                if let Some(sr) = &mut self.search
                    && sr.typing
                {
                    sr.q.push_str(&s.replace('\n', " "));
                }
            }
        }
    }

    // ---------------------------------------------------------------- palette

    pub fn open_palette(&mut self) {
        let mut input = TextInput::new("");
        input.multiline = false;
        self.palette = Some(PaletteState { input, sel: None, base: None, off: 0 });
    }

    pub fn palette_rows(&mut self) -> Vec<Row> {
        let tree = self.cmd_tree();
        let ctx = self.cmd_context();
        let Some(p) = &self.palette else { return vec![] };
        let q = p.base.clone().unwrap_or_else(|| p.input.value());
        palette::candidates(&tree, &q, &ctx, &self.cmd_hist)
    }

    fn palette_run(&mut self, input: &str) -> bool {
        let tree = self.cmd_tree();
        match palette::run(&tree, input) {
            Ok(act) => {
                self.palette = None;
                let t = input.trim().to_string();
                self.cmd_hist.retain(|h| *h != t);
                self.cmd_hist.insert(0, t);
                self.cmd_hist.truncate(8);
                sys::save_command_history(&self.cmd_hist);
                self.exec(act);
                true
            }
            Err(e) => {
                self.toast(e);
                false
            }
        }
    }

    fn palette_accept(&mut self, row: &Row) {
        let Row::Item { fill, dis, more, .. } = row else { return };
        if let Some(d) = dis {
            return self.toast(d.clone());
        }
        if let Some(p) = &mut self.palette {
            p.input.set(fill);
            p.sel = None;
            p.base = None;
            p.off = 0;
        }
        if !more {
            let f = fill.clone();
            self.palette_run(&f);
        }
    }

    pub fn palette_key(&mut self, k: KeyEvent) {
        let rows = self.palette_rows();
        let idx: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].selectable()).collect();
        let tree = self.cmd_tree();
        let Some(p) = &mut self.palette else { return };
        match k.code {
            KeyCode::Esc => self.palette = None,
            KeyCode::Tab | KeyCode::BackTab => {
                if idx.is_empty() {
                    return;
                }
                let d: isize = if k.code == KeyCode::BackTab { -1 } else { 1 };
                if p.base.is_none() {
                    if let Some(fill) = palette::exact(&tree, &p.input.value()) {
                        p.input.set(&fill);
                        return;
                    }
                    if idx.len() == 1 {
                        // complete only — Enter runs it (Tab must never run a command)
                        if let Row::Item { fill, dis: None, .. } = &rows[idx[0]] {
                            p.input.set(fill);
                        }
                        return;
                    }
                    if let Some(c) = palette::complete_common(&tree, &p.input.value()) {
                        p.input.set(&c);
                        return;
                    }
                    p.base = Some(p.input.value());
                    p.sel = Some(if d > 0 { idx[0] } else { idx[idx.len() - 1] });
                } else {
                    let j = p.sel.and_then(|s| idx.iter().position(|&i| i == s)).unwrap_or(0) as isize;
                    p.sel = Some(idx[(j + d).rem_euclid(idx.len() as isize) as usize]);
                }
                if let Some(Row::Item { fill, .. }) = p.sel.and_then(|s| rows.get(s)) {
                    p.input.set(fill);
                }
            }
            KeyCode::Down | KeyCode::Up => {
                if idx.is_empty() {
                    return;
                }
                let d: isize = if k.code == KeyCode::Down { 1 } else { -1 };
                p.sel = Some(match p.sel.and_then(|s| idx.iter().position(|&i| i == s)) {
                    None => {
                        if d > 0 {
                            idx[0]
                        } else {
                            idx[idx.len() - 1]
                        }
                    }
                    Some(j) => idx[(j as isize + d).rem_euclid(idx.len() as isize) as usize],
                });
            }
            KeyCode::Right if p.input.cur == p.input.text.len() => {
                if let Some((_, fill)) = palette::ghost(&tree, &p.input.value()) {
                    p.input.set(&fill);
                    p.base = None;
                    p.sel = None;
                }
            }
            KeyCode::Enter => {
                if let Some(s) = p.sel
                    && let Some(r) = rows.get(s).filter(|r| r.selectable()).cloned()
                {
                    return self.palette_accept(&r);
                }
                let q = p.input.value();
                // nothing typed and nothing highlighted: Enter does nothing
                if q.trim().is_empty() {
                    return;
                }
                if palette::run(&tree, &q).is_ok() {
                    self.palette_run(&q);
                    return;
                }
                // not complete yet: only fill in (never run something the user didn't pick)
                if let Some(fill) = palette::exact(&tree, &q) {
                    p.input.set(&fill);
                    return;
                }
                let first = idx.iter().map(|&i| rows[i].clone()).find(|r| matches!(r, Row::Item { dis: None, .. }));
                match first {
                    Some(Row::Item { fill, .. }) if fill != q => {
                        p.input.set(&fill);
                        p.base = None;
                        p.sel = None;
                    }
                    _ => {
                        self.palette_run(&q);
                    }
                }
            }
            _ => {
                if p.input.key(&k) {
                    p.base = None;
                    p.sel = None;
                    p.off = 0;
                }
            }
        }
    }

    /// Things to do with the selection, shown first in the command bar.
    pub fn cmd_context(&mut self) -> Vec<Row> {
        let mut out = Vec::new();
        let add = |out: &mut Vec<Row>, fill: &str, key: &str, desc: &str| {
            out.push(Row::Item { label: fill.trim().to_string(), fill: fill.to_string(), desc: desc.to_string(), key: key.to_string(), dis: None, more: fill.ends_with(' ') });
        };
        let head = self.head_name();
        if self.view == View::Log
            && matches!(self.focus, Focus::Commits | Focus::Files | Focus::Diff)
            && let Some(id) = self.sel_commit()
        {
            let summary = self.data.commits.get(self.sel).map(|c| c.summary.chars().take(46).collect::<String>()).unwrap_or_default();
            out.push(Row::Header(format!("For the selected commit  {}  {summary}", id.to_hex_with_len(7))));
            add(&mut out, "info", "I", "Details and full message");
            add(&mut out, "reword", "r", "Edit its message");
            add(&mut out, "squash", "s", "Squash into the commit below");
            add(&mut out, "fixup", "F", "Squash, drop its message");
            add(&mut out, "drop", "d", "Remove it from the branch");
            add(&mut out, "split", "E", "Split it into several commits");
            add(&mut out, "cherry-pick", "C", &format!("Copy it onto {head}"));
            add(&mut out, "revert", "R", "Create an undo commit");
            add(&mut out, "reset ", "g", &format!("Move {head} here (soft / mixed / hard)"));
            add(&mut out, "branch new", "b", "Create a branch here");
            add(&mut out, "tag new", "T", "Tag it");
            add(&mut out, "bisect start", "B", "It is broken — find where it started");
        }
        if let Some((n, kind)) = self.sel_ref() {
            out.push(Row::Header(format!("For the selected {}  {n}", match kind {
                RefKind::Local => "branch",
                RefKind::Remote => "remote branch",
                RefKind::Tag => "tag",
            })));
            if self.data.head_branch.as_deref() != Some(n.as_str()) {
                add(&mut out, &format!("checkout {n}"), "Space", "Switch to it");
                add(&mut out, &format!("merge {n}"), "m", &format!("Merge it into {head}"));
                add(&mut out, &format!("rebase {n}"), "r", &format!("Replay {head} on top of it"));
                add(&mut out, &format!("compare {n}"), "=", &format!("What differs from {head}"));
            }
            if let Ok((_, host)) = self.web_url(&Web::Ref(n.clone(), kind)) {
                add(&mut out, &format!("browse {n}"), "x w", &format!("View it on {host}"));
            }
            if kind == RefKind::Local {
                let abbr = self.forge.as_ref().map(|f| f.req()).unwrap_or("Pull Request");
                add(&mut out, &format!("pr {n}"), "o", &format!("Create / open its {abbr}"));
                add(&mut out, &format!("branch rename {n}"), "R", "Rename it");
                if self.data.head_branch.as_deref() != Some(n.as_str()) {
                    add(&mut out, &format!("branch delete {n}"), "d", "Delete it");
                }
            }
        }
        if self.focus == Focus::Refs
            && let Some(SideItem::Remote { name, .. }) = self.side.get(self.side_sel).cloned()
        {
            out.push(Row::Header(format!("For the selected remote  {name}  {}", self.remote_url(&name).unwrap_or_default())));
            add(&mut out, &format!("remote fetch {name}"), "f", "Download its new commits");
            add(&mut out, &format!("remote push {name}"), "P", "Push every local branch to it");
            if self.default_remote().as_deref() != Some(name.as_str()) {
                add(&mut out, &format!("remote default {name}"), "D", "Make it the one P pushes to");
            }
            if let Ok((_, host)) = self.web_url(&Web::Remote(name.clone())) {
                add(&mut out, &format!("remote browse {name}"), "o", &format!("Open it on {host}"));
            }
            add(&mut out, &format!("remote edit {name}"), "R", "Change its name / URL");
            add(&mut out, &format!("remote remove {name}"), "d", "Remove it from this repo");
        }
        if self.view == View::Changes {
            let side = self.last_side;
            if let Some(CItem::File { entry, .. }) = self.cur_item(side)
                && let Some(e) = self.status.entries.get(entry).cloned()
                && !e.conflict
            {
                out.push(Row::Header(format!("For the selected file  {}", e.path)));
                if side == Side::Unstaged {
                    add(&mut out, &format!("stage {}", e.path), "Space", "Stage it");
                    add(&mut out, &format!("discard {}", e.path), "d", "Throw away its changes");
                } else {
                    add(&mut out, &format!("unstage {}", e.path), "Space", "Unstage it");
                }
            }
            out.push(Row::Header("Changes".into()));
            add(&mut out, "commit ", "c", "Type a message, Enter to commit");
            add(&mut out, "stage all", "a", "Stage everything");
            if self.status.staged().next().is_some() {
                add(&mut out, "absorb", "F", "Move each staged fix into the commit that wrote those lines");
            }
            add(&mut out, "stash push ", "s", "Put everything aside");
        }
        out
    }

    /// The command tree of the `:` bar. Keys shown are the same shortcuts as everywhere else.
    pub fn cmd_tree(&self) -> Vec<Cmd> {
        let h = self.sel_commit();
        let need = |c: Cmd| match h {
            Some(_) => c,
            None => c.dis(Some("Select a commit in the graph first".into())),
        };
        let hid = h.unwrap_or_else(|| ObjectId::null(gix::hash::Kind::Sha1));
        let head = self.head_name();
        let others = |tags: bool| {
            let mut k = vec![RefKind::Local, RefKind::Remote];
            if tags {
                k.push(RefKind::Tag);
            }
            self.branch_names(&k).into_iter().filter(|(n, _)| *n != head).collect::<Vec<_>>()
        };
        let locals = self.branch_names(&[RefKind::Local]);
        let unstaged: Vec<(String, String)> = self.status.unstaged().filter(|e| !e.conflict).map(|e| (e.path.clone(), crate::changes::status_label(e.letter(false)).to_string())).collect();
        let staged: Vec<(String, String)> = self.status.staged().map(|e| (e.path.clone(), crate::changes::status_label(e.letter(true)).to_string())).collect();
        let stashes: Vec<(String, String)> = self.stashes.iter().map(|s| (format!("stash@{{{}}}", s.index), s.msg.clone())).collect();
        let stash_idx = |a: &[String]| a.first().map(|v| v.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)).unwrap_or(0);
        let wts: Vec<(String, String)> = self.worktrees.iter().filter(|w| !w.current).map(|w| (w.path.display().to_string(), w.branch.clone().unwrap_or_else(|| "detached".into()))).collect();
        let tags: Vec<(String, String)> = self.branch_names(&[RefKind::Tag]);
        let abbr = self.forge.as_ref().map(|f| f.req()).unwrap_or("Pull Request");
        let host = self.forge.as_ref().map(|f| f.name()).unwrap_or("the web");
        let rems: Vec<(String, String)> = self.remotes.clone();
        // branches with a page on the server (pushed local ones, remote ones) + tags
        let web_refs: Vec<(String, String)> = self.branch_names(&[RefKind::Local, RefKind::Remote, RefKind::Tag]).into_iter().filter(|(n, d)| (d != "branch" && d != "current branch") || self.data.upstreams.contains_key(n)).collect();
        let kinds: HashMap<String, RefKind> = self.data.refs.iter().map(|r| (r.name.clone(), r.kind)).collect();
        let kind_of = move |n: &str| kinds.get(n).copied().unwrap_or(RefKind::Local);
        let bis = self.status.bisecting;
        let mut all_stage = vec![("all".to_string(), "everything".to_string())];
        all_stage.extend(unstaged.clone());
        let mut all_unstage = vec![("all".to_string(), "everything".to_string())];
        all_unstage.extend(staged);
        vec![
            Cmd::act("fetch", "f", "Download new commits from the remote", Act::Fetch),
            Cmd::new("pull", "p", "Fetch + merge from the remote (instant)", |a, _| match a.first().map(String::as_str) {
                Some("--rebase") => Act::Pull { rebase: true },
                Some("options") => Act::PullForm,
                _ => Act::Pull { rebase: false },
            })
            .choice(true, vec![("--rebase".into(), "rebase instead of merge".into()), ("options".into(), "pick options in a dialog".into())]),
            Cmd::new("push", "P", "Upload the current branch (instant)", |a, _| match a.first().map(String::as_str) {
                Some("--force-with-lease") => Act::Push { branch: None, force: true, tags: false },
                Some("--tags") => Act::Push { branch: None, force: false, tags: true },
                Some("options") => Act::PushForm(None),
                Some("to") => Act::PushToForm(None),
                _ => Act::Push { branch: None, force: false, tags: false },
            })
            .choice(
                true,
                vec![
                    ("--force-with-lease".into(), "overwrite the remote, only after a rebase".into()),
                    ("--tags".into(), "also push tags".into()),
                    ("options".into(), "pick branch & options in a dialog".into()),
                    ("to".into(), "pick one or more remotes — once".into()),
                ],
            ),
            Cmd::new("commit", "c", "Commit staged changes — type a message, or Enter for the commit dialog", |_, t| if t.is_empty() { Act::CommitForm(false) } else { Act::QuickCommit(t.into()) })
                .text(true, "<message>  (optional — empty opens the commit dialog)"),
            Cmd::act("amend", "A", "Amend the last commit", Act::CommitForm(true)),
            Cmd::act("absorb", "F", "Move each staged fix into the commit of this branch that wrote those lines", Act::Absorb),
            Cmd::new("stage", "Space", "Stage a file, or everything", |a, _| if a[0] == "all" { Act::StageAll } else { Act::Stage(vec![a[0].clone()]) }).choice(false, all_stage),
            Cmd::new("unstage", "Space", "Unstage a file, or everything", |a, _| if a[0] == "all" { Act::UnstageAll } else { Act::Unstage(vec![a[0].clone()]) }).choice(false, all_unstage),
            Cmd::new("discard", "d", "Throw away unstaged changes of a file", |a, _| confirm("Discard changes?", vec![format!("Unstaged changes in {} will be deleted permanently.", a[0])], "Discard", true, Act::Discard(vec![a[0].clone()])))
                .choice(false, unstaged),
            Cmd::new("checkout", "Space", "Switch to a branch or tag", |a, _| Act::Checkout(a[0].clone())).alias(&["co", "switch"]).choice(false, others(true)),
            Cmd::group(
                "branch",
                "Create / delete / rename branches",
                vec![
                    Cmd::new("new", "b", "Create a branch at the selected commit and switch to it", move |_, _| Act::NewBranchForm(h)),
                    Cmd::new("delete", "d", "Delete a branch", |a, _| Act::DeleteBranch(a[0].clone())).choice(false, locals.clone()),
                    Cmd::new("rename", "R", "Rename a branch", |a, _| Act::RenameBranchForm(a[0].clone())).choice(false, locals.clone()),
                ],
            )
            .alias(&["br"]),
            Cmd::new("merge", "m", format!("Merge a branch into {head}"), |a, _| Act::MergeForm(Some(a[0].clone()))).choice(false, others(false)),
            Cmd::new("rebase", "r", format!("Replay {head} on top of another branch"), |a, _| Act::RebaseOnto(a[0].clone())).choice(false, others(false)),
            need(Cmd::act("info", "I", "Details and full message of the selected commit", Act::CommitInfo(hid)).alias(&["show", "details"])),
            need(Cmd::act("reword", "r", "Edit the selected commit message", Act::Reword(hid))),
            need(Cmd::act("squash", "s", "Squash the selected commit into the one below", Act::Squash(hid, false))),
            need(Cmd::act("fixup", "F", "Like squash, but drop its message", Act::Squash(hid, true))),
            need(Cmd::act("split", "E", "Split the selected commit into several commits", Act::Split(hid))),
            need(Cmd::act("drop", "d", "Remove the selected commit from the branch", confirm("Drop commit?", vec![format!("{} will be removed from the branch (undo brings it back).", hid.to_hex_with_len(7))], "Drop", true, Act::Drop(hid)))),
            need(Cmd::act("cherry-pick", "C", format!("Copy the selected commit onto {head}"), Act::CherryPick(vec![hid])).alias(&["cp", "pick"])),
            need(Cmd::act("revert", "R", "Create a commit that undoes the selected commit", Act::Revert(vec![hid]))),
            need(Cmd::new("reset", "g", format!("Move {head} to the selected commit"), move |a, _| {
                if a[0] == "hard" {
                    confirm("Hard reset?", vec!["Uncommitted changes are wiped and can't be brought back.".into()], "Reset", true, Act::Reset(hid, "hard".into()))
                } else {
                    Act::Reset(hid, a[0].clone())
                }
            })
            .choice(
                false,
                vec![("soft".into(), "keep changes, staged".into()), ("mixed".into(), "keep changes, unstaged".into()), ("hard".into(), "WIPE local changes".into())],
            )),
            Cmd::group(
                "stash",
                "Put changes aside temporarily",
                vec![
                    Cmd::new("push", "s", "Stash all changes", |_, t| Act::StashPush { msg: t.into(), untracked: true, keep_index: false, staged: false }).text(true, "<message>  (optional)"),
                    Cmd::act("pop", "S", "Bring back the latest stash and remove it", Act::StashApply(0, true)).dis(if self.stashes.is_empty() { Some("No stash".into()) } else { None }),
                    Cmd::new("apply", "Space", "Bring back a stash, keep it", move |a, _| Act::StashApply(stash_idx(a), false)).choice(false, stashes.clone()),
                    Cmd::new("drop", "d", "Delete a stash", move |a, _| {
                        let i = stash_idx(a);
                        confirm(format!("Drop stash@{{{i}}}?"), vec!["Deleted permanently.".into()], "Drop", true, Act::StashDrop(i))
                    })
                    .choice(false, stashes.clone()),
                    Cmd::new("rename", "R", "Rename a stash", move |a, _| Act::StashRenameForm(stash_idx(a))).choice(false, stashes.clone()),
                ],
            ),
            Cmd::group(
                "tag",
                "Create / delete tags",
                vec![
                    need(Cmd::act("new", "T", "Tag the selected commit", Act::TagForm(hid))),
                    Cmd::new("delete", "d", "Delete a tag", |a, _| confirm(format!("Delete tag {}?", a[0]), vec!["The local tag will be deleted.".into()], "Delete", true, Act::DeleteTag(a[0].clone()))).choice(false, tags),
                ],
            ),
            Cmd::new("compare", "=", format!("See what differs between {head} and …"), |a, _| Act::CompareWith(a[0].clone())).choice(false, others(true)),
            Cmd::new("pr", "o", format!("Create / open a {abbr} on {host}"), |a, _| Act::OpenPr(a.first().cloned())).alias(&["mr"]).choice(true, locals.clone()),
            Cmd::group(
                "bisect",
                "Find the commit that broke something",
                vec![
                    need(Cmd::act("start", "B", "The selected commit is BROKEN", Act::BisectStart(hid))),
                    Cmd::act("good", "G", "The selected commit works", Act::BisectMark(true)).dis(if bis { None } else { Some("Start a bisect first".into()) }),
                    Cmd::act("bad", "B", "The selected commit is broken", Act::BisectMark(false)).dis(if bis { None } else { Some("Start a bisect first".into()) }),
                    Cmd::act("reset", "", "Exit bisect", Act::BisectReset).dis(if bis { None } else { Some("No bisect running".into()) }),
                ],
            ),
            Cmd::group(
                "worktree",
                "Work on another branch in its own folder",
                vec![
                    Cmd::act("add", "n", "Create a worktree", Act::WorktreeForm),
                    Cmd::new("open", "Enter", "Open a worktree", |a, _| Act::WorktreeOpen(a[0].clone().into())).choice(false, wts.clone()),
                    Cmd::new("remove", "d", "Remove a worktree", |a, _| Act::WorktreeRemove(a[0].clone().into(), false)).choice(false, wts),
                ],
            )
            .alias(&["wt"]),
            Cmd::group(
                "submodule",
                "Manage submodules",
                vec![Cmd::act("update", "u", "Init + update all submodules", Act::SubUpdate(None)), Cmd::act("add", "n", "Add a submodule", Act::SubAddForm)],
            )
            .alias(&["sub"]),
            Cmd::group(
                "remote",
                "Add / edit / remove the remotes (GitHub, GitLab, a fork…)",
                vec![
                    Cmd::act("add", "n", "Add a remote (name + URL)", Act::RemoteAddForm),
                    Cmd::new("edit", "R", "Change a remote's name / URL", |a, _| Act::RemoteEditForm(a[0].clone())).choice(false, rems.clone()),
                    Cmd::new("remove", "d", "Remove a remote from this repo", |a, _| Act::RemoteRemove(a[0].clone())).choice(false, rems.clone()),
                    Cmd::new("fetch", "f", "Fetch one remote", |a, _| Act::RemoteFetch(a[0].clone())).choice(false, rems.clone()),
                    Cmd::new("push", "P", "Push every local branch to a remote (e.g. a new, empty repo)", |a, _| Act::PushAllBranches(a[0].clone())).choice(false, rems.clone()),
                    Cmd::new("default", "D", "Make a remote the one P pushes to", |a, _| Act::SetPushDefault(a[0].clone(), None)).choice(false, rems.clone()),
                    Cmd::new("signout", "S", "Forget the saved password / token of an https:// remote's host", |a, _| Act::SignOut(a[0].clone())).choice(false, rems.clone()),
                    Cmd::new("browse", "o", "Open a remote's page in the browser", |a, _| Act::OpenWeb(Web::Remote(a[0].clone()))).choice(false, rems),
                ],
            ),
            Cmd::new("browse", "x w", format!("View a branch or tag on {host}"), move |a, _| Act::OpenWeb(Web::Ref(a[0].clone(), kind_of(&a[0])))).choice(false, web_refs),
            Cmd::new("search", "/", "Find commits by message / author / SHA", |_, t| Act::Search(t.into())).text(false, "<text>"),
            Cmd::new("grep", "", "Find commits whose code added/removed <text>  (git log -S)", |_, t| Act::Grep(t.into())).text(false, "<code text>  e.g. todo!"),
            Cmd::new("review", "+", "Big diff for reviewing (+ bigger, _ smaller, Esc exit)", |a, _| match a.first().map(String::as_str) {
                Some("off") => Act::Zoom(0),
                Some("big") => Act::Zoom(1),
                _ => Act::Zoom(2),
            })
            .alias(&["zoom"])
            .choice(true, vec![("big".into(), "file list + big diff".into()), ("full".into(), "full screen, all files on one page".into()), ("off".into(), "back to normal".into())]),
            Cmd::act("undo", "z", "Undo the last action", Act::Undo),
            Cmd::act("redo", "Z", "Redo", Act::Redo),
            Cmd::act("reflog", "", "History of actions (what undo can restore)", Act::Reflog),
            Cmd::act("discard-all", "D", "Discard options (unstaged / untracked / everything)", Act::DiscardMenu),
            Cmd::group(
                "view",
                "Switch view",
                vec![Cmd::act("log", "3", "Graph + commit details", Act::ViewLog), Cmd::act("changes", "2", "Stage & commit", Act::ViewChanges)],
            ),
            Cmd::group(
                "diff",
                "Diff display",
                vec![
                    Cmd::act("split", "|", "Side by side", Act::SetSplit(true)),
                    Cmd::act("unified", "|", "One column", Act::SetSplit(false)),
                    Cmd::act("whitespace", "w", "Toggle ignoring whitespace-only changes", Act::ToggleWs),
                    Cmd::act("wrap", "", "Wrap long lines / cut them at the edge", Act::ToggleWrap),
                ],
            ),
            Cmd::act("scope", "a", "All branches / current branch only", Act::ToggleScope),
            Cmd::act("repo", "^R", "Switch to a recent repo", Act::RecentRepos),
            Cmd::act("parent", "", "Back to the repo this submodule belongs to", Act::OpenParent).dis(self.data.superproject.is_none().then(|| "This repo isn't a submodule".to_string())),
            Cmd::new("open", "^R o", "Open a repository on this computer", |_, t| Act::OpenForm(t.to_string())).text(true, "<folder>  (optional — the form opens)"),
            Cmd::new("clone", "^R n", "Clone a repository into a folder, then open it", |_, t| Act::CloneForm(t.to_string())).text(true, "<url>  (optional — the form opens)"),
            Cmd::act("sidebar", "\\", "Show / hide the sidebar", Act::ToggleSidebar),
            Cmd::act("fold", "", "Fold / unfold [3] Commits (Log) or [2] Staged (Changes) to its title row", Act::Fold),
            Cmd::act("layout", "^l", "Reset the layout: show every panel, leave zoom, default folding", Act::ResetLayout),
            Cmd::act("gitlog", "@", "Show / hide the git command log", Act::ToggleCmdLog),
            Cmd::act("help", "?", "All keyboard shortcuts", Act::Help),
            Cmd::act("quit", "q", "Quit vegit", Act::Quit),
        ]
    }

    // ---------------------------------------------------------------- menus (x / right click)

    /// `x` / right click: everything that can be done right here (with the same keys as the
    /// panel), and at the end "More…" — what works from anywhere. Nothing here: "More…" at once.
    pub fn open_menu(&mut self) {
        let n = self.popups.len();
        self.open_menu_inner();
        let added = self.popups.len() > n;
        match self.popups.last_mut() {
            Some(Popup::Menu(m)) if added => {
                m.items.push(SEP);
                m.items.push(item("x", "More: fetch · pull · push · commit · stash · undo · view…", Act::MoreMenu));
            }
            _ => self.more_menu(),
        }
    }

    /// What works from anywhere (the global keys), grouped.
    pub fn more_menu(&mut self) {
        let head = self.head_name();
        let op = self.status.op.is_some();
        let stash0 = !self.stashes.is_empty();
        let undo = self.undo.last().map(|u| format!("Undo: {}", u.label)).unwrap_or_else(|| "Undo".into());
        let pr_branch = self.ctx_branch();
        let abbr = self.forge.as_ref().map(|f| f.req()).unwrap_or("Pull Request");
        let ch = |c: char| Act::Key(KeyCode::Char(c));
        let items = vec![
            item("f", "Fetch all remotes", Act::Fetch),
            item("p", format!("Pull into '{head}'"), Act::Pull { rebase: false }),
            item("P", format!("Push '{head}'"), Act::Push { branch: self.data.head_branch.clone(), force: false, tags: false }),
            match &pr_branch {
                Some(b) => item("o", format!("Create / open the {abbr} of '{b}'"), Act::OpenPr(Some(b.clone()))),
                None => disabled("o", format!("Create / open a {abbr}"), "No branch here"),
            },
            SEP,
            item("b", format!("New branch from '{head}'…"), Act::NewBranchForm(None)),
            item("m", format!("Merge into '{head}'…"), Act::MergeForm(self.ctx_ref())),
            item("r", format!("Rebase '{head}'…"), Act::RebaseForm(self.ctx_ref())),
            if op { item("M", "Continue / skip / abort the merge or rebase…", Act::OpMenu) } else { disabled("M", "Continue / abort a merge or rebase", "Nothing in progress") },
            SEP,
            item("c", "Commit…", Act::CommitForm(false)),
            item("A", "Amend the last commit…", Act::CommitForm(true)),
            item("s", "Stash changes…", Act::StashForm),
            if stash0 { item("S", "Pop the latest stash", Act::StashApply(0, true)) } else { disabled("S", "Pop the latest stash", "No stash") },
            item("D", "Discard options…", Act::DiscardMenu),
            item("z", undo, Act::Undo),
            item("Z", "Redo", Act::Redo),
            SEP,
            item("2", "Changes (stage & commit)", Act::ViewChanges),
            item("3", "Commits (graph)", Act::ViewLog),
            item("/", "Search commits", ch('/')),
            item("+", "Bigger diff (review) — _ smaller", Act::Zoom(self.zoom + 1)),
            item("|", if self.split { "Diff: one column" } else { "Diff: side by side" }, Act::SetSplit(!self.split)),
            item("w", if self.ignore_ws { "Diff: show whitespace changes" } else { "Diff: ignore whitespace changes" }, Act::ToggleWs),
            item("`", if self.ch_tree { "File lists: flat" } else { "File lists: folder tree" }, Act::ToggleChangesTree),
            item("\\", if self.sidebar_visible { "Hide the sidebar" } else { "Show the sidebar" }, Act::ToggleSidebar),
            item("@", if self.show_cmd_log { "Hide the git command log" } else { "Show the git command log" }, Act::ToggleCmdLog),
            item("^l", "Reset layout", Act::ResetLayout),
            SEP,
            item("^r", "Recent repos · open / clone a repository…", Act::RecentRepos),
            item(":", "Command bar — every command by name", Act::Palette),
            item("?", "Every key", Act::Help),
            item("q", "Quit vegit", Act::Quit),
        ];
        self.popups.push(Popup::Menu(Menu::new("Everywhere", items)));
    }

    fn open_menu_inner(&mut self) {
        match self.focus {
            Focus::Refs => self.ref_menu(),
            Focus::Commits => self.commit_menu(),
            Focus::Files | Focus::Diff => self.file_menu(),
            Focus::Unstaged | Focus::Staged => self.changes_menu(),
            Focus::CDiff => self.cdiff_menu(),
        }
    }

    /// "View on GitHub" (or GitLab / Gitea / Bitbucket) — greyed out with the reason when there is
    /// no web page.
    fn web_item(&self, key: &str, w: Web) -> Option<MItem> {
        match self.web_url(&w) {
            Ok((_, host)) => item(key, format!("View on {host}"), Act::OpenWeb(w)),
            Err(why) => disabled(key, "View on remote", &why),
        }
    }

    fn ref_menu(&mut self) {
        let head = self.head_name();
        let Some(item_) = self.side.get(self.side_sel).cloned() else { return };
        let m = match item_ {
            SideItem::Ref { idx, .. } => {
                let r = self.data.refs[idx].clone();
                let n = r.name.clone();
                let is_cur = self.data.head_branch.as_deref() == Some(n.as_str());
                let cur_or = |k: &str, l: String, a: Act| if is_cur { disabled(k, l, "This is the current branch") } else { item(k, l, a) };
                match r.kind {
                    RefKind::Local => {
                        let f = self.forge.clone();
                        let pr_label = match (self.prs.get(&n), &f) {
                            (Some(p), Some(f)) => format!("Open {} {}{} on {}", f.abbr(), f.num(), p.number, f.name()),
                            (_, Some(f)) => format!("Create {} on {}", f.req(), f.name()),
                            _ => "Create Pull Request".into(),
                        };
                        Menu::new(
                            format!("Branch {n}"),
                            vec![
                                item("Enter", "Show it in the graph", Act::Key(KeyCode::Enter)),
                                cur_or("Space", "Checkout".into(), Act::Checkout(n.clone())),
                                SEP,
                                cur_or("m", format!("Merge '{n}' into '{head}'…"), Act::MergeForm(Some(n.clone()))),
                                cur_or("r", format!("Rebase '{head}' onto '{n}'"), Act::RebaseOnto(n.clone())),
                                SEP,
                                item("P", "Push", Act::Push { branch: Some(n.clone()), force: false, tags: false }),
                                if is_cur { item("p", "Pull", Act::Pull { rebase: false }) } else { disabled("p", "Pull", "Check the branch out to pull into it") },
                                item("t", "Push to… (pick one or more remotes, once)", Act::PushToForm(Some(n.clone()))),
                                item("O", "Push with options… (force, tags)", Act::PushForm(Some(n.clone()))),
                                if is_cur { item("L", "Pull with options… (rebase)", Act::PullForm) } else { disabled("L", "Pull with options…", "Check the branch out first") },
                                item("o", pr_label, Act::OpenPr(Some(n.clone()))),
                                self.web_item("w", Web::Ref(n.clone(), RefKind::Local)),
                                SEP,
                                cur_or("=", format!("Compare '{head}' → '{n}'"), Act::CompareWith(n.clone())),
                                SEP,
                                item("b", "New branch from here…", Act::NewBranchForm(Some(r.target))),
                                item("R", "Rename…", Act::RenameBranchForm(n.clone())),
                                if is_cur { disabled("d", "Delete…", "Can't delete the checked-out branch") } else { danger("d", "Delete", Act::DeleteBranch(n.clone())) },
                                SEP,
                                item("y", "Copy branch name", Act::Copy(n.clone())),
                            ],
                        )
                    }
                    RefKind::Remote => Menu::new(
                        format!("Remote {n}"),
                        vec![
                            item("Enter", "Show it in the graph", Act::Key(KeyCode::Enter)),
                            item("Space", "Checkout (create tracking branch)", Act::Checkout(n.clone())),
                            item("b", "New branch from here…", Act::NewBranchForm(Some(r.target))),
                            SEP,
                            item("m", format!("Merge into '{head}'…"), Act::MergeForm(Some(n.clone()))),
                            item("r", format!("Rebase '{head}' onto '{n}'"), Act::RebaseOnto(n.clone())),
                            item("=", format!("Compare '{head}' → '{n}'"), Act::CompareWith(n.clone())),
                            self.web_item("w", Web::Ref(n.clone(), RefKind::Remote)),
                            SEP,
                            danger("d", "Delete remote branch…", confirm("Delete remote branch?", vec![remote_delete_cmd(&n), "This affects everyone using the remote.".into()], "Delete", true, Act::DeleteRemoteBranch(n.clone()))),
                            item("y", "Copy name", Act::Copy(n.clone())),
                        ],
                    ),
                    RefKind::Tag => Menu::new(
                        format!("Tag {n}"),
                        vec![
                            item("Enter", "Show it in the graph", Act::Key(KeyCode::Enter)),
                            item("Space", "Checkout tag (detached)", Act::Checkout(n.clone())),
                            item("b", "New branch from here…", Act::NewBranchForm(Some(r.target))),
                            SEP,
                            item("m", format!("Merge into '{head}'…"), Act::MergeForm(Some(n.clone()))),
                            item("r", format!("Rebase '{head}' onto '{n}'"), Act::RebaseOnto(n.clone())),
                            item("=", format!("Compare '{head}' → '{n}'"), Act::CompareWith(n.clone())),
                            item("P", "Push tag to origin", Act::PushTag(n.clone())),
                            self.web_item("w", Web::Ref(n.clone(), RefKind::Tag)),
                            danger("d", "Delete tag…", confirm(format!("Delete tag {n}?"), vec!["The local tag will be deleted.".into()], "Delete", true, Act::DeleteTag(n.clone()))),
                            danger("D", "Delete tag on origin…", confirm(format!("Delete tag {n} on origin?"), vec![format!("git push origin --delete refs/tags/{n}"), "This affects everyone using the remote.".into()], "Delete", true, Act::DeleteRemoteTag(n.clone()))),
                            item("y", "Copy name", Act::Copy(n.clone())),
                        ],
                    ),
                }
            }
            SideItem::Stash(i) => Menu::new(
                format!("stash@{{{i}}}"),
                vec![
                    item("Space", "Apply", Act::StashApply(i, false)),
                    item("g", "Pop (apply + drop)", Act::StashApply(i, true)),
                    item("Enter", "View contents", Act::StashView(i)),
                    item("R", "Rename…", Act::StashRenameForm(i)),
                    danger("d", "Drop…", confirm(format!("Drop stash@{{{i}}}?"), vec![self.stashes.get(i).map(|s| s.msg.clone()).unwrap_or_default(), "Deleted permanently.".into()], "Drop", true, Act::StashDrop(i))),
                ],
            ),
            SideItem::Worktree(i) => {
                let Some(w) = self.worktrees.get(i).cloned() else { return };
                Menu::new(
                    format!("Worktree {}", w.path.display()),
                    vec![
                        if w.current { disabled("Enter", "Open this worktree", "You are in it") } else { item("Enter", "Open this worktree", Act::WorktreeOpen(w.path.clone())) },
                        item("n", "New worktree…", Act::WorktreeForm),
                        item("y", "Copy path", Act::Copy(w.path.display().to_string())),
                        SEP,
                        if w.main || w.current {
                            disabled("d", "Remove worktree…", "Can't remove the main / current worktree")
                        } else {
                            danger("d", "Remove worktree…", confirm("Remove worktree?", vec![w.path.display().to_string()], "Remove", true, Act::WorktreeRemove(w.path.clone(), false)))
                        },
                    ],
                )
            }
            SideItem::Submodule(i) => {
                let Some(s) = self.submodules.get(i).cloned() else { return };
                Menu::new(
                    format!("Submodule {}", s.path),
                    vec![
                        item("o", "Open it in vegit", Act::SubOpen(s.path.clone())),
                        item("u", if s.state == '-' { "Init + download (git submodule update --init)" } else { "Update to the recorded commit" }, Act::SubUpdate(Some(s.path.clone()))),
                        item("y", "Copy path", Act::Copy(s.path.clone())),
                        item("n", "Add a submodule…", Act::SubAddForm),
                        SEP,
                        danger("d", "Remove submodule…", confirm("Remove submodule?", vec![s.path.clone(), "git rm + remove from .gitmodules".into()], "Remove", true, Act::SubRemove(s.path.clone()))),
                    ],
                )
            }
            SideItem::Remote { name, .. } => {
                let url = self.remote_url(&name);
                Menu::new(
                    format!("Remote {name}"),
                    vec![
                        item("Enter", "Open / close its branches", Act::Key(KeyCode::Enter)),
                        item("h", if self.hidden_remotes().contains(&name) { "Show in graph" } else { "Hide from graph" }, Act::ToggleRemoteGraph(name.clone())),
                        item("f", format!("Fetch {name}"), Act::RemoteFetch(name.clone())),
                        if self.default_remote().as_deref() == Some(name.as_str()) {
                            disabled("D", "Make default for push (P)", "It already is")
                        } else {
                            item("D", "Make default for push (P)", Act::SetPushDefault(name.clone(), None))
                        },
                        item("P", "Push every local branch here (e.g. a new, empty repo)", Act::PushAllBranches(name.clone())),
                        self.web_item("o", Web::Remote(name.clone())),
                        match url {
                            Some(u) => item("y", "Copy URL", Act::Copy(u)),
                            None => disabled("y", "Copy URL", "Not a configured remote"),
                        },
                        SEP,
                        item("R", "Edit name / URL…", Act::RemoteEditForm(name.clone())),
                        match self.remote_url(&name).filter(|u| crate::auth::https_host(u).is_some()) {
                            Some(u) => item("S", format!("Sign out of {} (forget the saved password / token)", crate::auth::https_host(&u).unwrap_or_default()), Act::SignOut(name.clone())),
                            None => disabled("S", "Sign out (forget the saved password / token)", "Only for https:// remotes"),
                        },
                        item("n", "Add remote…", Act::RemoteAddForm),
                        danger("d", "Remove remote…", Act::RemoteRemove(name.clone())),
                    ],
                )
            }
            SideItem::Header { key, title, .. } => {
                let mut items = vec![item("Enter", "Open / close", Act::Key(KeyCode::Enter))];
                match key.as_str() {
                    "sec:branches" => items.push(item("b", format!("New branch from '{head}'…"), Act::NewBranchForm(None))),
                    "sec:remotes" => {
                        items.push(item("n", "Add remote…", Act::RemoteAddForm));
                        items.push(item("f", "Fetch all (git fetch --all --prune)", Act::Fetch));
                    }
                    "sec:stashes" => items.push(item("s", "Stash changes…", Act::StashForm)),
                    "sec:worktrees" => items.push(item("n", "New worktree…", Act::WorktreeForm)),
                    "sec:subs" => {
                        items.push(item("n", "Add submodule…", Act::SubAddForm));
                        items.push(item("u", "Update all (git submodule update --init --recursive)", Act::SubUpdate(None)));
                    }
                    _ => {}
                }
                Menu::new(title, items)
            }
            SideItem::Folder { label, .. } => Menu::new(label, vec![item("Enter", "Open / close the folder", Act::Key(KeyCode::Enter)), item("-", "Close the group it is in", Act::Key(KeyCode::Char('-')))]),
            SideItem::Changes => Menu::new("Local Changes", vec![item("Enter", "Show the changes (stage & commit)", Act::ViewChanges)]),
            SideItem::AllCommits => Menu::new(if self.scope_all { "All Commits" } else { "Current Branch" }, vec![item("Enter", "Show the graph", Act::ViewLog), item("a", if self.scope_all { "Only the current branch" } else { "All branches" }, Act::ToggleScope)]),
            SideItem::Parent => Menu::new("Parent repo", vec![item("Enter", "Back to the repo this submodule belongs to", Act::OpenParent)]),
            _ => return,
        };
        self.popups.push(Popup::Menu(m));
    }

    fn commit_menu(&mut self) {
        let Some(c) = self.data.commits.get(self.sel).cloned() else { return };
        let head = self.head_name();
        let h = c.id;
        if let Some(a) = self.range_log {
            let ids = self.range_ids(a);
            let n = ids.len();
            let shas: Vec<String> = ids.iter().map(|i| i.to_hex_with_len(7).to_string()).collect();
            self.popups.push(Popup::Menu(Menu::new(
                format!("{n} commits selected"),
                vec![
                    item("C", format!("Cherry-pick {n} commits into '{head}'"), Act::CherryPick(ids.clone())),
                    item("R", format!("Revert {n} commits"), Act::Revert(ids)),
                    item("y", "Copy SHAs", Act::Copy(shas.join(" "))),
                    SEP,
                    item("c", "Clear selection", Act::RangeLog),
                ],
            )));
            return;
        }
        if self.status.bisecting {
            self.popups.push(Popup::Menu(Menu::new(
                "Bisect",
                vec![item("G", "The selected commit WORKS (good)", Act::BisectMark(true)), item("B", "The selected commit is BROKEN (bad)", Act::BisectMark(false)), SEP, danger("e", "Exit bisect (git bisect reset)", Act::BisectReset)],
            )));
            return;
        }
        let is_head = Some(h) == self.data.head_id;
        let hs = |k: &str, l: &str, a: Act| if is_head { disabled(k, l, "This is HEAD") } else { item(k, l, a) };
        let short = c.short.clone();
        let host = self.forge.as_ref().map(|f| f.name()).unwrap_or("the web").to_string();
        // history rewriting only works for commits of the checked-out branch
        let why = if self.data.head_branch.is_none() {
            Some("HEAD is detached")
        } else if self.status.op.is_some() {
            Some("A merge / rebase is in progress")
        } else if !git::run(&self.data.workdir, &["merge-base", "--is-ancestor", &h.to_string(), "HEAD"]).ok {
            Some("Not on the current branch")
        } else {
            None
        };
        let rw = |k: &str, l: &str, a: Act| match why {
            Some(w) => disabled(k, l, w),
            None => item(k, l, a),
        };
        // Space checks out the commit's branch when it has one (like Fork), the commit itself otherwise
        let detach_only = "Checkout the commit only (detached HEAD)";
        let space = match self.checkout_targets(h).as_slice() {
            [] if is_head => disabled("Space", "Checkout commit (detached HEAD)", "This commit is checked out"),
            [] => item("Space", "Checkout commit (detached HEAD)", detach_confirm(h, &short)),
            [one] => item("Space", self.checkout_label(one), Act::Checkout(one.clone())),
            _ => item("Space", "Checkout a branch here…", Act::Key(KeyCode::Char(' '))),
        };
        // u: the commit itself, on every row (Space takes its branch when it has one)
        let detach = if is_head { disabled("u", detach_only, "This commit is checked out") } else { item("u", detach_only, detach_confirm(h, &short)) };
        let mut menu = Menu::new(
            format!("{short} · {}", c.summary.chars().take(40).collect::<String>()),
            vec![
                item("Enter", "Show its files", Act::Key(KeyCode::Enter)),
                space,
                item("b", "New branch here…", Act::NewBranchForm(Some(h))),
                item("T", "New tag here…", Act::TagForm(h)),
                SEP,
                rw("r", "Edit message (reword)…", Act::Reword(h)),
                rw("s", "Squash into commit below", Act::Squash(h, false)),
                rw("F", "Fixup into commit below (drop message)", Act::Squash(h, true)),
                rw("J", "Move commit down", Act::MoveCommit(h, 1)),
                rw("K", "Move commit up", Act::MoveCommit(h, -1)),
                rw("A", "Amend staged changes into this commit", Act::AmendInto(h)),
                rw("E", "Split commit into several…", Act::Split(h)),
                if why.is_some() { rw("d", "Drop commit…", Act::None) } else { danger("d", "Drop commit…", confirm("Drop commit?", vec![format!("{short} {} will be removed from the branch (undo brings it back).", c.summary)], "Drop", true, Act::Drop(h))) },
                SEP,
                hs("m", &format!("Merge into '{head}'…"), Act::MergeForm(self.ctx_ref())),
                hs("i", "Interactive rebase from here…", Act::IRebase(h)),
                hs("C", &format!("Cherry-pick into '{head}'"), Act::CherryPick(vec![h])),
                item("R", "Revert commit", Act::Revert(vec![h])),
                SEP,
                item("=", if self.compare_a.is_some() { "Exit compare".to_string() } else { "Compare: use this commit as A".to_string() }, Act::ToggleCompare),
                item("v", "Select multiple commits (start here)", Act::RangeLog),
                item("B", "Bisect: start, this commit is BROKEN", Act::BisectStart(h)),
                SEP,
                if is_head { disabled("g", format!("Reset '{head}' to here…"), "This is HEAD") } else { danger("g", format!("Reset '{head}' to here…"), Act::ResetForm(h)) },
                SEP,
                item("I", "Commit info — details and full message", Act::CommitInfo(h)),
                item("y", "Copy SHA", Act::Copy(h.to_string())),
                item("w", format!("View the commit on {host}"), Act::OpenCommitWeb(h)),
                SEP,
                item("/", "Search commits (message, author, SHA · Tab: code)", Act::Key(KeyCode::Char('/'))),
                if self.filtering() { item("n", "Next match", Act::Key(KeyCode::Char('n'))) } else { disabled("n", "Next match", "No search") },
                if self.filtering() { item("N", "Previous match", Act::Key(KeyCode::Char('N'))) } else { disabled("N", "Previous match", "No search") },
                item("a", if self.scope_all { "Only the current branch" } else { "All branches" }, Act::ToggleScope),
            ],
        );
        // right under the Space item
        menu.items.insert(2, detach);
        self.popups.push(Popup::Menu(menu));
    }

    /// Branches Space switches to from a commit row: its local branches, then its remote ones
    /// (`checkout` makes a tracking branch for those, or uses the local branch of that name).
    /// The current branch, and a remote whose local name is already listed, are left out.
    pub fn checkout_targets(&self, id: ObjectId) -> Vec<String> {
        let mut taken: Vec<&str> = self.data.head_branch.as_deref().into_iter().collect();
        let mut targets = Vec::new();
        for kind in [RefKind::Local, RefKind::Remote] {
            for r in self.data.refs_at(&id).filter(|r| r.kind == kind) {
                let local = if kind == RefKind::Local { r.name.as_str() } else { local_name(&r.name) };
                if !taken.contains(&local) {
                    taken.push(local);
                    targets.push(r.name.clone());
                }
            }
        }
        targets
    }

    fn checkout_label(&self, target: &str) -> String {
        let has_local = |n: &str| self.data.refs.iter().any(|r| r.kind == RefKind::Local && r.name == n);
        let local = local_name(target);
        if has_local(target) {
            format!("Checkout branch {target}")
        } else if has_local(local) {
            format!("Checkout branch {local} (your local copy of {target})")
        } else {
            format!("Checkout {target} as new local branch {local}")
        }
    }

    /// Space on a commit row that has several branches: pick one, or the commit itself.
    pub fn checkout_menu(&mut self, id: ObjectId, short: &str, targets: &[String]) {
        let mut items: Vec<Option<MItem>> = targets.iter().enumerate().map(|(i, t)| item(&(i + 1).to_string(), self.checkout_label(t), Act::Checkout(t.clone()))).collect();
        items.push(SEP);
        items.push(item("u", "Checkout the commit only (detached HEAD)", detach_confirm(id, short)));
        self.popups.push(Popup::Menu(Menu::new(format!("Checkout {short}"), items)));
    }

    pub fn range_ids(&self, anchor: usize) -> Vec<ObjectId> {
        let (a, b) = (anchor.min(self.sel), anchor.max(self.sel));
        (a..=b).filter_map(|i| self.data.commits.get(i).map(|c| c.id)).collect()
    }

    fn file_menu(&mut self) {
        let path = if let Some(t) = &self.tree {
            t.ft.file_at(t.sel).cloned()
        } else {
            match self.selected_diff().as_deref() {
                Some(Ok(f)) => f.get(self.file_sel).map(|f| f.path.clone()),
                _ => None,
            }
        };
        let Some(p) = path else { return };
        let rev = self.sel_commit();
        let restore = match rev {
            Some(id) if self.compare_a.is_none() => item(
                "u",
                "Restore file to this commit's version",
                confirm("Restore file?", vec![format!("{p} in your working tree will be replaced by the version in {}.", id.to_hex_with_len(7))], "Restore", true, Act::RestoreFile(p.clone(), id)),
            ),
            _ => disabled("u", "Restore file to this commit's version", "Select a single commit"),
        };
        let k = |c: char| Act::Key(KeyCode::Char(c));
        let in_files = self.focus == Focus::Files;
        let info = match self.detail_commit().map(|c| c.id) {
            Some(id) if self.tree.is_none() => item("I", "Commit info — details and full message", Act::CommitInfo(id)),
            _ => disabled("I", "Commit info", "Select a single commit"),
        };
        self.popups.push(Popup::Menu(Menu::new(
            p.clone(),
            vec![
                item("Enter", if in_files { "Show the diff (a folder: open / close)" } else { "Zoom in: bigger diff → full screen → edit the file" }, Act::Key(KeyCode::Enter)),
                item("]", "Next file", k(']')),
                item("[", "Previous file", k('[')),
                item("}", "Older commit", k('}')),
                item("{", "Newer commit", k('{')),
                item("+", "Review: bigger diff (_ smaller, Esc back)", Act::Zoom(self.zoom + 1)),
                SEP,
                item("B", "Blame", Act::Blame),
                item("H", "File history (filter commits)", Act::History),
                restore,
                item("t", if self.tree.is_some() { "Back to changed files" } else { "Browse repo file tree at this commit" }, Act::FileTree),
                SEP,
                item("|", if self.split { "Diff: one column" } else { "Diff: side by side" }, Act::SetSplit(!self.split)),
                item("w", if self.ignore_ws { "Diff: show whitespace changes" } else { "Diff: ignore whitespace changes" }, Act::ToggleWs),
                item("`", if self.ch_tree { "Files: flat list" } else { "Files: folder tree" }, Act::ToggleChangesTree),
                SEP,
                item("e", format!("Open in {}", crate::sys::editor().name), Act::OpenEditor(p.clone(), 1)),
                item("y", "Copy path", Act::Copy(p)),
                info,
            ],
        )));
    }

    fn changes_menu(&mut self) {
        let side = self.last_side;
        let un = side == Side::Unstaged;
        if matches!(&self.range_f, Some((s, _)) if *s == side) {
            let paths = self.range_paths(side);
            let n = paths.len();
            self.popups.push(Popup::Menu(Menu::new(
                format!("{n} files selected"),
                vec![
                    item("Space", format!("{} all selected", if un { "Stage" } else { "Unstage" }), if un { Act::Stage(paths.clone()) } else { Act::Unstage(paths.clone()) }),
                    item("s", "Stash selected files", Act::StashFiles(paths.clone())),
                    if un { danger("d", "Discard selected…", confirm("Discard changes?", vec![format!("Unstaged changes in {n} files will be deleted permanently.")], "Discard", true, Act::Discard(paths))) } else { SEP },
                    SEP,
                    item("c", "Clear selection", Act::ChangesRange),
                ],
            )));
            return;
        }
        let Some(it) = self.cur_item(side) else { return };
        let paths = it.paths(&self.status);
        let absorb = if self.status.staged().next().is_some() {
            item("F", "Absorb staged fixes into the commits that wrote those lines", Act::Absorb)
        } else {
            disabled("F", "Absorb staged fixes into the commits that wrote those lines", "Nothing staged")
        };
        let k = |c: char| Act::Key(KeyCode::Char(c));
        // the same in every list menu: the whole side, several files, next / previous, commit
        let common = |v: &mut Vec<Option<MItem>>| {
            v.push(item("a", if un { "Stage everything" } else { "Unstage everything" }, k('a')));
            v.push(item("v", "Select several files (↑↓ to extend)", k('v')));
            v.push(item("]", "Next file", k(']')));
            v.push(item("[", "Previous file", k('[')));
            v.push(SEP);
            v.push(item("c", "Commit…", Act::CommitForm(false)));
        };
        let m = match it {
            CItem::Dir { path, closed, files, .. } => {
                let (st, _) = crate::changes::dir_status(&self.status, &path, &files, side);
                let mut items = vec![
                    item("Space", format!("{} whole folder ({} file{})", if un { "Stage" } else { "Unstage" }, files.len(), if files.len() == 1 { "" } else { "s" }), if un { Act::Stage(paths.clone()) } else { Act::Unstage(paths.clone()) }),
                    item("Enter", if closed { "Open the folder" } else { "Close the folder" }, Act::Key(KeyCode::Enter)),
                ];
                if un {
                    items.push(danger("d", "Discard whole folder…", confirm("Discard folder?", vec![format!("All unstaged changes in {path}/ ({} files) will be deleted permanently.", files.len())], "Discard", true, Act::Discard(paths.clone()))));
                }
                items.push(item("s", "Stash this folder only", Act::StashFiles(paths.clone())));
                items.push(absorb.clone());
                items.push(if st == '?' { item("i", "Add folder to .gitignore", Act::Ignore(format!("{path}/"))) } else { disabled("i", "Add folder to .gitignore", "Only for untracked folders") });
                items.push(SEP);
                items.push(item("`", "Toggle view: tree / flat list", Act::ToggleChangesTree));
                items.push(item("y", "Copy path", Act::Copy(format!("{path}/"))));
                common(&mut items);
                Menu::new(format!("{path}/"), items)
            }
            CItem::File { entry, .. } => {
                let e = self.status.entries[entry].clone();
                if e.conflict {
                    Menu::new(
                        e.path.clone(),
                        vec![
                            item("Enter", "Open the conflict resolver", Act::Key(KeyCode::Enter)),
                            item("o", "Use ours for the whole file", Act::Resolve(e.path.clone(), true)),
                            item("t", "Use theirs for the whole file", Act::Resolve(e.path.clone(), false)),
                            item("Space", "Mark as resolved (git add)", Act::MarkResolved(e.path.clone())),
                            item("e", format!("Open in {}", crate::sys::editor().name), Act::OpenEditor(e.path.clone(), 1)),
                            SEP,
                            item("M", "Continue / abort…", Act::OpMenu),
                        ],
                    )
                } else {
                    let mut items = vec![
                        item("Enter", "Open the diff (stage single lines there)", Act::Key(KeyCode::Enter)),
                        item("Space", if un { "Stage" } else { "Unstage" }, if un { Act::Stage(paths.clone()) } else { Act::Unstage(paths.clone()) }),
                    ];
                    if un {
                        items.push(danger("d", "Discard changes…", confirm("Discard changes?", vec![format!("Unstaged changes in {} will be deleted permanently.", e.path)], "Discard", true, Act::Discard(paths.clone()))));
                    }
                    items.push(item("s", "Stash this file only", Act::StashFiles(paths.clone())));
                    items.push(absorb.clone());
                    items.push(if e.untracked { item("i", "Add to .gitignore", Act::Ignore(e.path.clone())) } else { disabled("i", "Add to .gitignore", "Only for untracked files") });
                    items.push(SEP);
                    items.push(item("`", "Toggle view: tree / flat list", Act::ToggleChangesTree));
                    items.push(item("e", format!("Open in {}", crate::sys::editor().name), Act::OpenEditor(e.path.clone(), 1)));
                    items.push(item("y", "Copy path", Act::Copy(e.path.clone())));
                    common(&mut items);
                    Menu::new(e.path.clone(), items)
                }
            }
        };
        self.popups.push(Popup::Menu(m));
    }

    fn cdiff_menu(&mut self) {
        let k = |c: char| Act::Key(KeyCode::Char(c));
        let Some((side, e)) = self.cdiff_file() else {
            // a folder: stage / unstage it as a whole
            if self.cur_item(self.last_side).is_some() {
                let st = self.last_side.staged();
                let items = vec![item("Space", if st { "Unstage the whole folder" } else { "Stage the whole folder" }, k(' ')), item("Enter", "Zoom in (bigger diff)", Act::Key(KeyCode::Enter))];
                self.popups.push(Popup::Menu(Menu::new("Folder", items)));
            }
            return;
        };
        if e.conflict {
            // the block under the cursor, then the whole file
            let p = e.path.clone();
            let items = vec![
                item("o", "Use ours for this block", k('o')),
                item("t", "Use theirs for this block", k('t')),
                item("b", "Use both — ours first", k('b')),
                item("B", "Use both — theirs first", k('B')),
                item("u", "Undo the choice for this block", k('u')),
                SEP,
                item("Space", "Mark the file resolved (git add)", k(' ')),
                item("O", "Use ours for the whole file", Act::Resolve(p.clone(), true)),
                item("T", "Use theirs for the whole file", Act::Resolve(p.clone(), false)),
                item("e", format!("Open in {}", crate::sys::editor().name), Act::OpenEditor(p, 1)),
                item("Enter", "Zoom in (bigger view)", Act::Key(KeyCode::Enter)),
                SEP,
                if self.status.op.is_some() { item("M", "Continue / skip / abort…", Act::OpMenu) } else { disabled("M", "Continue / abort…", "Nothing in progress") },
            ];
            self.popups.push(Popup::Menu(Menu::new(format!("Conflict · {}", e.path), items)));
            return;
        }
        let st = side.staged();
        let mut items = vec![
            item("Space", if st { "Unstage line / selection" } else { "Stage line / selection" }, Act::StageLines),
            item("a", if st { "Unstage whole hunk" } else { "Stage whole hunk" }, Act::StageHunk),
            item("v", "Start / clear range selection", Act::LineRange),
        ];
        if !st {
            items.push(danger("d", "Discard line / selection…", confirm("Discard lines?", vec!["The selected changed lines will be thrown away.".into(), "This can't be undone.".into()], "Discard", true, Act::DiscardLines)));
        }
        items.push(SEP);
        items.push(item("]", "Next file", k(']')));
        items.push(item("[", "Previous file", k('[')));
        items.push(item("Enter", "Zoom in: bigger diff → full screen → edit the file", Act::Key(KeyCode::Enter)));
        items.push(item("e", format!("Open in {}", crate::sys::editor().name), Act::OpenEditor(e.path.clone(), self.cdiff_line())));
        self.popups.push(Popup::Menu(Menu::new("Diff", items)));
    }

    fn discard_menu(&mut self) {
        if self.status.entries.is_empty() {
            return self.toast("Nothing to discard");
        }
        self.popups.push(Popup::Menu(Menu::new(
            "Discard options",
            vec![
                danger("u", "Discard all unstaged changes (keep staged, keep new files)", confirm("Discard unstaged changes?", vec!["All unstaged changes to tracked files are lost.".into()], "Discard", true, Act::DiscardAllUnstaged)),
                danger("n", "Delete all untracked files", confirm("Delete untracked files?", vec!["New files that were never added are deleted (git clean -fd).".into()], "Delete", true, Act::DiscardUntracked)),
                danger("a", "Discard everything (git reset --hard + clean)", confirm("Discard EVERYTHING?", vec!["Staged, unstaged and new files are all lost.".into(), "Your commits are not touched.".into()], "Discard all", true, Act::DiscardEverything)),
            ],
        )));
    }

    fn op_menu(&mut self) {
        let Some(op) = self.status.op.clone() else { return self.toast("No merge / rebase in progress") };
        use crate::status::OpKind;
        let unres = self.status.conflicts() > 0;
        let cont = |l: &str| if unres { disabled("c", l, "Resolve the conflicted files first") } else { item("c", l, Act::OpContinue) };
        if let Some(s) = self.splitting
            && op.kind == OpKind::Rebase
        {
            let short = s.to_hex_with_len(7).to_string();
            let left = self.status.entries.iter().filter(|e| !e.untracked).count();
            let fin = if left > 0 { format!("Finish: commit what is left ({left} file(s)) with the original message, then continue") } else { "Finish: replay the newer commits on top".to_string() };
            let m = Menu::new(
                format!("Splitting {short}"),
                vec![
                    cont(&fin),
                    SEP,
                    danger("a", "Abort — the commit goes back as it was", confirm("Abort split?", vec![format!("{short} and everything after it go back to how they were.")], "Abort", true, Act::OpAbort)),
                ],
            );
            return self.popups.push(Popup::Menu(m));
        }
        let m = match op.kind {
            OpKind::Rebase => Menu::new(
                "Rebase in progress",
                vec![
                    cont("Continue (git rebase --continue)"),
                    item("s", "Skip this commit (git rebase --skip)", Act::OpSkip),
                    SEP,
                    danger("a", "Abort — go back to before the rebase", confirm("Abort rebase?", vec!["Everything goes back to before the rebase.".into()], "Abort", true, Act::OpAbort)),
                ],
            ),
            OpKind::Merge => Menu::new(
                "Merge in progress",
                vec![cont("Commit the merge (finish)"), SEP, danger("a", "Abort merge", confirm("Abort merge?", vec!["Go back to the state before the merge.".into()], "Abort", true, Act::OpAbort))],
            ),
            OpKind::SquashMerge => Menu::new(
                "Squash merge in progress",
                vec![cont("Commit the squashed changes"), SEP, danger("a", "Abort squash merge", confirm("Abort squash merge?", vec!["The merged changes are removed again (git reset --merge).".into()], "Abort", true, Act::OpAbort))],
            ),
            OpKind::CherryPick | OpKind::Revert => {
                let w = if op.kind == OpKind::CherryPick { "Cherry-pick" } else { "Revert" };
                Menu::new(
                    format!("{w} in progress"),
                    vec![cont("Continue"), item("s", "Skip this commit", Act::OpSkip), SEP, danger("a", format!("Abort {w}"), confirm(format!("Abort {w}?"), vec![], "Abort", true, Act::OpAbort))],
                )
            }
        };
        self.popups.push(Popup::Menu(m));
    }

    fn recent_menu(&mut self) {
        let cur = self.data.workdir.clone();
        let repos: Vec<_> = sys::recent_repos().into_iter().filter(|p| *p != cur).take(12).collect();
        let keys = "123456789abc";
        // name first: long paths would hide it
        let mut items = vec![item("o", "Open a repository on this computer…", Act::OpenForm(String::new())), item("n", "Clone a repository…", Act::CloneForm(String::new())), SEP];
        items.extend(repos.iter().enumerate().map(|(i, p)| {
            let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            item(&keys[i..i + 1], format!("{name:<20}  {}", crate::ui::home_path(p)), Act::OpenRepo(p.clone()))
        }));
        if repos.is_empty() {
            items.push(disabled("", "No other recent repos yet", "o opens one by its folder"));
        }
        self.popups.push(Popup::Menu(Menu::new("Recent repos", items)));
    }

    /// A window with everything about one commit: who, when, parents, refs, size, full message.
    fn commit_info(&mut self, id: ObjectId) {
        let hex = id.to_string();
        let fmt = "%H%x00%an%x00%ae%x00%ad%x00%cn%x00%ce%x00%cd%x00%P%x00%D%x00%s%x00%b";
        let Ok(out) = git::ok(&self.data.workdir, &["show", "-s", "--no-show-signature", "--date=format:%Y-%m-%d %H:%M %z", &format!("--format={fmt}"), &hex]) else {
            self.toast("Couldn't read the commit");
            return;
        };
        let f: Vec<&str> = out.splitn(11, '\0').collect();
        if f.len() < 11 {
            self.toast("Couldn't read the commit");
            return;
        }
        let parents: Vec<&str> = f[7].split_whitespace().collect();
        // size against the first parent, like the diff shown
        let stat = match parents.first() {
            Some(p) => git::ok(&self.data.workdir, &["diff", "--shortstat", p, &hex]),
            None => git::ok(&self.data.workdir, &["show", "--shortstat", "--format=", &hex]),
        }
        .unwrap_or_default();
        const W: usize = 96;
        let mut lines: Vec<Vec<(String, Tone)>> = Vec::new();
        for l in crate::ui::wrap(f[9], W) {
            lines.push(vec![(l, Tone::Title)]);
        }
        lines.push(vec![]);
        let row = |k: &str, v: String, t: Tone| vec![(format!("{k:<10}"), Tone::Dim), (v, t)];
        lines.push(row("Commit", f[0].to_string(), Tone::Warn));
        lines.push(row("Author", format!("{} <{}>", f[1], f[2]), Tone::Normal));
        lines.push(row("Date", f[3].to_string(), Tone::Normal));
        if (f[4], f[5]) != (f[1], f[2]) || f[6] != f[3] {
            lines.push(row("Committer", format!("{} <{}> · {}", f[4], f[5], f[6]), Tone::Dim));
        }
        if !parents.is_empty() {
            let ps: Vec<String> = parents.iter().map(|p| p.chars().take(10).collect()).collect();
            lines.push(row(if ps.len() > 1 { "Parents" } else { "Parent" }, ps.join("  "), Tone::Warn));
        }
        if !f[8].trim().is_empty() {
            lines.push(row("Refs", f[8].trim().to_string(), Tone::Good));
        }
        if !stat.trim().is_empty() {
            lines.push(row("Changes", stat.trim().to_string(), Tone::Normal));
        }
        let body = f[10].trim_end();
        if !body.trim().is_empty() {
            lines.push(vec![]);
            for l in body.lines() {
                if l.trim().is_empty() {
                    lines.push(vec![]);
                    continue;
                }
                // keep the indent of list items when a long line wraps
                let ind = l.len() - l.trim_start_matches([' ', '-', '*', '•']).len();
                for (k, part) in crate::ui::wrap(l, W.saturating_sub(if ind > 0 { ind } else { 0 })).into_iter().enumerate() {
                    let pad = if k > 0 { " ".repeat(ind) } else { String::new() };
                    lines.push(vec![(format!("{pad}{part}"), Tone::Normal)]);
                }
            }
        }
        let title = format!("Commit {}", &hex[..7]);
        self.popups.push(Popup::Info(Info { title, lines, off: 0, width: W as u16 + 4 }));
    }

    fn reflog_info(&mut self) {
        let s = git::ok(&self.data.workdir, &["reflog", "-n", "60", "--format=%h%x00%gd%x00%cr%x00%gs"]).unwrap_or_default();
        let mut lines: Vec<Vec<(String, Tone)>> = Vec::new();
        if !self.undo.is_empty() {
            lines.push(vec![("Undo in this session (z):".into(), Tone::Title)]);
            for u in self.undo.iter().rev() {
                lines.push(vec![("  • ".into(), Tone::Dim), (u.label.clone(), Tone::Normal)]);
            }
            lines.push(vec![]);
        }
        lines.push(vec![("git reflog (where HEAD has been):".into(), Tone::Title)]);
        for l in s.lines() {
            let f: Vec<&str> = l.split('\0').collect();
            if f.len() == 4 {
                lines.push(vec![(format!("{} ", f[0]), Tone::Warn), (format!("{:<10} ", f[1]), Tone::Dim), (format!("{:<16} ", f[2]), Tone::Dim), (f[3].to_string(), Tone::Normal)]);
            }
        }
        self.popups.push(Popup::Info(Info { title: "Reflog — action history".into(), lines, off: 0, width: 100 }));
    }
}

/// The command a remote-branch delete really runs.
pub fn remote_delete_cmd(n: &str) -> String {
    match n.split_once('/') {
        Some((r, b)) => format!("git push {r} --delete {b}"),
        None => format!("git push --delete {n}"),
    }
}

/// `origin/feature/x` → `feature/x` (the same rule as `checkout`).
fn local_name(remote: &str) -> &str {
    remote.split_once('/').map_or(remote, |(_, b)| b)
}

pub fn detach_confirm(id: ObjectId, short: &str) -> Act {
    confirm(format!("Checkout commit {short}?"), vec!["HEAD will be detached.".into(), "To keep working here, create a branch (b).".into()], "Checkout", false, Act::CheckoutCommit(id, short.to_string()))
}

pub fn help() -> Info {
    let t = |s: &str| vec![(s.to_string(), Tone::Title)];
    let k = |key: &str, d: &str| vec![(format!(" {key:<14}"), Tone::Key), (d.to_string(), Tone::Normal)];
    let sy = |c: &str, tone: Tone, d: &str| vec![("   ".to_string(), Tone::Normal), (c.to_string(), tone), (format!("  {d}"), Tone::Normal)];
    let lines = vec![
        t("GENERAL"),
        k("?", "this screen"),
        k(": or Ctrl+P", "command bar — Tab completes, like your shell"),
        k("1 2 3 4 5", "jump to panel: Refs · Changes · Commits · Files · Diff  (2 again: Unstaged ↔ Staged)"),
        k("Tab ← → h l", "switch panel"),
        k("↑ ↓", "move · PgUp/PgDn ^u ^d: page · Home/End: top/bottom"),
        k("x", "menu (= right click): everything you can do with the selected item, with its keys · x again in it: everything else"),
        k("z / Z", "undo / redo"),
        k("Ctrl+R", "recent repos"),
        k("@", "show / hide the git command log"),
        k("\\", "show / hide the sidebar"),
        k("^l", "reset the layout (bring hidden panels back)"),
        k("-", "sidebar: close the group the row is in"),
        k("| / w", "diff unified-split / ignore whitespace"),
        k("q", "quit"),
        vec![],
        t("REMOTE & BRANCHES"),
        k("f / p / P", "fetch / pull / push — instant (options: x on a branch, or :push / :pull)"),
        k("x → t", "on a branch: push to one or more remotes, once (P pushes to the default remote)"),
        k("x → D", "on a remote: make it the default for push (P)"),
        k("x → S", "on an https:// remote: sign out (git asks how to sign in next time)"),
        k("o", "create / open a Pull Request (GitHub · Gitea · Bitbucket) or Merge Request (GitLab)"),
        k("x w", "view a branch / tag / commit on GitHub · GitLab · Gitea · Bitbucket (:browse)"),
        k("b", "new branch"),
        k("m / r", "merge / rebase"),
        k("M", "merge / rebase in progress: continue / skip / abort"),
        k("s / S", "stash / pop the latest stash"),
        vec![],
        t("REFS (sidebar)"),
        k("Space", "checkout branch · apply stash"),
        k("Enter", "jump to commit · open a group / worktree · view stash"),
        k("=", "compare the current branch → this branch"),
        k("d", "delete branch / tag / stash / worktree · remove remote"),
        k("R", "rename branch / stash · edit remote (name / URL)"),
        k("g", "pop stash"),
        k("n / u", "new worktree · add submodule / update submodule · add remote"),
        k("f / o", "on a remote: fetch it / open its page"),
        k("h", "on a remote: draw / hide its branches in the graph (only the default remote is drawn at first)"),
        vec![],
        t("COMMITS (graph)"),
        k("Enter", "show the commit's files"),
        k("/  n N", "search · next / prev result (Tab: search code content -S)"),
        k("a", "all branches / current branch only"),
        k("r", "edit message (reword)"),
        k("s / F", "squash / fixup into the commit below"),
        k("J / K", "move commit down / up"),
        k("A", "amend staged changes into this commit"),
        k("E", "split the commit: its changes come back in Changes, commit them in parts, then M → finish"),
        k("d", "drop commit"),
        k("v", "multi-select commits → C cherry-pick · R revert"),
        k("=", "compare: pick A, then go to B"),
        k("B / G", "bisect: bad / good"),
        k("Space", "checkout its branch (remote → new local branch), else the commit"),
        k("u", "checkout the commit itself (detached HEAD), even when it has a branch"),
        k("b / T", "new branch / tag at the commit"),
        k("C / R", "cherry-pick / revert"),
        k("i", "interactive rebase from here"),
        k("g", "reset to here"),
        k("I", "commit info: details and full message"),
        k("y", "copy SHA"),
        vec![],
        t("REVIEW (big diff)"),
        k("+ / _", "bigger / smaller: normal → big diff → full screen"),
        k("Enter", "in a diff: zoom in → full screen → open the file in your editor"),
        k("] / [", "next / previous file"),
        k("} / {", "older / newer commit"),
        k("Esc", "exit review"),
        vec![],
        t("FILES / DIFF"),
        k("t", "repo file tree at the commit"),
        k("B / H", "blame / file history"),
        vec![],
        t("CHANGES"),
        k("Space", "stage / unstage file or whole folder"),
        k("v", "multi-select files"),
        k("`", "tree view / flat list"),
        k("Enter", "expand / collapse folder · open the file diff"),
        k("a", "stage / unstage all"),
        k("d / D", "discard / discard options"),
        k("i", "add to .gitignore"),
        k("c / A", "commit / amend"),
        k("F", "absorb: move each staged fix into the commit of this branch that wrote those lines"),
        k("e", "open in your editor (VS Code, Zed, … or $EDITOR)"),
        vec![],
        t("DIFF IN CHANGES"),
        k("Space", "stage / unstage the line (or range)"),
        k("v", "start selecting a range of lines"),
        k("a", "stage / unstage the whole hunk"),
        k("d", "discard line / range"),
        vec![],
        t("CONFLICT"),
        k("o / t", "use Ours / Theirs for the block"),
        k("b / B", "use both (ours first / theirs first)"),
        k("u", "undo the choice"),
        k("Space", "mark the file resolved"),
        k("M", "continue / skip / abort"),
        vec![],
        t("STATUS SYMBOLS (files & folders, leftmost column)"),
        sy("?", Tone::Good, "new, untracked"),
        sy("A", Tone::Good, "new, staged"),
        sy("M", Tone::Warn, "modified"),
        sy("D", Tone::Bad, "deleted (name struck through)"),
        sy("R", Tone::Title, "renamed (← old name)"),
        sy("U", Tone::Bad, "conflicted"),
        sy(" ", Tone::Normal, "(blank) folder still exists, only files inside changed"),
        vec![],
        t("SIDEBAR SYMBOLS"),
        sy("●", Tone::Good, "current branch · on a remote: the one P pushes to (x → D changes it)"),
        sy("↑2", Tone::Good, "2 commits to push"),
        sy("↓1", Tone::Warn, "1 commit to pull"),
        sy("new", Tone::Normal, "branch never pushed — not on the remote yet (↑ = its commits no remote has)"),
        sy("#12✓", Tone::Good, "open Pull Request #12 (GitLab: Merge Request !12) — ✓ CI passed · ✗ failed · … running"),
        sy("⌂", Tone::Key, "branch is open in another worktree"),
        sy("☁", Tone::Dim, "(graph) on the server too: local branch = remote, nothing to push or pull"),
        vec![],
        t("MOUSE"),
        vec![("  click = select · double-click = main action · right click = menu · wheel = scroll".into(), Tone::Dim)],
    ];
    Info { title: concat!("Keyboard shortcuts — vegit ", env!("CARGO_PKG_VERSION")).into(), lines, off: 0, width: 118 }
}
