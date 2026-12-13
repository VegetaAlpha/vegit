# vegit

A fast git client that runs in the terminal — commit graph, staging (files, folders,
lines), history editing, branches, stash, conflicts, push / pull — with mouse support.
macOS, Windows and Linux.

![vegit: commit graph, commit details and diff](images/log.png)

## What it does

- **History** — a seamless graph of every branch (drawn as an image in iTerm2, kitty,
  WezTerm and Windows Terminal; with line characters in other terminals such as macOS
  Terminal), unified / split diffs with changed-word highlight and syntax colours,
  search by message or content, compare, blame, file history.
- **Changes** — staged and unstaged files as folder trees; stage a file, a folder, a
  hunk or single lines; commit, amend, discard; **absorb** (`F`) moves each staged fix
  into the commit of the branch that wrote those lines.

  ![Changes: stage single lines](images/changes.png)

- **Branches and history editing** — checkout, merge, rebase, cherry-pick, revert,
  reset; reword / squash / fixup / drop / reorder / split commits right on the graph; stash,
  tags, worktrees, submodules, bisect, conflict resolver, pull requests.
- **Undo / redo** (`z` / `Z`) for commits, resets, rebases and more.
- **Fetch / pull / push** in the background; asks for passwords and SSH passphrases
  only when git needs them. Signing in over HTTPS offers your GitHub CLI login, the
  SSH address or a token.
- **Clone** — `vegit clone URL`, or start vegit outside a repository: a start screen
  to clone one or open a recent one.
- **Remotes** — add, rename, change the URL of or remove a remote right in the sidebar;
  view a remote, branch, tag or commit on GitHub / GitLab / Gitea / Bitbucket.
- **Command bar** (`:`) — forgot a key? It lists what you can do with the selected item,
  then every command, with its key.

  ![Command bar](images/commands.png)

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

Then run `vegit` inside any git repository (or `vegit path/to/repo`). Press `?` for the
keys, `:` for the command bar.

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
