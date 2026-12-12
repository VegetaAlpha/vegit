//! The `:` command bar — a small shell: commands with sub-commands and arguments, Tab completion,
//! fish-style ghost suggestion, aliases (`co`, `cp`), fuzzy matching, recent commands, and the
//! things you can do with the selected item listed before anything is typed.

use std::rc::Rc;

use crate::popup::Act;

pub type RunFn = Rc<dyn Fn(&[String], &str) -> Act>;

#[derive(Clone, Debug)]
pub enum Arg {
    None,
    /// Free text (`commit <message>`); `opt` = may be empty.
    Text { opt: bool, ph: String },
    /// One of a list of values (value, description).
    Choice { opt: bool, opts: Vec<(String, String)> },
}

#[derive(Clone)]
pub struct Cmd {
    pub name: String,
    pub alias: Vec<String>,
    /// Keyboard shortcut shown next to the command.
    pub key: String,
    pub desc: String,
    pub arg: Arg,
    pub sub: Vec<Cmd>,
    /// Why it can't be used now.
    pub dis: Option<String>,
    /// What to run: gets the argument values / text.
    pub run: RunFn,
}

impl Cmd {
    pub fn new(name: &str, key: &str, desc: impl Into<String>, run: impl Fn(&[String], &str) -> Act + 'static) -> Self {
        Cmd { name: name.into(), alias: vec![], key: key.into(), desc: desc.into(), arg: Arg::None, sub: vec![], dis: None, run: Rc::new(run) }
    }
    /// A plain action without arguments.
    pub fn act(name: &str, key: &str, desc: impl Into<String>, act: Act) -> Self {
        Cmd::new(name, key, desc, move |_, _| act.clone())
    }
    pub fn group(name: &str, desc: &str, sub: Vec<Cmd>) -> Self {
        Cmd { name: name.into(), alias: vec![], key: String::new(), desc: desc.into(), arg: Arg::None, sub, dis: None, run: Rc::new(|_, _| Act::None) }
    }
    pub fn alias(mut self, a: &[&str]) -> Self {
        self.alias = a.iter().map(|s| s.to_string()).collect();
        self
    }
    pub fn text(mut self, opt: bool, ph: &str) -> Self {
        self.arg = Arg::Text { opt, ph: ph.into() };
        self
    }
    pub fn choice(mut self, opt: bool, opts: Vec<(String, String)>) -> Self {
        self.arg = Arg::Choice { opt, opts };
        self
    }
    pub fn dis(mut self, why: Option<String>) -> Self {
        self.dis = why;
        self
    }
    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.name.as_str()).chain(self.alias.iter().map(String::as_str))
    }
    fn has_more(&self) -> bool {
        !self.sub.is_empty() || !matches!(self.arg, Arg::None)
    }
}

/// A row of the candidate list.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Header(String),
    Info(String, String),
    Item { label: String, fill: String, desc: String, key: String, dis: Option<String>, more: bool },
}

impl Row {
    pub fn selectable(&self) -> bool {
        matches!(self, Row::Item { .. })
    }
}

/// Something that can be typed at the cursor: a command name or an argument value.
#[derive(Clone, Debug)]
pub struct Opt {
    pub name: String,
    pub alias: Vec<String>,
    pub desc: String,
    pub key: String,
    pub dis: Option<String>,
    /// More words follow (sub-command or argument).
    pub more: bool,
    /// An argument value rather than a command.
    pub value: bool,
}

impl Opt {
    fn of(c: &Cmd) -> Self {
        Opt { name: c.name.clone(), alias: c.alias.clone(), desc: c.desc.clone(), key: c.key.clone(), dis: c.dis.clone(), more: c.has_more(), value: false }
    }
}

pub struct Resolved<'a> {
    pub node: Option<&'a Cmd>,
    pub args: Vec<String>,
    /// Input up to (and including the space after) the last complete token.
    pub prefix: String,
    /// The word being typed.
    pub part: String,
    pub text_mode: bool,
    pub text: String,
    /// What fits at the cursor.
    pub opts: Vec<Opt>,
    pub bad: Option<String>,
    /// Byte index just after the last command / sub-command word.
    pub node_end: usize,
}

pub fn resolve<'a>(tree: &'a [Cmd], input: &str) -> Resolved<'a> {
    let mut toks: Vec<(String, usize)> = Vec::new();
    let mut start = None;
    for (i, c) in input.char_indices() {
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                toks.push((input[s..i].to_string(), i));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        toks.push((input[s..].to_string(), input.len()));
    }
    let ends_space = input.is_empty() || input.ends_with(char::is_whitespace);
    let done_n = if ends_space { toks.len() } else { toks.len().saturating_sub(1) };
    let mut list: &[Cmd] = tree;
    let mut node: Option<&Cmd> = None;
    let mut args = Vec::new();
    let mut prefix = String::new();
    let mut pend = 0usize;
    let mut node_end = 0usize;
    let empty = |node, args, prefix, bad: String| Resolved { node, args, prefix, part: String::new(), text_mode: false, text: String::new(), opts: vec![], bad: Some(bad), node_end: 0 };
    for (t, end) in toks.iter().take(done_n) {
        if let Some(n) = node
            && matches!(n.arg, Arg::Text { .. })
        {
            break;
        }
        if let Some(n) = node
            && matches!(n.arg, Arg::Choice { .. })
        {
            args.push(t.clone());
            prefix = format!("{} ", &input[..*end]);
            pend = *end;
            continue;
        }
        match list.iter().find(|c| c.names().any(|x| x == t)) {
            Some(n) => {
                node = Some(n);
                list = &n.sub;
                prefix = format!("{} ", &input[..*end]);
                pend = *end;
                node_end = *end;
            }
            None => return empty(node, args, prefix, t.clone()),
        }
    }
    if let Some(n) = node
        && matches!(n.arg, Arg::Text { .. })
    {
        // (the separator may be a non-breaking space: slice by position, not by prefix length)
        let text = input.get(pend..).unwrap_or("").trim().to_string();
        return Resolved { node, args, prefix, part: String::new(), text_mode: true, text, opts: vec![], bad: None, node_end };
    }
    let part = if ends_space { String::new() } else { toks.last().map(|t| t.0.clone()).unwrap_or_default() };
    let mut opts = Vec::new();
    match node {
        None => opts.extend(list.iter().map(Opt::of)),
        Some(n) if !n.sub.is_empty() => opts.extend(n.sub.iter().map(Opt::of)),
        Some(n) => {
            if let Arg::Choice { opts: o, .. } = &n.arg
                && args.is_empty()
            {
                opts.extend(o.iter().map(|(v, d)| Opt { name: v.clone(), alias: vec![], desc: d.clone(), key: String::new(), dis: None, more: false, value: true }));
            }
        }
    }
    Resolved { node, args, prefix, part, text_mode: false, text: String::new(), opts, bad: None, node_end }
}

fn fuzzy(s: &str, q: &str) -> bool {
    let mut it = q.chars().peekable();
    for c in s.chars() {
        if it.peek() == Some(&c) {
            it.next();
        }
    }
    it.peek().is_none()
}

/// Candidate rows for the input. `context` rows (things to do with the selection) and `recent`
/// commands are shown first when nothing is typed.
pub fn candidates(tree: &[Cmd], input: &str, context: &[Row], recent: &[String]) -> Vec<Row> {
    if input.trim().is_empty() {
        let mut out: Vec<Row> = context.to_vec();
        if !recent.is_empty() {
            out.push(Row::Header("Recent".into()));
            out.extend(recent.iter().map(|r| Row::Item { label: r.clone(), fill: r.clone(), desc: String::new(), key: String::new(), dis: None, more: false }));
        }
        out.push(Row::Header("All commands — type to filter, Tab to complete".into()));
        out.extend(tree.iter().map(|c| Row::Item {
            label: c.name.clone(),
            fill: format!("{}{}", c.name, if c.has_more() { " " } else { "" }),
            desc: c.desc.clone(),
            key: c.key.clone(),
            dis: c.dis.clone(),
            more: c.has_more(),
        }));
        return out;
    }
    let r = resolve(tree, input);
    if let Some(b) = r.bad {
        return vec![Row::Info(format!("Unknown \"{b}\""), "Backspace, then Tab to see what fits here".into())];
    }
    if r.text_mode {
        let n = r.node.expect("text mode has a node");
        let ph = match &n.arg {
            Arg::Text { ph, .. } => ph.clone(),
            _ => String::new(),
        };
        let line = if r.text.is_empty() { ph } else { format!("Enter → {} \"{}\"", n.name, r.text) };
        return vec![Row::Header(format!("{} — {}", n.name, n.desc)), Row::Info(line, String::new())];
    }
    if r.opts.is_empty() {
        if !r.part.is_empty() && !matches!(r.node.map(|n| &n.arg), Some(Arg::Choice { .. })) {
            return vec![Row::Info(format!("Unknown \"{}\"", r.part), format!("{} takes nothing more", r.node.map(|n| n.name.as_str()).unwrap_or("")))];
        }
        return match r.node {
            Some(n) => vec![Row::Info(format!("Enter → {}", input.trim()), n.desc.clone())],
            None => vec![],
        };
    }
    let part = r.part.to_lowercase();
    let mut scored: Vec<(u8, Row)> = r
        .opts
        .into_iter()
        .filter_map(|Opt { name, alias, desc, key, dis, more, .. }| {
            let names: Vec<String> = std::iter::once(name.to_lowercase()).chain(alias.iter().map(|a| a.to_lowercase())).collect();
            let sc = if part.is_empty() {
                1
            } else if names.contains(&part) {
                4
            } else if names.iter().any(|n| n.starts_with(&part)) {
                3
            } else if names.iter().any(|n| n.contains(&part)) {
                2
            } else if names.iter().any(|n| fuzzy(n, &part)) {
                1
            } else {
                0
            };
            (sc > 0).then(|| {
                let fill = format!("{}{}{}", r.prefix, name, if more { " " } else { "" });
                (sc, Row::Item { label: name, fill, desc, key, dis, more })
            })
        })
        .collect();
    if scored.is_empty() {
        return vec![Row::Info(format!("Unknown \"{}\"", r.part), "Backspace, then Tab to see what fits here".into())];
    }
    scored.sort_by_key(|x| std::cmp::Reverse(x.0));
    scored.into_iter().map(|(_, r)| r).collect()
}

/// What Enter does with this input: the act to run, or why it can't run yet.
pub fn run(tree: &[Cmd], input: &str) -> Result<Act, String> {
    let r = resolve(tree, input);
    // a value with spaces (a file name): everything after the command is one argument
    if let Some(n) = r.node
        && let Arg::Choice { opts, .. } = &n.arg
    {
        let rest = input.get(r.node_end..).unwrap_or("").trim();
        if !rest.is_empty() && opts.iter().any(|(v, _)| v == rest) {
            if let Some(d) = &n.dis {
                return Err(d.clone());
            }
            return Ok((n.run)(&[rest.to_string()], ""));
        }
    }
    if let Some(b) = r.bad {
        return Err(format!("Unknown \"{b}\""));
    }
    let mut node = r.node;
    let mut args = r.args.clone();
    if !r.part.is_empty() {
        let hit = r.opts.iter().find(|o| o.name == r.part || o.alias.contains(&r.part));
        match hit {
            Some(o) if o.value => args.push(o.name.clone()),
            Some(_) => {
                let list: &[Cmd] = match node {
                    Some(n) => &n.sub,
                    None => tree,
                };
                node = list.iter().find(|c| c.names().any(|x| x == r.part));
            }
            None => return Err(format!("Unknown \"{}\"", r.part)),
        }
    }
    let Some(n) = node else { return Err("Type a command".into()) };
    if let Some(d) = &n.dis {
        return Err(d.clone());
    }
    if !n.sub.is_empty() && args.is_empty() && matches!(n.arg, Arg::None) {
        return Err(format!("{}: pick one of its sub-commands", n.name));
    }
    match &n.arg {
        Arg::Choice { opt: false, .. } if args.is_empty() => return Err(format!("{} needs a value", n.name)),
        Arg::Text { opt: false, .. } if r.text.is_empty() => return Err(format!("{} needs text after it", n.name)),
        Arg::Choice { opts, .. } => {
            if let Some(a) = args.first()
                && !opts.iter().any(|(v, _)| v == a)
            {
                return Err(format!("Unknown value \"{a}\" for {}", n.name));
            }
            if args.len() > 1 {
                return Err(format!("{} takes one value", n.name));
            }
        }
        Arg::None if !args.is_empty() => return Err(format!("{} takes nothing more", n.name)),
        _ => {}
    }
    Ok((n.run)(&args, &r.text))
}

/// Fish-style suggestion: the rest of the first matching name.
pub fn ghost(tree: &[Cmd], input: &str) -> Option<(String, String)> {
    let r = resolve(tree, input);
    if r.bad.is_some() || r.text_mode || r.part.is_empty() {
        return None;
    }
    let part = r.part.to_lowercase();
    let n = r.part.chars().count();
    r.opts.iter().filter(|o| o.dis.is_none()).find(|o| o.name.to_lowercase().starts_with(&part) && o.name.chars().count() > n).map(|o| {
        let rest: String = o.name.chars().skip(n).collect();
        (rest, format!("{}{}{}", r.prefix, o.name, if o.more { " " } else { "" }))
    })
}

/// The typed word is exactly a command / alias / value: the input that selects it.
pub fn exact(tree: &[Cmd], input: &str) -> Option<String> {
    let r = resolve(tree, input);
    if r.bad.is_some() || r.text_mode || r.part.is_empty() {
        return None;
    }
    r.opts.iter().find(|o| o.name == r.part || o.alias.contains(&r.part)).map(|o| format!("{}{}{}", r.prefix, o.name, if o.more { " " } else { "" }))
}

/// Tab: complete the longest common prefix of what fits, if that adds anything.
pub fn complete_common(tree: &[Cmd], input: &str) -> Option<String> {
    let r = resolve(tree, input);
    if r.bad.is_some() || r.text_mode || r.part.is_empty() {
        return None;
    }
    let p = r.part.to_lowercase();
    // an exact alias / name ("co") wins over longer names it is a prefix of ("commit")
    if r.opts.iter().any(|o| o.name.to_lowercase() == p || o.alias.iter().any(|a| a.to_lowercase() == p)) {
        return None;
    }
    let names: Vec<&String> = r.opts.iter().map(|o| &o.name).filter(|n| n.to_lowercase().starts_with(&p)).collect();
    let first = names.first()?;
    let mut lcp: String = first.to_string();
    for n in &names[1..] {
        while !n.to_lowercase().starts_with(&lcp.to_lowercase()) {
            lcp.pop();
        }
    }
    (lcp.chars().count() > r.part.chars().count()).then(|| format!("{}{}", r.prefix, lcp))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<Cmd> {
        vec![
            Cmd::new("checkout", "Space", "Switch", |a, _| Act::Checkout(a[0].clone()))
                .alias(&["co", "switch"])
                .choice(false, vec![("main".into(), "branch".into()), ("feature/x".into(), "branch".into())]),
            Cmd::new("commit", "c", "Commit", |_, t| Act::QuickCommit(t.into())).text(true, "<message>"),
            Cmd::new("cherry-pick", "C", "Copy", |_, _| Act::Fetch).alias(&["cp"]),
            Cmd::group("stash", "Stash", vec![Cmd::new("pop", "S", "Pop", |_, _| Act::StashApply(0, true)), Cmd::new("push", "s", "Push", |_, _| Act::StashForm)]),
            Cmd::new("fetch", "f", "Fetch", |_, _| Act::Fetch),
        ]
    }

    #[test]
    fn completes_names_aliases_and_values() {
        let t = tree();
        let rows = candidates(&t, "co", &[], &[]);
        assert!(matches!(&rows[0], Row::Item { label, .. } if label == "checkout"));
        assert_eq!(complete_common(&t, "ch"), Some("che".into())); // checkout / cherry-pick share "che"
        assert_eq!(complete_common(&t, "che"), None); // checkout / cherry-pick
        assert_eq!(complete_common(&t, "chec"), Some("checkout".into()));
        assert_eq!(complete_common(&t, "sta"), Some("stash".into()));
        let rows = candidates(&t, "co ", &[], &[]);
        assert!(rows.iter().any(|r| matches!(r, Row::Item { label, fill, .. } if label == "feature/x" && fill == "co feature/x")));
        assert_eq!(ghost(&t, "fe"), Some(("tch".into(), "fetch".into())));
    }

    #[test]
    fn runs_with_arguments_and_text() {
        let t = tree();
        assert!(matches!(run(&t, "co main"), Ok(Act::Checkout(b)) if b == "main"));
        assert!(matches!(run(&t, "checkout feature/x"), Ok(Act::Checkout(b)) if b == "feature/x"));
        assert!(matches!(run(&t, "commit fix the bug"), Ok(Act::QuickCommit(m)) if m == "fix the bug"));
        assert!(matches!(run(&t, "stash pop"), Ok(Act::StashApply(0, true))));
        assert!(run(&t, "stash").is_err());
        assert_eq!(complete_common(&t, "co"), None); // alias "co" is exact
        assert_eq!(exact(&t, "co"), Some("checkout ".into()));
        assert!(run(&t, "checkout nope").is_err());
        assert!(run(&t, "fetch extra").is_err());
        assert!(matches!(run(&t, "commit\u{a0}hi"), Ok(Act::QuickCommit(m)) if m == "hi"));
        assert_eq!(ghost(&t, "checkout \u{212a}"), None); // Kelvin sign: no panic
        assert!(run(&t, "co").is_err());
        assert!(run(&t, "nope").is_err());
        assert!(matches!(candidates(&t, "zz x", &[], &[])[0], Row::Info(..)));
    }
}
