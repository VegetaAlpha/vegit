# vegit

A fast git client that runs in the terminal — as easy to read as Fork or SourceTree,
as quick as lazygit. Commit graph, staging down to single lines, history editing,
branches and remotes, with the mouse. macOS, Windows and Linux.

![vegit: commit graph, commit details and diff](images/log.png)

## What it does

### History

- A **seamless graph of every branch** — drawn as a picture where the terminal can
  show one (iTerm2, kitty, WezTerm, Windows Terminal), with line characters elsewhere.
- Unified or side-by-side **diffs** with changed-word highlight and syntax colours;
  `+` zooms into a big review view, full screen, every file of the commit on one page.
- **Search** by message, author or SHA (`/`), or by code content (`git log -S`);
  **compare** two commits or branches (`=`); **blame** (`B`); **file history** (`H`);
  the **file tree** at any commit (`t`).

### Changes

- Staged and unstaged files as **folder trees**; stage a file, a folder, a hunk or
  **single lines**; discard; add to `.gitignore`; commit and amend.
- Opens at once, even with thousands of changed files — diffs are read in the background.
- **Absorb** (`F`): each staged fix goes into the commit of the branch that wrote those
  lines — no need to find it yourself.

![Changes: stage single lines](images/changes.png)

### Edit history right on the graph

- Reword (`r`), squash / fixup (`s` / `F`), drop (`d`), move up / down (`K` / `J`),
  amend staged changes into an older commit (`A`), interactive rebase (`i`).
- **Split a commit** (`E`): its changes come back in Changes — commit them in parts,
  and what is left keeps the original message, author and date.
- **Undo / redo** (`z` / `Z`) for commits, rebases, resets and more.

![Splitting a commit: one part staged, the rest still to commit](images/split.png)

### Branches and remotes

- `Space` on a commit checks out its branch (a remote one becomes a local branch);
  `u` checks out the commit itself.
- Merge, rebase, cherry-pick, revert, reset; stash (also single files);
  tags, worktrees, submodules (`‹ parent` takes you back from one), bisect, a conflict
  resolver, pull / merge requests (`o`).
- **Remotes** in the sidebar: add, rename, change the URL, remove. `P` pushes to the
  default remote (marked `●`); *Push to…* sends a branch to any remotes at once.
- The graph draws the default remote's branches; other remotes (a template, an upstream)
  start hidden. `h` on a remote draws it too or hides it again, remembered per repository.
- View a branch, tag or commit on GitHub, GitLab, Gitea or Bitbucket.

### Fetch, pull, push — and signing in

- Fetch / pull / push run in the background; vegit only asks when git needs something
  (an SSH passphrase, a password).
- Over **HTTPS** it offers how to sign in: your GitHub CLI login, the repo's SSH
  address, or a token — just the token on GitHub, GitLab and Gitea, which don't read the
  user name with one; a self-hosted server can also take your user name and password.
  vegit never stores a password — git's own credential helper does (Git Credential
  Manager opens no window of its own: vegit asks). Esc once cancels the sign-in for the
  whole fetch / pull / push, even when it reaches several remotes.

### Open and clone

- Start vegit outside a repository for the start screen: open a repository already on
  your computer (type its folder, or drag the folder onto the terminal), clone one, or
  pick a recent one. Inside a repo the same is under `Ctrl+R` (`o` open · `n` clone) and
  `:open <folder>`.
- `vegit clone URL [FOLDER]` clones, then opens the new repo when the clone is done.

![Start screen: clone a repository or open a recent one](images/start.png)

### Command bar and menus

Forgot a key? `:` lists what you can do with the selected item, then every command,
with its key. `x` (or a right click) opens a menu with every action for the item under
the cursor; `More…` at its end has what works from anywhere.

The sidebar remembers which groups you opened or closed, per repository.

![Command bar](images/commands.png)

## Keys

| Key | |
|---|---|
| `?` | every key |
| `:` | command bar |
| `x` or right click | every action for the selected item |
| `1`–`5` | jump to a panel: refs · changes · commits · files · diff |
| `Space` / `u` | on a commit: check out its branch / the commit itself |
| `c` / `A` | commit / amend |
| `f` / `p` / `P` | fetch / pull / push |
| `/` | search commits |
| `z` / `Z` | undo / redo |
| `q` | quit |

## Install

**macOS / Linux — Homebrew**

```sh
brew install VegetaAlpha/tap/vegit
```

**macOS / Linux — without Homebrew** (no sudo needed; run it again to update)

```sh
curl -fsSL https://raw.githubusercontent.com/VegetaAlpha/vegit/main/install.sh | sh
```

It downloads the newest release for your system (macOS Apple Silicon / Intel, Linux x86_64),
checks its checksum, puts `vegit` in `~/.local/bin` and adds that folder to your `PATH`
(`~/.zshrc`, `~/.bashrc` / `~/.bash_profile` or fish). Open a new terminal and type `vegit`.
`VEGIT_VERSION=v0.1.4` picks a version, `VEGIT_INSTALL_DIR=…` another folder.

**Windows — PowerShell** (no admin needed; run it again to update)

```powershell
irm https://raw.githubusercontent.com/VegetaAlpha/vegit/main/install.ps1 | iex
```

It downloads the newest release, checks its checksum, puts `vegit.exe` in
`%LOCALAPPDATA%\Programs\vegit` and adds that folder to your `PATH`. Open a new terminal
and type `vegit`. (vegit is also on its way to winget.)

vegit needs [Git for Windows](https://git-scm.com/download/win) and the
[Visual C++ Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe) — most PCs
already have it; the script tells you if one is missing.

**Manual** — download the archive for your system from
[Releases](https://github.com/VegetaAlpha/vegit/releases) and unpack it. `git` must be installed.

- macOS / Linux: put `vegit` in a folder on your `PATH`, e.g. `sudo mv vegit /usr/local/bin/`.
- Windows: put `vegit.exe` in a folder, e.g. `%LOCALAPPDATA%\Programs\vegit`. Then
  Start → type *environment variables* → **Edit environment variables for your account**
  → `Path` → **Edit** → **New** → that folder → OK. Open a new terminal (PowerShell, cmd
  or Git Bash) and type `vegit`.

Then run `vegit` inside any git repository (or `vegit path/to/repo`, or `vegit clone URL`).

## Terminals

vegit draws the commit graph as a picture where the terminal can show one, and with line
characters (`│ ─ ╭ ╮ ● ○`) everywhere else — it always shows a graph.

| Terminal | Commit graph |
|---|---|
| iTerm2, WezTerm | picture (sharp on Retina screens) |
| kitty, Ghostty | picture |
| Windows Terminal 1.22+ | picture (Sixel) |
| VS Code (also Cursor, Windsurf, VSCodium), macOS Terminal, older Windows consoles, most Linux terminals | lines |

## Build from source

Needs [Rust](https://rustup.rs) (stable) and `git`.

```sh
git clone https://github.com/VegetaAlpha/vegit
cd vegit
cargo build --release      # → target/release/vegit
```

`cargo test` runs the tests; `vegit --snapshot 120x30` renders one frame without a terminal.

## License

[MIT](LICENSE)
