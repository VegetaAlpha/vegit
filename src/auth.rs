//! Signing in over HTTPS: what git's askpass prompts mean, the ways vegit offers to answer a
//! "Username for 'https://host'" prompt (gh login / switch to SSH / create a token / type it),
//! and readable messages for sign-in errors. vegit never stores a secret: the answer goes to
//! git, and git's own credential helper (Keychain, Git Credential Manager…) keeps it.

/// A prompt from git: `Username for 'https://github.com': ` / `Password for 'https://me@github.com': `.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub password: bool,
    /// `https://host[:port]` (no user)
    pub base: String,
    pub host: String,
}

pub fn parse_prompt(p: &str) -> Option<Prompt> {
    let (password, rest) = match p.strip_prefix("Username for '") {
        Some(r) => (false, r),
        None => (true, p.strip_prefix("Password for '")?),
    };
    let url = rest.split('\'').next()?;
    let (scheme, after) = url.split_once("://")?;
    let hostport = after.split('/').next()?;
    let hostport = hostport.rsplit_once('@').map(|(_, h)| h).unwrap_or(hostport);
    let host = hostport.split(':').next()?.to_lowercase();
    if host.is_empty() {
        return None;
    }
    Some(Prompt { password, base: format!("{scheme}://{hostport}"), host })
}

/// The host of an http(s) URL (`https://user@host:port/path` → `host`), lower case.
pub fn https_host(url: &str) -> Option<String> {
    let after = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let hp = after.split('/').next()?;
    let hp = hp.rsplit_once('@').map(|(_, h)| h).unwrap_or(hp);
    Some(hp.split(':').next()?.to_lowercase())
}

/// `https://github.com/owner/repo(.git)` → `git@github.com:owner/repo.git`, for the big hosts
/// whose SSH address is known (a self-hosted server's SSH port / user can't be guessed).
pub fn ssh_url(url: &str) -> Option<String> {
    let host = https_host(url)?;
    if !matches!(host.as_str(), "github.com" | "gitlab.com" | "bitbucket.org" | "codeberg.org") {
        return None;
    }
    let after = url.split_once("://")?.1;
    let path = after.split_once('/')?.1.trim_end_matches('/');
    if path.split('/').filter(|s| !s.is_empty()).count() < 2 {
        return None;
    }
    let path = path.strip_suffix(".git").unwrap_or(path);
    Some(format!("git@{host}:{path}.git"))
}

/// The first path part of an http(s) URL: the owner (`https://github.com/owner/repo` → owner).
pub fn owner(url: &str) -> Option<String> {
    let after = url.split_once("://")?.1;
    let o = after.split('/').nth(1)?;
    (!o.is_empty()).then(|| o.to_string())
}

/// The page where a token for git can be made (prefilled where the host allows it).
pub fn token_page(host: &str, base: &str, kind: Option<crate::forge::Kind>) -> Option<String> {
    use crate::forge::Kind;
    match (host, kind) {
        ("github.com", _) => Some("https://github.com/settings/tokens/new?scopes=repo,workflow&description=vegit".into()),
        (_, Some(Kind::GitHub)) => Some(format!("{base}/settings/tokens/new?scopes=repo&description=vegit")),
        (_, Some(Kind::GitLab)) | ("gitlab.com", _) => Some(format!("{base}/-/user_settings/personal_access_tokens?name=vegit&scopes=read_repository,write_repository")),
        (_, Some(Kind::Gitea)) | ("codeberg.org", _) => Some(format!("{base}/user/settings/applications")),
        ("bitbucket.org", _) | (_, Some(Kind::Bitbucket)) => Some("https://bitbucket.org/account/settings/app-passwords/new".into()),
        _ => None,
    }
}

/// A sign-in failure in git's output, in plain words (None: not a sign-in problem).
pub fn explain(text: &str) -> Option<String> {
    let host = text
        .split(['\'', ' ', '\n'])
        .find_map(|w| https_host(w.trim_end_matches(['/', ':', '.'])))
        .or_else(|| text.split_once("@").and_then(|(_, r)| r.split([':', ' ', '\n']).next()).map(|h| h.to_string()))
        .unwrap_or_else(|| "the server".into());
    let t = text.to_lowercase();
    if t.contains("password authentication is not supported") || t.contains("support for password authentication was removed") {
        return Some(format!("{host} doesn't take your account password here — sign in with a token or the GitHub CLI (try again)"));
    }
    if t.contains("could not read username") || t.contains("could not read password") || t.contains("terminal prompts disabled") {
        return Some(format!("Sign-in to {host} cancelled"));
    }
    if t.contains("authentication failed") || t.contains("invalid username or password") || t.contains("invalid credentials") || t.contains("http basic: access denied") {
        return Some(format!("Sign-in to {host} failed — wrong or expired token? Try again: vegit asks how to sign in"));
    }
    if t.contains("permission denied (publickey") {
        return Some(format!("{host} refused your SSH key — add it to your account, or use the HTTPS address"));
    }
    if t.contains("host key verification failed") {
        return Some(format!("SSH doesn't know {host} yet — run `ssh -T git@{host}` once in a terminal and answer yes"));
    }
    if (t.contains("repository not found") || t.contains("not found")) && t.contains("https://") {
        return Some(format!("{host}: repository not found — wrong address, or this account can't see it"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts() {
        assert_eq!(parse_prompt("Username for 'https://github.com': "), Some(Prompt { password: false, base: "https://github.com".into(), host: "github.com".into() }));
        assert_eq!(
            parse_prompt("Password for 'https://VegetaAlpha@git.corp.lan:3000': "),
            Some(Prompt { password: true, base: "https://git.corp.lan:3000".into(), host: "git.corp.lan".into() })
        );
        assert_eq!(parse_prompt("Enter passphrase for key '/Users/me/.ssh/id_ed25519': "), None);
    }

    #[test]
    fn urls() {
        assert_eq!(ssh_url("https://github.com/VegetaAlpha/vegit-playground-https.git").as_deref(), Some("git@github.com:VegetaAlpha/vegit-playground-https.git"));
        assert_eq!(ssh_url("https://me@github.com/o/r/").as_deref(), Some("git@github.com:o/r.git"));
        assert_eq!(ssh_url("https://git.corp.lan/o/r.git"), None);
        assert_eq!(ssh_url("https://github.com/o"), None);
        assert_eq!(owner("https://github.com/VegetaAlpha/x.git").as_deref(), Some("VegetaAlpha"));
        assert_eq!(https_host("https://me@GitHub.com:443/o/r").as_deref(), Some("github.com"));
    }

    #[test]
    fn errors_in_plain_words() {
        let e = explain("remote: Invalid username or token. Password authentication is not supported for Git operations.\nfatal: Authentication failed for 'https://github.com/o/r.git/'").unwrap();
        assert!(e.starts_with("github.com doesn't take"), "{e}");
        let e = explain("fatal: could not read Username for 'https://github.com': Device not configured").unwrap();
        assert_eq!(e, "Sign-in to github.com cancelled");
        let e = explain("git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.").unwrap();
        assert!(e.starts_with("github.com refused your SSH key"), "{e}");
        assert_eq!(explain("error: failed to push some refs ... [rejected] main -> main (fetch first)"), None);
    }
}
