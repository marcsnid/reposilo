//! URL → forge detection and owner/repo extraction

use std::str::FromStr;

use anyhow::{bail, Context, Result};
use radicle::identity::RepoId;
use radicle::storage::git::transport::local::Url as RadicleUrl;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForgeKind {
    GitHub,
    GitLab,
    Forgejo,
    Radicle,
    Generic,
}

impl ForgeKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Forgejo => "forgejo",
            Self::Radicle => "radicle",
            Self::Generic => "generic",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ForgeInfo {
    pub kind: ForgeKind,
    pub owner: String,
    pub name: String,
}

fn parse_radicle(url: &str) -> Result<RepoId> {
    if url.starts_with("rad://") {
        RadicleUrl::from_str(url)
            .map(|u| u.repo)
            .with_context(|| format!("invalid Radicle URL: {url}"))
    } else {
        RepoId::from_str(url).with_context(|| format!("invalid Radicle shorthand: {url}"))
    }
}

/// Detect the forge type and extract owner/repo from a repo URL.
/// Handles https://, ssh (git@host:path), file:// and plain local paths
/// (the latter two count as Generic, which makes testing with local
/// fixture remotes trivial).
pub fn detect(url: &str) -> Result<ForgeInfo> {
    let trimmed = url.trim();
    if trimmed.starts_with("rad:") {
        let repo = parse_radicle(trimmed)?;
        return Ok(ForgeInfo {
            kind: ForgeKind::Radicle,
            owner: "radicle".to_string(),
            name: repo.canonical(),
        });
    }

    let u = trimmed.trim_end_matches(".git");

    let (host, path) = if let Some(rest) = u.strip_prefix("git@") {
        // scp-like ssh URL: git@github.com:owner/repo
        let (h, p) = rest.split_once(':').with_context(|| format!("cannot parse ssh git url: {url}"))?;
        (Some(h.to_string()), p.to_string())
    } else if let Some(rest) = u.strip_prefix("file://") {
        (None, rest.to_string())
    } else if let Some(rest) = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")) {
        let (h, p) = rest.split_once('/').unwrap_or((rest, ""));
        (Some(h.to_string()), p.to_string())
    } else {
        // plain local path
        (None, u.to_string())
    };

    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        bail!("url does not contain owner/repo path segments: {url}");
    }
    let owner = segs[segs.len() - 2].to_string();
    let name = segs[segs.len() - 1].to_string();

    let kind = match host.as_deref() {
        Some("github.com") => ForgeKind::GitHub,
        Some("gitlab.com") => ForgeKind::GitLab,
        // Codeberg is the flagship Forgejo instance.
        Some("codeberg.org") => ForgeKind::Forgejo,
        _ => ForgeKind::Generic,
    };

    Ok(ForgeInfo { kind, owner, name })
}

pub fn canonical_origin(url: &str) -> String {
    if let Ok(info) = detect(url) {
        if info.kind == ForgeKind::Radicle {
            return format!("rad://{}", info.name);
        }
    }
    url.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO_ID: &str = "z2w8RArM3gaBXZxXhQUswE3hhLcss";
    const NAMESPACE_ID: &str = "z6Mkifeb5NPS6j7JP72kEQEeuqMTpCAVcHsJi1C86jGTzHRi";

    #[test]
    fn github_https() {
        let i = detect("https://github.com/BurntSushi/ripgrep.git").unwrap();
        assert_eq!(i.kind, ForgeKind::GitHub);
        assert_eq!(i.owner, "BurntSushi");
        assert_eq!(i.name, "ripgrep");
    }

    #[test]
    fn github_ssh() {
        let i = detect("git@github.com:BurntSushi/ripgrep.git").unwrap();
        assert_eq!(i.kind, ForgeKind::GitHub);
        assert_eq!(i.owner, "BurntSushi");
        assert_eq!(i.name, "ripgrep");
    }

    #[test]
    fn gitlab_subgroup_takes_last_two() {
        let i = detect("https://gitlab.com/group/subgroup/project").unwrap();
        assert_eq!(i.kind, ForgeKind::GitLab);
        assert_eq!(i.owner, "subgroup");
        assert_eq!(i.name, "project");
    }

    #[test]
    fn codeberg_is_forgejo() {
        let i = detect("https://codeberg.org/dnkl/foot.git").unwrap();
        assert_eq!(i.kind, ForgeKind::Forgejo);
        assert_eq!(i.owner, "dnkl");
        assert_eq!(i.name, "foot");
    }

    #[test]
    fn local_file_url() {
        let i = detect("file:///tmp/fixture/remote").unwrap();
        assert_eq!(i.kind, ForgeKind::Generic);
        assert_eq!(i.owner, "fixture");
        assert_eq!(i.name, "remote");
    }

    #[test]
    fn too_short_fails() {
        assert!(detect("https://github.com/onlyowner").is_err());
    }

    #[test]
    fn radicle_url() {
        let i = detect(&format!("rad://{REPO_ID}")).unwrap();
        assert_eq!(i.kind, ForgeKind::Radicle);
        assert_eq!(i.kind.id(), "radicle");
        assert_eq!(i.owner, "radicle");
        assert_eq!(i.name, REPO_ID);
    }

    #[test]
    fn radicle_url_with_peer_namespace() {
        let i = detect(&format!("rad://{REPO_ID}/{NAMESPACE_ID}")).unwrap();
        assert_eq!(i.kind, ForgeKind::Radicle);
        assert_eq!(i.owner, "radicle");
        assert_eq!(i.name, REPO_ID);
    }

    #[test]
    fn radicle_shorthand() {
        let i = detect(&format!("rad:{REPO_ID}")).unwrap();
        assert_eq!(i.kind, ForgeKind::Radicle);
        assert_eq!(i.owner, "radicle");
        assert_eq!(i.name, REPO_ID);
    }

    #[test]
    fn canonical_origin_radicle_and_other_urls() {
        assert_eq!(
            canonical_origin(&format!("rad://{REPO_ID}/{NAMESPACE_ID}")),
            format!("rad://{REPO_ID}")
        );
        assert_eq!(
            canonical_origin(&format!(" rad:{REPO_ID} ")),
            format!("rad://{REPO_ID}")
        );
        assert_eq!(
            canonical_origin(" https://github.com/BurntSushi/ripgrep.git "),
            "https://github.com/BurntSushi/ripgrep.git"
        );
        assert_eq!(canonical_origin(" /tmp/fixture/remote "), "/tmp/fixture/remote");
    }

    #[test]
    fn invalid_radicle_rid_fails() {
        assert!(detect("rad://not-a-rid").is_err());
        assert!(detect("rad:not-a-rid").is_err());
    }

    #[test]
    fn invalid_radicle_namespace_fails() {
        assert!(detect(&format!("rad://{REPO_ID}/not-a-namespace")).is_err());
    }
}