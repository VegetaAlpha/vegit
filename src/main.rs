//! vegit — a fast git TUI (lazygit speed, Fork clarity). macOS & Windows.

mod absorb;
mod app;
mod askpass;
mod auth;
mod changes;
mod clone;
mod diff;
mod filetree;
mod forge;
mod git;
mod gitcli;
mod graph;
mod highlight;
mod imgdiff;
mod menus;
mod ops;
mod palette;
mod patch;
mod popup;
mod repo;
mod select;
mod shot;
mod status;
mod sys;
mod termimg;
mod ui;
mod ui2;

use std::io::Write;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use ratatui::crossterm::cursor::SetCursorStyle;
use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use ratatui::crossterm::execute;
use ratatui_image::picker::Picker;

/// Commits per page of history: more load as you scroll (like SourceTree / lazygit).
const DEFAULT_LIMIT: usize = 3_000;

struct Args {
    path: PathBuf,
    limit: usize,
    /// `--snapshot WxH`: render one frame as text and exit (used for testing without a TTY).
    snapshot: Option<(u16, u16)>,
    /// `--graph-png FILE`: write the first screen of the graph as a PNG and exit.
    graph_png: Option<PathBuf>,
    /// `--keys "…"`: with `--snapshot`, press these keys before rendering.
    keys: String,
    /// `--html FILE`: with `--snapshot`, also write the frame as HTML (README screenshots).
    html: Option<PathBuf>,
    /// `--ansi`: with `--snapshot`, print the frame with colours (`cat` it in a real terminal).
    ansi: bool,
    /// `vegit clone URL [FOLDER]`: clone, then open the repo.
    clone: Option<(String, Option<PathBuf>)>,
}

/// The repository at `path`, or — when `path` is a folder that isn't one — nothing: vegit then
/// opens its start screen (clone / recent repos).
fn open_or_start(path: &std::path::Path, open: impl FnOnce(&std::path::Path) -> Result<repo::RepoData>) -> Result<repo::RepoData> {
    match open(path) {
        Ok(d) => Ok(d),
        Err(_) if path.is_dir() => Ok(repo::RepoData { workdir: std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()), ..Default::default() }),
        Err(e) => Err(e),
    }
}

/// `vegit clone URL [FOLDER]`: start the clone (into FOLDER, or a folder named after the repo).
fn begin_clone(app: &mut app::App, args: &Args) {
    let Some((url, dir)) = &args.clone else { return };
    let dest = match dir {
        Some(d) => std::env::current_dir().map(|c| c.join(d)).unwrap_or_else(|_| d.clone()),
        None => app.data.workdir.join(clone::repo_name(url).unwrap_or_else(|| "repo".into())),
    };
    if clone::free(&dest) {
        app.start_clone(url, dest);
    } else {
        app.clone_form(url);
        app.toast(format!("{} already exists and isn't empty — pick another folder", ui::home_path(&dest)));
    }
}

fn parse_args() -> Result<Args> {
    let mut a = Args { path: PathBuf::from("."), limit: DEFAULT_LIMIT, snapshot: None, graph_png: None, keys: String::new(), html: None, ansi: false, clone: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "vegit {} — git TUI\n\nUSAGE: vegit [PATH] [--limit N]   (N = commits per page, default 3000)\n       vegit clone URL [FOLDER]  (clone, then open it)\n\nOutside a repository vegit opens its start screen: clone a repo or pick a recent one.",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("vegit {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--limit" => a.limit = it.next().context("--limit needs a number")?.parse()?,
            "--snapshot" => {
                let v = it.next().context("--snapshot needs WxH")?;
                let (w, h) = v.split_once('x').context("--snapshot needs WxH")?;
                a.snapshot = Some((w.parse()?, h.parse()?));
            }
            "--ansi" => a.ansi = true,
            "--html" => a.html = Some(it.next().context("--html needs a file")?.into()),
            "--keys" => a.keys = it.next().context("--keys needs a string")?,
            "--graph-png" => a.graph_png = Some(it.next().context("--graph-png needs a file")?.into()),
            s if s.starts_with('-') => bail!("unknown option {s}"),
            "clone" if a.clone.is_none() => {
                let url = it.next().context("vegit clone needs a URL")?;
                let dir = it.next().filter(|d| !d.starts_with('-')).map(PathBuf::from);
                a.clone = Some((url, dir));
            }
            s => a.path = PathBuf::from(s),
        }
    }
    Ok(a)
}

/// vegit started by git as a helper (askpass / editor) instead of as the TUI.
fn helper_mode() -> Option<i32> {
    let argv: Vec<String> = std::env::args().collect();
    match argv.get(1).map(String::as_str) {
        Some("--git-editor") => Some(argv.get(2).map(|f| i32::from(git::editor_mode(std::path::Path::new(f)).is_err())).unwrap_or(1)),
        Some("--sequence-editor") => Some(argv.get(2).map(|f| i32::from(git::sequence_editor_mode(std::path::Path::new(f)).is_err())).unwrap_or(1)),
        Some(p) if !p.starts_with('-') => std::env::var("VEGIT_ASKPASS").ok().map(|a| askpass::client(&a, &argv[1..].join(" "))),
        _ => None,
    }
}

fn main() -> Result<()> {
    if let Some(code) = helper_mode() {
        std::process::exit(code);
    }
    let args = parse_args()?;

    if let Some(file) = args.graph_png {
        let data = repo::load(&args.path, args.limit)?;
        let rows = graph::layout(&data.commits);
        let n = rows.len().min(40);
        let lanes = rows[..n].iter().map(|r| r.width()).max().unwrap_or(1);
        let head = data.head_id.and_then(|h| data.index.get(&h).copied()).filter(|&i| i < n);
        let img = graph::render(
            &rows[..n],
            graph::cells_for_lanes(lanes),
            &graph::RenderOpts { cell_w: 9.0, cell_h: 18.0, selected: Some(1), selected_rgb: (0x2f, 0x41, 0x70), head },
        );
        img.save(&file)?;
        return Ok(());
    }

    if let Some((w, h)) = args.snapshot {
        // VEGIT_SNAPSHOT_ASKPASS=1: git's prompts come up as popups (test the sign-in screens);
        // a <Wait> stops at one, the next keys answer it
        let asks = std::env::var_os("VEGIT_SNAPSHOT_ASKPASS").and_then(|_| askpass::serve());
        git::init_env(asks.as_ref().map(|(a, _)| a.clone()));
        let data = if args.clone.is_some() { open_or_start(&args.path, |_| bail!("cloning"))? } else { open_or_start(&args.path, |p| repo::load(p, args.limit))? };
        let mut app = app::App::new(data, Picker::halfblocks(), None);
        if let Some((_, rx)) = asks {
            app.ask_rx = Some(rx);
        }
        begin_clone(&mut app, &args);
        app.limit = args.limit;
        // --html screenshots show the graph image, like iTerm2 / kitty
        app.text_graph = args.html.is_none();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h))?;
        // first frame sets panel sizes (paging, review offsets), then keys, then the real frame
        term.draw(|f| ui::draw(f, &mut app))?;
        if !args.keys.is_empty() {
            // "<Wait>" between keys lets background jobs (fetch / push) finish first
            for part in args.keys.split("<Wait>") {
                app.press(part);
                app.wait_jobs(std::time::Duration::from_secs(60));
                term.draw(|f| ui::draw(f, &mut app))?;
            }
        }
        // the diffs / line counts that drawing asked for: read on threads, so draw again with them
        for _ in 0..3 {
            if !app.wait_reads(std::time::Duration::from_secs(10)) {
                break;
            }
            term.draw(|f| ui::draw(f, &mut app))?;
        }
        let buf = term.backend().buffer().clone();
        if let Some(file) = &args.html {
            shot::write(&app, &buf, file)?;
        }
        if args.ansi {
            print!("{}", shot::ansi(&buf));
            return Ok(());
        }
        let mut out = std::io::stdout().lock();
        for y in 0..h {
            // like a real terminal: a wide char (emoji, CJK) covers the next cell
            let mut line = String::new();
            let mut skip = 0;
            for x in 0..w {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                let sym = buf[(x, y)].symbol();
                skip = unicode_width::UnicodeWidthStr::width(sym).saturating_sub(1);
                line.push_str(sym);
            }
            writeln!(out, "{}", line.trim_end())?;
        }
        return Ok(());
    }

    // `vegit clone URL`: start with no repository, the clone opens it
    let data = if args.clone.is_some() { open_or_start(&args.path, |_| bail!("cloning"))? } else { open_or_start(&args.path, repo::open)? };
    let start = data.git_dir.as_os_str().is_empty();
    // refs first (fast), history streams in the background
    let loader = (!start).then(|| repo::spawn_history(&data, args.limit, true, &data.hidden_remotes(&sys::graph_remotes(&data.workdir))));
    let mut terminal = ratatui::init();
    // the terminal's own cursor (shown only in the search field) blinks as a thin bar
    execute!(std::io::stdout(), EnableMouseCapture, SetCursorStyle::BlinkingBar)?;
    // Ask the terminal which image protocol it speaks (kitty / iTerm2 / Sixel); fall back to halfblocks.
    let mut picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    let (term_program, lc_terminal) = (std::env::var("TERM_PROGRAM").ok(), std::env::var("LC_TERMINAL").ok());
    let detected = termimg::Detected {
        protocol: picker.protocol_type(),
        tmux: picker.tmux_detected(),
        term_program: term_program.as_deref(),
        lc_terminal: lc_terminal.as_deref(),
    };
    picker.set_protocol_type(termimg::choose(&detected));
    let mut app = app::App::new(data, picker, loader);
    app.limit = args.limit;
    app.start_services();
    begin_clone(&mut app, &args);
    let result = app.run(&mut terminal);
    let _ = execute!(std::io::stdout(), DisableMouseCapture, SetCursorStyle::DefaultUserShape);
    ratatui::restore();
    result
}
