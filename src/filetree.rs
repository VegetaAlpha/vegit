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
