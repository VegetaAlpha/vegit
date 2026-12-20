//! Application state, the event loop, keys and mouse.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::Result;
use gix::ObjectId;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;

use crate::askpass::{self, Ask};
use crate::changes::{CItem, ConflictView, DiffDone, DiffReq, Side, WorkDiff};
use crate::diff::{self, FileDiff};
use crate::filetree::FileTree;
use crate::forge::{self, Forge};
use crate::git;
use crate::gitcli::{self, BlameLine, StashInfo, Submodule, Worktree};
use crate::graph::{GraphRow, Layouter};
use crate::highlight::Highlighter;
use crate::menus::PaletteState;
use crate::ops::{After, PrInfo, Snap};
use crate::popup::*;
use crate::repo::{self, CommitInfo, LoadMsg, RefKind, RepoData, natural_cmp};
use crate::status::{self, Status};
use crate::sys;
use crate::ui;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Log,
    Changes,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Refs,
    Unstaged,
    Staged,
    Commits,
    Files,
    Diff,
    /// The diff panel of the Changes view (line staging, conflict resolver).
    CDiff,
}

impl Focus {
    pub fn number(self) -> u8 {
        match self {
            Focus::Refs => 1,
            Focus::Unstaged | Focus::Staged => 2,
            Focus::Commits => 3,
            Focus::Files => 4,
            Focus::Diff | Focus::CDiff => 5,
        }
    }
}

#[derive(Clone, Debug)]
pub enum SideItem {
    /// The repository's name on top (Fork style) — Local Changes / All Commits sit under it.
    Repo,
    /// "‹ parent": this repo is a submodule — back to the repo it belongs to.
    Parent,
    /// Thin line between the repository rows and the ref sections (never selected).
    Rule,
    Changes,
    AllCommits,
    Header { key: String, title: &'static str, count: usize, closed: bool },
    /// A remote (`origin`) — its branches are listed under it.
    Remote { key: String, name: String, count: usize, closed: bool },
    Folder { key: String, label: String, depth: u16, closed: bool },
    /// `idx` into `RepoData::refs`; `label` is the last path part shown in the tree.
    Ref { idx: usize, depth: u16, label: String },
    Stash(usize),
    Worktree(usize),
    Submodule(usize),
}

impl SideItem {
    pub fn key(&self) -> String {
        match self {
            SideItem::Repo => "repo".into(),
            SideItem::Parent => "parent".into(),
            SideItem::Rule => "rule".into(),
            SideItem::Changes => "changes".into(),
            SideItem::AllCommits => "all".into(),
            SideItem::Header { key, .. } | SideItem::Folder { key, .. } | SideItem::Remote { key, .. } => key.clone(),
            SideItem::Ref { idx, .. } => format!("ref:{idx}"),
            SideItem::Stash(i) => format!("stash:{i}"),
            SideItem::Worktree(i) => format!("wt:{i}"),
            SideItem::Submodule(i) => format!("sub:{i}"),
        }
    }

    /// Rows that only shape the list (title, line) — skipped by ↑↓ and clicks.
    pub fn is_decor(&self) -> bool {
        matches!(self, SideItem::Repo | SideItem::Rule)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Panel(Focus),
    Side(usize),
    /// A row of the start screen (no repository open).
    Start(usize),
    Commit(usize),
    File(usize),
    CItem(Side, usize),
    /// A pickable line of the Changes diff (index into the picks).
    CLine(usize),
    /// A conflict block.
    Block(usize),
    Tab(View),
    MenuItem(usize),
    PaletteRow(usize),
    /// Inside a popup (clicks there don't close it).
    Popup,
    /// The search box at the bottom of the Commits panel.
    SearchBox,
    /// The small ‹ / › in a panel title: hide / show the sidebar.
    ToggleSidebar,
    /// The × in the git command log's title.
    HideCmdLog,
    /// "↺ Reset layout" in the top bar.
    ResetLayout,
    /// The ▾ / ▸ on the main panel's title: fold / unfold it.
    Fold,
    /// A key in the bottom key bar: clicking it presses that key.
    Key(KeyCode, KeyModifiers),
    /// OK / Yes (true) or Cancel (false) button of a form / confirmation.
    Button(bool),
    /// "… more" under a commit message: open the full-screen review.
    /// the commit header of the Files panel: opens the commit info window
    CommitInfo,
    /// a field of a form (field, radio option)
    FormField(usize, usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GraphKey {
    pub off: usize,
    pub rows: usize,
    pub sel: Option<usize>,
    pub cells_w: u16,
    pub focused: bool,
    pub loaded: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DiffKey {
    Commit(ObjectId, bool),
    Range(ObjectId, ObjectId, bool),
}

pub type DiffRc = Rc<std::result::Result<Vec<FileDiff>, String>>;

/// Rows of the Unstaged / Staged lists, cached by (status generation, open folders, tree mode).
pub type ChCache = ((u64, u64, bool), Rc<Vec<CItem>>, Rc<Vec<CItem>>);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SearchMode {
    /// message / author / SHA
    Text,
    /// code that was added or removed (`git log -S`)
    Content,
}

pub struct Search {
    pub q: String,
    pub typing: bool,
    pub mode: SearchMode,
    pub content_hits: Option<HashSet<ObjectId>>,
    /// Enter pressed at commit `.0`, the quick jump (titles only) went to `.1`: when git's
    /// answer comes back and the user has not moved, jump again from `.0` with every match.
    pub jumped: Option<(usize, usize)>,
}

/// File content at a revision: `Ok(None)` = binary.
pub type FileText = Rc<std::result::Result<Option<Vec<String>>, String>>;

pub struct TreeView {
    pub rev: ObjectId,
    pub ft: FileTree,
    pub sel: usize,
    pub off: usize,
    pub content: Option<(String, FileText)>,
}

pub struct BlameView {
    pub path: String,
    pub rev: String,
    pub lines: Vec<BlameLine>,
    pub off: usize,
}

pub struct App {
    pub data: RepoData,
    pub rows: Vec<GraphRow>,
    layouter: Layouter,
    loader: Option<Receiver<LoadMsg>>,
    load_done: bool,
    ab_done: bool,
    /// How many commits one page of history has (more load as you scroll).
    pub limit: usize,
    pub scope_all: bool,
    /// The remotes the user turned on / off in this repo's graph (see `RepoData::hidden_remotes`).
    pub remote_shown: HashMap<String, bool>,
    want_sel: Option<ObjectId>,

    pub view: View,
    pub focus: Focus,
    pub sidebar_visible: bool,
    /// [3] Commits folded down to its title row (▸), Files / Diff take the height.
    pub commits_folded: bool,
    /// The sidebar view follows its selection (keys / clicks); the mouse wheel turns it off so
    /// the list can scroll away from the selected row.
    pub side_follow: bool,
    /// Set while drawing: the search field fits in the top bar (else the Commits panel shows it).
    pub search_in_header: bool,
    /// [2] Staged folded by hand: (folded, was the staged list empty then). Without it — or once
    /// the list went from empty to not (or back) — Staged folds by itself exactly when empty.
    pub staged_fold: Option<(bool, bool)>,
    pub collapsed: HashSet<String>,
    pub side: Vec<SideItem>,
    pub side_sel: usize,
    pub side_off: usize,

    pub sel: usize,
    pub off: usize,
    /// The commit list scrolls to keep the selection visible (false after mouse-wheel scrolling).
    pub follow: bool,
    moved: bool,
    sel_changed: Instant,
    pub range_log: Option<usize>,
    pub stash_commit: Option<CommitInfo>,
    pub stash_untracked: Option<ObjectId>,

    pub file_sel: usize,
    /// Commit file list as a tree: the cursor row, the rows of the last frame, closed folders.
    pub file_row: usize,
    pub file_rows: Vec<crate::filetree::PRow>,
    pub file_sel_seen: usize,
    pub log_closed: HashSet<String>,
    pub file_off: usize,
    pub diff_off: usize,
    diffs: HashMap<DiffKey, DiffRc>,
    bodies: HashMap<ObjectId, Rc<str>>,
    /// A diff is waiting for the selection to settle.
    pub pending: bool,

    pub picker: Picker,
    pub graph_cache: Option<(GraphKey, Protocol)>,
    /// Where the graph sits in the last frame, drawn or hidden by a popup (`--html` screenshots).
    pub graph_rect: Option<ratatui::layout::Rect>,
    /// No image protocol (Terminal.app, plain xterm…): draw the graph with characters.
    pub text_graph: bool,
    /// Pictures shown in a diff (`imgdiff`): decoded on a thread, then drawn.
    pub imgs: crate::imgdiff::Loader,
    /// Bumped when a picture arrives (the frame changes).
    pub img_ver: u64,
    pub hl: Highlighter,

    pub zoom: u8,
    pub rev_off: usize,
    pub rev_heads: Vec<usize>,
    /// Full-screen review: open at this file.
    pub rev_goto: Option<usize>,
    /// File history: select this file in each commit's list.
    pub want_file: Option<String>,
    pub split: bool,
    /// Long diff lines wrap onto more rows (instead of being cut at the panel edge).
    pub wrap: bool,
    pub ignore_ws: bool,
    pub search: Option<Search>,
    pub compare_a: Option<usize>,
    pub history: Option<(String, HashSet<ObjectId>)>,
    pub tree: Option<TreeView>,
    pub blame: Option<BlameView>,
    pub open_editor: Option<(String, u32)>,

    // ---- Changes view
    pub status: Status,
    pub status_gen: u64,
    pub ch_tree: bool,
    pub ch_closed: HashSet<String>,
    pub ch_ver: u64,
    pub ch_cache: Option<ChCache>,
    pub sel_u: String,
    pub idx_u: usize,
    pub off_u: usize,
    pub sel_s: String,
    pub idx_s: usize,
    pub off_s: usize,
    /// the Unstaged / Staged lists keep the selected row in view (off after a mouse scroll)
    pub ch_follow: bool,
    pub last_side: Side,
    pub range_f: Option<(Side, String)>,
    pub work_diffs: HashMap<(Side, String), WorkDiff>,
    /// the diffs from before the last refresh, shown until the new ones are read
    pub work_diffs_old: HashMap<(Side, String), WorkDiff>,
    /// asked of the diff worker, not answered yet
    pub diff_wanted: HashSet<(Side, String)>,
    pub diff_gen: u64,
    pub diff_ver: u64,
    pub diff_req: Option<Sender<DiffReq>>,
    pub diff_done: Option<Receiver<DiffDone>>,
    pub dcur: usize,
    pub vstart: Option<usize>,
    pub cd_off: usize,
    pub cd_key: String,
    pub conflict: Option<ConflictView>,
    pub draft_msg: (String, String),
    /// Reword messages of a rebase that stopped on a conflict (VEGIT_MSGS for continue).
    pub rebase_msgs: Option<std::path::PathBuf>,
    /// The commit being split: its rebase is stopped on it and its changes are back in Changes
    /// (also in `.git/vegit-split`, so a restarted vegit knows).
    pub splitting: Option<ObjectId>,
    /// GitHub CLI token to answer the password prompt that follows "use your gh sign-in" (host, token).
    pub gh_secret: Option<(String, String)>,
    /// A remote was switched to SSH to sign in: the job that failed meanwhile runs again.
    pub auth_retry: bool,
    /// Esc on a sign-in to this host: its next questions are cancelled until no fetch / pull /
    /// push runs (see `cancel_ask`).
    pub auth_cancelled: Option<String>,
    /// vegit sent the user name for this host: git's password question takes the token
    /// (true: the token page was opened in the browser).
    pub token_next: Option<(String, bool)>,
    /// Arguments of each running background job (to run it again).
    pub job_args: HashMap<u64, Vec<String>>,
    /// When the current busy job started (the spinner turns from it).
    pub busy_since: Option<Instant>,
    /// The sidebar folds as last saved for this repo (written again only when they change).
    pub saved_folds: Option<HashSet<String>>,
    /// No repository open (vegit started outside one): the start screen (clone / recent repos).
    pub start: bool,
    pub start_sel: usize,
    /// The URL being cloned (sign-in offers its SSH address).
    pub cloning: Option<String>,
    /// Picked "clone with the SSH address": the failed clone runs again with it.
    pub clone_url_swap: Option<String>,

    // ---- repo extras
    pub stashes: Vec<StashInfo>,
    pub worktrees: Vec<Worktree>,
    pub submodules: Vec<Submodule>,
    /// (name, fetch URL) of every remote.
    pub remotes: Vec<(String, String)>,
    pub forge: Option<Forge>,
    pub prs: HashMap<String, PrInfo>,
    pub pr_tx: Sender<HashMap<String, PrInfo>>,
    pr_rx: Receiver<HashMap<String, PrInfo>>,

    // ---- popups, commands, jobs
    pub popups: Vec<Popup>,
    pub palette: Option<PaletteState>,
    pub cmd_hist: Vec<String>,
    pub cmd_log: Vec<(i64, String, String, bool)>,
    pub show_cmd_log: bool,
    pub busy: Vec<String>,
    pub spin: usize,
    pub job_tx: Sender<git::JobDone>,
    job_rx: Receiver<git::JobDone>,
    pub job_seq: u64,
    pub job_after: HashMap<u64, After>,
    pub ask_rx: Option<Receiver<Ask>>,
    pub undo: Vec<Snap>,
    pub redo: Vec<Snap>,
    watcher: Option<notify::RecommendedWatcher>,
    /// file-system changes: (when, touches refs)
    fs_rx: Option<Receiver<FsEvent>>,
    fs_dirty: Option<(Instant, bool)>,
    quiet_until: Instant,
    last_status: Instant,
    /// the newest file-system change seen, also one the quiet window dropped
    last_change: Option<Instant>,
    /// when the status / the refs shown were read: a change from before is in them
    status_read: Instant,
    refs_read: Instant,
    counts_rx: Option<Receiver<status::Counts>>,
    /// a status read on a thread: when it started, the paths it is about (see `local_scope`),
    /// and the result
    status_rx: Option<(Instant, Option<HashSet<String>>, Receiver<Status>)>,
    /// the only paths the queued commands (and the watcher meanwhile) changed: after them only
    /// these need new line counts and diffs; `None` when that is not known
    pub local_scope: Option<HashSet<String>>,
    /// stage / unstage / discard / stash commands: run in the background one at a time, in order
    pub local_q: VecDeque<(Vec<String>, String, After)>,
    pub local_running: bool,
    /// read the status again / reload (a stash moved refs) when the queue is done
    pub local_status: bool,
    pub local_reload: bool,
    last_click: (Instant, u16, u16),
    /// mouse text selection: where a left-button drag started (and the panel inside)
    drag: Option<(u16, u16, Rect)>,
    pub text_sel: Option<crate::select::Sel>,
    /// text the last selection picked up, put on the clipboard after the frame
    pub copied: Option<String>,

    pub quit: bool,
    pub msg: Option<(String, Instant)>,
    pub hits: Vec<(Rect, Hit)>,
    pub page: usize,
    /// A search found nothing yet in the loaded pages: jump when loading is done.
    pub jump_pending: bool,
    /// Visible rows of the open info page (to stop scrolling at the end).
    pub info_vis: usize,
}

const SETTLE: Duration = Duration::from_millis(110);

impl App {
    pub fn new(data: RepoData, picker: Picker, loader: Option<Receiver<LoadMsg>>) -> Self {
        let (job_tx, job_rx) = mpsc::channel();
        let (pr_tx, pr_rx) = mpsc::channel();
        let text_graph = picker.protocol_type() == ratatui_image::picker::ProtocolType::Halfblocks;
        let mut app = App {
            data,
            rows: Vec::new(),
            layouter: Layouter::default(),
            loader,
            load_done: false,
            ab_done: false,
            limit: 50_000,
            scope_all: true,
            remote_shown: HashMap::new(),
            want_sel: None,
            view: View::Log,
            focus: Focus::Commits,
            sidebar_visible: true,
            commits_folded: false,
            side_follow: true,
            search_in_header: true,
            staged_fold: None,
            collapsed: HashSet::new(),
            side: Vec::new(),
            side_sel: 0,
            side_off: 0,
            sel: 0,
            off: 0,
            follow: true,
            moved: false,
            sel_changed: Instant::now() - SETTLE,
            range_log: None,
            stash_commit: None,
            stash_untracked: None,
            file_sel: 0,
            file_row: 0,
            file_rows: Vec::new(),
            file_sel_seen: usize::MAX,
            log_closed: HashSet::new(),
            file_off: 0,
            diff_off: 0,
            diffs: HashMap::new(),
            bodies: HashMap::new(),
            pending: false,
            picker,
            graph_cache: None,
            graph_rect: None,
            text_graph,
            imgs: Default::default(),
            img_ver: 0,
            hl: Highlighter::default(),
            zoom: 0,
            rev_off: 0,
            rev_heads: Vec::new(),
            rev_goto: None,
            want_file: None,
            split: false,
            wrap: true,
            ignore_ws: false,
            search: None,
            compare_a: None,
            history: None,
            tree: None,
            blame: None,
            open_editor: None,
            status: Status::default(),
            status_gen: 0,
            ch_tree: true,
            ch_closed: HashSet::new(),
            ch_ver: 0,
            ch_cache: None,
            sel_u: String::new(),
            idx_u: 0,
            off_u: 0,
            sel_s: String::new(),
            idx_s: 0,
            off_s: 0,
            ch_follow: true,
            last_side: Side::Unstaged,
            range_f: None,
            work_diffs: HashMap::new(),
            work_diffs_old: HashMap::new(),
            diff_wanted: HashSet::new(),
            diff_gen: 0,
            diff_ver: 0,
            diff_req: None,
            diff_done: None,
            dcur: 0,
            vstart: None,
            cd_off: 0,
            cd_key: String::new(),
            conflict: None,
            draft_msg: (String::new(), String::new()),
            rebase_msgs: None,
            splitting: None,
            gh_secret: None,
            auth_retry: false,
            auth_cancelled: None,
            token_next: None,
            job_args: HashMap::new(),
            busy_since: None,
            saved_folds: None,
            start: false,
            start_sel: 0,
            cloning: None,
            clone_url_swap: None,
            stashes: Vec::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            remotes: Vec::new(),
            forge: None,
            prs: HashMap::new(),
            pr_tx,
            pr_rx,
            popups: Vec::new(),
            palette: None,
            cmd_hist: sys::command_history(),
            cmd_log: Vec::new(),
            show_cmd_log: false,
            busy: Vec::new(),
            spin: 0,
            job_tx,
            job_rx,
            job_seq: 0,
            job_after: HashMap::new(),
            ask_rx: None,
            undo: Vec::new(),
            redo: Vec::new(),
            watcher: None,
            fs_rx: None,
            fs_dirty: None,
            quiet_until: Instant::now(),
            last_status: Instant::now(),
            last_change: None,
            status_read: Instant::now(),
            refs_read: Instant::now(),
            counts_rx: None,
            status_rx: None,
            local_scope: None,
            local_q: VecDeque::new(),
            local_running: false,
            local_status: false,
            local_reload: false,
            last_click: (Instant::now() - Duration::from_secs(5), 0, 0),
            drag: None,
            text_sel: None,
            copied: None,
            quit: false,
            msg: None,
            hits: Vec::new(),
            page: 10,
            info_vis: 20,
            jump_pending: false,
        };
        // no repository: the start screen, nothing to read
        app.start = app.data.git_dir.as_os_str().is_empty();
        if !app.start {
            app.init_repo_state();
        }
        app
    }

    /// The remotes the graph leaves out now.
    pub fn hidden_remotes(&self) -> Vec<String> {
        self.data.hidden_remotes(&self.remote_shown)
    }

    /// Everything that depends on the repository (also after switching repos).
    fn init_repo_state(&mut self) {
        self.remote_shown = sys::graph_remotes(&self.data.workdir);
        for c in &self.data.commits {
            self.rows.push(self.layouter.push(c));
        }
        self.sel = self.data.head_id.and_then(|h| self.data.index.get(&h).copied()).unwrap_or(0);
        self.load_extras();
        // the sidebar opens the way it was left in this repo
        self.collapsed = self.default_collapsed();
        let (open, closed) = sys::sidebar_folds(&self.data.workdir);
        self.collapsed.extend(closed);
        for k in &open {
            self.collapsed.remove(k);
        }
        self.saved_folds = Some(self.collapsed.clone());
        self.refresh_status();
        self.rebuild_side();
        if let Some(i) = self.side.iter().position(|s| matches!(s, SideItem::Ref { .. })) {
            self.side_sel = i;
        }
        // a rebase vegit started was stopped (maybe vegit was closed): its reword messages
        let m = self.data.git_dir.join("vegit-rebase-msgs");
        if self.data.git_dir.join("rebase-merge").exists() && m.exists() {
            self.rebase_msgs = Some(m);
        }
        // opened in the middle of a merge / rebase with conflicts: go straight to them
        if self.status.conflicts() > 0 {
            self.goto_conflicts();
        }
        // origin, else the first remote (load_extras sorted them)
        self.forge = self.remotes.first().and_then(|(_, u)| forge::detect(u));
    }

    fn load_extras(&mut self) {
        let x = gitcli::extras(&self.data.workdir);
        self.stashes = x.stashes;
        self.worktrees = x.worktrees;
        self.remotes = x.remotes;
        self.submodules = gitcli::submodules(&self.data.workdir);
    }

    /// Start the interactive-only services: password prompts, file watching, PR badges.
    pub fn start_services(&mut self) {
        let addr = match askpass::serve() {
            Some((addr, rx)) => {
                self.ask_rx = Some(rx);
                Some(addr)
            }
            None => None,
        };
        git::init_env(addr);
        if self.start {
            return;
        }
        crate::highlight::warm_up();
        self.watch();
        self.load_prs();
        sys::remember_repo(&self.data.workdir);
    }

    fn watch(&mut self) {
        use notify::Watcher;
        let (raw_tx, raw_rx) = mpsc::channel::<(Instant, Vec<PathBuf>)>();
        let res = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            // stamped here: the event loop may be busy and read it late
            let _ = raw_tx.send((Instant::now(), ev.paths));
        });
        if let Ok(mut w) = res
            && w.watch(&self.data.workdir, notify::RecursiveMode::Recursive).is_ok()
        {
            if !self.data.git_dir.starts_with(&self.data.workdir) {
                let _ = w.watch(&self.data.git_dir, notify::RecursiveMode::Recursive);
            }
            let (tx, rx) = mpsc::channel();
            let (workdir, git_dir) = (self.data.workdir.clone(), self.data.git_dir.clone());
            std::thread::spawn(move || filter_fs_events(&workdir, &git_dir, raw_rx, tx));
            self.watcher = Some(w);
            self.fs_rx = Some(rx);
        }
    }

    /// Switch the app to another repository (worktree, submodule, recent repo).
    pub fn reset_with(&mut self, data: RepoData) {
        self.start = false;
        self.remote_shown = sys::graph_remotes(&data.workdir);
        self.loader = Some(repo::spawn_history(&data, self.limit, self.scope_all, &data.hidden_remotes(&self.remote_shown)));
        self.data = data;
        self.rows.clear();
        self.layouter = Layouter::default();
        self.load_done = false;
        self.ab_done = false;
        self.want_sel = None;
        self.moved = false;
        self.view = View::Log;
        self.focus = Focus::Commits;
        self.off = 0;
        self.follow = true;
        self.diffs.clear();
        self.graph_cache = None;
        self.zoom = 0;
        self.search = None;
        self.compare_a = None;
        self.history = None;
        self.tree = None;
        self.blame = None;
        self.stash_commit = None;
        self.range_log = None;
        self.range_f = None;
        self.conflict = None;
        self.popups.clear();
        self.undo.clear();
        self.redo.clear();
        self.prs.clear();
        self.side.clear();
        self.side_sel = 0;
        self.ch_closed.clear();
        self.init_repo_state();
        self.drain_first_batch();
        self.watcher = None;
        self.watch();
        self.load_prs();
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let _ = execute!(std::io::stdout(), EnableBracketedPaste);
        // only draw when something changed: an idle vegit uses no CPU
        let mut last_sig = None;
        let mut input = true;
        while !self.quit {
            self.drain_loader();
            self.drain_background();
            self.maybe_load_more();
            let sig = (
                self.data.commits.len(),
                self.status_gen,
                self.job_after.len(),
                self.popups.len(),
                self.busy.len(),
                self.spin,
                self.prs.len(),
                self.msg.as_ref().map(|(m, _)| m.len()),
                self.loader.is_some(),
                self.ab_done,
                self.diff_ver,
                self.img_ver,
            );
            if input || self.pending || last_sig != Some(sig) {
                terminal.draw(|f| ui::draw(f, self))?;
                last_sig = Some(sig);
                // copied quietly, like a terminal; only a failure is worth a word
                if let Some(t) = self.copied.take()
                    && !sys::copy(&t)
                {
                    self.toast("Couldn't reach the clipboard");
                }
            }
            input = false;
            // a queued stage / a status read finishes in a moment: show it as soon as it is there
            // a picture being decoded / drawn too: it shows ~80 ms sooner than with the 60 ms wait
            let wait = if self.local_busy() || self.status_rx.is_some() || self.imgs.busy() {
                16
            } else if !self.busy.is_empty() {
                90
            } else if self.loader.is_some() || self.pending || self.fs_dirty.is_some() || self.counts_rx.is_some() || self.status_rx.is_some() || !self.diff_wanted.is_empty() || self.imgs.busy() {
                60
            } else {
                250
            };
            if event::poll(Duration::from_millis(wait))? {
                input = true;
                // handle everything that is already queued, then draw once
                loop {
                    match event::read()? {
                        // Windows reports key releases too — only react to presses.
                        Event::Key(k) if k.kind == KeyEventKind::Press => self.on_key(k),
                        Event::Mouse(m) => self.on_mouse(m),
                        Event::Paste(s) => self.paste(&s),
                        Event::Resize(..) => {
                            self.graph_cache = None;
                            self.imgs.resized();
                        }
                        _ => {}
                    }
                    if self.quit || self.open_editor.is_some() || !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
            if !self.busy.is_empty() {
                // one frame per 90 ms, however often the loop runs
                self.spin = self.busy_since.map_or(self.spin.wrapping_add(1), |t| (t.elapsed().as_millis() / 90) as usize);
            }
            if let Some((path, line)) = self.open_editor.take() {
                self.run_editor(terminal, &path, line)?;
            }
            if self.msg.as_ref().is_some_and(|(m, t)| t.elapsed() > Duration::from_millis(2500 + 40 * m.len() as u64)) {
                self.msg = None;
            }
        }
        let _ = execute!(std::io::stdout(), DisableBracketedPaste);
        Ok(())
    }

    /// Jobs, password prompts, PR info and file-system changes.
    fn drain_background(&mut self) {
        // file changes first: a queued command finishing below must know what else changed
        self.drain_fs_events();
        self.drain_status();
        self.drain_diffs();
        if self.imgs.drain() {
            self.img_ver += 1;
        }
        let done: Vec<git::JobDone> = self.job_rx.try_iter().collect();
        for d in done {
            self.job_done(d);
        }
        if let Some(rx) = &self.ask_rx {
            let asks: Vec<Ask> = rx.try_iter().collect();
            for a in asks {
                self.on_ask(a);
            }
        }
        // the fetch / pull / push a sign-in was for is over: the next one asks again
        if !self.job_after.values().any(|a| !a.is_local()) {
            self.auth_cancelled = None;
            self.token_next = None;
        }
        if let Ok(m) = self.pr_rx.try_recv() {
            self.prs = m;
        }
        let counted = self.counts_rx.as_ref().map(|rx| rx.try_recv());
        match counted {
            Some(Ok(c)) => {
                match &c.only {
                    Some(paths) => {
                        for p in paths {
                            self.status.counts_u.remove(p);
                            self.status.counts_s.remove(p);
                        }
                        self.status.counts_u.extend(c.unstaged);
                        self.status.counts_s.extend(c.staged);
                    }
                    None => {
                        self.status.counts_u = c.unstaged;
                        self.status.counts_s = c.staged;
                    }
                }
                self.status_gen += 1;
                self.counts_rx = None;
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => self.counts_rx = None,
            _ => {}
        }
        if let Some((t, refs)) = self.fs_dirty
            && t.elapsed() > Duration::from_millis(350)
            && self.last_status.elapsed() > Duration::from_millis(800)
            && self.busy.is_empty()
            && self.status_rx.is_none()
        {
            // another program changes the repo (an editor, a script): never freeze for it
            self.fs_dirty = None;
            if refs {
                self.reload_with(true);
            } else {
                self.refresh_status_bg();
            }
        }
    }

    fn drain_fs_events(&mut self) {
        let Some(rx) = &self.fs_rx else { return };
        let events: Vec<FsEvent> = rx.try_iter().collect();
        for (t, refs, touched) in events {
            // a change while the queue runs that is not one of its paths: count everything again
            if self.local_busy()
                && let Some(scope) = &self.local_scope
                && !touched.as_ref().is_some_and(|ps| ps.iter().all(|p| in_scope(scope, p)))
            {
                self.local_scope = None;
            }
            self.last_change = Some(self.last_change.map_or(t, |c| c.max(t)));
            // already in what was read after it
            if t < self.status_read && (!refs || t < self.refs_read) {
                continue;
            }
            if Instant::now() < self.quiet_until {
                continue;
            }
            let r = self.fs_dirty.map(|(_, r)| r).unwrap_or(false) || refs;
            self.fs_dirty = Some((t, r));
        }
    }

    /// Open the file at the line. A windowed editor (VS Code, Zed, …) opens next to vegit;
    /// a terminal editor (nano, vim) takes over the terminal until it is closed.
    fn run_editor(&mut self, terminal: &mut DefaultTerminal, path: &str, line: u32) -> Result<()> {
        let file = self.data.workdir.join(path);
        let ed = sys::editor();
        let mut cmd = std::process::Command::new(&ed.prog);
        cmd.args(&ed.args).current_dir(&self.data.workdir);
        let base = std::path::Path::new(&ed.prog).file_stem().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
        match base.as_str() {
            "code" | "cursor" | "windsurf" => {
                cmd.arg("--goto").arg(format!("{}:{line}", file.display()));
            }
            "zed" | "subl" => {
                cmd.arg(format!("{}:{line}", file.display()));
            }
            "notepad" => {
                cmd.arg(&file);
            }
            _ => {
                cmd.arg(format!("+{line}")).arg(&file);
            }
        }
        if ed.gui {
            use std::process::Stdio;
            match cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                Ok(_) => self.toast(format!("Opened {path} in {}", ed.name)),
                Err(e) => self.toast(format!("Couldn't start {}: {e}", ed.name)),
            }
            return Ok(());
        }
        let _ = execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste, ratatui::crossterm::cursor::SetCursorStyle::DefaultUserShape);
        ratatui::restore();
        let status = cmd.status();
        *terminal = ratatui::init();
        let _ = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste, ratatui::crossterm::cursor::SetCursorStyle::BlinkingBar);
        self.graph_cache = None;
        if let Err(e) = status {
            self.toast(format!("Couldn't start {}: {e}", ed.name));
        }
        self.refresh_status();
        Ok(())
    }

    /// Take whatever the background loader has produced so far.
    pub fn drain_loader(&mut self) {
        let Some(rx) = &self.loader else { return };
        let msgs: Vec<LoadMsg> = rx.try_iter().collect();
        self.apply_load(msgs);
    }

    fn apply_load(&mut self, msgs: Vec<LoadMsg>) {
        for m in msgs {
            match &m {
                LoadMsg::Failed(e) => {
                    let e = e.clone();
                    self.toast(format!("History load failed: {e}"));
                    self.load_done = true;
                }
                LoadMsg::Done { .. } => self.load_done = true,
                LoadMsg::AheadBehind(..) => self.ab_done = true,
                LoadMsg::Batch(_) => {}
            }
            if let Some(batch) = self.data.apply(m) {
                for c in &batch {
                    self.rows.push(self.layouter.push(c));
                }
                self.data.append(batch);
                if let Some(w) = self.want_sel
                    && let Some(&i) = self.data.index.get(&w)
                {
                    self.sel = i;
                    self.want_sel = None;
                } else if !self.moved
                    && let Some(&h) = self.data.head_id.and_then(|h| self.data.index.get(&h))
                {
                    self.sel = h;
                }
            }
        }
        if self.load_done {
            // the commit to select isn't in the history at all
            if !self.data.truncated && self.want_sel.take().is_some() {
                self.sel = self.data.head_id.and_then(|h| self.data.index.get(&h).copied()).unwrap_or(0);
            }
            self.sel = self.sel.min(self.data.commits.len().saturating_sub(1));
        }
        if self.load_done && self.ab_done {
            self.loader = None;
            if self.jump_pending && !self.data.truncated {
                self.jump_pending = false;
                self.jump_match(1, true);
            }
        }
    }

    /// Wait (briefly) for the first batch so a reload doesn't flash an empty list.
    fn drain_first_batch(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline && self.data.commits.is_empty() && !self.load_done {
            let Some(rx) = &self.loader else { break };
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(m) => {
                    let mut v = vec![m];
                    v.extend(rx.try_iter());
                    self.apply_load(v);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
    }

    /// Re-read refs, history, stashes, worktrees and status after a change.
    pub fn reload(&mut self) {
        self.reload_with(false);
    }

    /// `bg_status`: read the status on a thread (the old list stays until then).
    pub fn reload_with(&mut self, bg_status: bool) {
        let keep = self.data.commits.get(self.sel).map(|c| c.id);
        let started = Instant::now();
        match repo::open(&self.data.workdir) {
            Ok(mut d) => {
                self.refs_read = started;
                if self.fs_dirty.is_some_and(|(t, _)| t < started) {
                    self.fs_dirty = None;
                }
                d.ahead_behind = std::mem::take(&mut self.data.ahead_behind);
                d.unpushed = std::mem::take(&mut self.data.unpushed);
                // load at least as much as was there, so the selection is still in it
                let count = self.limit.max(self.data.commits.len());
                self.loader = Some(repo::spawn_history(&d, count, self.scope_all, &d.hidden_remotes(&self.remote_shown)));
                self.data = d;
                self.rows.clear();
                self.layouter = Layouter::default();
                self.load_done = false;
                self.ab_done = false;
                self.want_sel = keep;
                self.moved = true;
                self.graph_cache = None;
                if let Some(c) = &self.compare_a
                    && *c >= self.data.commits.len()
                {
                    self.compare_a = None;
                }
                self.drain_first_batch();
                self.load_extras();
                self.rebuild_side();
                if bg_status {
                    self.refresh_status_bg();
                } else {
                    self.refresh_status();
                }
                self.quiet_until = Instant::now() + Duration::from_millis(700);
                if self.stash_commit.as_ref().is_some_and(|s| !self.stashes.iter().any(|x| x.id == s.id)) {
                    self.stash_commit = None;
                }
            }
            Err(e) => self.toast(format!("Reload failed: {e}")),
        }
    }

    /// The status is known to be current: the file watcher runs and saw no change since the
    /// status was read (also none the quiet window dropped). Then opening Changes need not run
    /// `git status` again. Changes vegit made itself (checkout, commit) come before its reload.
    pub fn status_fresh(&self) -> bool {
        self.watcher.is_some() && self.last_change.is_none_or(|t| t < self.status_read) && self.status.error.is_none()
    }

    pub fn refresh_status(&mut self) {
        let started = Instant::now();
        let st = status::load(&self.data.workdir, &self.data.git_dir);
        self.status_rx = None;
        self.apply_status(st, started, None);
    }

    /// Read the status on a thread: the old list stays until the new one comes.
    pub fn refresh_status_bg(&mut self) {
        self.refresh_status_bg_for(None);
    }

    /// `scope`: only these paths changed since the last read (see `local_scope`).
    pub fn refresh_status_bg_for(&mut self, scope: Option<HashSet<String>>) {
        let (tx, rx) = mpsc::channel();
        let (workdir, git_dir) = (self.data.workdir.clone(), self.data.git_dir.clone());
        std::thread::spawn(move || {
            let _ = tx.send(status::load(&workdir, &git_dir));
        });
        self.status_rx = Some((Instant::now(), scope, rx));
    }

    /// A first command goes into the queue: from now on note which paths change. A read still
    /// running for an earlier batch is replaced at the end, so its paths carry over.
    pub fn begin_local_scope(&mut self) {
        self.local_scope = match &self.status_rx {
            Some((_, scope, _)) => scope.clone(),
            None => Some(HashSet::new()),
        };
    }

    pub fn status_reading(&self) -> bool {
        self.status_rx.is_some()
    }

    fn drain_status(&mut self) {
        let Some((started, _, rx)) = &self.status_rx else { return };
        let started = *started;
        match rx.try_recv() {
            Ok(st) => {
                let scope = self.status_rx.take().and_then(|(_, s, _)| s);
                // read before a queued command ran: the queue reads again when it is done
                if st.workdir == self.data.workdir && !self.local_busy() {
                    self.apply_status(st, started, scope);
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => self.status_rx = None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    /// `scope`: only these paths changed, so the other line counts and diffs are still right.
    fn apply_status(&mut self, mut st: Status, started: Instant, scope: Option<HashSet<String>>) {
        let same_repo = self.status.workdir == st.workdir;
        // a rename pairs two paths (its counts come from both); a full count still running
        // would be lost; too many paths make too long a command line
        let scope = scope.filter(|s| same_repo && self.counts_rx.is_none() && s.len() <= 100 && !touches_rename(&self.status, &st, s));
        if st.entries.is_empty() {
            self.counts_rx = None;
        } else {
            // the line counts come a moment later; until then the old ones stay, no flicker
            if same_repo {
                st.counts_u = std::mem::take(&mut self.status.counts_u);
                st.counts_s = std::mem::take(&mut self.status.counts_s);
            }
            let wanted = |p: &String| scope.as_ref().is_none_or(|s| s.contains(p));
            let untracked = st.entries.iter().filter(|e| e.untracked && wanted(&e.path)).map(|e| e.path.clone()).collect();
            let only = scope.as_ref().map(|s| s.iter().cloned().collect());
            self.counts_rx = Some(status::spawn_counts(&self.data.workdir, untracked, only));
        }
        self.status = st;
        self.status_read = started;
        if self.fs_dirty.is_some_and(|(t, refs)| !refs && t < started) {
            self.fs_dirty = None;
        }
        self.status_gen += 1;
        // a split lasts as long as its rebase
        let sf = self.data.git_dir.join("vegit-split");
        if self.status.op.as_ref().is_some_and(|o| o.kind == status::OpKind::Rebase) {
            if self.splitting.is_none() {
                self.splitting = std::fs::read_to_string(&sf).ok().and_then(|s| ObjectId::from_hex(s.trim().as_bytes()).ok());
            }
        } else if self.splitting.take().is_some() || sf.exists() {
            let _ = std::fs::remove_file(&sf);
        }
        match &scope {
            Some(paths) => self.forget_diffs(paths),
            None => self.clear_work_diffs(),
        }
        if !same_repo {
            self.work_diffs_old.clear();
        }
        self.last_status = Instant::now();
        if let Some(c) = &self.conflict
            && !self.status.get(&c.path).is_some_and(|e| e.conflict)
        {
            self.conflict = None;
        }
        if self.status.op.is_none() && self.status.conflicts() == 0 && self.focus == Focus::CDiff && self.view == View::Log {
            self.focus = Focus::Commits;
        }
    }

    /// Load the next page of history (`all`: everything that is left).
    pub fn load_more(&mut self, all: bool) {
        if self.loader.is_some() || !self.data.truncated {
            return;
        }
        // (git wants a 32-bit count; "-1" means no limit)
        let count = if all { 1_000_000_000 } else { self.limit };
        self.loader = Some(repo::spawn_more(&self.data, self.data.commits.len(), count, self.scope_all, &self.hidden_remotes()));
        self.data.loading = true;
        self.load_done = false;
        // ahead/behind is already known
        self.ab_done = true;
    }

    /// Near the end of what's loaded, or something needs older commits: load more.
    pub fn maybe_load_more(&mut self) {
        if self.loader.is_some() || !self.data.truncated {
            return;
        }
        let n = self.data.commits.len();
        let near_end = self.sel + 300 >= n || (!self.follow && self.off + 300 >= n);
        // a search / file history / a commit to select must see the whole history
        let needs_all = self.filtering() || self.want_sel.is_some();
        if needs_all {
            self.load_more(true);
        } else if near_end {
            self.load_more(false);
        }
    }

    /// Select HEAD once it is loaded.
    /// The full message body of a commit (read with git when first needed, then cached).
    pub fn commit_body(&mut self, c: &CommitInfo) -> Rc<str> {
        if !c.body.is_empty() {
            return c.body.as_str().into();
        }
        if let Some(b) = self.bodies.get(&c.id) {
            return b.clone();
        }
        let b: Rc<str> = gitcli::commit_body(&self.data.workdir, &c.id).into();
        if self.bodies.len() > 500 {
            self.bodies.clear();
        }
        self.bodies.insert(c.id, b.clone());
        b
    }

    pub fn select_head(&mut self) {
        let Some(h) = self.data.head_id else { return };
        match self.data.index.get(&h) {
            Some(&i) => self.select_commit_idx(i),
            None => self.want_sel = Some(h),
        }
    }

    pub fn toast(&mut self, s: impl Into<String>) {
        self.msg = Some((s.into(), Instant::now()));
    }

    // ---------------------------------------------------------------- sidebar tree

    pub fn rebuild_side(&mut self) {
        let keep = self.side.get(self.side_sel).map(SideItem::key);
        let data = &self.data;
        // Fork layout: repo name → Local Changes / All Commits → a line → every section,
        // always listed (even when empty), with no blank rows between them
        let mut items = vec![SideItem::Repo, SideItem::Changes, SideItem::AllCommits, SideItem::Rule];
        if self.data.superproject.is_some() {
            items.insert(0, SideItem::Parent);
        }
        for (key, title, kind) in [("sec:branches", "Branches", RefKind::Local), ("sec:remotes", "Remotes", RefKind::Remote), ("sec:tags", "Tags", RefKind::Tag)] {
            let idx: Vec<usize> = (0..data.refs.len()).filter(|&i| data.refs[i].kind == kind).collect();
            let closed = self.collapsed.contains(key);
            items.push(SideItem::Header { key: key.into(), title, count: idx.len(), closed });
            if closed {
                continue;
            }
            if kind == RefKind::Remote {
                // one row per remote, its branches under it
                let mut names: Vec<String> = self.remotes.iter().map(|(n, _)| n.clone()).collect();
                for &i in &idx {
                    if let Some((r, _)) = data.refs[i].name.split_once('/')
                        && !names.iter().any(|n| n == r)
                    {
                        names.push(r.to_string());
                    }
                }
                for rname in names {
                    let mine: Vec<(String, usize)> = idx
                        .iter()
                        .filter_map(|&i| data.refs[i].name.strip_prefix(&format!("{rname}/")).map(|rest| (rest.to_string(), i)))
                        .collect();
                    let rkey = format!("remote:{rname}");
                    let rclosed = self.collapsed.contains(&rkey);
                    items.push(SideItem::Remote { key: rkey, name: rname.clone(), count: mine.len(), closed: rclosed });
                    if !rclosed {
                        tree_items(&mine, "", 2, &format!("dir:{key}:{rname}/"), &self.collapsed, &mut items);
                    }
                }
                continue;
            }
            if kind == RefKind::Tag {
                let mut idx = idx;
                idx.sort_by(|&a, &b| natural_cmp(&data.refs[b].name, &data.refs[a].name));
                items.extend(idx.into_iter().map(|i| SideItem::Ref { idx: i, depth: 1, label: data.refs[i].name.clone() }));
            } else {
                let names: Vec<(String, usize)> = idx.into_iter().map(|i| (data.refs[i].name.clone(), i)).collect();
                tree_items(&names, "", 1, &format!("dir:{key}:"), &self.collapsed, &mut items);
            }
        }
        for (key, title, n, mk) in [
            ("sec:stashes", "Stashes", self.stashes.len(), SideItem::Stash as fn(usize) -> SideItem),
            ("sec:worktrees", "Worktrees", self.worktrees.len(), SideItem::Worktree as fn(usize) -> SideItem),
            ("sec:subs", "Submodules", self.submodules.len(), SideItem::Submodule as fn(usize) -> SideItem),
        ] {
            let closed = self.collapsed.contains(key);
            items.push(SideItem::Header { key: key.into(), title, count: n, closed });
            if !closed {
                items.extend((0..n).map(mk));
            }
        }
        self.side = items;
        if let Some(k) = keep
            && let Some(i) = self.side.iter().position(|s| s.key() == k)
        {
            self.side_sel = i;
        }
        self.side_sel = self.side_sel.min(self.side.len().saturating_sub(1));
        // never rest on the title / line rows
        if self.side.get(self.side_sel).is_some_and(SideItem::is_decor)
            && let Some(i) = self.side.iter().position(|s| !s.is_decor())
        {
            self.side_sel = i;
        }
        self.remember_folds();
    }

    /// Save the sidebar folds of this repo when they changed: only what differs from the
    /// defaults, and only groups that still exist (a deleted branch folder is forgotten).
    fn remember_folds(&mut self) {
        if self.start || self.saved_folds.as_ref() == Some(&self.collapsed) {
            return;
        }
        let def = self.default_collapsed();
        let mut open: Vec<String> = def.difference(&self.collapsed).filter(|k| self.fold_alive(k)).cloned().collect();
        let mut closed: Vec<String> = self.collapsed.difference(&def).filter(|k| self.fold_alive(k)).cloned().collect();
        open.sort();
        closed.sort();
        sys::save_sidebar_folds(&self.data.workdir, &open, &closed);
        self.saved_folds = Some(self.collapsed.clone());
    }

    /// The group a fold key names is still there: a section, a remote, a folder of refs.
    fn fold_alive(&self, key: &str) -> bool {
        if key.starts_with("sec:") {
            return true;
        }
        if let Some(r) = key.strip_prefix("remote:") {
            return self.remotes.iter().any(|(n, _)| n == r) || self.data.refs.iter().any(|x| x.kind == RefKind::Remote && x.name.starts_with(&format!("{r}/")));
        }
        // dir:sec:branches:feature / dir:sec:remotes:origin/feature / dir:sec:tags:v1
        let Some((sec, p)) = key.strip_prefix("dir:sec:").and_then(|r| r.split_once(':')) else { return false };
        let kind = match sec {
            "branches" => RefKind::Local,
            "remotes" => RefKind::Remote,
            "tags" => RefKind::Tag,
            _ => return false,
        };
        let p = format!("{p}/");
        self.data.refs.iter().any(|x| x.kind == kind && x.name.starts_with(&p))
    }

    /// `-` in the sidebar: close the open group the cursor is on, or the group the row is in
    /// (moving up to it). Returns false when there is nothing to close.
    fn side_close_group(&mut self) -> bool {
        let depth = |it: &SideItem| -> Option<u16> {
            match it {
                SideItem::Header { .. } => Some(0),
                SideItem::Remote { .. } | SideItem::Stash(_) | SideItem::Worktree(_) | SideItem::Submodule(_) => Some(1),
                SideItem::Folder { depth, .. } | SideItem::Ref { depth, .. } => Some(*depth),
                _ => None, // repo name, Local Changes, All Commits, the line
            }
        };
        let i = self.side_sel;
        let Some(it) = self.side.get(i).cloned() else { return false };
        let Some(d) = depth(&it) else { return false };
        let group = matches!(it, SideItem::Header { .. } | SideItem::Remote { .. } | SideItem::Folder { .. });
        let closed = matches!(it, SideItem::Header { closed: true, .. } | SideItem::Remote { closed: true, .. } | SideItem::Folder { closed: true, .. });
        if group && !closed {
            self.toggle_side(i);
            return true;
        }
        // a row inside a group (or a closed group): go up to the group it is in and close it
        let parent = (0..i).rev().find(|&j| {
            let s = &self.side[j];
            matches!(s, SideItem::Header { .. } | SideItem::Remote { .. } | SideItem::Folder { .. }) && depth(s).is_some_and(|pd| pd < d)
        });
        match parent {
            Some(p) => {
                if !matches!(self.side[p], SideItem::Header { closed: true, .. } | SideItem::Remote { closed: true, .. } | SideItem::Folder { closed: true, .. }) {
                    self.toggle_side(p);
                } else {
                    self.select_side(p);
                }
                true
            }
            None => false,
        }
    }

    /// Sidebar folding at start: like Fork, tags and each remote are closed (their counts
    /// show on the row).
    pub fn default_collapsed(&self) -> HashSet<String> {
        let mut c: HashSet<String> = self.remotes.iter().map(|(n, _)| format!("remote:{n}")).collect();
        c.insert("sec:tags".to_string());
        c
    }

    /// Something is hidden / zoomed / folded differently from the start: the reset button lights up.
    pub fn layout_changed(&self) -> bool {
        // (the sidebar's open / closed groups are remembered per repo: not "layout")
        !self.sidebar_visible || self.zoom > 0 || self.show_cmd_log || self.commits_folded || self.staged_fold.is_some_and(|(_, e)| e == self.staged_empty())
    }

    pub fn staged_empty(&self) -> bool {
        self.status.staged().next().is_none()
    }

    /// Is [2] Staged folded to its title row right now (by hand, or by itself while empty)?
    pub fn staged_folded(&self) -> bool {
        let empty = self.staged_empty();
        match self.staged_fold {
            Some((folded, was_empty)) if was_empty == empty => folded,
            _ => empty,
        }
    }

    /// The ▾ / ▸ on the main panel of the screen: fold / unfold [3] Commits or [2] Staged.
    pub fn toggle_fold(&mut self) {
        match self.view {
            View::Log => self.commits_folded = !self.commits_folded,
            View::Changes => self.staged_fold = Some((!self.staged_folded(), self.staged_empty())),
        }
        // the cursor never stays in a folded panel
        let ps = self.panels();
        if !ps.contains(&self.focus) {
            self.focus = ps.iter().copied().find(|p| *p != Focus::Refs).unwrap_or(Focus::Diff);
            self.note_side();
        }
    }

    fn toggle_side(&mut self, i: usize) {
        let key = match self.side.get(i) {
            Some(SideItem::Header { key, .. } | SideItem::Folder { key, .. } | SideItem::Remote { key, .. }) => key.clone(),
            _ => return,
        };
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
        self.side_sel = i;
        self.side_follow = true;
        self.rebuild_side();
    }

    // ---------------------------------------------------------------- diff / detail

    /// The commit whose details are shown (a stash overrides the graph selection).
    pub fn detail_commit(&self) -> Option<&CommitInfo> {
        self.stash_commit.as_ref().or_else(|| self.data.commits.get(self.sel))
    }

    /// Key of the diff shown for the current selection (commit, or A → B when comparing).
    pub fn detail_key(&self) -> Option<DiffKey> {
        let c = self.detail_commit()?;
        match self.compare_a {
            Some(a) if a != self.sel && self.stash_commit.is_none() => Some(DiffKey::Range(self.data.commits.get(a)?.id, c.id, self.ignore_ws)),
            _ => Some(DiffKey::Commit(c.id, self.ignore_ws)),
        }
    }

    /// The two copies of a changed picture in the shown commit (or between the two compared
    /// commits); `None` on the side that has none (added / deleted).
    pub fn commit_pictures(&self, fd: &FileDiff) -> Option<(Option<crate::imgdiff::Src>, Option<crate::imgdiff::Src>)> {
        use crate::imgdiff::Src;
        let (old_rev, new_rev) = match self.detail_key()? {
            DiffKey::Commit(id, _) => (self.detail_commit()?.parents.first().copied(), id),
            DiffKey::Range(a, b, _) => (Some(a), b),
        };
        let old = if fd.status == 'A' { None } else { old_rev.map(|r| Src::Rev(r, fd.old_path.clone().unwrap_or_else(|| fd.path.clone()))) };
        // a stash's untracked files live in its third parent
        let new_rev = match self.stash_untracked {
            Some(u) if fd.status == 'A' && self.stash_commit.is_some() && !crate::imgdiff::in_commit(&self.data.workdir, new_rev, &fd.path) => u,
            _ => new_rev,
        };
        let new = (fd.status != 'D').then(|| Src::Rev(new_rev, fd.path.clone()));
        Some((old, new))
    }

    /// The current diff, computed once the selection has settled (then cached).
    pub fn selected_diff(&mut self) -> Option<DiffRc> {
        let key = self.detail_key()?;
        if let Some(d) = self.diffs.get(&key) {
            self.pending = false;
            return Some(d.clone());
        }
        if self.sel_changed.elapsed() < SETTLE {
            self.pending = true;
            return None;
        }
        self.pending = false;
        let d = match key {
            DiffKey::Commit(_, ws) => {
                let c = self.detail_commit()?.clone();
                let mut d = diff::commit_diff(&self.data.workdir, &c, ws);
                // a stash made with -u: its untracked files are the third parent's tree
                if self.stash_commit.is_some()
                    && let (Ok(files), Some(u)) = (&mut d, self.stash_untracked)
                {
                    let root = CommitInfo { id: u, short: String::new(), parents: vec![], summary: String::new(), body: String::new(), author: "".into(), time: 0, tz: 0 };
                    if let Ok(more) = diff::commit_diff(&self.data.workdir, &root, ws) {
                        files.extend(more);
                    }
                }
                d
            }
            DiffKey::Range(a, b, ws) => diff::range_diff(&self.data.workdir, &a, &b, ws),
        };
        let d = Rc::new(d.map_err(|e| e.to_string()));
        if self.diffs.len() > 200 {
            self.diffs.clear();
        }
        self.diffs.insert(key, d.clone());
        Some(d)
    }


    pub fn tree_content(&mut self) -> Option<(String, FileText)> {
        let t = self.tree.as_mut()?;
        let path = t.ft.file_at(t.sel)?.clone();
        if let Some((p, c)) = &t.content
            && *p == path
        {
            return Some((p.clone(), c.clone()));
        }
        let c = Rc::new(gitcli::show_file(&self.data.workdir, &t.rev, &path).map_err(|e| e.to_string()));
        t.content = Some((path.clone(), c.clone()));
        Some((path, c))
    }

    pub fn select_commit_idx(&mut self, i: usize) {
        let n = self.data.commits.len();
        if n == 0 {
            return;
        }
        let i = i.min(n - 1);
        self.moved = true;
        self.follow = true;
        self.want_sel = None;
        if self.stash_commit.take().is_some() || i != self.sel {
            if let Some((p, _)) = &self.history {
                self.want_file = Some(p.clone());
            }
            self.sel = i;
            self.sel_changed = Instant::now();
            self.file_sel = 0;
            // a new commit: the cursor goes to its first file row
            self.file_sel_seen = usize::MAX;
            self.file_off = 0;
            self.diff_off = 0;
            self.rev_off = 0;
            self.tree = None;
        }
    }

    fn select_side(&mut self, i: usize) {
        if self.side.is_empty() {
            return;
        }
        self.side_sel = i.min(self.side.len() - 1);
        self.side_follow = true;
        if let SideItem::Ref { idx, .. } = self.side[self.side_sel] {
            let target = self.data.refs[idx].target;
            let hidden = self.hidden_remotes();
            if let Some(&ci) = self.data.index.get(&target) {
                if self.view != View::Log {
                    self.view = View::Log;
                }
                self.select_commit_idx(ci);
            } else if let Some(remote) = self.data.remote_of(&self.data.refs[idx]).filter(|r| hidden.iter().any(|h| h == r)) {
                self.toast(format!("{remote} is hidden from the graph · h on {remote} shows it"));
            } else if self.data.truncated && self.scope_all {
                // older than what is loaded: load the rest, then select it
                self.want_sel = Some(target);
                self.moved = true;
                self.load_more(true);
            }
        }
    }

    // ---------------------------------------------------------------- search / filters

    pub fn is_match(&self, i: usize) -> bool {
        let c = &self.data.commits[i];
        if let Some((_, set)) = &self.history
            && !set.contains(&c.id)
        {
            return false;
        }
        let Some(s) = &self.search else { return true };
        if s.q.is_empty() {
            return true;
        }
        match s.mode {
            SearchMode::Content => s.content_hits.as_ref().is_none_or(|h| h.contains(&c.id)),
            SearchMode::Text => text_match(c, &s.q.to_lowercase(), s.content_hits.as_ref()),
        }
    }

    /// How many loaded commits match the search (the "N found" of the search field). The query
    /// is lower-cased once here, not once per commit: this runs on every key while typing.
    pub fn match_count(&self) -> usize {
        match &self.search {
            Some(s) if !s.q.is_empty() && s.mode == SearchMode::Text && self.history.is_none() => {
                let q = s.q.to_lowercase();
                self.data.commits.iter().filter(|c| text_match(c, &q, s.content_hits.as_ref())).count()
            }
            _ => (0..self.data.commits.len()).filter(|&i| self.is_match(i)).count(),
        }
    }

    pub fn filtering(&self) -> bool {
        // a message search filters live while typing; a code search (-S) only after Enter
        self.history.is_some() || self.search.as_ref().is_some_and(|s| !s.q.is_empty() && (!s.typing || s.mode == SearchMode::Text))
    }

    fn jump_match(&mut self, dir: isize, include_current: bool) {
        let n = self.data.commits.len();
        if n == 0 {
            return;
        }
        let start = self.sel as isize;
        for k in 0..n as isize {
            let step = if include_current { k } else { k + 1 };
            let i = (start + dir * step).rem_euclid(n as isize) as usize;
            if self.is_match(i) {
                self.select_commit_idx(i);
                return;
            }
        }
        if self.loader.is_some() || self.data.truncated {
            // try again once the older pages are in
            self.jump_pending = true;
            self.toast("Searching older history…");
        } else {
            self.toast("No matching commit");
        }
    }

    pub fn finish_search(&mut self) {
        let Some(s) = &mut self.search else { return };
        s.typing = false;
        if s.q.is_empty() {
            self.search = None;
            return;
        }
        // message bodies (not kept in memory) and code changes are searched by git, in the
        // background; a message search already matches titles / authors / SHAs meanwhile
        let (q, mode) = (s.q.clone(), s.mode);
        let filter = match mode {
            SearchMode::Text => vec!["-i".to_string(), "-F".to_string(), format!("--grep={q}")],
            SearchMode::Content => vec![format!("-S{q}")],
        };
        let mut args = vec!["log".to_string(), "--format=%H".to_string(), "--all".to_string()];
        args.extend(filter);
        self.spawn_job(args, "searching…", crate::ops::After::Search { q, mode });
        let from = self.sel;
        if mode == SearchMode::Text {
            self.jump_match(1, true);
        }
        let to = self.sel;
        if let Some(s) = &mut self.search {
            s.jumped = Some((from, to));
        }
    }

    /// The background `git log` of [`finish_search`] is back. Ignored when the search changed
    /// meanwhile.
    pub fn search_hits(&mut self, q: &str, mode: SearchMode, out: &git::Out) {
        let Some(s) = &mut self.search else { return };
        if s.q != q || s.mode != mode {
            return;
        }
        if !out.ok {
            return self.toast(format!("search failed: {}", out.error_line()));
        }
        let set: HashSet<ObjectId> = out.stdout.lines().filter_map(|l| ObjectId::from_hex(l.trim().as_bytes()).ok()).collect();
        let n = set.len();
        s.content_hits = Some(set);
        let jumped = s.jumped.take();
        if mode == SearchMode::Content {
            self.toast(format!("{n} commits added or removed \"{q}\""));
        }
        // same result as searching in one go: the first match from where Enter was pressed —
        // unless the user moved on in the meantime
        if let Some((from, to)) = jumped
            && self.sel == to
        {
            self.sel = from;
            self.jump_match(1, true);
        }
    }

    // ---------------------------------------------------------------- movement

    fn move_in(&mut self, focus: Focus, d: isize) {
        let mv = |cur: usize, n: usize| -> usize { if n == 0 { 0 } else { (cur as isize + d).clamp(0, n as isize - 1) as usize } };
        match focus {
            Focus::Refs => {
                let mut i = mv(self.side_sel, self.side.len());
                // title / line rows are skipped; at the very top (the repo name) step down
                // instead, so Home / PgUp land on Local Changes
                let mut dir = d.signum();
                while self.side.get(i).is_some_and(SideItem::is_decor) {
                    let next = (i as isize + dir).clamp(0, self.side.len() as isize - 1) as usize;
                    if next == i {
                        if dir < 0 {
                            dir = 1;
                            continue;
                        }
                        i = self.side_sel;
                        break;
                    }
                    i = next;
                }
                self.select_side(i);
            }
            Focus::Commits => {
                let i = mv(self.sel, self.data.commits.len());
                self.select_commit_idx(i);
            }
            Focus::Files => {
                if let Some(t) = &mut self.tree {
                    t.sel = mv(t.sel, t.ft.items.len());
                } else {
                    self.file_row = mv(self.file_row, self.file_rows.len());
                    if let Some(crate::filetree::PRow::File { idx, .. }) = self.file_rows.get(self.file_row) {
                        self.file_sel = *idx;
                    }
                    self.file_sel_seen = self.file_sel;
                }
                self.diff_off = 0;
            }
            Focus::Diff => {
                if self.zoom == 2 {
                    self.rev_off = (self.rev_off as isize + d).max(0) as usize;
                } else {
                    self.diff_off = (self.diff_off as isize + d).max(0) as usize;
                }
            }
            Focus::Unstaged | Focus::Staged => {
                let side = if focus == Focus::Staged { Side::Staged } else { Side::Unstaged };
                let n = self.items(side).len();
                let cur = self.sel_index(side).unwrap_or(0);
                self.select_item(side, mv(cur, n));
            }
            Focus::CDiff => self.move_cdiff(d),
        }
    }

    fn move_cdiff(&mut self, d: isize) {
        let Some((side, e)) = self.cdiff_file() else {
            self.cd_off = (self.cd_off as isize + d).max(0) as usize;
            return;
        };
        if e.conflict {
            if let Some(cv) = self.conflict_view(&e.path) {
                let n = cv.blocks().len();
                cv.cur = (cv.cur as isize + d).clamp(0, n.saturating_sub(1) as isize) as usize;
            }
            return;
        }
        // not read yet: scroll, never wait for git on a key
        let n = match self.work_diffs.get(&(side, e.path.clone())).map(|d| d.as_ref()) {
            Some(Ok(Some(fd))) => Self::picks(fd).len(),
            _ => 0,
        };
        if n == 0 {
            self.cd_off = (self.cd_off as isize + d).max(0) as usize;
        } else {
            self.dcur = (self.dcur as isize + d).clamp(0, n as isize - 1) as usize;
        }
    }

    /// New-file line number under the cursor of the Changes diff (for $EDITOR).
    pub fn cdiff_line(&mut self) -> u32 {
        let Some((side, e)) = self.cdiff_file() else { return 1 };
        let wd = self.work_diff(side, &e.path);
        let Ok(Some(fd)) = wd.as_ref() else { return 1 };
        let picks = Self::picks(fd);
        picks
            .get(self.dcur.min(picks.len().saturating_sub(1)))
            .and_then(|&(h, l)| {
                let line = &fd.hunks[h].lines[l];
                line.new.or(line.old)
            })
            .unwrap_or(1)
    }

    /// Mouse wheel: scroll the view without changing the selection.
    fn scroll_view(&mut self, focus: Focus, d: isize) {
        let add = |v: usize| (v as isize + d).max(0) as usize;
        match focus {
            Focus::Refs => {
                self.side_follow = false;
                self.side_off = add(self.side_off).min(self.side.len().saturating_sub(1));
            }
            Focus::Commits => {
                self.follow = false;
                self.off = add(self.off).min(self.data.commits.len().saturating_sub(1));
            }
            Focus::Files => {
                if let Some(t) = &mut self.tree {
                    t.off = (t.off as isize + d).max(0) as usize;
                } else {
                    self.file_off = add(self.file_off);
                }
            }
            Focus::Diff => self.move_in(Focus::Diff, d),
            Focus::Unstaged => {
                self.ch_follow = false;
                self.off_u = add(self.off_u);
            }
            Focus::Staged => {
                self.ch_follow = false;
                self.off_s = add(self.off_s);
            }
            Focus::CDiff => {
                if let Some(cv) = &mut self.conflict {
                    cv.off = (cv.off as isize + d).max(0) as usize;
                } else {
                    self.cd_off = add(self.cd_off);
                }
            }
        }
    }

    pub fn panels(&self) -> Vec<Focus> {
        let sb = self.sidebar_visible;
        match (self.view, self.zoom) {
            (View::Log, 2) => vec![Focus::Diff],
            (View::Log, 1) => vec![Focus::Files, Focus::Diff],
            (View::Changes, 2) => vec![Focus::CDiff],
            (View::Changes, 1) => {
                let mut v = vec![Focus::Staged, Focus::Unstaged, Focus::CDiff];
                if self.staged_folded() {
                    v.remove(0);
                }
                v
            }
            (View::Log, _) => {
                let mut v = vec![Focus::Commits, Focus::Files, Focus::Diff];
                if self.commits_folded {
                    v.remove(0);
                }
                if sb {
                    v.insert(0, Focus::Refs);
                }
                v
            }
            (View::Changes, _) => {
                let mut v = vec![Focus::Staged, Focus::Unstaged, Focus::CDiff];
                if self.staged_folded() {
                    v.remove(0);
                }
                if sb {
                    v.insert(0, Focus::Refs);
                }
                v
            }
        }
    }

    fn cycle(&mut self, d: isize) {
        let ps = self.panels();
        let i = ps.iter().position(|p| *p == self.focus).unwrap_or(0) as isize;
        self.focus = ps[(i + d).rem_euclid(ps.len() as isize) as usize];
        self.note_side();
    }

    /// Remember which list the Changes diff follows.
    fn note_side(&mut self) {
        match self.focus {
            Focus::Unstaged => self.last_side = Side::Unstaged,
            Focus::Staged => self.last_side = Side::Staged,
            _ => {}
        }
    }

    pub fn set_zoom(&mut self, z: u8) {
        let z = z.min(if self.tree.is_some() && self.view == View::Log { 1 } else { 2 });
        if z == self.zoom {
            if z == 2 {
                self.toast("Already full screen");
            }
            return;
        }
        // keep the same file when going in and out of full screen
        if self.view == View::Log {
            if z == 2 {
                self.rev_goto = Some(self.file_sel);
            } else if self.zoom == 2 {
                self.file_sel = self.rev_heads.iter().filter(|&&h| h <= self.rev_off + 1).count().saturating_sub(1);
            }
        }
        self.zoom = z;
        self.rev_off = 0;
        self.graph_cache = None;
        let diff = if self.view == View::Log { Focus::Diff } else { Focus::CDiff };
        if z > 0 || !self.panels().contains(&self.focus) {
            self.focus = diff;
        }
        self.toast(match z {
            _ if self.tree.is_some() && self.view == View::Log => {
                if z == 0 {
                    "Normal view"
                } else {
                    "Big view"
                }
            }
            0 => "Normal view",
            1 => "Review: big diff",
            _ => "Review: full screen",
        });
    }

    fn jump_panel(&mut self, n: u8) {
        // a panel that the review zoom shows too is just focused — the zoom stays; only a
        // panel it hides (the sidebar, [3] Commits, the other screen) leaves the review
        let ps = self.panels();
        let shown_here = match n {
            2 => self.view == View::Changes && ps.iter().any(|p| matches!(p, Focus::Staged | Focus::Unstaged)),
            4 => self.view == View::Log && ps.contains(&Focus::Files),
            5 => true,
            _ => false,
        };
        if !shown_here && self.zoom > 0 {
            self.set_zoom(0);
        }
        match n {
            1 => {
                self.sidebar_visible = true;
                self.focus = Focus::Refs;
            }
            2 => {
                if self.view == View::Changes && self.focus == Focus::Unstaged && self.staged_folded() {
                    // Staged is folded: stay in Unstaged
                } else if self.view == View::Changes && self.focus == Focus::Unstaged {
                    self.focus = Focus::Staged;
                } else if self.view == View::Changes && self.focus == Focus::Staged {
                    self.focus = Focus::Unstaged;
                } else {
                    self.exec(Act::ViewChanges);
                }
                self.note_side();
            }
            3 => {
                self.view = View::Log;
                self.commits_folded = false;
                self.focus = Focus::Commits;
            }
            4 => {
                self.view = View::Log;
                self.focus = Focus::Files;
            }
            _ => self.focus = if self.view == View::Log { Focus::Diff } else { Focus::CDiff },
        }
    }

    /// `]` / `[` in the diff: next / previous file.
    fn step_file(&mut self, d: isize) {
        if self.zoom == 2 && self.view == View::Log {
            let off = self.rev_off;
            let t = if d > 0 { self.rev_heads.iter().copied().find(|&h| h > off) } else { self.rev_heads.iter().copied().rev().find(|&h| h < off).or(Some(0)) };
            match t {
                Some(t) => self.rev_off = t,
                None => self.toast("Last file"),
            }
            return;
        }
        if let Some(t) = &mut self.tree {
            match t.ft.step_file(t.sel, d) {
                Some(i) => {
                    t.sel = i;
                    self.diff_off = 0;
                }
                None => self.toast(if d > 0 { "Last file" } else { "First file" }),
            }
            return;
        }
        // next / previous file in the order shown (folders are skipped)
        let mut i = self.file_row as isize + d;
        while i >= 0 && (i as usize) < self.file_rows.len() {
            if let crate::filetree::PRow::File { idx, .. } = self.file_rows[i as usize] {
                self.file_row = i as usize;
                self.file_sel = idx;
                self.file_sel_seen = idx;
                self.diff_off = 0;
                return;
            }
            i += d;
        }
        self.toast(if d > 0 { "Last file" } else { "First file" });
    }

    /// The Files cursor is on a folder of the commit's file tree.
    pub fn file_on_dir(&self) -> Option<&crate::filetree::PRow> {
        if self.tree.is_some() {
            return None;
        }
        self.file_rows.get(self.file_row).filter(|r| matches!(r, crate::filetree::PRow::Dir { .. }))
    }

    fn toggle_file_dir(&mut self, row: usize) -> bool {
        if let Some(crate::filetree::PRow::Dir { path, .. }) = self.file_rows.get(row) {
            let p = path.clone();
            if !self.log_closed.remove(&p) {
                self.log_closed.insert(p);
            }
            self.file_row = row;
            return true;
        }
        false
    }

    /// `]` / `[` in the Changes diff: next / previous file of the list.
    fn step_change_file(&mut self, d: isize) {
        let side = self.last_side;
        let items = self.items(side);
        let cur = self.sel_index(side).unwrap_or(0) as isize;
        let mut i = cur + d;
        while i >= 0 && (i as usize) < items.len() {
            if !items[i as usize].is_dir() {
                return self.select_item(side, i as usize);
            }
            i += d;
        }
        self.toast(if d > 0 { "Last file" } else { "First file" });
    }

    fn diff_enter(&mut self) {
        if self.zoom < 2 {
            return self.set_zoom(self.zoom + 1);
        }
        if self.view == View::Changes {
            if let Some((_, e)) = self.cdiff_file() {
                let line = self.cdiff_line();
                self.open_editor = Some((e.path, line));
            }
            return;
        }
        // full screen: open the file under the top of the page in the editor
        let Some(d) = self.selected_diff() else { return };
        let Ok(files) = d.as_ref() else { return };
        let fi = self.rev_heads.iter().filter(|&&h| h <= self.rev_off + 1).count().saturating_sub(1);
        if let Some(f) = files.get(fi) {
            let line = f.hunks.first().map(|h| h.new_start.max(1)).unwrap_or(1);
            self.open_editor = Some((f.path.clone(), line));
        }
    }

    pub fn open_blame(&mut self) {
        if self.file_on_dir().is_some() {
            return self.toast("Select a file (not a folder)");
        }
        let Some(c) = self.detail_commit() else { return };
        let rev = c.id;
        let path = if let Some(t) = &self.tree {
            t.ft.file_at(t.sel).cloned()
        } else {
            match self.selected_diff().as_deref() {
                Some(Ok(f)) => f.get(self.file_sel).filter(|f| f.status != 'D').map(|f| f.path.clone()),
                _ => None,
            }
        };
        let Some(path) = path else { return self.toast("Select a file first (deleted files have no blame)") };
        let binary = match self.selected_diff().as_deref() {
            Some(Ok(f)) => f.iter().any(|f| f.path == path && f.binary),
            _ => false,
        };
        if binary {
            return self.toast("Binary file — no blame");
        }
        match gitcli::blame(&self.data.workdir, &rev, &path) {
            Ok(lines) => self.blame = Some(BlameView { path, rev: rev.to_hex_with_len(7).to_string(), lines, off: 0 }),
            Err(e) => self.toast(format!("blame failed: {e}")),
        }
    }

    pub fn open_history(&mut self) {
        if self.file_on_dir().is_some() {
            return self.toast("Select a file (not a folder)");
        }
        let path = if let Some(t) = &self.tree {
            t.ft.file_at(t.sel).cloned()
        } else {
            match self.selected_diff().as_deref() {
                Some(Ok(f)) => f.get(self.file_sel).map(|f| f.path.clone()),
                _ => None,
            }
        };
        let Some(path) = path else { return };
        // --follow: also the commits from before a rename
        let mut ids = gitcli::log_ids(&self.data.workdir, &["--follow", "--", &path]);
        if let (Ok(set), Ok(all)) = (&mut ids, gitcli::log_ids(&self.data.workdir, &["--all", "--", &path])) {
            set.extend(all);
        }
        self.want_file = Some(path.clone());
        match ids {
            Ok(set) => {
                let n = set.len();
                self.history = Some((path.clone(), set));
                self.focus = Focus::Commits;
                self.toast(format!("{n} commits touch {path}"));
            }
            Err(e) => self.toast(format!("history failed: {e}")),
        }
    }

    pub fn toggle_tree(&mut self) {
        if self.tree.take().is_some() {
            return;
        }
        if self.zoom == 2 {
            self.set_zoom(1);
        }
        let Some(c) = self.detail_commit() else { return };
        let rev = c.id;
        match gitcli::ls_tree(&self.data.workdir, &rev) {
            Ok(files) => self.tree = Some(TreeView { rev, ft: FileTree::new(files), sel: 0, off: 0, content: None }),
            Err(e) => self.toast(format!("ls-tree failed: {e}")),
        }
        self.diff_off = 0;
    }

    /// Path of the file selected in the Log view's Files panel.
    fn log_file_path(&mut self) -> Option<String> {
        if let Some(t) = &self.tree {
            return t.ft.file_at(t.sel).cloned();
        }
        match self.selected_diff().as_deref() {
            Some(Ok(f)) => f.get(self.file_sel).map(|f| f.path.clone()),
            _ => None,
        }
    }

    // ---------------------------------------------------------------- keys

    /// Feed keys as if typed (snapshot testing). Tokens split on spaces; `<Enter>` `<Esc>` `<Tab>`
    /// `<Up>` `<Down>` `<Left>` `<Right>` `<PgDn>` `<PgUp>` `<Space>` `<BS>` `<S-Tab>` are named
    /// keys, `^d` is Ctrl+d, `M-x` is Alt+x; anything else is typed character by character.
    /// Feed keys as if typed (snapshot testing). Spaces separate keys; `<Enter>` `<Esc>` `<Tab>`
    /// `<S-Tab>` `<Up>` `<Down>` `<Left>` `<Right>` `<PgDn>` `<PgUp>` `<Home>` `<End>` `<Space>`
    /// `<BS>` are named keys (also inside a word: `fix<Space>bug`), `^d` is Ctrl+d, `M-x` is Alt+x.
    pub fn press(&mut self, keys: &str) {
        for tok in keys.split(' ').filter(|t| !t.is_empty()) {
            if let Some(c) = tok.strip_prefix('^').and_then(|r| r.chars().next()).filter(|_| tok.chars().count() == 2) {
                self.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
            } else if let Some(c) = tok.strip_prefix("M-").and_then(|r| r.chars().next()).filter(|_| tok.chars().count() == 3) {
                self.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
            } else {
                let mut rest = tok;
                while !rest.is_empty() {
                    let named = [
                        ("<Enter>", KeyCode::Enter),
                        ("<Esc>", KeyCode::Esc),
                        ("<Tab>", KeyCode::Tab),
                        ("<S-Tab>", KeyCode::BackTab),
                        ("<Up>", KeyCode::Up),
                        ("<Down>", KeyCode::Down),
                        ("<Left>", KeyCode::Left),
                        ("<Right>", KeyCode::Right),
                        ("<PgDn>", KeyCode::PageDown),
                        ("<PgUp>", KeyCode::PageUp),
                        ("<Home>", KeyCode::Home),
                        ("<End>", KeyCode::End),
                        ("<Space>", KeyCode::Char(' ')),
                        ("<BS>", KeyCode::Backspace),
                    ]
                    .into_iter()
                    .find(|(n, _)| rest.starts_with(n));
                    match named {
                        Some((n, code)) => {
                            self.on_key(KeyEvent::new(code, KeyModifiers::NONE));
                            rest = &rest[n.len()..];
                        }
                        None => {
                            let c = rest.chars().next().expect("non-empty");
                            self.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
                            rest = &rest[c.len_utf8()..];
                        }
                    }
                }
            }
            self.sel_changed = Instant::now() - SETTLE;
            self.drain_background();
            self.maybe_load_more();
            self.wait_loader();
        }
    }

    /// Snapshot testing: finish loading history pages synchronously.
    fn wait_loader(&mut self) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.loader.is_some() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            self.drain_loader();
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) {
        self.text_sel = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if self.palette.is_some() {
            return self.palette_key(k);
        }
        if !self.popups.is_empty() {
            return self.popup_key(k);
        }
        if self.start {
            return self.key_start(k);
        }
        let page = self.page.max(1) as isize;
        if let Some(b) = &mut self.blame {
            let n = b.lines.len();
            match k.code {
                KeyCode::Esc | KeyCode::Char('q' | 'Q') | KeyCode::Char('B') | KeyCode::Enter => self.blame = None,
                KeyCode::Down => b.off = (b.off + 1).min(n.saturating_sub(1)),
                KeyCode::Up => b.off = b.off.saturating_sub(1),
                KeyCode::PageDown | KeyCode::Char(' ') => b.off = (b.off + 20).min(n.saturating_sub(1)),
                KeyCode::PageUp => b.off = b.off.saturating_sub(20),
                _ => {}
            }
            return;
        }
        if let Some(s) = &mut self.search
            && s.typing
        {
            match k.code {
                KeyCode::Esc => self.search = None,
                KeyCode::Enter => self.finish_search(),
                KeyCode::Tab => {
                    s.mode = if s.mode == SearchMode::Text { SearchMode::Content } else { SearchMode::Text };
                    s.content_hits = None;
                }
                KeyCode::Backspace => {
                    s.q.pop();
                }
                KeyCode::Char(c) if !ctrl => s.q.push(c),
                _ => {}
            }
            return;
        }

        // movement works the same everywhere
        let nav = match k.code {
            KeyCode::Down if !ctrl => Some(1),
            KeyCode::Up if !ctrl => Some(-1),
            KeyCode::PageDown => Some(page),
            KeyCode::PageUp => Some(-page),
            KeyCode::Char('d') if ctrl => Some(page / 2),
            KeyCode::Char('u') if ctrl => Some(-page / 2),
            KeyCode::Home => Some(isize::MIN / 2),
            KeyCode::End => Some(isize::MAX / 2),
            KeyCode::Char('g') if self.focus != Focus::Commits && !self.on_stash() => Some(isize::MIN / 2),
            KeyCode::Char('G') if self.focus != Focus::Commits => Some(isize::MAX / 2),
            _ => None,
        };
        if let Some(d) = nav {
            return self.move_in(self.focus, d);
        }
        if k.code == KeyCode::Esc && self.zoom > 0 && self.vstart.is_none() && self.range_f.is_none() {
            return self.set_zoom(0);
        }
        // Ctrl+letter is always global (Ctrl+R = recent repos, not reword)
        let handled = ctrl
            || match self.focus {
            Focus::Refs => self.key_refs(&k),
            Focus::Commits => self.key_commits(&k),
            Focus::Files => self.key_files(&k),
            Focus::Diff => self.key_diff(&k),
            Focus::Unstaged => self.key_list(Side::Unstaged, &k),
            Focus::Staged => self.key_list(Side::Staged, &k),
                Focus::CDiff => self.key_cdiff(&k),
            };
        if !handled || ctrl {
            self.key_global(&k);
        }
    }

    fn key_global(&mut self, k: &KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let act = match k.code {
            KeyCode::Char('q' | 'Q') => Act::Quit, // Q too: Caps Lock on
            // `/` searches commits from any panel that doesn't use it itself
            KeyCode::Char('/') if !ctrl => return self.start_search(),
            KeyCode::Char('?') => Act::Help,
            KeyCode::Char(':') => Act::Palette,
            KeyCode::Char('p') if ctrl => Act::Palette,
            KeyCode::Char('r') if ctrl => Act::RecentRepos,
            KeyCode::Char('l') if ctrl => Act::ResetLayout,
            KeyCode::Char(c @ '1'..='5') => return self.jump_panel(c as u8 - b'0'),
            KeyCode::Tab | KeyCode::Right => return self.cycle(1),
            KeyCode::BackTab | KeyCode::Left => return self.cycle(-1),
            KeyCode::Char('@') => Act::ToggleCmdLog,
            KeyCode::Char('`') => Act::ToggleChangesTree,
            KeyCode::Char('\\') => Act::ToggleSidebar,
            KeyCode::Char('|') => {
                self.split = !self.split;
                return self.toast(if self.split { "Diff: split" } else { "Diff: unified" });
            }
            KeyCode::Char('w') => {
                self.sel_changed = Instant::now() - SETTLE;
                Act::ToggleWs
            }
            KeyCode::Char('+') => Act::Zoom(self.zoom + 1),
            KeyCode::Char('_') => Act::Zoom(self.zoom.saturating_sub(1)),
            KeyCode::Char('z') => Act::Undo,
            KeyCode::Char('Z') => Act::Redo,
            KeyCode::Char('f') => Act::Fetch,
            KeyCode::Char('p') => Act::Pull { rebase: false },
            KeyCode::Char('P') => Act::Push { branch: self.data.head_branch.clone(), force: false, tags: false },
            KeyCode::Char('b') => Act::NewBranchForm(None),
            KeyCode::Char('m') => Act::MergeForm(self.ctx_ref()),
            KeyCode::Char('r') => Act::RebaseForm(self.ctx_ref()),
            KeyCode::Char('s') => Act::StashForm,
            KeyCode::Char('S') => Act::StashApply(0, true),
            KeyCode::Char('c') => Act::CommitForm(false),
            KeyCode::Char('A') => Act::CommitForm(true),
            KeyCode::Char('o') => Act::OpenPr(self.ctx_branch()),
            KeyCode::Char('M') => Act::OpMenu,
            KeyCode::Char('D') => Act::DiscardMenu,
            KeyCode::Char('x') => return self.open_menu(),
            KeyCode::Esc => {
                if self.blame.is_some() {
                    self.blame = None;
                } else if self.tree.is_some() && self.focus != Focus::Commits {
                    self.tree = None;
                } else if self.range_log.take().is_some() || self.compare_a.take().is_some() || self.history.take().is_some() || self.search.take().is_some() {
                    self.toast("Cleared");
                } else if self.stash_commit.take().is_some() {
                    self.sel_changed = Instant::now() - SETTLE;
                } else {
                    match self.focus {
                        Focus::Diff => self.focus = Focus::Files,
                        Focus::Files => self.focus = Focus::Commits,
                        Focus::CDiff => self.focus = self.last_side.focus(),
                        _ => {}
                    }
                }
                return;
            }
            _ => return,
        };
        self.exec(act);
    }

    /// Rewriting a commit that is already on the remote: ask first (it needs a force push).
    fn if_pushed(&self, id: ObjectId, what: &str, act: Act) -> Act {
        let up = self.data.head_branch.as_ref().and_then(|b| self.data.upstreams.get(b)).map(|u| u.short.clone());
        match up {
            Some(u) if git::run(&self.data.workdir, &["merge-base", "--is-ancestor", &id.to_string(), &u]).ok => confirm(
                format!("{what} a pushed commit?"),
                vec![format!("This commit is already on {u}."), "Rewriting it means pushing with force-with-lease afterwards.".into()],
                what,
                true,
                act,
            ),
            _ => act,
        }
    }

    fn on_stash(&self) -> bool {
        self.focus == Focus::Refs && matches!(self.side.get(self.side_sel), Some(SideItem::Stash(_)))
    }

    pub fn ctx_ref(&self) -> Option<String> {
        if let Some((n, _)) = self.sel_ref() {
            // merging / rebasing onto the branch you're on makes no sense: no preselection
            return (self.data.head_branch.as_deref() != Some(n.as_str())).then_some(n);
        }
        let id = self.sel_commit()?;
        if Some(id) == self.data.head_id {
            return None;
        }
        self.data.refs.iter().filter(|r| r.kind != RefKind::Tag).find(|r| r.target == id).map(|r| r.name.clone()).or_else(|| Some(id.to_string()))
    }

    pub fn ctx_branch(&self) -> Option<String> {
        if let Some((n, RefKind::Local)) = self.sel_ref() {
            return Some(n);
        }
        if self.view == View::Log
            && let Some(id) = self.sel_commit()
            && let Some(r) = self.data.refs.iter().find(|r| r.kind == RefKind::Local && r.target == id)
        {
            return Some(r.name.clone());
        }
        self.data.head_branch.clone()
    }

    fn key_refs(&mut self, k: &KeyEvent) -> bool {
        if k.code == KeyCode::Char('/') {
            self.start_search();
            return true;
        }
        // `-` closes the group the row is in and moves up to it (← / → stay "change panel",
        // like everywhere else); Enter on a group's row opens / closes it
        if k.code == KeyCode::Char('-') && self.side_close_group() {
            return true;
        }
        let Some(it) = self.side.get(self.side_sel).cloned() else { return false };
        let code = k.code;
        let act = match (&it, code) {
            // from the sidebar these only switch the screen; the cursor stays in the sidebar
            (SideItem::Parent, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.exec(Act::OpenParent);
                return true;
            }
            (SideItem::Changes | SideItem::AllCommits, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.exec(if matches!(it, SideItem::Changes) { Act::ViewChanges } else { Act::ViewLog });
                self.focus = Focus::Refs;
                return true;
            }
            (SideItem::Header { .. } | SideItem::Folder { .. } | SideItem::Remote { .. }, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.toggle_side(self.side_sel);
                return true;
            }
            (SideItem::Header { key, .. }, KeyCode::Char('n')) if key == "sec:worktrees" => Act::WorktreeForm,
            (SideItem::Header { key, .. }, KeyCode::Char('n')) if key == "sec:remotes" => Act::RemoteAddForm,
            (SideItem::Remote { name, .. }, _) => match code {
                KeyCode::Char('h') => Act::ToggleRemoteGraph(name.clone()),
                KeyCode::Char('n') => Act::RemoteAddForm,
                KeyCode::Char('f') => Act::RemoteFetch(name.clone()),
                KeyCode::Char('R') => Act::RemoteEditForm(name.clone()),
                KeyCode::Char('d') => Act::RemoteRemove(name.clone()),
                KeyCode::Char('o') => Act::OpenWeb(crate::popup::Web::Remote(name.clone())),
                KeyCode::Char('D') => Act::SetPushDefault(name.clone(), None),
                KeyCode::Char('P') => Act::PushAllBranches(name.clone()),
                KeyCode::Char('S') => Act::SignOut(name.clone()),
                KeyCode::Char('y') => match self.remote_url(name) {
                    Some(u) => Act::Copy(u),
                    None => return false,
                },
                _ => return false,
            },
            (SideItem::Header { key, .. }, KeyCode::Char('n')) if key == "sec:subs" => Act::SubAddForm,
            (SideItem::Header { key, .. }, KeyCode::Char('u')) if key == "sec:subs" => Act::SubUpdate(None),
            (SideItem::Ref { idx, .. }, _) => {
                let r = self.data.refs[*idx].clone();
                let n = r.name.clone();
                let is_cur = self.data.head_branch.as_deref() == Some(n.as_str());
                match code {
                    KeyCode::Enter => {
                        self.view = View::Log;
                        self.focus = Focus::Commits;
                        if !self.data.index.contains_key(&r.target) {
                            self.toast(if !self.scope_all {
                                "Hidden — only the current branch is shown"
                            } else if self.loader.is_some() {
                                "Loading older history…"
                            } else {
                                "That ref is not in the history"
                            });
                        }
                        return true;
                    }
                    KeyCode::Char(' ') if r.kind == RefKind::Tag => {
                        confirm(format!("Checkout tag {n}?"), vec!["HEAD will be detached.".into()], "Checkout", false, Act::Checkout(n))
                    }
                    KeyCode::Char(' ') if is_cur => {
                        self.toast("Already on this branch");
                        return true;
                    }
                    KeyCode::Char(' ') => Act::Checkout(n),
                    KeyCode::Char('d') => match r.kind {
                        RefKind::Local => Act::DeleteBranch(n),
                        RefKind::Remote => confirm("Delete remote branch?", vec![crate::menus::remote_delete_cmd(&n), "This affects everyone using the remote.".into()], "Delete", true, Act::DeleteRemoteBranch(n)),
                        RefKind::Tag => confirm(format!("Delete tag {n}?"), vec!["The local tag will be deleted.".into()], "Delete", true, Act::DeleteTag(n)),
                    },
                    KeyCode::Char('R') if r.kind == RefKind::Local => Act::RenameBranchForm(n),
                    // a new branch starts at the selected ref (not at HEAD)
                    KeyCode::Char('b') => Act::NewBranchForm(Some(r.target)),
                    KeyCode::Char('y') => Act::Copy(n),
                    KeyCode::Char('=') if !is_cur => Act::CompareWith(n),
                    KeyCode::Char('o') if r.kind == RefKind::Local => Act::OpenPr(Some(n)),
                    KeyCode::Char('P') if r.kind == RefKind::Tag => Act::PushTag(n),
                    KeyCode::Char('P') if r.kind == RefKind::Local => Act::Push { branch: Some(n), force: false, tags: false },
                    _ => return false,
                }
            }
            (SideItem::Stash(i), _) => {
                let i = *i;
                match code {
                    KeyCode::Char(' ') => Act::StashApply(i, false),
                    KeyCode::Char('g') => Act::StashApply(i, true),
                    KeyCode::Enter => Act::StashView(i),
                    KeyCode::Char('R') => Act::StashRenameForm(i),
                    KeyCode::Char('d') => confirm(format!("Drop stash@{{{i}}}?"), vec![self.stashes.get(i).map(|s| s.msg.clone()).unwrap_or_default(), "Deleted permanently.".into()], "Drop", true, Act::StashDrop(i)),
                    _ => return false,
                }
            }
            (SideItem::Worktree(i), _) => {
                let Some(w) = self.worktrees.get(*i).cloned() else { return false };
                match code {
                    KeyCode::Enter | KeyCode::Char(' ') if w.current => {
                        self.toast("You are in this worktree");
                        return true;
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => Act::WorktreeOpen(w.path),
                    KeyCode::Char('n') => Act::WorktreeForm,
                    KeyCode::Char('y') => Act::Copy(w.path.display().to_string()),
                    KeyCode::Char('d') if !w.main && !w.current => confirm("Remove worktree?", vec![w.path.display().to_string()], "Remove", true, Act::WorktreeRemove(w.path, false)),
                    _ => return false,
                }
            }
            (SideItem::Submodule(i), _) => {
                let Some(s) = self.submodules.get(*i).cloned() else { return false };
                match code {
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        self.open_menu();
                        return true;
                    }
                    KeyCode::Char('u') => Act::SubUpdate(Some(s.path)),
                    KeyCode::Char('o') => Act::SubOpen(s.path),
                    KeyCode::Char('y') => Act::Copy(s.path),
                    KeyCode::Char('n') => Act::SubAddForm,
                    KeyCode::Char('d') => confirm("Remove submodule?", vec![s.path.clone()], "Remove", true, Act::SubRemove(s.path)),
                    _ => return false,
                }
            }
            _ => return false,
        };
        self.exec(act);
        true
    }

    /// Open the search box of the graph (from any panel: `/`, the sidebar row, a click).
    pub fn start_search(&mut self) {
        self.view = View::Log;
        self.commits_folded = false; // the results are shown there
        if self.zoom > 0 {
            self.set_zoom(0);
        }
        self.focus = Focus::Commits;
        self.search = Some(Search { q: String::new(), typing: true, mode: SearchMode::Text, content_hits: None, jumped: None });
    }

    fn key_commits(&mut self, k: &KeyEvent) -> bool {
        if k.code == KeyCode::Char('/') {
            self.start_search();
            return true;
        }
        let Some(c) = self.data.commits.get(self.sel).cloned() else { return false };
        let h = c.id;
        if let Some(a) = self.range_log {
            let ids = self.range_ids(a);
            let act = match k.code {
                KeyCode::Char('C') => Act::CherryPick(ids),
                KeyCode::Char('R') => Act::Revert(ids),
                KeyCode::Char('y') => Act::Copy(ids.iter().map(|i| i.to_hex_with_len(7).to_string()).collect::<Vec<_>>().join(" ")),
                KeyCode::Char('v') | KeyCode::Esc => {
                    self.range_log = None;
                    return true;
                }
                _ => return false,
            };
            self.exec(act);
            return true;
        }
        if self.status.bisecting {
            match k.code {
                KeyCode::Char('G') => {
                    self.exec(Act::BisectMark(true));
                    return true;
                }
                KeyCode::Char('B') => {
                    self.exec(Act::BisectMark(false));
                    return true;
                }
                _ => {}
            }
        }
        let act = match k.code {
            KeyCode::Enter => {
                self.focus = Focus::Files;
                return true;
            }
            KeyCode::Char('/') => {
                self.start_search();
                return true;
            }
            KeyCode::Char('n') if self.filtering() => {
                self.jump_match(1, false);
                return true;
            }
            KeyCode::Char('N') if self.filtering() => {
                self.jump_match(-1, false);
                return true;
            }
            KeyCode::Char('a') => Act::ToggleScope,
            KeyCode::Char('=') => Act::ToggleCompare,
            KeyCode::Char('v') => Act::RangeLog,
            KeyCode::Char(' ') => match self.checkout_targets(h).as_slice() {
                [] if Some(h) == self.data.head_id => {
                    self.toast("This commit is already checked out");
                    return true;
                }
                [] => crate::menus::detach_confirm(h, &c.short),
                [one] => Act::Checkout(one.clone()),
                many => {
                    self.checkout_menu(h, &c.short, many);
                    return true;
                }
            },
            KeyCode::Char('u') if Some(h) == self.data.head_id => {
                self.toast("This commit is already checked out");
                return true;
            }
            KeyCode::Char('u') => crate::menus::detach_confirm(h, &c.short),
            KeyCode::Char('b') => Act::NewBranchForm(Some(h)),
            KeyCode::Char('T') => Act::TagForm(h),
            KeyCode::Char('C') => Act::CherryPick(vec![h]),
            KeyCode::Char('R') => Act::Revert(vec![h]),
            KeyCode::Char('r') => Act::Reword(h),
            KeyCode::Char('s') => self.if_pushed(h, "Squash", Act::Squash(h, false)),
            KeyCode::Char('F') => self.if_pushed(h, "Fixup", Act::Squash(h, true)),
            KeyCode::Char('d') => confirm("Drop commit?", vec![format!("{} {} will be removed from the branch (undo brings it back).", c.short, c.summary)], "Drop", true, Act::Drop(h)),
            KeyCode::Char('J') => self.if_pushed(h, "Move", Act::MoveCommit(h, 1)),
            KeyCode::Char('K') => self.if_pushed(h, "Move", Act::MoveCommit(h, -1)),
            KeyCode::Char('A') => Act::AmendInto(h),
            KeyCode::Char('E') => self.if_pushed(h, "Split", Act::Split(h)),
            KeyCode::Char('B') => Act::BisectStart(h),
            KeyCode::Char('g') if Some(h) == self.data.head_id => {
                self.toast("This is already HEAD");
                return true;
            }
            KeyCode::Char('g') => Act::ResetForm(h),
            KeyCode::Char('G') => {
                self.move_in(Focus::Commits, isize::MAX / 2);
                return true;
            }
            KeyCode::Char('i') if Some(h) == self.data.head_id => {
                self.toast("Pick an older commit — the rebase starts after it");
                return true;
            }
            KeyCode::Char('i') => Act::IRebase(h),
            KeyCode::Char('y') => Act::Copy(h.to_string()),
            KeyCode::Char('I') => Act::CommitInfo(h),
            KeyCode::Char('}') => {
                self.move_in(Focus::Commits, 1);
                return true;
            }
            KeyCode::Char('{') => {
                self.move_in(Focus::Commits, -1);
                return true;
            }
            _ => return false,
        };
        self.exec(act);
        true
    }

    fn key_files(&mut self, k: &KeyEvent) -> bool {
        match k.code {
            KeyCode::Enter | KeyCode::Char(' ') => {
                // a folder opens / closes; on a file Enter goes to its diff / content
                let toggled = match &mut self.tree {
                    Some(t) => t.ft.toggle(t.sel),
                    None => self.toggle_file_dir(self.file_row),
                };
                if !toggled && k.code == KeyCode::Enter {
                    self.focus = Focus::Diff;
                }
            }
            KeyCode::Char('t') => self.toggle_tree(),
            KeyCode::Char('I') if self.tree.is_none() => {
                if let Some(id) = self.detail_commit().map(|c| c.id) {
                    self.exec(Act::CommitInfo(id));
                }
            }
            KeyCode::Char('B') => self.open_blame(),
            KeyCode::Char('H') => self.open_history(),
            KeyCode::Char(']') => self.step_file(1),
            KeyCode::Char('[') => self.step_file(-1),
            KeyCode::Char('}') => self.move_in(Focus::Commits, 1),
            KeyCode::Char('{') => self.move_in(Focus::Commits, -1),
            KeyCode::Char('y') => {
                if let Some(p) = self.log_file_path() {
                    self.exec(Act::Copy(p));
                }
            }
            KeyCode::Char('e') => {
                if let Some(p) = self.log_file_path() {
                    self.open_editor = Some((p, 1));
                }
            }
            KeyCode::Esc if self.tree.is_some() => self.tree = None,
            _ => return false,
        }
        true
    }

    fn key_diff(&mut self, k: &KeyEvent) -> bool {
        match k.code {
            KeyCode::Enter => self.diff_enter(),
            KeyCode::Char(']') => self.step_file(1),
            KeyCode::Char('[') => self.step_file(-1),
            KeyCode::Char('}') => self.move_in(Focus::Commits, 1),
            KeyCode::Char('{') => self.move_in(Focus::Commits, -1),
            KeyCode::Char('B') => self.open_blame(),
            KeyCode::Char('H') => self.open_history(),
            _ => return false,
        }
        true
    }

    fn key_list(&mut self, side: Side, k: &KeyEvent) -> bool {
        self.last_side = side;
        let it = self.cur_item(side);
        match k.code {
            KeyCode::Enter => match &it {
                Some(CItem::Dir { key, .. }) => self.toggle_dir(side, key),
                Some(_) => self.focus = Focus::CDiff,
                None => {}
            },
            KeyCode::Right if matches!(&it, Some(CItem::Dir { closed: true, .. })) => {
                if let Some(CItem::Dir { key, .. }) = &it {
                    self.toggle_dir(side, key);
                }
            }
            KeyCode::Left if matches!(&it, Some(CItem::Dir { closed: false, .. })) => {
                if let Some(CItem::Dir { key, .. }) = &it {
                    self.toggle_dir(side, key);
                }
            }
            KeyCode::Char(' ') => self.toggle_stage(side),
            KeyCode::Char('a') => self.exec(if side.staged() { Act::UnstageAll } else { Act::StageAll }),
            KeyCode::Char('v') => self.exec(Act::ChangesRange),
            KeyCode::Char('F') => self.exec(Act::Absorb),
            KeyCode::Esc if self.range_f.is_some() => self.range_f = None,
            KeyCode::Char('d') if !side.staged() => {
                let paths = self.range_paths(side);
                if paths.is_empty() || paths.iter().all(|p| self.status.get(p).is_some_and(|e| e.conflict)) {
                    return true;
                }
                let what = if paths.len() == 1 { paths[0].clone() } else { format!("{} files", paths.len()) };
                self.exec(confirm("Discard changes?", vec![format!("Unstaged changes in {what} will be deleted permanently.")], "Discard", true, Act::Discard(paths)));
            }
            KeyCode::Char('i') if !side.staged() => match &it {
                Some(CItem::File { entry, .. }) if self.status.entries[*entry].untracked => {
                    let p = self.status.entries[*entry].path.clone();
                    self.exec(Act::Ignore(p));
                }
                Some(CItem::Dir { path, files, .. }) if crate::changes::dir_status(&self.status, path, files, side).0 == '?' => {
                    let p = format!("{path}/");
                    self.exec(Act::Ignore(p));
                }
                _ => self.toast("Only untracked files / folders can be ignored"),
            },
            KeyCode::Char('e') => {
                if let Some(CItem::File { entry, .. }) = &it {
                    let p = self.status.entries[*entry].path.clone();
                    self.open_editor = Some((p, 1));
                }
            }
            KeyCode::Char('y') => {
                if let Some(it) = &it {
                    let p = match it {
                        CItem::Dir { path, .. } => format!("{path}/"),
                        CItem::File { entry, .. } => self.status.entries[*entry].path.clone(),
                    };
                    self.exec(Act::Copy(p));
                }
            }
            KeyCode::Char(']') => self.step_change_file(1),
            KeyCode::Char('[') => self.step_change_file(-1),
            _ => return false,
        }
        true
    }

    fn key_cdiff(&mut self, k: &KeyEvent) -> bool {
        let file = self.cdiff_file();
        if let Some((_, e)) = &file
            && e.conflict
        {
            let p = e.path.clone();
            use crate::changes::Choice;
            match k.code {
                KeyCode::Char('o') => self.pick_block(Some(Choice::Ours)),
                KeyCode::Char('t') => self.pick_block(Some(Choice::Theirs)),
                KeyCode::Char('b') => self.pick_block(Some(Choice::Both)),
                KeyCode::Char('B') => self.pick_block(Some(Choice::BothTheirsFirst)),
                KeyCode::Char('u') => self.pick_block(None),
                KeyCode::Char(' ') => {
                    let deleted = self.conflict_view(&p).is_some_and(|c| c.deleted_note.is_some());
                    if deleted {
                        self.popups.push(Popup::Menu(Menu::new(
                            format!("{p} — deleted on one side"),
                            vec![item("y", "Keep the file (git add)", Act::KeepDeleted(p.clone(), true)), danger("d", "Delete the file (git rm)", Act::KeepDeleted(p, false))],
                        )));
                    } else {
                        self.mark_resolved(&p);
                    }
                }
                KeyCode::Char('e') => self.open_editor = Some((p, 1)),
                KeyCode::Enter => self.diff_enter(),
                KeyCode::Esc => self.focus = self.last_side.focus(),
                _ => return false,
            }
            return true;
        }
        if file.is_none() {
            // a folder: stage / unstage it as a whole
            match k.code {
                KeyCode::Char(' ') => self.toggle_stage(self.last_side),
                KeyCode::Enter => self.diff_enter(),
                KeyCode::Esc => self.focus = self.last_side.focus(),
                _ => return false,
            }
            return true;
        }
        match k.code {
            KeyCode::Char(' ') => self.apply_lines(false, false),
            KeyCode::Char('a') => self.apply_lines(true, false),
            KeyCode::Char('v') => self.exec(Act::LineRange),
            KeyCode::Char('d') => self.ask_discard_lines(),
            KeyCode::Char('e') => {
                let line = self.cdiff_line();
                if let Some((_, e)) = file {
                    self.open_editor = Some((e.path, line));
                }
            }
            KeyCode::Char(']') => self.step_change_file(1),
            KeyCode::Char('[') => self.step_change_file(-1),
            KeyCode::Enter => self.diff_enter(),
            KeyCode::Esc => {
                if self.vstart.take().is_none() {
                    self.focus = self.last_side.focus();
                }
            }
            _ => return false,
        }
        true
    }

    // ---------------------------------------------------------------- mouse

    fn on_mouse(&mut self, m: MouseEvent) {
        let hit = self
            .hits
            .iter()
            .rev()
            .find(|(r, _)| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height)
            .map(|(_, h)| *h);
        match m.kind {
            MouseEventKind::Down(btn @ (MouseButton::Left | MouseButton::Right)) => {
                self.text_sel = None;
                self.drag = None;
                // text can be selected in a panel, or in an info window (commit info, help, reflog)
                let info = matches!(self.popups.last(), Some(Popup::Info(_)));
                if btn == MouseButton::Left && self.blame.is_none() && self.palette.is_none() && (self.popups.is_empty() || info) {
                    let inside = |r: &Rect| m.column > r.x && m.column + 1 < r.right() && m.row > r.y && m.row + 1 < r.bottom();
                    let want = |h: &Hit| if info { matches!(h, Hit::Popup) } else { matches!(h, Hit::Panel(_)) };
                    if let Some((r, _)) = self.hits.iter().rev().find(|(r, h)| want(h) && inside(r)) {
                        self.drag = Some((m.column, m.row, Rect::new(r.x + 1, r.y + 1, r.width - 2, r.height - 2)));
                    }
                }
                let dbl = btn == MouseButton::Left && self.last_click.0.elapsed() < Duration::from_millis(400) && self.last_click.1 == m.column && self.last_click.2 == m.row;
                self.last_click = (Instant::now(), m.column, m.row);
                if self.blame.is_some() {
                    self.blame = None;
                    return;
                }
                if self.palette.is_some() {
                    match hit {
                        Some(Hit::PaletteRow(i)) => {
                            let rows = self.palette_rows();
                            if let Some(p) = &mut self.palette {
                                p.sel = Some(i);
                            }
                            if let Some(r) = rows.get(i).cloned() {
                                self.palette_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                                let _ = r;
                            }
                        }
                        Some(Hit::Popup) => {}
                        _ => self.palette = None,
                    }
                    return;
                }
                if !self.popups.is_empty() {
                    match hit {
                        Some(Hit::Button(ok)) => {
                            let key = match (ok, self.popups.last()) {
                                (true, Some(Popup::Form(_))) => KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
                                (true, _) => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                                (false, _) => KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                            };
                            self.popup_key(key);
                        }
                        Some(Hit::FormField(fi, k)) => {
                            if let Some(Popup::Form(fm)) = self.popups.last_mut()
                                && let Some(fl) = fm.fields.get_mut(fi)
                            {
                                fm.fi = fi;
                                match &mut fl.kind {
                                    FieldKind::Radio(_, sel) => *sel = k,
                                    FieldKind::Check(b) => *b = !*b,
                                    _ => {}
                                }
                            }
                        }
                        // a row of the interactive rebase list: select it (keys change its action)
                        Some(Hit::MenuItem(i)) if matches!(self.popups.last(), Some(Popup::IRebase(_))) => {
                            if let Some(Popup::IRebase(ir)) = self.popups.last_mut() {
                                ir.sel = i;
                            }
                        }
                        Some(Hit::MenuItem(i)) => {
                            if let Some(Popup::Menu(mm)) = self.popups.last_mut() {
                                mm.sel = i;
                            }
                            if let Some(Popup::Ask(a)) = self.popups.last_mut() {
                                a.sel = i;
                            }
                            self.popup_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                        }
                        Some(Hit::Popup) => {}
                        _ => {
                            if matches!(self.popups.last(), Some(Popup::Menu(_) | Popup::Info(_))) {
                                self.popups.pop();
                            }
                        }
                    }
                    return;
                }
                let right = btn == MouseButton::Right;
                // a click outside the search box ends typing there (like Enter: the query stays
                // as a filter, an empty box closes) — keys go back to the panels
                if hit != Some(Hit::SearchBox) && self.search.as_ref().is_some_and(|s| s.typing) {
                    self.finish_search();
                }
                match hit {
                    Some(Hit::Start(i)) => {
                        self.start_sel = i;
                        self.start_open();
                    }
                    Some(Hit::Tab(v)) => self.exec(if v == View::Log { Act::ViewLog } else { Act::ViewChanges }),
                    Some(Hit::Key(code, mods)) => {
                        self.on_key(KeyEvent::new(code, mods));
                    }
                    // clicking the box again edits the current query instead of starting over
                    Some(Hit::SearchBox) => match &mut self.search {
                        Some(s) => {
                            s.typing = true;
                            self.view = View::Log;
                            self.focus = Focus::Commits;
                        }
                        None => self.start_search(),
                    },
                    Some(Hit::ToggleSidebar) => self.exec(Act::ToggleSidebar),
                    Some(Hit::HideCmdLog) => self.exec(Act::ToggleCmdLog),
                    Some(Hit::ResetLayout) => self.exec(Act::ResetLayout),
                    Some(Hit::Fold) => self.exec(Act::Fold),
                    Some(Hit::CommitInfo) => {
                        if let Some(id) = self.detail_commit().map(|c| c.id) {
                            self.exec(Act::CommitInfo(id));
                        }
                    }
                    Some(Hit::Panel(p)) => {
                        self.focus = p;
                        self.note_side();
                        if dbl && matches!(p, Focus::Diff | Focus::CDiff) {
                            self.set_zoom(if self.zoom > 0 { 0 } else { 1 });
                        }
                    }
                    Some(Hit::Side(i)) => {
                        self.focus = Focus::Refs;
                        if self.side.get(i).is_some_and(SideItem::is_decor) {
                            return;
                        }
                        // "‹ parent" is a link: one click goes back
                        if matches!(self.side.get(i), Some(SideItem::Parent)) && !right {
                            return self.exec(Act::OpenParent);
                        }
                        if matches!(self.side.get(i), Some(SideItem::Header { .. } | SideItem::Folder { .. } | SideItem::Remote { .. })) && !right {
                            self.toggle_side(i);
                        } else {
                            self.select_side(i);
                            if dbl {
                                self.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                            }
                        }
                    }
                    Some(Hit::Commit(i)) => {
                        self.focus = Focus::Commits;
                        self.select_commit_idx(i);
                        if dbl {
                            self.focus = Focus::Files;
                        }
                    }
                    Some(Hit::File(i)) => {
                        self.focus = Focus::Files;
                        if let Some(t) = &mut self.tree {
                            t.sel = i;
                            if !right {
                                t.ft.toggle(i);
                            }
                        } else if !self.toggle_file_dir(i) || right {
                            self.file_row = i;
                            if let Some(crate::filetree::PRow::File { idx, .. }) = self.file_rows.get(i) {
                                self.file_sel = *idx;
                                self.file_sel_seen = *idx;
                            }
                            if dbl {
                                self.focus = Focus::Diff;
                            }
                        }
                        self.diff_off = 0;
                    }
                    Some(Hit::CItem(side, i)) => {
                        self.focus = side.focus();
                        self.select_item(side, i);
                        if dbl {
                            match self.cur_item(side) {
                                Some(CItem::Dir { key, .. }) => self.toggle_dir(side, &key),
                                Some(_) => self.toggle_stage(side),
                                None => {}
                            }
                        }
                    }
                    Some(Hit::CLine(i)) => {
                        self.focus = Focus::CDiff;
                        self.dcur = i;
                        if dbl {
                            self.vstart = None;
                            self.apply_lines(false, false);
                        }
                    }
                    Some(Hit::Block(i)) => {
                        self.focus = Focus::CDiff;
                        if let Some(c) = &mut self.conflict {
                            c.cur = i;
                        }
                    }
                    _ => {}
                }
                if right && hit.is_some() {
                    self.open_menu();
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some((x, y, area)) = self.drag else { return };
                let b = (m.column.clamp(area.x, area.right() - 1), m.row.clamp(area.y, area.bottom() - 1));
                if self.text_sel.is_some() || b != (x, y) {
                    self.text_sel = Some(crate::select::Sel { area, a: (x, y), b, copy: false });
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.drag = None;
                if let Some(s) = &mut self.text_sel {
                    s.copy = true;
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                self.text_sel = None;
                let d = if m.kind == MouseEventKind::ScrollDown { 3 } else { -3 };
                if let Some(b) = &mut self.blame {
                    b.off = (b.off as isize + d).clamp(0, b.lines.len().saturating_sub(1) as isize) as usize;
                    return;
                }
                if let Some(Popup::Info(i)) = self.popups.last_mut() {
                    i.off = (i.off as isize + d).max(0) as usize;
                    return;
                }
                if !self.popups.is_empty() || self.palette.is_some() {
                    return;
                }
                let target = match hit {
                    Some(Hit::Panel(p)) => p,
                    Some(Hit::Side(_)) => Focus::Refs,
                    Some(Hit::Commit(_)) => Focus::Commits,
                    Some(Hit::File(_)) => Focus::Files,
                    Some(Hit::CItem(s, _)) => s.focus(),
                    Some(Hit::CLine(_) | Hit::Block(_)) => Focus::CDiff,
                    _ => return,
                };
                self.scroll_view(target, d);
            }
            _ => {}
        }
    }


    /// Snapshot testing: the diffs and line counts asked while drawing have arrived (they are
    /// read on worker threads; a real terminal just draws again when they come).
    pub fn wait_reads(&mut self, max: Duration) -> bool {
        let end = Instant::now() + max;
        let mut waited = false;
        while (!self.diff_wanted.is_empty() || self.counts_rx.is_some() || self.status_rx.is_some() || self.imgs.busy()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
            self.drain_background();
            waited = true;
        }
        waited
    }

    /// Wait for the queued stage / unstage / stash commands, then read the status they left.
    pub fn finish_local(&mut self) {
        if !self.local_busy() {
            return;
        }
        while self.local_busy() {
            match self.job_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(d) => self.job_done(d),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        self.refresh_status();
    }

    /// Snapshot testing: wait until background jobs are done (and handle their results).
    pub fn wait_jobs(&mut self, max: Duration) {
        let end = Instant::now() + max;
        while (!self.job_after.is_empty() || self.status_rx.is_some()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            self.drain_background();
            // git asks something: the next keys answer it
            if matches!(self.popups.last(), Some(Popup::Ask(_))) {
                break;
            }
        }
        self.drain_loader();
    }
}

/// Pass on the file-system events that can change what vegit shows, as (when, touches refs).
/// Changes in folders git ignores are dropped: a game editor or a build writing its cache all
/// the time would otherwise make vegit re-read the status again and again.
fn filter_fs_events(workdir: &Path, git_dir: &Path, raw: Receiver<(Instant, Vec<PathBuf>)>, tx: Sender<FsEvent>) {
    let repo = gix::open(workdir).ok();
    let mut excludes = repo.as_ref().and_then(exclude_stack);
    for (t, paths) in raw {
        let mut refs = false;
        let mut any = false;
        let mut touched = Some(Vec::new());
        for p in &paths {
            let s = p.to_string_lossy();
            if s.contains("/.git/objects") || s.contains("\\.git\\objects") || s.ends_with(".lock") || s.contains("vegit-") {
                continue;
            }
            if let Ok(rel) = p.strip_prefix(git_dir) {
                any = true;
                let rel = rel.to_string_lossy().replace('\\', "/");
                if rel.starts_with("refs") || rel == "HEAD" || rel == "packed-refs" {
                    refs = true;
                }
                if rel == "info/exclude" {
                    excludes = repo.as_ref().and_then(exclude_stack);
                }
                // a stage only rewrites the index; anything else in the git dir has no path
                if !rel.is_empty() && rel != "index" {
                    touched = None;
                }
                continue;
            }
            if p.file_name().is_some_and(|n| n == ".gitignore") {
                any = true;
                touched = None;
                excludes = repo.as_ref().and_then(exclude_stack);
                continue;
            }
            let Ok(rel) = p.strip_prefix(workdir) else { continue };
            if let (Some(r), Some(ex)) = (&repo, excludes.as_mut())
                && ignored(r, ex, rel, p.is_dir())
            {
                continue;
            }
            any = true;
            if let Some(t) = touched.as_mut() {
                t.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
        if any && tx.send((t, refs, touched)).is_err() {
            break;
        }
    }
}

/// A file-system change: when, whether refs moved, and the worktree paths it touched (`None`
/// when it touched something no path stands for: the git dir besides the index, a .gitignore).
type FsEvent = (Instant, bool, Option<Vec<String>>);

/// The path is one of `scope`, a folder holding one of them, or inside one (a submodule).
fn in_scope(scope: &HashSet<String>, path: &str) -> bool {
    scope.contains(path) || scope.iter().any(|s| s.strip_prefix(path).is_some_and(|r| r.starts_with('/')) || path.strip_prefix(s.as_str()).is_some_and(|r| r.starts_with('/')))
}

/// A rename pairs two paths: its counts and diff depend on both, so a path scope can't cover it.
fn touches_rename(old: &Status, new: &Status, scope: &HashSet<String>) -> bool {
    old.entries.iter().chain(&new.entries).any(|e| e.orig.as_ref().is_some_and(|o| scope.contains(o) || scope.contains(&e.path)))
}

fn exclude_stack(repo: &gix::Repository) -> Option<gix::AttributeStack<'_>> {
    let index = repo.index_or_empty().ok()?;
    repo.excludes(&index, None, Default::default()).ok()
}

/// Git ignores the path and does not track it (a tracked file still shows its changes).
fn ignored(repo: &gix::Repository, excludes: &mut gix::AttributeStack<'_>, rel: &Path, is_dir: bool) -> bool {
    use gix::bstr::ByteSlice;
    let mode = is_dir.then_some(gix::index::entry::Mode::DIR);
    if !excludes.at_path(rel, mode).is_ok_and(|p| p.is_excluded()) {
        return false;
    }
    let key = rel.to_string_lossy().replace('\\', "/");
    !repo.index_or_empty().is_ok_and(|i| i.entry_by_path(key.as_bytes().as_bstr()).is_some())
}

/// Build the folder tree for ref names (`feature/x` → folder `feature/`).
fn tree_items(names: &[(String, usize)], prefix: &str, depth: u16, keyp: &str, collapsed: &HashSet<String>, out: &mut Vec<SideItem>) {
    let pri = |n: &str| match n {
        "main" | "master" => 0,
        "develop" | "dev" => 1,
        _ => 2,
    };
    let mut leaves: Vec<(String, usize)> = Vec::new();
    let mut groups: std::collections::BTreeMap<String, Vec<(String, usize)>> = Default::default();
    for (n, i) in names {
        match n.split_once('/') {
            Some((g, rest)) => groups.entry(g.to_string()).or_default().push((rest.to_string(), *i)),
            None => leaves.push((n.clone(), *i)),
        }
    }
    leaves.sort_by(|a, b| pri(&a.0).cmp(&pri(&b.0)).then_with(|| natural_cmp(&a.0, &b.0)));
    for (label, idx) in leaves {
        out.push(SideItem::Ref { idx, depth, label });
    }
    for (g, sub) in groups {
        let key = format!("{keyp}{prefix}{g}");
        let closed = collapsed.contains(&key);
        out.push(SideItem::Folder { key, label: format!("{g}/"), depth, closed });
        if !closed {
            tree_items(&sub, &format!("{prefix}{g}/"), depth + 1, keyp, collapsed, out);
        }
    }
}

/// A message search hit: subject or author contains `q` (already lower-case), the SHA starts with
/// it, or `git log --grep` found it in the body. No allocation per commit for ASCII queries.
fn text_match(c: &CommitInfo, q: &str, body_hits: Option<&HashSet<ObjectId>>) -> bool {
    contains_ci(&c.summary, q) || contains_ci(&c.author, q) || sha_prefix(&c.id, q) || body_hits.is_some_and(|h| h.contains(&c.id))
}

/// `hay` contains `needle` (lower-case), ignoring case.
fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_ascii() {
        let n = needle.as_bytes();
        n.is_empty() || hay.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
    } else {
        hay.to_lowercase().contains(needle)
    }
}

/// The commit's SHA starts with `q` (lower-case hex), compared on the raw bytes.
fn sha_prefix(id: &ObjectId, q: &str) -> bool {
    let b = id.as_bytes();
    q.len() <= b.len() * 2
        && q.bytes().enumerate().all(|(i, ch)| {
            let nib = if i % 2 == 0 { b[i / 2] >> 4 } else { b[i / 2] & 0xf };
            let want = match ch {
                b'0'..=b'9' => ch - b'0',
                b'a'..=b'f' => ch - b'a' + 10,
                _ => return false,
            };
            nib == want
        })
}

#[cfg(test)]
mod watch_tests {
    #[test]
    fn path_scope_covers_folders_and_submodules() {
        let scope: std::collections::HashSet<String> = ["a/b.txt".to_string(), "assets/kit".to_string()].into();
        assert!(super::in_scope(&scope, "a/b.txt"));
        assert!(super::in_scope(&scope, "a"));
        assert!(super::in_scope(&scope, "assets/kit/x.ts"));
        assert!(!super::in_scope(&scope, "a/bc.txt"));
        assert!(!super::in_scope(&scope, "c.txt"));
    }

    use super::*;

    fn files(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            // a symlink: git check-ignore stops at a path "beyond a symbolic link"
            if e.file_type().is_ok_and(|t| t.is_symlink()) {
                continue;
            }
            // a submodule: git check-ignore refuses its paths
            if p.is_dir() && !p.join(".git").exists() {
                files(&p, root, out);
            } else if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_path_buf());
            }
        }
    }

    /// `VEGIT_CMP_REPO=path cargo test -- --ignored ignored_matches_git`: every file on disk,
    /// ignored by gix vs `git check-ignore` (which also leaves tracked files out).
    #[test]
    #[ignore]
    fn ignored_matches_git() {
        let dir = PathBuf::from(std::env::var("VEGIT_CMP_REPO").unwrap_or_else(|_| ".".into()));
        let repo = gix::open(&dir).unwrap();
        let root = repo.workdir().unwrap().to_path_buf();
        let mut ex = exclude_stack(&repo).unwrap();
        let mut all = Vec::new();
        files(&root, &root, &mut all);
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let mine: HashSet<String> = all.iter().filter(|p| ignored(&repo, &mut ex, p, false)).map(|p| slash(p)).collect();
        // through a file: a big list written to a pipe while git answers on another would block
        let list = std::env::temp_dir().join(format!("vegit-ignore-test-{}", std::process::id()));
        std::fs::write(&list, all.iter().map(|p| slash(p) + "\n").collect::<String>()).unwrap();
        let mut c = git::command(&root, &["check-ignore", "--stdin"]);
        c.stdin(std::fs::File::open(&list).unwrap());
        let out = c.output().unwrap();
        let _ = std::fs::remove_file(&list);
        let git: HashSet<String> = String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect();
        let only_mine: Vec<_> = mine.difference(&git).take(10).collect();
        let only_git: Vec<_> = git.difference(&mine).take(10).collect();
        assert!(only_mine.is_empty() && only_git.is_empty(), "only gix: {only_mine:?}\nonly git: {only_git:?}");
        eprintln!("{} files, {} ignored, identical", all.len(), git.len());
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn contains_ignoring_case() {
        assert!(contains_ci("Fix Bug in Parser", "bug in"));
        assert!(contains_ci("ABC", "abc"));
        assert!(!contains_ci("abc", "abd"));
        assert!(contains_ci("anything", ""));
        assert!(contains_ci("Sửa LỖI giao diện", "lỗi")); // non-ASCII falls back to to_lowercase
        assert!(!contains_ci("ab", "abc"));
    }

    #[test]
    fn sha_prefix_on_bytes() {
        let id = ObjectId::from_hex(b"9adeced0123456789abcdef0123456789abcdef0").unwrap();
        assert!(sha_prefix(&id, "9adeced"));
        assert!(sha_prefix(&id, "9a"));
        assert!(sha_prefix(&id, "9"));
        assert!(!sha_prefix(&id, "9adecee"));
        assert!(!sha_prefix(&id, "fix")); // not hex
        assert!(sha_prefix(&id, "9adeced0123456789abcdef0123456789abcdef0"));
        assert!(!sha_prefix(&id, "9adeced0123456789abcdef0123456789abcdef00"));
    }
}

#[cfg(test)]
mod sign_in_tests {
    use super::*;
    use crate::popup::Popup;
    use std::sync::mpsc::{Receiver, channel};

    /// A repo whose two remotes are on one Gitea server (like `origin` + `template`).
    fn app(name: &str) -> (App, PathBuf) {
        let dir = std::env::temp_dir().join(format!("vegit-signin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").current_dir(&dir).args(args).output().unwrap().status.success(), "git {args:?}");
        git(&["init", "-q", "-b", "main"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "first"]);
        let mut app = App::new(crate::repo::load(&dir, 100).unwrap(), Picker::halfblocks(), None);
        app.remotes = vec![("origin".into(), "https://gitea.example.com/org/repo.git".into()), ("template".into(), "https://gitea.example.com/org/template.git".into())];
        (app, dir)
    }

    fn ask(app: &mut App, prompt: &str) -> Receiver<Option<String>> {
        let (reply, rx) = channel();
        app.on_ask(Ask { prompt: prompt.into(), reply });
        rx
    }

    #[test]
    fn a_token_needs_no_user_name_on_gitea() {
        let (mut app, dir) = app("token");
        app.job_after.insert(1, crate::ops::After::Fetch);
        let user = ask(&mut app, "Username for 'https://gitea.example.com': ");
        let Some(Popup::Ask(a)) = app.popups.pop() else { panic!("no sign-in popup") };
        let labels: Vec<String> = a.choices.iter().map(|c| c.label()).collect();
        assert_eq!(labels, ["Paste a token", "Make a new token in the browser, then paste it", "Type your user name and password"]);
        app.sign_in(a, 0);
        assert_eq!(user.try_recv().unwrap().as_deref(), Some("token"), "vegit answers the user name");
        assert!(app.popups.is_empty());
        let _token = ask(&mut app, "Password for 'https://token@gitea.example.com': ");
        let Some(Popup::Ask(a)) = app.popups.last() else { panic!("no token box") };
        assert!(a.input.masked && a.note.starts_with("Paste the token"), "{}", a.note);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn esc_cancels_the_sign_in_for_every_remote_of_the_fetch() {
        let (mut app, dir) = app("esc");
        app.job_after.insert(1, crate::ops::After::Fetch);
        let origin = ask(&mut app, "Username for 'https://gitea.example.com': ");
        app.popup_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(origin.try_recv().unwrap(), None);
        let template = ask(&mut app, "Username for 'https://gitea.example.com': ");
        assert_eq!(template.try_recv().unwrap(), None, "the next remote is cancelled without asking");
        assert!(app.popups.is_empty());
        // the fetch is over: the next one asks again
        app.job_after.clear();
        app.drain_background();
        let _again = ask(&mut app, "Username for 'https://gitea.example.com': ");
        assert!(matches!(app.popups.last(), Some(Popup::Ask(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
