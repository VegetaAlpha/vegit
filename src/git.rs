//! Running the `git` CLI. Every write goes through here (see CLAUDE.md: read with gix, write
//! with git). All commands get the same environment:
//! - `GIT_ASKPASS` / `SSH_ASKPASS` point back at vegit itself, so passwords and SSH passphrases
//!   are asked in a vegit popup instead of garbling the terminal (see `askpass.rs`);
//! - `GIT_EDITOR` is vegit in "keep" mode, so git never opens an editor behind the TUI
//!   (merge / revert / rebase messages are kept as git prepared them);
//! - English messages (`LC_ALL=C`) so outputs like "CONFLICT" / "rejected" can be recognised.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::Sender;

use anyhow::{Result, bail};

static ENV: OnceLock<Vec<(String, String)>> = OnceLock::new();

/// A path to hand to git (an argument or a variable such as `GIT_INDEX_FILE`). On Windows
/// `canonicalize` gives `\\?\C:\…`, a form Git for Windows can't open.
pub fn arg_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p.to_path_buf(),
    }
}

/// Path of our own executable, quoted for git's `sh -c` (Git for Windows ships a sh too).
pub fn self_cmd() -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("vegit"));
    let s = exe.display().to_string();
    let s = if cfg!(windows) { s.replace('\\', "/") } else { s };
    format!("\"{s}\"")
}

/// Set once at start-up: the askpass address (if the server runs).
pub fn init_env(askpass: Option<String>) {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let mut v = vec![
        ("LC_ALL".to_string(), "C".to_string()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("GIT_EDITOR".into(), format!("{} --git-editor", self_cmd())),
        // `git merge` without a message would otherwise wait for an editor
        ("GIT_MERGE_AUTOEDIT".into(), "no".into()),
    ];
    if let Some(addr) = askpass {
        v.push(("VEGIT_ASKPASS".into(), addr));
        v.push(("GIT_ASKPASS".into(), exe.clone()));
        v.push(("SSH_ASKPASS".into(), exe));
        v.push(("SSH_ASKPASS_REQUIRE".into(), "force".into()));
        // Git Credential Manager keeps and gives the saved sign-in, but opens no window of
        // its own: git asks vegit instead
        v.push(("GCM_INTERACTIVE".into(), "never".into()));
    }
    let _ = ENV.set(v);
}

pub fn command(workdir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("git");
    c.current_dir(workdir).args(["-c", "core.quotepath=false", "-c", "color.ui=false"]).args(args).stdin(Stdio::null());
    if let Some(env) = ENV.get() {
        c.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    c
}

#[derive(Debug, Clone, Default)]
pub struct Out {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    /// Everything git printed (stdout, then stderr), trimmed.
    pub fn text(&self) -> String {
        let mut s = self.stdout.trim_end().to_string();
        let e = self.stderr.trim_end();
        if !e.is_empty() {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(e);
        }
        s
    }

    /// A one-line summary of the error for a toast.
    pub fn error_line(&self) -> String {
        let t = self.text();
        let pick = t
            .lines()
            // Git Credential Manager's "can't open my window" (GCM_INTERACTIVE=never) is not the error
            .find(|l| (l.starts_with("error:") || l.starts_with("fatal:")) && !l.contains("interactivity has been disabled"))
            .or_else(|| t.lines().find(|l| !l.trim().is_empty() && !l.starts_with("hint:")))
            .unwrap_or("git failed");
        pick.trim_start_matches("error: ").trim_start_matches("fatal: ").trim().to_string()
    }
}

pub fn run_with(mut c: Command, input: Option<&str>) -> Out {
    if input.is_some() {
        c.stdin(Stdio::piped());
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return Out { ok: false, stdout: String::new(), stderr: format!("couldn't run git: {e}") },
    };
    let mut child = child;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(text.as_bytes());
    }
    match child.wait_with_output() {
        Ok(o) => Out {
            ok: o.status.success(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        },
        Err(e) => Out { ok: false, stdout: String::new(), stderr: e.to_string() },
    }
}

pub fn run(workdir: &Path, args: &[&str]) -> Out {
    run_with(command(workdir, args), None)
}

/// Run and return stdout, or the error text.
pub fn ok(workdir: &Path, args: &[&str]) -> Result<String> {
    let o = run(workdir, args);
    if !o.ok {
        bail!("{}", o.error_line());
    }
    Ok(o.stdout)
}

/// A finished background command.
pub struct JobDone {
    pub id: u64,
    pub cmdline: String,
    pub out: Out,
}

/// Run git on a worker thread (network commands: fetch / pull / push).
pub fn spawn(workdir: &Path, args: Vec<String>, id: u64, tx: Sender<JobDone>) {
    let workdir = workdir.to_path_buf();
    std::thread::spawn(move || {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run(&workdir, &a);
        let _ = tx.send(JobDone { id, cmdline: format!("git {}", args.join(" ")), out });
    });
}

/// A temporary file under the system temp folder (removed by the caller).
pub fn temp_file(name: &str, content: &str) -> Result<PathBuf> {
    let p = std::env::temp_dir().join(format!("vegit-{}-{name}", std::process::id()));
    std::fs::write(&p, content)?;
    Ok(p)
}

// ---------------------------------------------------------------- editor modes
//
// git calls these when vegit is set as GIT_EDITOR / GIT_SEQUENCE_EDITOR.

/// `vegit --git-editor FILE`: keep the message git prepared, unless a rebase step asks for a
/// message we already know (reword from the commit list / interactive rebase).
pub fn editor_mode(file: &Path) -> Result<()> {
    if std::env::var_os("VEGIT_STRIP_TEMPLATE").is_some()
        && let Ok(t) = std::fs::read_to_string(file)
    {
        std::fs::write(file, strip_template(&t))?;
    }
    let (Ok(msgs), Ok(git_dir)) = (std::env::var("VEGIT_MSGS"), std::env::var("VEGIT_GIT_DIR")) else {
        return Ok(());
    };
    let done = std::fs::read_to_string(Path::new(&git_dir).join("rebase-merge").join("done")).unwrap_or_default();
    let Some(last) = done.lines().rev().find(|l| !l.trim().is_empty() && !l.starts_with('#')) else { return Ok(()) };
    let mut it = last.split_whitespace();
    let action = it.next().unwrap_or("");
    let sha = it.next().unwrap_or("");
    if !matches!(action, "reword" | "r") || sha.is_empty() {
        return Ok(());
    }
    let all = std::fs::read_to_string(&msgs).unwrap_or_default();
    for rec in all.split('\0').collect::<Vec<_>>().chunks(2) {
        if let [full, msg] = rec
            && !full.is_empty()
            && (full.starts_with(sha) || sha.starts_with(full))
        {
            std::fs::write(file, format!("{msg}\n"))?;
        }
    }
    Ok(())
}

/// Remove only the comment lines git itself adds to a squash / reword message (with
/// `commit.cleanup=whitespace` git keeps every other line, including ones starting with '#').
pub fn strip_template(t: &str) -> String {
    let is_header = |l: &str| {
        let Some(r) = l.strip_prefix("# ") else { return false };
        (r.starts_with("This is a combination of ") && r.ends_with(" commits."))
            || r == "This is the 1st commit message:"
            || (r.starts_with("This is the commit message #") && r.ends_with(':'))
            || (r.starts_with("The ") && r.ends_with(" will be skipped:"))
    };
    let mut out: Vec<&str> = Vec::new();
    let mut skipping = false;
    for l in t.lines() {
        if l.starts_with("# Please enter the commit message") || l.starts_with("# Please enter a commit message") {
            break;
        }
        if is_header(l) {
            skipping = l.ends_with("will be skipped:");
            continue;
        }
        if skipping && l.starts_with("# ") {
            continue;
        }
        out.push(l);
    }
    format!("{}\n", out.join("\n").trim())
}

/// `vegit --sequence-editor TODO`: rewrite git's rebase todo with the plan in `VEGIT_PLAN`
/// (lines "action full-sha", in the wanted order). Commits git did not list are ignored; with no
/// plan the todo is kept as is (used for `--autosquash`).
pub fn sequence_editor_mode(todo: &Path) -> Result<()> {
    let Ok(plan_file) = std::env::var("VEGIT_PLAN") else { return Ok(()) };
    let plan = std::fs::read_to_string(plan_file)?;
    let text = std::fs::read_to_string(todo)?;
    std::fs::write(todo, rewrite_todo(&text, &plan))?;
    Ok(())
}

pub fn rewrite_todo(todo: &str, plan: &str) -> String {
    let plan: Vec<(&str, &str)> = plan.lines().filter_map(|l| l.split_once(' ')).collect();
    if plan.is_empty() {
        return todo.to_string();
    }
    // the commits git wants to replay (abbreviated ids)
    let listed: Vec<&str> = todo
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            match it.next() {
                Some("pick" | "p") => it.next(),
                _ => None,
            }
        })
        .collect();
    let mut out = String::new();
    for (action, sha) in &plan {
        if listed.iter().any(|a| sha.starts_with(a) || a.starts_with(sha)) {
            out.push_str(&format!("{action} {sha}\n"));
        }
    }
    // anything git listed that the plan doesn't mention stays as a pick, at the end
    for a in &listed {
        if !plan.iter().any(|(_, sha)| sha.starts_with(a) || a.starts_with(sha)) {
            out.push_str(&format!("pick {a}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn paths_handed_to_git_can_be_opened() {
        use std::path::{Path, PathBuf};
        assert_eq!(super::arg_path(Path::new(r"\\?\C:\repo\.git\x")), PathBuf::from(r"C:\repo\.git\x"));
        assert_eq!(super::arg_path(Path::new(r"\\?\UNC\server\share\x")), PathBuf::from(r"\\server\share\x"));
        assert_eq!(super::arg_path(Path::new("/private/var/repo/.git/x")), PathBuf::from("/private/var/repo/.git/x"));

        // the git dir as vegit holds it (canonicalized), used the two ways vegit does
        let dir = std::env::temp_dir().join(format!("vegit-argpath-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str], index: &Path| std::process::Command::new("git").current_dir(&dir).env("GIT_INDEX_FILE", index).args(args).output().unwrap();
        let git_dir_raw = dir.join(".git");
        assert!(git(&["init", "-q"], &git_dir_raw.join("index")).status.success());
        let git_dir = std::fs::canonicalize(&git_dir_raw).unwrap();
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        let list = git_dir.join("vegit-test-list");
        std::fs::write(&list, "a.txt\0").unwrap();
        let index = super::arg_path(&git_dir.join("vegit-test-index"));
        let from_file = format!("--pathspec-from-file={}", super::arg_path(&list).display());
        let added = git(&["add", &from_file, "--pathspec-file-nul"], &index);
        let listed = git(&["ls-files"], &index);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
        assert_eq!(String::from_utf8_lossy(&listed.stdout), "a.txt\n");
    }

    use super::*;

    #[test]
    fn todo_follows_the_plan() {
        let todo = "pick aaaaaaa one\npick bbbbbbb two\npick ccccccc three\n\n# Rebase x onto y\n";
        let plan = format!("pick {}\nsquash {}\ndrop {}\n", "c".repeat(40), "a".repeat(40), "b".repeat(40));
        let out = rewrite_todo(todo, &plan);
        assert_eq!(out, format!("pick {}\nsquash {}\ndrop {}\n", "c".repeat(40), "a".repeat(40), "b".repeat(40)));
        assert_eq!(rewrite_todo(todo, ""), todo);
    }

    #[test]
    fn squash_template_keeps_hash_lines() {
        let t = "# This is a combination of 2 commits.\n# This is the 1st commit message:\n\ntwo\n\n#42 closes issue\n\n# The commit message #2 will be skipped:\n\n# three\n\n# Please enter the commit message for your changes.\n# Lines starting\n";
        assert_eq!(strip_template(t), "two\n\n#42 closes issue\n");
    }

    #[test]
    fn error_line_prefers_fatal() {
        let o = Out { ok: false, stdout: String::new(), stderr: "hint: x\nfatal: not a branch\n".into() };
        assert_eq!(o.error_line(), "not a branch");
        let gcm = Out { ok: false, stdout: String::new(), stderr: "fatal: Cannot prompt because user interactivity has been disabled.\n ! [rejected] main -> main (fetch first)\nerror: failed to push some refs\n".into() };
        assert_eq!(gcm.error_line(), "failed to push some refs");
    }
}
