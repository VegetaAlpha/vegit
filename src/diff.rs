//! Commit diffs. We ask the `git` CLI for the patch (exactly what git shows, including rename
//! detection) and parse the unified diff ourselves.

use std::path::Path;
use std::process::Command;

use anyhow::{bail, Result};

use gix::ObjectId;

use crate::repo::CommitInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Add,
    Del,
}

#[derive(Debug, Clone)]
pub struct Line {
    pub kind: LineKind,
    /// Display text (tabs expanded, no CR).
    pub text: String,
    /// The exact line content from the patch (tabs, CR kept) — used to build partial patches.
    pub raw: String,
    /// Followed by "\ No newline at end of file".
    pub no_eol: bool,
    pub old: Option<u32>,
    pub new: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct Hunk {
    pub old_start: u32,
    pub new_start: u32,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    /// 'M', 'A', 'D' or 'R'.
    pub status: char,
    pub binary: bool,
    /// (old mode, new mode) when the file mode changed (e.g. chmod +x).
    pub mode: Option<(String, String)>,
    pub hunks: Vec<Hunk>,
    pub adds: usize,
    pub dels: usize,
}

/// Diff of a commit against its first parent (or the empty tree for a root commit).
/// `ignore_ws` hides whitespace-only changes (`git diff -w`).
pub fn commit_diff(workdir: &Path, commit: &CommitInfo, ignore_ws: bool) -> Result<Vec<FileDiff>> {
    let id = commit.id.to_string();
    let mut args: Vec<String> = ["diff-tree", "-p", "-M", "-r", "--no-color", "--no-ext-diff", "--no-commit-id"].map(String::from).to_vec();
    if ignore_ws {
        args.push("-w".into());
    }
    match commit.parents.first() {
        // merge commits: diff against the first parent
        Some(p) => args.extend([p.to_string(), id]),
        None => args.extend(["--root".to_string(), id]),
    }
    run(workdir, &args)
}

/// Compare two commits, always reading old → new:
/// - one contains the other → plain diff from the older to the newer;
/// - they diverged → what `b` changed since it forked from `a` (`git diff a...b`).
pub fn range_diff(workdir: &Path, a: &ObjectId, b: &ObjectId, ignore_ws: bool) -> Result<Vec<FileDiff>> {
    let mut args: Vec<String> = ["diff", "-M", "--no-color", "--no-ext-diff"].map(String::from).to_vec();
    if ignore_ws {
        args.push("-w".into());
    }
    let base = Command::new("git")
        .current_dir(workdir)
        .args(["merge-base", &a.to_string(), &b.to_string()])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| ObjectId::from_hex(String::from_utf8_lossy(&o.stdout).trim().as_bytes()).ok());
    match base {
        Some(m) if m == *b => args.extend([b.to_string(), a.to_string()]),
        Some(m) if m == *a => args.extend([a.to_string(), b.to_string()]),
        _ => args.push(format!("{a}...{b}")),
    }
    run(workdir, &args)
}

/// Working tree vs index (`staged == false`) or index vs HEAD (`staged == true`) for one file.
pub fn work_diff(workdir: &Path, path: &str, orig: Option<&str>, staged: bool) -> Result<Option<FileDiff>> {
    let paths: Vec<String> = orig.into_iter().chain([path]).map(String::from).collect();
    Ok(work_diffs(workdir, &paths, staged)?.into_iter().find(|f| f.path == path))
}

/// `work_diff` of several files in one git call (a staged rename needs its old path listed too).
pub fn work_diffs(workdir: &Path, paths: &[String], staged: bool) -> Result<Vec<FileDiff>> {
    let mut args: Vec<String> = ["diff", "--no-color", "--no-ext-diff", "-M"].map(String::from).to_vec();
    if staged {
        args.push("--cached".into());
    }
    args.push("--".into());
    args.extend(paths.iter().cloned());
    run(workdir, &args)
}

/// A new, untracked file shown as one big addition (git has no diff for it yet).
pub fn untracked_diff(workdir: &Path, path: &str) -> FileDiff {
    let mut fd = FileDiff { path: path.into(), old_path: None, status: 'A', binary: false, mode: None, hunks: vec![], adds: 0, dels: 0 };
    let full = workdir.join(path);
    if full.is_dir() {
        fd.binary = true; // nested repository / submodule folder
        return fd;
    }
    let Ok(bytes) = read_text(&full) else { return fd };
    let Some(bytes) = bytes else {
        fd.binary = true;
        return fd;
    };
    let text = String::from_utf8_lossy(&bytes);
    let ends_nl = text.ends_with('\n');
    let mut lines: Vec<Line> = Vec::new();
    for (i, l) in text.split_inclusive('\n').enumerate() {
        let raw = l.strip_suffix('\n').unwrap_or(l);
        let shown = raw.strip_suffix('\r').unwrap_or(raw);
        lines.push(Line { kind: LineKind::Add, text: shown.replace('\t', "    "), raw: raw.to_string(), no_eol: false, old: None, new: Some(i as u32 + 1) });
    }
    if !ends_nl && let Some(l) = lines.last_mut() {
        l.no_eol = true;
    }
    fd.adds = lines.len();
    if !lines.is_empty() {
        fd.hunks.push(Hunk { old_start: 0, new_start: 1, lines });
    }
    fd
}

/// A file's bytes, or `None` when it is binary: a NUL byte in the first 8000 bytes, as git
/// decides. Only those 8000 bytes of a binary file are read (a 150 MB video in the Changes
/// list used to be read whole just to be called binary).
fn read_text(file: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let mut f = std::fs::File::open(file)?;
    let mut bytes = Vec::with_capacity(8000);
    (&mut f).take(8000).read_to_end(&mut bytes)?;
    if bytes.contains(&0) {
        return Ok(None);
    }
    f.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn run(workdir: &Path, args: &[String]) -> Result<Vec<FileDiff>> {
    let out = Command::new("git")
        .current_dir(workdir)
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()?;
    if !out.status.success() {
        bail!("git failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(parse(&String::from_utf8_lossy(&out.stdout)))
}

/// A path as git prints it in a diff: `b/x`, `"b/with \"quote\""` (C-quoted), and with a tab at
/// the end when the name contains a space.
fn strip_prefix_path(s: &str) -> String {
    let s = s.trim_end_matches(['\r', '\n']).trim_end_matches('\t');
    let s = unquote(s);
    s.strip_prefix("a/").or_else(|| s.strip_prefix("b/")).unwrap_or(&s).to_string()
}

/// Undo git's C-style quoting (`"a\tb\303\251"` → bytes → UTF-8).
pub fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')) else { return s.to_string() };
    let b = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let c = b[i + 1];
            if (b'0'..=b'7').contains(&c) && i + 3 < b.len() + 1 && b[i + 1..].len() >= 3 {
                let oct = &inner[i + 1..i + 4];
                if let Ok(v) = u8::from_str_radix(oct, 8) {
                    out.push(v);
                    i += 4;
                    continue;
                }
            }
            out.push(match c {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                b'a' => 7,
                b'b' => 8,
                b'f' => 12,
                b'v' => 11,
                other => other,
            });
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `git diff` unified output.
pub fn parse(text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let (mut old_no, mut new_no) = (0u32, 0u32);
    for raw in text.split('\n') {
        // Windows checkouts: show lines without the trailing CR
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // "a/x b/y" — the b/ side is the new path (quoted when it has odd characters)
            let path = if rest.ends_with('"') {
                rest.rfind(" \"b/").map(|i| strip_prefix_path(&rest[i + 1..])).unwrap_or_else(|| rest.to_string())
            } else {
                rest.rsplit_once(" b/").map(|(_, b)| b.to_string()).unwrap_or_else(|| rest.to_string())
            };
            files.push(FileDiff { path, old_path: None, status: 'M', binary: false, mode: None, hunks: vec![], adds: 0, dels: 0 });
            continue;
        }
        let Some(f) = files.last_mut() else { continue };
        if let Some(m) = line.strip_prefix("old mode ") {
            f.mode = Some((m.to_string(), String::new()));
        } else if let Some(m) = line.strip_prefix("new mode ") {
            if let Some((_, n)) = &mut f.mode {
                *n = m.to_string();
            }
        } else if line.starts_with("new file mode") {
            f.status = 'A';
        } else if line.starts_with("deleted file mode") {
            f.status = 'D';
        } else if let Some(p) = line.strip_prefix("rename from ") {
            f.status = 'R';
            f.old_path = Some(unquote(p));
        } else if let Some(p) = line.strip_prefix("rename to ") {
            f.path = unquote(p);
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            f.binary = true;
        } else if let Some(p) = line.strip_prefix("+++ ") {
            if p != "/dev/null" {
                f.path = strip_prefix_path(p);
            }
        } else if line.starts_with("--- ") && f.hunks.is_empty() {
            // path already known from the header
        } else if let Some(h) = line.strip_prefix("@@ ") {
            // @@ -a,b +c,d @@
            let mut it = h.split_whitespace();
            let num = |s: Option<&str>, sign: char| -> u32 {
                s.and_then(|s| s.strip_prefix(sign))
                    .and_then(|s| s.split(',').next())
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0)
            };
            let o = num(it.next(), '-');
            let n = num(it.next(), '+');
            old_no = o;
            new_no = n;
            f.hunks.push(Hunk { old_start: o, new_start: n, lines: vec![] });
        } else if let Some(hunk) = f.hunks.last_mut() {
            let (kind, body) = match line.chars().next() {
                Some('+') => (LineKind::Add, &line[1..]),
                Some('-') => (LineKind::Del, &line[1..]),
                Some(' ') => (LineKind::Context, &line[1..]),
                Some('\\') => {
                    // "\ No newline at end of file" belongs to the line before it
                    if let Some(l) = hunk.lines.last_mut() {
                        l.no_eol = true;
                    }
                    continue;
                }
                _ => continue,
            };
            let raw_body = raw.get(1..).unwrap_or("").to_string();
            let (old, new) = match kind {
                LineKind::Context => {
                    old_no += 1;
                    new_no += 1;
                    (Some(old_no - 1), Some(new_no - 1))
                }
                LineKind::Del => {
                    old_no += 1;
                    f.dels += 1;
                    (Some(old_no - 1), None)
                }
                LineKind::Add => {
                    new_no += 1;
                    f.adds += 1;
                    (None, Some(new_no - 1))
                }
            };
            hunk.lines.push(Line { kind, text: body.replace('\t', "    "), raw: raw_body, no_eol: false, old, new });
        }
    }
    files
}

#[cfg(test)]
mod tests {
    #[test]
    fn untracked_files_binary_from_their_start() {
        let dir = std::env::temp_dir().join(format!("vegit-untracked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        // binary: a NUL early on, then lots of text (only the start is looked at)
        let mut bin = vec![b'x'; 100];
        bin.push(0);
        bin.extend(std::iter::repeat_n(b'a', 50_000));
        std::fs::write(dir.join("v.bin"), &bin).unwrap();
        // text: a NUL only after the first 8000 bytes stays text, like git
        let mut late = "line\n".repeat(2000).into_bytes();
        late.push(0);
        std::fs::write(dir.join("late.txt"), &late).unwrap();
        std::fs::write(dir.join("t.txt"), "one\ntwo\nthree").unwrap();
        std::fs::write(dir.join("empty.txt"), "").unwrap();
        let d = |p: &str| super::untracked_diff(&dir, p);
        let (b, l, t, e, f, gone) = (d("v.bin"), d("late.txt"), d("t.txt"), d("empty.txt"), d("folder"), d("missing"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(b.binary && b.hunks.is_empty());
        assert!(!l.binary && l.adds == 2001, "{}", l.adds);
        assert!(!t.binary && t.adds == 3 && t.hunks[0].lines[2].no_eol);
        assert!(!e.binary && e.adds == 0 && e.hunks.is_empty());
        assert!(f.binary, "a folder (nested repository)");
        assert!(!gone.binary && gone.hunks.is_empty());
    }

    use super::*;

    const SAMPLE: &str = "diff --git a/src/a.rs b/src/a.rs\n\
index 111..222 100644\n\
--- a/src/a.rs\n\
+++ b/src/a.rs\n\
@@ -10,3 +10,4 @@ fn x() {\n \
keep\n\
-old\n\
+new\n\
+more\n \
tail\n\
diff --git a/img.png b/img.png\n\
new file mode 100644\n\
Binary files /dev/null and b/img.png differ\n\
diff --git a/old/name.rs b/new/name.rs\n\
similarity index 100%\n\
rename from old/name.rs\n\
rename to new/name.rs\n\
diff --git a/gone.txt b/gone.txt\n\
deleted file mode 100644\n\
--- a/gone.txt\n\
+++ /dev/null\n\
@@ -1 +0,0 @@\n\
-bye\r\n";

    #[test]
    fn parses_files_statuses_and_counts() {
        let f = parse(SAMPLE);
        assert_eq!(f.len(), 4);
        assert_eq!((f[0].path.as_str(), f[0].status, f[0].adds, f[0].dels), ("src/a.rs", 'M', 2, 1));
        assert!(f[1].binary && f[1].status == 'A');
        assert_eq!((f[2].status, f[2].old_path.as_deref(), f[2].path.as_str()), ('R', Some("old/name.rs"), "new/name.rs"));
        assert_eq!((f[3].status, f[3].path.as_str(), f[3].dels), ('D', "gone.txt", 1));
        assert_eq!(f[3].hunks[0].lines[0].text, "bye"); // CR stripped
    }

    #[test]
    fn odd_file_names() {
        let d = "diff --git a/my file.txt b/my file.txt\n--- a/my file.txt\t\n+++ b/my file.txt\t\n@@ -1 +1 @@\n-a\n+b\n\
diff --git \"a/q\\\"x\" \"b/q\\\"x\"\n--- \"a/q\\\"x\"\n+++ \"b/q\\\"x\"\n@@ -1 +1 @@\n-a\n+b\n";
        let f = parse(d);
        assert_eq!(f[0].path, "my file.txt");
        assert_eq!(f[1].path, "q\"x");
        assert_eq!(unquote("\"\\303\\251\""), "é");
    }

    #[test]
    fn numbers_lines() {
        let f = parse(SAMPLE);
        let l = &f[0].hunks[0].lines;
        assert_eq!((l[0].old, l[0].new), (Some(10), Some(10)));
        assert_eq!((l[1].old, l[1].new), (Some(11), None));
        assert_eq!((l[2].old, l[2].new), (None, Some(11)));
        assert_eq!((l[4].old, l[4].new), (Some(12), Some(13)));
    }
}
