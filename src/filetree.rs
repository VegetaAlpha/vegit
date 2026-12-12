//! Folder tree over a flat list of paths (`git ls-tree -r`): folders first, open / close,
//! single-child folder chains shown as one row (`src/main/java/`), like VS Code's compact folders.

use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
struct Node {
    dirs: BTreeMap<String, Node>,
    /// (name, index into `FileTree::files`)
    files: Vec<(String, usize)>,
    count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// `path` is the full folder path with a trailing `/`; `label` may span several levels.
    Dir { path: String, label: String, depth: usize, open: bool, count: usize },
    File { idx: usize, depth: usize },
}

pub struct FileTree {
    pub files: Vec<String>,
    root: Node,
    open: HashSet<String>,
    pub items: Vec<Item>,
}

impl FileTree {
    pub fn new(files: Vec<String>) -> Self {
        let mut root = Node::default();
        for (i, f) in files.iter().enumerate() {
            let mut node = &mut root;
            node.count += 1;
            let mut parts = f.split('/').peekable();
            while let Some(p) = parts.next() {
                if parts.peek().is_none() {
                    node.files.push((p.to_string(), i));
                } else {
                    node = node.dirs.entry(p.to_string()).or_default();
                    node.count += 1;
                }
            }
        }
        let mut t = FileTree { files, root, open: HashSet::new(), items: Vec::new() };
        t.rebuild();
        t
    }

    fn rebuild(&mut self) {
        let mut items = Vec::new();
        walk(&self.root, "", 0, &self.open, &mut items);
        self.items = items;
    }

    /// Open / close the folder at row `i`. Returns false if the row is a file.
    pub fn toggle(&mut self, i: usize) -> bool {
        let Some(Item::Dir { path, open, .. }) = self.items.get(i) else { return false };
        if *open {
            self.open.remove(path);
        } else {
            self.open.insert(path.clone());
        }
        self.rebuild();
        true
    }

    pub fn file_at(&self, i: usize) -> Option<&String> {
        match self.items.get(i)? {
            Item::File { idx, .. } => self.files.get(*idx),
            Item::Dir { .. } => None,
        }
    }

    /// Next / previous visible file row from `i` (skips folders).
    pub fn step_file(&self, i: usize, d: isize) -> Option<usize> {
        let mut j = i as isize;
        loop {
            j += d;
            if j < 0 || j >= self.items.len() as isize {
                return None;
            }
            if matches!(self.items[j as usize], Item::File { .. }) {
                return Some(j as usize);
            }
        }
    }
}

fn walk(node: &Node, prefix: &str, depth: usize, open: &HashSet<String>, out: &mut Vec<Item>) {
    for (name, child) in &node.dirs {
        // compact chains: a/ → b/ → c/ with nothing else in between shows as one row `a/b/c/`
        let mut label = format!("{name}/");
        let mut path = format!("{prefix}{name}/");
        let mut cur = child;
        while cur.files.is_empty() && cur.dirs.len() == 1 {
            let (n, c) = cur.dirs.iter().next().expect("one dir");
            label.push_str(&format!("{n}/"));
            path.push_str(&format!("{n}/"));
            cur = c;
        }
        let is_open = open.contains(&path);
        out.push(Item::Dir { path: path.clone(), label, depth, open: is_open, count: cur.count });
        if is_open {
            walk(cur, &path, depth + 1, open, out);
        }
    }
    for (_, idx) in &node.files {
        out.push(Item::File { idx: *idx, depth });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> FileTree {
        FileTree::new(
            ["README.md", "src/main.rs", "src/ui/draw.rs", "docs/a/b/c.md", "Cargo.toml"].map(String::from).to_vec(),
        )
    }

    #[test]
    fn folders_first_closed_and_compacted() {
        let t = tree();
        let labels: Vec<String> = t
            .items
            .iter()
            .map(|i| match i {
                Item::Dir { label, count, .. } => format!("{label}({count})"),
                Item::File { idx, .. } => t.files[*idx].clone(),
            })
            .collect();
        assert_eq!(labels, ["docs/a/b/(1)", "src/(2)", "README.md", "Cargo.toml"]);
    }

    #[test]
    fn open_close_and_step() {
        let mut t = tree();
        assert!(t.toggle(1)); // src/
        assert_eq!(t.items.len(), 6); // docs, src, ui/, main.rs, README, Cargo
        assert!(matches!(&t.items[2], Item::Dir { label, depth: 1, .. } if label == "ui/"));
        assert_eq!(t.file_at(3).map(String::as_str), Some("src/main.rs"));
        assert_eq!(t.step_file(0, 1), Some(3));
        assert_eq!(t.step_file(3, -1), None);
        assert!(!t.toggle(3));
        assert!(t.toggle(1));
        assert_eq!(t.items.len(), 4);
    }
}

// ---------------------------------------------------------------- generic path lists

/// A row of a list of changed paths shown as a tree (commit files, …).
#[derive(Clone, Debug, PartialEq)]
pub enum PRow {
    /// `files` are indexes into the input paths.
    Dir { path: String, label: String, depth: usize, closed: bool, files: Vec<usize> },
    File { idx: usize, depth: usize, label: String },
}

/// Folders first (open unless listed in `closed`), single-child chains compacted; `tree == false`
/// gives a flat list of full paths in the input order.
pub fn path_rows(paths: &[&str], closed: &HashSet<String>, tree: bool) -> Vec<PRow> {
    if !tree {
        return paths.iter().enumerate().map(|(i, p)| PRow::File { idx: i, depth: 0, label: p.to_string() }).collect();
    }
    #[derive(Default)]
    struct N {
        dirs: BTreeMap<String, N>,
        files: Vec<usize>,
    }
    fn all(n: &N, out: &mut Vec<usize>) {
        for c in n.dirs.values() {
            all(c, out);
        }
        out.extend(&n.files);
    }
    let mut root = N::default();
    for (i, p) in paths.iter().enumerate() {
        let parts: Vec<&str> = p.split('/').collect();
        let mut n = &mut root;
        for d in &parts[..parts.len() - 1] {
            n = n.dirs.entry(d.to_string()).or_default();
        }
        n.files.push(i);
    }
    fn walk(n: &N, prefix: &str, depth: usize, paths: &[&str], closed: &HashSet<String>, out: &mut Vec<PRow>) {
        for (name, child) in &n.dirs {
            let (mut label, mut path, mut cur) = (name.clone(), format!("{prefix}{name}"), child);
            while cur.files.is_empty() && cur.dirs.len() == 1 {
                let (nm, c) = cur.dirs.iter().next().expect("one");
                label = format!("{label}/{nm}");
                path = format!("{path}/{nm}");
                cur = c;
            }
            let is_closed = closed.contains(&path);
            let mut files = Vec::new();
            all(cur, &mut files);
            out.push(PRow::Dir { path: path.clone(), label, depth, closed: is_closed, files });
            if !is_closed {
                walk(cur, &format!("{path}/"), depth + 1, paths, closed, out);
            }
        }
        let mut fs = n.files.clone();
        fs.sort_by(|a, b| paths[*a].cmp(paths[*b]));
        for i in fs {
            let label = paths[i].rsplit('/').next().unwrap_or(paths[i]).to_string();
            out.push(PRow::File { idx: i, depth, label });
        }
    }
    let mut out = Vec::new();
    walk(&root, "", 0, paths, closed, &mut out);
    out
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn rows_for_changed_paths() {
        let paths = ["src/a.rs", "src/ui/b.rs", "README.md", "docs/x/y.md"];
        let rows = path_rows(&paths, &HashSet::new(), true);
        let labels: Vec<String> = rows
            .iter()
            .map(|r| match r {
                PRow::Dir { label, depth, .. } => format!("{depth}:{label}/"),
                PRow::File { label, depth, .. } => format!("{depth}:{label}"),
            })
            .collect();
        assert_eq!(labels, ["0:docs/x/", "1:y.md", "0:src/", "1:ui/", "2:b.rs", "1:a.rs", "0:README.md"]);
        let mut closed = HashSet::new();
        closed.insert("src".to_string());
        assert_eq!(path_rows(&paths, &closed, true).len(), 4);
        assert_eq!(path_rows(&paths, &closed, false).len(), 4);
    }
}
