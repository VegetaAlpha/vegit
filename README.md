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

- Checkout, merge, rebase, cherry-pick, revert, reset; stash (also single files);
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
  address, or a token (the user name is filled in). vegit never stores a password —
  git's own credential helper does.

### Clone

- `vegit clone URL [FOLDER]`, or start vegit outside a repository: a start screen to
  clone one or open a recent one. The new repo opens when the clone is done.

![Start screen: clone a repository or open a recent one](images/start.png)

### Command bar

Forgot a key? `:` lists what you can do with the selected item, then every command,
with its key.

![Command bar](images/commands.png)

## Keys

| Key | |
|---|---|
| `?` | every key |
| `:` | command bar |
| `x` or right click | menu for the selected item |
| `1`–`5` | jump to a panel: refs · changes · commits · files · diff |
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

**Windows — winget**

```powershell
winget install vegit
```

**Manual** — download the archive for your system from
[Releases](https://github.com/VegetaAlpha/vegit/releases), unpack it and put
`vegit` (`vegit.exe` on Windows) in a folder on your `PATH`. `git` must be installed.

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
