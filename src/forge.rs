//! URL → forge detection and owner/repo extraction

use anyhow::{bail, Context, Result};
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

struct RadicleOrigin {
    rid: String,
    seed: Option<String>,
}

fn validate_radicle_rid(rid: &str) -> Result<()> {
    let valid = rid.len() >= 20
        && rid.starts_with('z')
        && rid.bytes().all(|b| {
            matches!(
                b,
                b'1'..=b'9'
                    | b'A'..=b'H'
                    | b'J'..=b'N'
                    | b'P'..=b'Z'
                    | b'a'..=b'k'
                    | b'm'..=b'z'
            )
        });
    if !valid {
        bail!("invalid Radicle repository id: {rid}");
    }
    Ok(())
}

fn parse_radicle_origin(url: &str) -> Result<Option<RadicleOrigin>> {
    let trimmed = url.trim();
    if let Some(rest) = trimmed.strip_prefix("rad://") {
        let rid = rest.split('/').next().unwrap_or_default();
        validate_radicle_rid(rid)?;
        return Ok(Some(RadicleOrigin { rid: rid.to_string(), seed: None }));
    }
    if let Some(rest) = trimmed.strip_prefix("rad:") {
        validate_radicle_rid(rest)?;
        return Ok(Some(RadicleOrigin { rid: rest.to_string(), seed: None }));
    }

    const GATEWAY: &str = "https://radicle.network/";
    if trimmed == "https://radicle.network" || trimmed.starts_with(GATEWAY) {
        let path = trimmed.strip_prefix(GATEWAY).context("invalid Radicle gateway URL")?;
        let path = path.strip_prefix("nodes/").context("invalid Radicle gateway URL")?;
        let (seed, rest) = path.split_once('/').context("invalid Radicle gateway URL")?;
        if seed.is_empty() || seed.chars().any(char::is_whitespace) {
            bail!("invalid Radicle gateway seed");
        }
        let rest = rest.strip_prefix("rad:").context("invalid Radicle gateway URL")?;
        let rid = rest.split('/').next().unwrap_or_default();
        validate_radicle_rid(rid)?;
        return Ok(Some(RadicleOrigin { rid: rid.to_string(), seed: Some(seed.to_string()) }));
    }
    Ok(None)
}

/// Detect the forge type and extract owner/repo from a repo URL.
/// Handles https://, ssh (git@host:path), file:// and plain local paths
/// (the latter two count as Generic, which makes testing with local
/// fixture remotes trivial).
pub fn detect(url: &str) -> Result<ForgeInfo> {
    let trimmed = url.trim();
    if let Some(origin) = parse_radicle_origin(trimmed)? {
        return Ok(ForgeInfo {
            kind: ForgeKind::Radicle,
            owner: "radicle".to_string(),
            name: origin.rid,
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

fn normalize_radicle_seed(seed: &str) -> Result<String> {
    let seed = seed.trim();
    if seed.is_empty() || seed.chars().any(char::is_whitespace) {
        bail!("invalid Radicle seed: {seed}");
    }
    let base = if seed.starts_with("http://")
        || seed.starts_with("https://")
        || seed.starts_with("file://")
    {
        seed.to_string()
    } else {
        if seed.contains("://") {
            bail!("invalid Radicle seed: {seed}");
        }
        format!("https://{seed}")
    };
    let base = base.trim_end_matches('/').to_string();
    let valid = ["http://", "https://", "file://"]
        .iter()
        .any(|scheme| base.strip_prefix(scheme).is_some_and(|rest| !rest.is_empty()));
    if !valid {
        bail!("invalid Radicle seed: {seed}");
    }
    Ok(base)
}

/// Resolve a Radicle origin to the public seed's git clone URL.
pub fn radicle_clone_url(origin: &str, default_seed: &str) -> Result<String> {
    let Some(parsed) = parse_radicle_origin(origin)? else {
        return Ok(origin.trim().to_string());
    };
    let seed = parsed.seed.as_deref().unwrap_or(default_seed);
    let base = normalize_radicle_seed(seed)?;
    Ok(format!("{base}/{}.git", parsed.rid))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RID: &str = "z123456789abcdefghijkmnopqrstuvwxyz";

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
        let i = detect(&format!("rad://{RID}")).unwrap();
        assert_eq!(i.kind, ForgeKind::Radicle);
        assert_eq!(i.kind.id(), "radicle");
        assert_eq!(i.owner, "radicle");
        assert_eq!(i.name, RID);
    }

    #[test]
    fn radicle_url_ignores_namespace() {
        let i = detect(&format!("rad://{RID}/namespace/ignored")).unwrap();
        assert_eq!(i.kind, ForgeKind::Radicle);
        assert_eq!(i.owner, "radicle");
        assert_eq!(i.name, RID);
    }

    #[test]
    fn radicle_shorthand() {
        let i = detect(&format!("rad:{RID}")).unwrap();
        assert_eq!(i.kind, ForgeKind::Radicle);
        assert_eq!(i.owner, "radicle");
        assert_eq!(i.name, RID);
    }

    #[test]
    fn radicle_gateway() {
        let url = format!("https://radicle.network/nodes/seed.example.com/rad:{RID}/extra/path");
        let i = detect(&url).unwrap();
        assert_eq!(i.kind, ForgeKind::Radicle);
        assert_eq!(i.owner, "radicle");
        assert_eq!(i.name, RID);
        assert_eq!(canonical_origin(&url), format!("rad://{RID}"));
    }

    #[test]
    fn canonical_origin_radicle_and_other_urls() {
        assert_eq!(
            canonical_origin(&format!("rad://{RID}/namespace")),
            format!("rad://{RID}")
        );
        assert_eq!(
            canonical_origin(&format!(" rad:{RID} ")),
            format!("rad://{RID}")
        );
        assert_eq!(
            canonical_origin(" https://github.com/BurntSushi/ripgrep.git "),
            "https://github.com/BurntSushi/ripgrep.git"
        );
        assert_eq!(canonical_origin(" /tmp/fixture/remote "), "/tmp/fixture/remote");
    }

    #[test]
    fn radicle_clone_url_uses_default_seed() {
        assert_eq!(
            radicle_clone_url(&format!("rad:{RID}"), "seed.example.com/").unwrap(),
            format!("https://seed.example.com/{RID}.git")
        );
        assert_eq!(
            radicle_clone_url(&format!("rad://{RID}"), "https://seed.example.com/base/").unwrap(),
            format!("https://seed.example.com/base/{RID}.git")
        );
        assert_eq!(
            radicle_clone_url(&format!("rad:{RID}"), "file:///tmp/seed/").unwrap(),
            format!("file:///tmp/seed/{RID}.git")
        );
    }

    #[test]
    fn radicle_clone_url_prefers_gateway_seed() {
        let origin = format!("https://radicle.network/nodes/embedded.example.com/rad:{RID}");
        assert_eq!(
            radicle_clone_url(&origin, "file:///tmp/default").unwrap(),
            format!("https://embedded.example.com/{RID}.git")
        );
    }

    #[test]
    fn radicle_clone_url_leaves_other_origins_unchanged() {
        assert_eq!(
            radicle_clone_url(" https://github.com/o/r.git ", "not a seed").unwrap(),
            "https://github.com/o/r.git"
        );
    }

    #[test]
    fn invalid_radicle_rid_fails() {
        assert!(detect("rad://not-a-rid").is_err());
        assert!(detect("rad:not-a-rid").is_err());
        assert!(detect("rad:z123456789abcdefghijkmnopqrstuvwxy0").is_err());
        assert!(radicle_clone_url("rad:not-a-rid", "seed.example.com").is_err());
    }

    #[test]
    fn invalid_radicle_seed_and_gateway_fail() {
        assert!(radicle_clone_url(&format!("rad:{RID}"), "").is_err());
        assert!(radicle_clone_url(&format!("rad:{RID}"), "https://").is_err());
        assert!(radicle_clone_url(&format!("rad:{RID}"), "ftp://seed.example.com").is_err());
        assert!(detect("https://radicle.network/nodes/seed.example.com/not-rad:id").is_err());
        assert!(detect("https://radicle.network/nodes//rad:id").is_err());
        assert!(radicle_clone_url(
            &format!("https://radicle.network/nodes/seed.example.com/rad:not-a-rid"),
            "seed.example.com"
        )
        .is_err());
    }
}
