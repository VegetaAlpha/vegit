//! Partial patches for staging / unstaging / discarding single lines or hunks.
//!
//! The diff we show is "pre → post" (index → worktree for unstaged, HEAD → index for staged).
//! - **Forward** (stage selected lines: `git apply --cached`): unselected `+` lines are dropped,
//!   unselected `-` lines become context — the result only changes what was picked.
//! - **Reverse** (unstage: `git apply --cached -R`, discard: `git apply -R`): the patch is applied
//!   backwards to the post-image, so unselected `+` lines become context and unselected `-`
//!   lines are dropped.
//!
//! Headers always describe a modification (`--- a/x` / `+++ b/x`), like lazygit: that also works
//! for a new file that was added with `git add -N` (its index entry is an empty file).

use crate::diff::{FileDiff, LineKind};

pub fn build(fd: &FileDiff, selected: &dyn Fn(usize, usize) -> bool, reverse: bool) -> Option<String> {
    // Both sides use the current name: for a staged rename the index has only the new path, and
    // an "a/old → b/new" header would make `git apply -R` undo the rename.
    let p = &fd.path;
    let mut out = format!("diff --git a/{p} b/{p}\n--- a/{p}\n+++ b/{p}\n");
    let mut any = false;
    // forward: shift of the new side caused by earlier hunks; reverse: shift of the old side
    let mut shift: i64 = 0;
    for (hi, h) in fd.hunks.iter().enumerate() {
        // (mark, raw text, no newline at end of file)
        let mut rows: Vec<(char, &str, bool)> = Vec::new();
        let mut changes = 0;
        for (li, l) in h.lines.iter().enumerate() {
            let sel = selected(hi, li);
            let mark = match (l.kind, sel, reverse) {
                (LineKind::Context, _, _) => Some(' '),
                (LineKind::Add, true, _) => Some('+'),
                (LineKind::Del, true, _) => Some('-'),
                (LineKind::Add, false, false) => None,
                (LineKind::Del, false, false) => Some(' '),
                (LineKind::Add, false, true) => Some(' '),
                (LineKind::Del, false, true) => None,
            };
            if let Some(m) = mark {
                if m != ' ' {
                    changes += 1;
                }
                rows.push((m, &l.raw, l.no_eol));
            }
        }
        if changes == 0 {
            continue;
        }
        any = true;
        // "\ No newline at end of file" may only follow the last line of a side. A line that
        // lost its newline on one side but now has lines after it is split into -/+.
        let last_old = rows.iter().rposition(|r| r.0 != '+');
        let last_new = rows.iter().rposition(|r| r.0 != '-');
        let mut body = String::new();
        let (mut n_old, mut n_new) = (0i64, 0i64);
        let line = |body: &mut String, m: char, t: &str, eol_mark: bool| {
            body.push(m);
            body.push_str(t);
            body.push('\n');
            if eol_mark {
                body.push_str("\\ No newline at end of file\n");
            }
        };
        for (i, (m, t, no_eol)) in rows.iter().copied().enumerate() {
            let lo = Some(i) == last_old;
            let ln = Some(i) == last_new;
            match m {
                ' ' => {
                    n_old += 1;
                    n_new += 1;
                    match (no_eol, lo, ln) {
                        (true, true, false) => {
                            line(&mut body, '-', t, true);
                            line(&mut body, '+', t, false);
                        }
                        (true, false, true) => {
                            line(&mut body, '-', t, false);
                            line(&mut body, '+', t, true);
                        }
                        (true, true, true) => line(&mut body, ' ', t, true),
                        _ => line(&mut body, ' ', t, false),
                    }
                }
                '-' => {
                    n_old += 1;
                    line(&mut body, '-', t, no_eol && lo);
                }
                _ => {
                    n_new += 1;
                    line(&mut body, '+', t, no_eol && ln);
                }
            }
        }
        let (os, ns) = if reverse {
            let ns = h.new_start as i64;
            ((ns + shift).max(0), ns)
        } else {
            let os = h.old_start as i64;
            (os, (os + shift).max(0))
        };
        // an empty side starts at the line before (git's convention for "-0,0" / "+N,0")
        let os = if n_old == 0 && os > 0 && reverse { os - 1 } else { os };
        let ns = if n_new == 0 && ns > 0 && !reverse { ns - 1 } else { ns };
        out.push_str(&format!("@@ -{os},{n_old} +{ns},{n_new} @@\n"));
        out.push_str(&body);
        shift += if reverse { n_old - n_new } else { n_new - n_old };
    }
    any.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::parse;

    const D: &str = "diff --git a/f.txt b/f.txt\n\
--- a/f.txt\n\
+++ b/f.txt\n\
@@ -1,4 +1,4 @@\n \
a\n\
-b\n\
-c\n\
+B\n\
+C\n \
d\n\
@@ -10,2 +10,3 @@\n \
x\n\
+y\n \
z\n";

    #[test]
    fn stage_one_line_forward() {
        let fd = &parse(D)[0];
        // pick only "-b" (hunk 0, line 1)
        let p = build(fd, &|h, l| h == 0 && l == 1, false).unwrap();
        assert_eq!(p, "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,4 +1,3 @@\n a\n-b\n c\n d\n");
    }

    #[test]
    fn forward_shifts_later_hunks() {
        let fd = &parse(D)[0];
        // "+B" in hunk 0 and "+y" in hunk 1
        let p = build(fd, &|h, l| (h == 0 && l == 3) || (h == 1 && l == 1), false).unwrap();
        assert!(p.contains("@@ -1,4 +1,5 @@\n a\n b\n c\n+B\n d\n"));
        assert!(p.contains("@@ -10,2 +11,3 @@\n x\n+y\n z\n"));
    }

    #[test]
    fn unstage_reverse_keeps_unpicked_adds_as_context() {
        let fd = &parse(D)[0];
        // reverse-pick "+C" only
        let p = build(fd, &|h, l| h == 0 && l == 4, true).unwrap();
        assert!(p.contains("@@ -1,3 +1,4 @@\n a\n B\n+C\n d\n"), "{p}");
    }

    #[test]
    fn no_newline_line_followed_by_more_lines_is_split() {
        // "one\ntwo" → "one\ntwo\nthree\nfour": stage only "+three"
        let d = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,4 @@\n one\n-two\n\\ No newline at end of file\n+two\n+three\n+four\n\\ No newline at end of file\n";
        let fd = &parse(d)[0];
        let three = fd.hunks[0].lines.iter().position(|l| l.text == "three").unwrap();
        let p = build(fd, &|_, l| l == three, false).unwrap();
        assert!(p.contains("@@ -1,2 +1,3 @@\n one\n-two\n\\ No newline at end of file\n+two\n+three\n"), "{p}");
    }

    #[test]
    fn nothing_selected_is_none() {
        let fd = &parse(D)[0];
        assert!(build(fd, &|_, _| false, false).is_none());
    }

    #[test]
    fn keeps_no_newline_marker_and_tabs() {
        let d = "diff --git a/t b/t\n--- a/t\n+++ b/t\n@@ -1 +1 @@\n-\told\n\\ No newline at end of file\n+\tnew\n\\ No newline at end of file\n";
        let fd = &parse(d)[0];
        let p = build(fd, &|_, _| true, false).unwrap();
        assert!(p.ends_with("-\told\n\\ No newline at end of file\n+\tnew\n\\ No newline at end of file\n"), "{p}");
    }
}
