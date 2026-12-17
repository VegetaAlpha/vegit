//! Popups: menus (`x` / right click), forms, confirmations, info pages, password prompts and the
//! interactive-rebase editor. Each popup only holds data; what happens when it is accepted is an
//! [`Act`] that the app executes.

use std::sync::mpsc::Sender;

use gix::ObjectId;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

// ---------------------------------------------------------------- actions

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMode {
    FastForward,
    NoFf,
    Squash,
}

/// Everything the user can trigger from a key, a menu, a form or the command bar.
#[derive(Clone, Debug)]
pub enum Act {
    None,
    // ---- view
    ViewLog,
    ViewChanges,
    Zoom(u8),
    SetSplit(bool),
    ToggleWs,
    ToggleWrap,
    ToggleSidebar,
    /// Back to the default layout (sidebar shown, no zoom, git log closed, default folding).
    ResetLayout,
    /// Fold / unfold the main panel ([3] Commits in Log, [2] Staged in Changes).
    Fold,
    ToggleCmdLog,
    ToggleScope,
    ToggleChangesTree,
    Help,
    Quit,
    Palette,
    Search(String),
    Grep(String),
    CompareWith(String),
    ToggleCompare,
    RangeLog,
    FileTree,
    Blame,
    History,
    OpenEditor(String, u32),
    // ---- remote
    Fetch,
    Pull { rebase: bool },
    PullThenPush { rebase: bool, branch: String, tags: bool },
    PullForm,
    Push { branch: Option<String>, force: bool, tags: bool },
    PushForm(Option<String>),
    /// Pick the remote(s) a branch goes to, and maybe make it the default for `P`.
    PushToForm(Option<String>),
    /// Push a branch to these remotes once (force: with lease).
    PushTo { branch: String, remotes: Vec<String>, force: bool },
    /// Make a remote the one `P` pushes to (then push this branch there).
    SetPushDefault(String, Option<String>),
    /// Forget the saved sign-in for this remote's host (`git credential reject`).
    SignOut(String),
    /// Push every local branch to a remote (a new, empty repo).
    PushAllBranches(String),
    OpenPr(Option<String>),
    OpenCommitWeb(ObjectId),
    /// Open a remote / branch / tag page in the browser ("View on GitHub").
    OpenWeb(Web),
    RemoteAddForm,
    RemoteEditForm(String),
    /// Ask first (what goes away), then `RemoteRemoveNow`.
    RemoteRemove(String),
    RemoteRemoveNow(String),
    RemoteFetch(String),
    /// Draw / leave out a remote's branches in the graph.
    ToggleRemoteGraph(String),
    // ---- refs
    Checkout(String),
    CheckoutCommit(ObjectId, String),
    StashAndCheckout(String),
    NewBranchForm(Option<ObjectId>),
    RenameBranchForm(String),
    DeleteBranch(String),
    ForceDeleteBranch(String),
    DeleteRemoteBranch(String),
    TagForm(ObjectId),
    DeleteTag(String),
    DeleteRemoteTag(String),
    PushTag(String),
    MergeForm(Option<String>),
    RebaseForm(Option<String>),
    RebaseOnto(String),
    IRebase(ObjectId),
    OpMenu,
    OpContinue,
    OpSkip,
    OpAbort,
    // ---- commits
    Reword(ObjectId),
    Squash(ObjectId, bool),
    Drop(ObjectId),
    MoveCommit(ObjectId, isize),
    AmendInto(ObjectId),
    /// Split a commit into several: stop on it with its changes back in Changes.
    Split(ObjectId),
    /// Staged changes into the commits that wrote those lines.
    Absorb,
    CherryPick(Vec<ObjectId>),
    Revert(Vec<ObjectId>),
    ResetForm(ObjectId),
    Reset(ObjectId, String),
    BisectStart(ObjectId),
    BisectMark(bool),
    BisectReset,
    Copy(String),
    RestoreFile(String, ObjectId),
    // ---- changes
    Stage(Vec<String>),
    Unstage(Vec<String>),
    StageAll,
    UnstageAll,
    Discard(Vec<String>),
    DiscardMenu,
    DiscardAllUnstaged,
    DiscardUntracked,
    DiscardEverything,
    Ignore(String),
    CommitForm(bool),
    CommitStageAll(bool),
    QuickCommit(String),
    QuickCommitAll(String),
    StageLines,
    StageHunk,
    DiscardLines,
    LineRange,
    ChangesRange,
    StashForm,
    StashPush { msg: String, untracked: bool, keep_index: bool, staged: bool },
    StashFiles(Vec<String>),
    StashApply(usize, bool),
    StashDrop(usize),
    StashRenameForm(usize),
    StashView(usize),
    Resolve(String, bool),
    MarkResolved(String),
    KeepDeleted(String, bool),
    // ---- repo
    Undo,
    Redo,
    Reflog,
    /// Full details and message of a commit
    CommitInfo(ObjectId),
    RecentRepos,
    /// The menu of what works from anywhere (end of every `x` menu).
    MoreMenu,
    /// This repo is a submodule: open the repo it belongs to.
    OpenParent,
    /// The clone form (URL prefilled).
    CloneForm(String),
    /// Open a repository on this computer: the form (empty), or that folder at once.
    OpenForm(String),
    OpenRepo(std::path::PathBuf),
    WorktreeForm,
    WorktreeOpen(std::path::PathBuf),
    WorktreeRemove(std::path::PathBuf, bool),
    SubUpdate(Option<String>),
    SubAddForm,
    SubRemove(String),
    SubOpen(String),
    /// Show a confirmation, then run the inner act.
    Confirm(Box<Confirm>),
    /// Behave as if this key was pressed (menu items that mirror a key).
    Key(KeyCode),
}

/// What "View on GitHub / GitLab / …" opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Web {
    /// The repo page of a remote (by remote name).
    Remote(String),
    /// A local branch (through its upstream), a remote branch (`origin/x`) or a tag.
    Ref(String, crate::repo::RefKind),
}

// ---------------------------------------------------------------- text input

#[derive(Clone, Debug, Default)]
pub struct TextInput {
    pub text: Vec<char>,
    pub cur: usize,
    pub multiline: bool,
    pub masked: bool,
}

impl TextInput {
    pub fn new(s: &str) -> Self {
        let text: Vec<char> = s.chars().collect();
        TextInput { cur: text.len(), text, multiline: false, masked: false }
    }
    pub fn value(&self) -> String {
        self.text.iter().collect()
    }
    pub fn set(&mut self, s: &str) {
        self.text = s.chars().collect();
        self.cur = self.text.len();
    }
    pub fn insert_str(&mut self, s: &str) {
        for c in s.chars() {
            if c == '\r' {
                continue;
            }
            // a pasted line break in a one-line field becomes a space
            let c = if c == '\n' && !self.multiline { ' ' } else { c };
            self.text.insert(self.cur, c);
            self.cur += 1;
        }
    }
    /// Line / column of the cursor (for multi-line fields).
    pub fn cursor_line_col(&self) -> (usize, usize) {
        let before = &self.text[..self.cur];
        let line = before.iter().filter(|c| **c == '\n').count();
        let col = before.iter().rev().take_while(|c| **c != '\n').count();
        (line, col)
    }
    /// Returns true if the key was used.
    pub fn key(&mut self, k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            KeyCode::Char('a') if ctrl => self.cur = self.line_start(),
            KeyCode::Char('e') if ctrl => self.cur = self.line_end(),
            KeyCode::Char('u') if ctrl => {
                let s = self.line_start();
                self.text.drain(s..self.cur);
                self.cur = s;
            }
            KeyCode::Char('k') if ctrl => {
                let e = self.line_end();
                self.text.drain(self.cur..e);
            }
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Backspace if alt || ctrl => self.delete_word(),
            // Option+←/→ in iTerm2 / macOS Terminal send Alt+b / Alt+f
            KeyCode::Char('b') if alt => self.word_left(),
            KeyCode::Char('f') if alt => self.word_right(),
            KeyCode::Char(c) if !ctrl => {
                self.text.insert(self.cur, c);
                self.cur += 1;
            }
            KeyCode::Backspace => {
                if self.cur > 0 {
                    self.cur -= 1;
                    self.text.remove(self.cur);
                }
            }
            KeyCode::Delete => {
                if self.cur < self.text.len() {
                    self.text.remove(self.cur);
                }
            }
            KeyCode::Left if alt || ctrl => self.word_left(),
            KeyCode::Right if alt || ctrl => self.word_right(),
            KeyCode::Left => self.cur = self.cur.saturating_sub(1),
            KeyCode::Right => self.cur = (self.cur + 1).min(self.text.len()),
            KeyCode::Home => self.cur = self.line_start(),
            KeyCode::End => self.cur = self.line_end(),
            KeyCode::Enter if self.multiline => {
                self.text.insert(self.cur, '\n');
                self.cur += 1;
            }
            KeyCode::Up if self.multiline => {
                let (line, col) = self.cursor_line_col();
                if line == 0 {
                    return false;
                }
                let s = self.line_start();
                let prev_start = self.text[..s - 1].iter().rposition(|c| *c == '\n').map(|i| i + 1).unwrap_or(0);
                self.cur = (prev_start + col).min(s - 1);
            }
            KeyCode::Down if self.multiline => {
                let (_, col) = self.cursor_line_col();
                let e = self.line_end();
                if e >= self.text.len() {
                    return false;
                }
                let next_start = e + 1;
                let next_end = self.text[next_start..].iter().position(|c| *c == '\n').map(|i| next_start + i).unwrap_or(self.text.len());
                self.cur = (next_start + col).min(next_end);
            }
            _ => return false,
        }
        true
    }
    fn line_start(&self) -> usize {
        self.text[..self.cur].iter().rposition(|c| *c == '\n').map(|i| i + 1).unwrap_or(0)
    }
    fn line_end(&self) -> usize {
        self.text[self.cur..].iter().position(|c| *c == '\n').map(|i| self.cur + i).unwrap_or(self.text.len())
    }
    fn delete_word(&mut self) {
        let mut i = self.cur;
        while i > 0 && self.text[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !self.text[i - 1].is_whitespace() {
            i -= 1;
        }
        self.text.drain(i..self.cur);
        self.cur = i;
    }
    fn word_left(&mut self) {
        while self.cur > 0 && self.text[self.cur - 1].is_whitespace() {
            self.cur -= 1;
        }
        while self.cur > 0 && !self.text[self.cur - 1].is_whitespace() {
            self.cur -= 1;
        }
    }
    fn word_right(&mut self) {
        let n = self.text.len();
        while self.cur < n && self.text[self.cur].is_whitespace() {
            self.cur += 1;
        }
        while self.cur < n && !self.text[self.cur].is_whitespace() {
            self.cur += 1;
        }
    }
}

// ---------------------------------------------------------------- popups

#[derive(Clone, Debug)]
pub struct MItem {
    pub key: String,
    pub label: String,
    pub danger: bool,
    /// Why it can't be used right now (shown greyed out).
    pub dis: Option<String>,
    pub act: Act,
}

pub fn item(key: &str, label: impl Into<String>, act: Act) -> Option<MItem> {
    Some(MItem { key: key.into(), label: label.into(), danger: false, dis: None, act })
}
pub fn danger(key: &str, label: impl Into<String>, act: Act) -> Option<MItem> {
    Some(MItem { key: key.into(), label: label.into(), danger: true, dis: None, act })
}
pub fn disabled(key: &str, label: impl Into<String>, why: &str) -> Option<MItem> {
    Some(MItem { key: key.into(), label: label.into(), danger: false, dis: Some(why.into()), act: Act::None })
}
/// `None` items are separators.
pub const SEP: Option<MItem> = None;

#[derive(Clone, Debug)]
pub struct Menu {
    pub title: String,
    pub items: Vec<Option<MItem>>,
    pub sel: usize,
}

impl Menu {
    pub fn new(title: impl Into<String>, items: Vec<Option<MItem>>) -> Self {
        let sel = items.iter().position(|i| i.as_ref().is_some_and(|i| i.dis.is_none())).unwrap_or(0);
        Menu { title: title.into(), items, sel }
    }
    pub fn step(&mut self, d: isize) {
        let n = self.items.len() as isize;
        if n == 0 {
            return;
        }
        let mut i = self.sel as isize;
        for _ in 0..n {
            i = (i + d).rem_euclid(n);
            if self.items[i as usize].as_ref().is_some_and(|it| it.dis.is_none()) {
                self.sel = i as usize;
                return;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Confirm {
    pub title: String,
    pub lines: Vec<String>,
    pub yes: String,
    pub danger: bool,
    pub act: Act,
}

pub fn confirm(title: impl Into<String>, lines: Vec<String>, yes: &str, danger: bool, act: Act) -> Act {
    Act::Confirm(Box::new(Confirm { title: title.into(), lines, yes: yes.into(), danger, act }))
}

#[derive(Clone, Debug, Copy, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Dim,
    Title,
    Key,
    Good,
    Bad,
    Warn,
}

#[derive(Clone, Debug)]
pub struct Info {
    pub title: String,
    /// Each line is a list of (text, tone) segments.
    pub lines: Vec<Vec<(String, Tone)>>,
    pub off: usize,
    pub width: u16,
}

#[derive(Clone, Debug)]
pub enum FieldKind {
    Text(TextInput),
    Area(TextInput),
    Check(bool),
    /// (value, label, description)
    Radio(Vec<(String, String, String)>, usize),
    Note(String),
}

#[derive(Clone, Debug)]
pub struct Field {
    pub key: &'static str,
    pub label: String,
    pub hint: String,
    pub kind: FieldKind,
}

pub fn text(key: &'static str, label: &str, value: &str, hint: &str) -> Field {
    Field { key, label: label.into(), hint: hint.into(), kind: FieldKind::Text(TextInput::new(value)) }
}
pub fn area(key: &'static str, label: &str, value: &str) -> Field {
    let mut t = TextInput::new(value);
    t.multiline = true;
    Field { key, label: label.into(), hint: String::new(), kind: FieldKind::Area(t) }
}
pub fn check(key: &'static str, label: &str, value: bool, hint: &str) -> Field {
    Field { key, label: label.into(), hint: hint.into(), kind: FieldKind::Check(value) }
}
pub fn radio(key: &'static str, label: &str, opts: Vec<(String, String, String)>, sel: usize) -> Field {
    Field { key, label: label.into(), hint: String::new(), kind: FieldKind::Radio(opts, sel) }
}
pub fn note(s: &str) -> Field {
    Field { key: "", label: String::new(), hint: String::new(), kind: FieldKind::Note(s.into()) }
}

/// What a submitted form does.
#[derive(Clone, Debug)]
pub enum FormKind {
    Commit { amend: bool },
    NewBranch { at: Option<ObjectId> },
    RenameBranch { old: String },
    Tag { at: ObjectId },
    Merge,
    Rebase,
    Reset { id: ObjectId },
    Reword { id: ObjectId },
    Stash,
    StashRename { index: usize },
    Pull,
    Push,
    /// "Push to…": the remotes behind the check boxes r0, r1…
    PushTo { branch: String, remotes: Vec<String> },
    WorktreeNew,
    SubmoduleAdd,
    RemoteAdd,
    RemoteEdit { old: String },
    /// Message for an interactive-rebase line.
    IRebaseReword { index: usize },
    Clone,
    /// Open a repository on this computer.
    Open,
}

#[derive(Clone, Debug)]
pub struct Form {
    pub title: String,
    pub desc: Vec<String>,
    pub fields: Vec<Field>,
    pub fi: usize,
    pub ok: String,
    pub kind: FormKind,
    pub width: u16,
}

impl Form {
    pub fn new(title: impl Into<String>, fields: Vec<Field>, ok: &str, kind: FormKind) -> Self {
        let fi = fields.iter().position(|f| !matches!(f.kind, FieldKind::Note(_))).unwrap_or(0);
        Form { title: title.into(), desc: vec![], fields, fi, ok: ok.into(), kind, width: 72 }
    }
    pub fn get(&self, key: &str) -> String {
        match self.fields.iter().find(|f| f.key == key).map(|f| &f.kind) {
            Some(FieldKind::Text(t) | FieldKind::Area(t)) => t.value(),
            Some(FieldKind::Radio(o, i)) => o.get(*i).map(|o| o.0.clone()).unwrap_or_default(),
            Some(FieldKind::Check(b)) => if *b { "1".into() } else { String::new() },
            _ => String::new(),
        }
    }
    pub fn flag(&self, key: &str) -> bool {
        !self.get(key).is_empty()
    }
    pub fn step(&mut self, d: isize) {
        let idx: Vec<usize> = (0..self.fields.len()).filter(|&i| !matches!(self.fields[i].kind, FieldKind::Note(_))).collect();
        if idx.is_empty() {
            return;
        }
        let k = idx.iter().position(|&i| i == self.fi).unwrap_or(0) as isize;
        self.fi = idx[(k + d).rem_euclid(idx.len() as isize) as usize];
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RAction {
    Pick,
    Reword,
    /// Stop on the commit (split commit).
    Edit,
    Squash,
    Fixup,
    Drop,
}

impl RAction {
    pub fn word(self) -> &'static str {
        match self {
            RAction::Pick => "pick",
            RAction::Reword => "reword",
            RAction::Edit => "edit",
            RAction::Squash => "squash",
            RAction::Fixup => "fixup",
            RAction::Drop => "drop",
        }
    }
}

#[derive(Clone, Debug)]
pub struct IRItem {
    pub id: ObjectId,
    pub summary: String,
    pub action: RAction,
    pub msg: Option<String>,
}

/// Interactive rebase editor. Items are listed newest first (like the graph).
#[derive(Clone, Debug)]
pub struct IRebase {
    pub base: ObjectId,
    pub label: String,
    pub items: Vec<IRItem>,
    pub sel: usize,
}

pub struct AskPass {
    pub prompt: String,
    pub input: TextInput,
    pub reply: Sender<Option<String>>,
    /// A "Username for 'https://…'" prompt first offers ways to sign in (empty: just the box).
    pub choices: Vec<SignIn>,
    pub sel: usize,
    /// A line under the box (what to type there).
    pub note: String,
}

/// Ways to answer git's "Username for 'https://host'" prompt.
#[derive(Clone, Debug)]
pub enum SignIn {
    /// The GitHub CLI is signed in: answer with its account and token.
    Gh { login: String, token: String },
    /// Point the remote at its SSH address (the SSH key signs in), then run the command again.
    /// No remote: the repo being cloned — clone from its SSH address instead.
    Ssh { remote: Option<String>, url: String },
    /// Paste a token. `user`: sent by vegit as the user name (the server reads only the token),
    /// or `None`: typed first. `page`: open the page that makes a token first.
    Token { page: Option<String>, user: Option<String> },
    /// The account's user name and password (a self-hosted server may take them).
    Password,
}

impl SignIn {
    pub fn label(&self) -> String {
        match self {
            SignIn::Gh { login, .. } => format!("Use your GitHub CLI sign-in ({login}) — nothing to type"),
            SignIn::Ssh { remote: Some(remote), .. } => format!("Switch '{remote}' to SSH — your SSH key signs in"),
            SignIn::Ssh { remote: None, .. } => "Clone with the SSH address instead — your SSH key signs in".into(),
            SignIn::Token { page: None, user: Some(_) } => "Paste a token".into(),
            SignIn::Token { page: None, user: None } => "Type your user name, then paste a token".into(),
            SignIn::Token { page: Some(_), .. } => "Make a new token in the browser, then paste it".into(),
            SignIn::Password => "Type your user name and password".into(),
        }
    }
}

pub enum Popup {
    Menu(Menu),
    Form(Form),
    Confirm(Confirm),
    Info(Info),
    Ask(AskPass),
    IRebase(IRebase),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn text_input_editing() {
        let mut t = TextInput::new("hello world");
        assert!(t.key(&KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL)));
        assert_eq!(t.value(), "hello ");
        t.key(&k(KeyCode::Char('x')));
        t.key(&k(KeyCode::Home));
        t.key(&k(KeyCode::Delete));
        assert_eq!(t.value(), "ello x");
        t.insert_str("a\nb");
        assert_eq!(t.value(), "a bello x"); // single line: the newline becomes a space
    }

    #[test]
    fn multiline_moves_between_lines() {
        let mut t = TextInput::new("ab\ncdef");
        t.multiline = true;
        assert_eq!(t.cursor_line_col(), (1, 4));
        t.key(&k(KeyCode::Up));
        assert_eq!(t.cursor_line_col(), (0, 2));
        t.key(&k(KeyCode::Enter));
        assert_eq!(t.value(), "ab\n\ncdef");
    }

    #[test]
    fn sign_in_asks_a_user_name_only_when_the_server_reads_it() {
        assert_eq!(SignIn::Token { page: None, user: Some("token".into()) }.label(), "Paste a token");
        assert_eq!(SignIn::Token { page: None, user: None }.label(), "Type your user name, then paste a token");
        assert_eq!(SignIn::Password.label(), "Type your user name and password");
    }

    #[test]
    fn menu_skips_separators_and_disabled() {
        let mut m = Menu::new("t", vec![disabled("a", "x", "no"), item("b", "y", Act::None), SEP, item("c", "z", Act::None)]);
        assert_eq!(m.sel, 1);
        m.step(1);
        assert_eq!(m.sel, 3);
        m.step(1);
        assert_eq!(m.sel, 1);
    }
}
