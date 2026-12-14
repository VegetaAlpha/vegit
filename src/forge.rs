//! Where the repo is hosted (GitHub / GitLab / Gitea / Bitbucket) and the web links for pull
//! requests (GitLab: merge requests) and commits.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    GitHub,
    GitLab,
    Gitea,
    Bitbucket,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forge {
    pub kind: Kind,
    /// e.g. `https://github.com/owner/repo`
    pub base: String,
}

impl Forge {
    pub fn name(&self) -> &'static str {
        match self.kind {
            Kind::GitHub => "GitHub",
            Kind::GitLab => "GitLab",
            Kind::Gitea => "Gitea",
            Kind::Bitbucket => "Bitbucket",
        }
    }
    /// "PR" or "MR"
    pub fn abbr(&self) -> &'static str {
        if self.kind == Kind::GitLab { "MR" } else { "PR" }
    }
    pub fn req(&self) -> &'static str {
        if self.kind == Kind::GitLab { "Merge Request" } else { "Pull Request" }
    }
    /// "#" or "!"
    pub fn num(&self) -> &'static str {
        if self.kind == Kind::GitLab { "!" } else { "#" }
    }
    pub fn new_pr_url(&self, branch: &str, target: &str) -> String {
        let b = encode(branch);
        match self.kind {
            Kind::GitHub => format!("{}/compare/{}...{}?expand=1", self.base, encode(target), b),
            Kind::GitLab => format!("{}/-/merge_requests/new?merge_request%5Bsource_branch%5D={b}&merge_request%5Btarget_branch%5D={}", self.base, encode(target)),
            Kind::Gitea => format!("{}/compare/{}...{}", self.base, encode(target), b),
            Kind::Bitbucket => format!("{}/pull-requests/new?source={b}&dest={}", self.base, encode(target)),
        }
    }
    pub fn pr_url(&self, n: u64) -> String {
        match self.kind {
            Kind::GitHub => format!("{}/pull/{n}", self.base),
            Kind::GitLab => format!("{}/-/merge_requests/{n}", self.base),
            Kind::Gitea => format!("{}/pulls/{n}", self.base),
            Kind::Bitbucket => format!("{}/pull-requests/{n}", self.base),
        }
    }
    /// The page of a branch (its files at the tip).
    pub fn branch_url(&self, branch: &str) -> String {
        let b = encode(branch);
        match self.kind {
            Kind::GitHub => format!("{}/tree/{b}", self.base),
            Kind::GitLab => format!("{}/-/tree/{b}", self.base),
            Kind::Gitea => format!("{}/src/branch/{b}", self.base),
            Kind::Bitbucket => format!("{}/src/{b}", self.base),
        }
    }
    /// The page of a tag (GitHub: its release page, which also shows a tag without a release).
    pub fn tag_url(&self, tag: &str) -> String {
        let t = encode(tag);
        match self.kind {
            Kind::GitHub => format!("{}/releases/tag/{t}", self.base),
            Kind::GitLab => format!("{}/-/tags/{t}", self.base),
            Kind::Gitea => format!("{}/src/tag/{t}", self.base),
            Kind::Bitbucket => format!("{}/src/{t}", self.base),
        }
    }
    pub fn commit_url(&self, sha: &str) -> String {
        match self.kind {
            Kind::GitHub | Kind::Gitea => format!("{}/commit/{sha}", self.base),
            Kind::GitLab => format!("{}/-/commit/{sha}", self.base),
            Kind::Bitbucket => format!("{}/commits/{sha}", self.base),
        }
    }
}

fn encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// Parse a remote URL: `git@host:owner/repo.git`, `ssh://git@host:22/owner/repo`,
/// `https://host/owner/repo.git`.
pub fn detect(url: &str) -> Option<Forge> {
    let url = url.trim();
    // local paths are not web hosts: file://…, /abs, ./rel, C:/ or C:\ (Windows)
    let b = url.as_bytes();
    if url.starts_with("file:") || url.starts_with('/') || url.starts_with('.') || url.starts_with('~') || (b.len() > 2 && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')) {
        return None;
    }
    // an http(s) URL keeps its scheme and port for the web page (a self-hosted Gitea on
    // http://git.company.lan:3000); an ssh port is not the web port
    let mut web_scheme = "https";
    let mut web_port = None;
    let (host, path) = if let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) {
        if url.starts_with("http://") {
            web_scheme = "http";
        }
        let rest = rest.split_once('@').map(|(_, r)| r).unwrap_or(rest);
        let (h, p) = rest.split_once('/')?;
        web_port = h.split_once(':').map(|(_, port)| port.to_string());
        (h, p)
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let rest = rest.split_once('@').map(|(_, r)| r).unwrap_or(rest);
        let (h, p) = rest.split_once('/')?;
        (h.split(':').next().unwrap_or(h), p)
    } else {
        // scp-like: user@host:path
        let rest = url.split_once('@').map(|(_, r)| r).unwrap_or(url);
        rest.split_once(':')?
    };
    let host = host.split(':').next().unwrap_or(host).to_lowercase();
    if !host.contains('.') && host != "localhost" {
        return None;
    }
    let path = path.trim_end_matches('/').trim_end_matches(".git").trim_start_matches('/');
    if path.is_empty() {
        return None;
    }
    let kind = if host.contains("github") {
        Kind::GitHub
    } else if host.contains("gitlab") {
        Kind::GitLab
    } else if host.contains("bitbucket") {
        Kind::Bitbucket
    } else {
        // codeberg, gitea.*, forgejo, self-hosted
        Kind::Gitea
    };
    // ssh.github.com style hosts → web host
    let web = host.trim_start_matches("ssh.").to_string();
    let port = web_port.map(|p| format!(":{p}")).unwrap_or_default();
    Some(Forge { kind, base: format!("{web_scheme}://{web}{port}/{path}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_hosts_and_builds_urls() {
        let g = detect("git@github.com:VegetaAlpha/vegit.git").unwrap();
        assert_eq!((g.kind, g.base.as_str()), (Kind::GitHub, "https://github.com/VegetaAlpha/vegit"));
        assert_eq!(g.new_pr_url("feature/x", "main"), "https://github.com/VegetaAlpha/vegit/compare/main...feature/x?expand=1");
        let l = detect("https://gitlab.com/group/sub/proj.git").unwrap();
        assert_eq!((l.kind, l.abbr(), l.num()), (Kind::GitLab, "MR", "!"));
        assert!(l.new_pr_url("a b", "main").contains("source_branch%5D=a%20b"));
        let c = detect("ssh://git@codeberg.org:22/me/x").unwrap();
        assert_eq!((c.kind, c.base.as_str()), (Kind::Gitea, "https://codeberg.org/me/x"));
        let b = detect("https://user@bitbucket.org/team/repo.git").unwrap();
        assert_eq!(b.pr_url(7), "https://bitbucket.org/team/repo/pull-requests/7");
        assert_eq!(g.branch_url("feature/x"), "https://github.com/VegetaAlpha/vegit/tree/feature/x");
        assert_eq!(g.tag_url("v0.1.1"), "https://github.com/VegetaAlpha/vegit/releases/tag/v0.1.1");
        assert_eq!(l.branch_url("dev"), "https://gitlab.com/group/sub/proj/-/tree/dev");
        assert_eq!(c.branch_url("main"), "https://codeberg.org/me/x/src/branch/main");
        let h = detect("http://git.company.lan:3000/team/app.git").unwrap();
        assert_eq!((h.kind, h.base.as_str()), (Kind::Gitea, "http://git.company.lan:3000/team/app"));
        assert!(detect("/local/path").is_none());
        assert!(detect("file:///tmp/x.git").is_none());
        assert!(detect("C:/repos/x.git").is_none());
        assert!(detect("C:\\repos\\x.git").is_none());
    }
}
