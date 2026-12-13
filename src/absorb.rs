//! Absorb (like `git absorb`): each staged change goes into the commit of the current branch that
//! wrote the lines it touches — "amend into an older commit", but vegit finds the commit itself.
//!
//! Pure logic only (parsing `git diff -U0` and `git blame --porcelain`, picking a commit per
//! hunk, writing the patches); `App::do_absorb` in `ops.rs` runs git.

use std::collections::HashMap;

/// One hunk of `git diff -U0` (no context lines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// First removed line in the old file — or, when nothing is removed, the line the new lines
    /// go after (0 = top of the file), like the unified-diff header.
    pub old_start: usize,
    pub old_len: usize,
    pub new_len: usize,
    /// The `-` / `+` / `\` lines, each with its newline.
    pub body: String,
}

/// The hunks of one modified file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub hunks: Vec<Hunk>,
}

/// Parse `git diff --cached -U0 --no-renames --src-prefix=a/ --dst-prefix=b/`. Only plain
/// modified text files can be absorbed: new / deleted / binary files, mode changes and quoted
/// paths are left out and counted in the second value.
pub fn parse_diff(diff: &str) -> (Vec<FileDiff>, usize) {
    let mut files = Vec::new();
    let mut skipped = 0;
    let mut cur: Option<FileDiff> = None;
    let mut ok = false;
    let mut in_hunk = false;
    let flush = |cur: &mut Option<FileDiff>, ok: bool, files: &mut Vec<FileDiff>, skipped: &mut usize| {
        if let Some(f) = cur.take() {
            if ok && !f.hunks.is_empty() {
                files.push(f);
            } else {
                *skipped += 1;
            }
        }
    };
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush(&mut cur, ok, &mut files, &mut skipped);
            in_hunk = false;
            let path = git_path(rest.trim_end_matches(['\n', '\r']));
            ok = path.is_some();
            cur = Some(FileDiff { path: path.unwrap_or_default(), hunks: Vec::new() });
            continue;
        }
        let Some(f) = cur.as_mut() else { continue };
        if line.starts_with("@@ ") {
            match parse_header(line) {
                Some((a, n, m)) => f.hunks.push(Hunk { old_start: a, old_len: n, new_len: m, body: String::new() }),
                None => ok = false,
            }
            in_hunk = true;
            continue;
        }
        if in_hunk {
            if let Some(h) = f.hunks.last_mut()
                && (line.starts_with('-') || line.starts_with('+') || line.starts_with('\\'))
            {
                h.body.push_str(line);
                if !line.ends_with('\n') {
                    h.body.push('\n');
                }
            }
            continue;
        }
        // header lines between "diff --git" and the first hunk
        if line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
            || line.starts_with("old mode")
            || line.starts_with("new mode")
            || line.starts_with("Binary files")
            || line.starts_with("GIT binary patch")
            || line.starts_with("rename ")
            || line.starts_with("copy ")
        {
            ok = false;
        }
    }
    flush(&mut cur, ok, &mut files, &mut skipped);
    (files, skipped)
}

/// The path of a `diff --git a/X b/X` line (no renames, so both halves are equal); None when git
/// quoted it.
fn git_path(rest: &str) -> Option<String> {
    if rest.starts_with('"') || rest.len() < 7 || !(rest.len() - 5).is_multiple_of(2) {
        return None;
    }
    let n = (rest.len() - 5) / 2;
    let (a, b) = (rest.get(2..2 + n)?, rest.get(2 + n + 3..)?);
    (rest.starts_with("a/") && rest.get(2 + n..2 + n + 3) == Some(" b/") && a == b).then(|| a.to_string())
}

/// `@@ -a[,n] +b[,m] @@…` → (a, n, m).
fn parse_header(l: &str) -> Option<(usize, usize, usize)> {
    let mut it = l.split_whitespace().skip(1);
    let old = it.next()?.strip_prefix('-')?;
    let new = it.next()?.strip_prefix('+')?;
    let range = |s: &str| -> Option<(usize, usize)> {
        match s.split_once(',') {
            Some((a, n)) => Some((a.parse().ok()?, n.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (a, n) = range(old)?;
    let (_, m) = range(new)?;
    Some((a, n, m))
}

/// `git blame --porcelain` → the commit (full hex id) of each line, line 1 first.
pub fn parse_blame(porcelain: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in porcelain.lines() {
        if l.starts_with('\t') {
            continue;
        }
        let mut it = l.split(' ');
        let (Some(sha), Some(_orig), Some(fin)) = (it.next(), it.next(), it.next()) else { continue };
        if !(sha.len() == 40 || sha.len() == 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(fin) = fin.parse::<usize>() else { continue };
        if fin == 0 {
            continue;
        }
        if out.len() < fin {
            out.resize(fin, String::new());
        }
        out[fin - 1] = sha.to_string();
    }
    out
}

/// The commit a hunk belongs to, as its rank in the branch's own commits (0 = newest), or None.
///
/// - Changed / removed lines: all of them were written by the same commit of the branch.
/// - Only added lines: the lines right above and below come from the same commit.
///
/// And no newer commit of the branch wrote a line right next to the change: moving the change
/// that far back would make the rebase stop on a conflict.
pub fn owner(h: &Hunk, lines: &[String], rank: &HashMap<String, usize>) -> Option<usize> {
    let who = |l: usize| -> Option<Option<usize>> {
        if l == 0 || l > lines.len() {
            return None; // no such line
        }
        Some(rank.get(&lines[l - 1]).copied())
    };
    let (own, around): (Vec<usize>, Vec<usize>) = if h.old_len > 0 {
        let lo = h.old_start;
        let hi = h.old_start + h.old_len - 1;
        ((lo..=hi).collect(), vec![lo.wrapping_sub(1), hi + 1])
    } else {
        (vec![h.old_start, h.old_start + 1], vec![])
    };
    let mut target: Option<usize> = None;
    let mut any = false;
    for l in own {
        match who(l) {
            None if h.old_len == 0 => continue, // top / bottom of the file
            None => return None,
            Some(None) => return None, // older than the branch, or not blamed
            Some(Some(r)) => {
                if target.is_some_and(|t| t != r) {
                    return None;
                }
                target = Some(r);
                any = true;
            }
        }
    }
    let t = target.filter(|_| any)?;
    for l in around {
        if let Some(Some(r)) = who(l)
            && r < t
        {
            return None;
        }
    }
    Some(t)
}

/// A patch of some hunks of one file (`picked` = indexes into `f.hunks`, ascending) for a tree
/// that already has the hunks in `applied` (index, new_len - old_len) of the same file. Apply
/// with `git apply --unidiff-zero`.
pub fn file_patch(f: &FileDiff, picked: &[usize], applied: &[(usize, isize)]) -> String {
    let mut s = format!("diff --git a/{p} b/{p}\n--- a/{p}\n+++ b/{p}\n", p = f.path);
    let mut pd: isize = 0;
    for &i in picked {
        let h = &f.hunks[i];
        let shift: isize = applied.iter().filter(|(j, _)| *j < i).map(|(_, d)| d).sum();
        let a = h.old_start as isize + shift;
        let b = if h.old_len == 0 {
            a + 1 + pd
        } else if h.new_len == 0 {
            a - 1 + pd
        } else {
            a + pd
        };
        s.push_str(&format!("@@ -{},{} +{},{} @@\n", a.max(0), h.old_len, b.max(0), h.new_len));
        s.push_str(&h.body);
        pd += h.new_len as isize - h.old_len as isize;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/src/a.rs b/src/a.rs\nindex 111..222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3 +3 @@ fn x\n-old\n+new\n@@ -10,0 +11,2 @@\n+one\n+two\n\
diff --git a/new.txt b/new.txt\nnew file mode 100644\nindex 000..333\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hi\n\
diff --git a/my file b/my file\nindex 1..2 100644\n--- a/my file\n+++ b/my file\n@@ -1,2 +0,0 @@\n--- a/x\n-b\n\\ No newline at end of file\n";

    #[test]
    fn parses_only_modified_files() {
        let (files, skipped) = parse_diff(DIFF);
        assert_eq!(skipped, 1);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!(files[0].hunks[0], Hunk { old_start: 3, old_len: 1, new_len: 1, body: "-old\n+new\n".into() });
        assert_eq!(files[0].hunks[1], Hunk { old_start: 10, old_len: 0, new_len: 2, body: "+one\n+two\n".into() });
        assert_eq!(files[1].path, "my file");
        assert_eq!(files[1].hunks[0].body, "--- a/x\n-b\n\\ No newline at end of file\n");
        assert_eq!(git_path("\"a/x\\ty\" \"b/x\\ty\""), None);
    }

    #[test]
    fn blame_lines() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let p = format!("{a} 1 1 2\nauthor X\nsummary s\nfilename f\n\tl1\n{a} 2 2\n\tl2\n{b} 5 3 1\nprevious {a} f\nfilename f\n\tl3\n");
        assert_eq!(parse_blame(&p), vec![a.clone(), a, b]);
    }

    fn lines(s: &str) -> Vec<String> {
        s.chars().map(|c| c.to_string()).collect()
    }

    #[test]
    fn picks_the_commit_that_wrote_the_lines() {
        // ranks: n = newest, o = older; '.' = before the branch
        let rank: HashMap<String, usize> = [("n".to_string(), 0), ("o".to_string(), 1)].into();
        let l = lines("..ooo.nn");
        let h = |a, n, m| Hunk { old_start: a, old_len: n, new_len: m, body: String::new() };
        assert_eq!(owner(&h(4, 1, 1), &l, &rank), Some(1)); // inside o
        assert_eq!(owner(&h(4, 2, 0), &l, &rank), Some(1));
        assert_eq!(owner(&h(2, 2, 1), &l, &rank), None); // part older than the branch
        assert_eq!(owner(&h(3, 0, 2), &l, &rank), Some(1)); // added between two o lines
        assert_eq!(owner(&h(5, 0, 1), &l, &rank), None); // between o and '.'
        assert_eq!(owner(&h(8, 0, 1), &l, &rank), Some(0)); // after the last line
        assert_eq!(owner(&h(7, 1, 1), &l, &rank), Some(0));
        // o's line right next to n's change is fine; n's line right next to o's change is not
        let l = lines("oonn");
        assert_eq!(owner(&h(3, 1, 1), &l, &rank), Some(0));
        assert_eq!(owner(&h(2, 1, 1), &l, &rank), None);
    }

    #[test]
    fn patches_follow_earlier_hunks() {
        let f = FileDiff {
            path: "f".into(),
            hunks: vec![
                Hunk { old_start: 2, old_len: 0, new_len: 2, body: "+x\n+y\n".into() },
                Hunk { old_start: 5, old_len: 1, new_len: 1, body: "-a\n+b\n".into() },
                Hunk { old_start: 9, old_len: 2, new_len: 0, body: "-c\n-d\n".into() },
            ],
        };
        // all at once: the same numbers as git
        assert_eq!(file_patch(&f, &[0, 1, 2], &[]), "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -2,0 +3,2 @@\n+x\n+y\n@@ -5,1 +7,1 @@\n-a\n+b\n@@ -9,2 +10,0 @@\n-c\n-d\n");
        // hunk 0 already in (2 more lines): the others move down
        assert_eq!(file_patch(&f, &[1, 2], &[(0, 2)]), "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -7,1 +7,1 @@\n-a\n+b\n@@ -11,2 +10,0 @@\n-c\n-d\n");
    }
}
