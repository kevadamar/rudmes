//! Minimal, safe parser for `~/.ssh/config` (`Host`, `HostName`, `Port`, `User`,
//! `IdentityFile`, `ProxyJump`).

use std::path::PathBuf;

/// Parsed host entry from `~/.ssh/config`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedSshHost {
    pub hostname: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub identity_file: Option<PathBuf>,
    pub proxy_jump: Option<String>,
}

#[derive(Debug, Clone)]
struct HostBlock {
    patterns: Vec<String>,
    host: ResolvedSshHost,
}

/// Parsed representation of an OpenSSH client config file.
#[derive(Debug, Clone, Default)]
pub struct SshConfigFile {
    blocks: Vec<HostBlock>,
}

impl SshConfigFile {
    /// Loads `~/.ssh/config` if it exists; returns an empty config otherwise.
    #[must_use]
    pub fn load_default() -> Self {
        let Some(home) = dirs::home_dir() else {
            return Self::default();
        };
        let path = home.join(".ssh").join("config");
        match std::fs::read_to_string(&path) {
            Ok(text) => parse_ssh_config(&text),
            Err(_) => Self::default(),
        }
    }

    /// Resolves effective OpenSSH options for `alias` (first-match wins, per `ssh_config(5)`).
    #[must_use]
    pub fn resolve(&self, alias: &str) -> ResolvedSshHost {
        let mut out = ResolvedSshHost::default();
        for block in &self.blocks {
            if matches_patterns(&block.patterns, alias) {
                if out.hostname.is_none() {
                    out.hostname.clone_from(&block.host.hostname);
                }
                if out.port.is_none() {
                    out.port = block.host.port;
                }
                if out.user.is_none() {
                    out.user.clone_from(&block.host.user);
                }
                if out.identity_file.is_none() {
                    out.identity_file.clone_from(&block.host.identity_file);
                }
                if out.proxy_jump.is_none() {
                    out.proxy_jump.clone_from(&block.host.proxy_jump);
                }
            }
        }
        out
    }
}

/// Parses OpenSSH client config text into structured host blocks.
#[must_use]
pub fn parse_ssh_config(input: &str) -> SshConfigFile {
    let mut blocks = Vec::new();
    let mut current: Option<HostBlock> = None;

    for raw_line in input.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, rest)) = split_directive(line) else {
            continue;
        };
        let value = rest.trim().trim_matches('"');
        match key.to_ascii_lowercase().as_str() {
            "host" => {
                if let Some(block) = current.take() {
                    blocks.push(block);
                }
                let patterns = value.split_whitespace().map(str::to_string).collect();
                current = Some(HostBlock {
                    patterns,
                    host: ResolvedSshHost::default(),
                });
            }
            "hostname" => {
                if let Some(block) = &mut current {
                    block.host.hostname = Some(value.to_string());
                }
            }
            "port" => {
                if let Some(block) = &mut current
                    && let Ok(port) = value.parse::<u16>()
                {
                    block.host.port = Some(port);
                }
            }
            "user" => {
                if let Some(block) = &mut current {
                    block.host.user = Some(value.to_string());
                }
            }
            "identityfile" => {
                if let Some(block) = &mut current {
                    block.host.identity_file = Some(expand_tilde(value));
                }
            }
            "proxyjump" => {
                if let Some(block) = &mut current
                    && !value.eq_ignore_ascii_case("none")
                {
                    block.host.proxy_jump = Some(value.to_string());
                }
            }
            _ => {}
        }
    }

    if let Some(block) = current {
        blocks.push(block);
    }

    SshConfigFile { blocks }
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    let idx = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = &line[..idx];
    let rest = line[idx..].trim_start_matches(|c: char| c.is_whitespace() || c == '=');
    Some((key, rest))
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

fn matches_patterns(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for pat in patterns {
        if let Some(neg) = pat.strip_prefix('!') {
            if wildcard_match(neg, alias) {
                return false;
            }
        } else if wildcard_match(pat, alias) {
            matched = true;
        }
    }
    matched
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut match_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            match_ti = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_wildcard_and_proxy_jump() {
        let cfg = parse_ssh_config(
            "
            # Bastion config
            Host prod-db
                HostName 10.0.0.15
                Port 2222
                User ops
                ProxyJump bastion.internal
                IdentityFile /tmp/id_ed25519

            Host *
                User fallback
                Port 22
            ",
        );

        let resolved = cfg.resolve("prod-db");
        assert_eq!(resolved.hostname.as_deref(), Some("10.0.0.15"));
        assert_eq!(resolved.port, Some(2222));
        assert_eq!(resolved.user.as_deref(), Some("ops"));
        assert_eq!(resolved.proxy_jump.as_deref(), Some("bastion.internal"));
        assert_eq!(
            resolved.identity_file,
            Some(PathBuf::from("/tmp/id_ed25519"))
        );

        let other = cfg.resolve("staging");
        assert_eq!(other.user.as_deref(), Some("fallback"));
        assert_eq!(other.port, Some(22));
    }
}
