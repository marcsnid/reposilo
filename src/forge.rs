//! URL → forge detection and owner/repo extraction

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForgeKind {
    GitHub,
    GitLab,
    Forgejo,
    Tangled,
    Radicle,
    Generic,
}

impl ForgeKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Forgejo => "forgejo",
            Self::Tangled => "tangled",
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

struct ResolvedRadicleOrigin {
    rid: String,
    base: String,
    node_host: Option<String>,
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

fn normalize_host(host: &str) -> String {
    let host = host.to_ascii_lowercase();
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

fn parse_remote_origin(url: &str) -> Result<(Option<String>, String)> {
    let u = url.trim().trim_end_matches(".git");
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
    Ok((host.map(|h| normalize_host(&h)), path))
}

/// Extract a normalized host from an HTTP(S) or scp-like SSH origin.
pub fn origin_host(url: &str) -> Option<String> {
    parse_remote_origin(url).ok().and_then(|(host, _)| host)
}

/// Detect the forge type and extract owner/repo from a repo URL.
/// Handles https://, ssh (git@host:path), file:// and plain local paths
/// (the latter two count as Generic, which makes testing with local
/// fixture remotes trivial). Host matching ignores case and a leading `www.`.
pub fn detect(url: &str) -> Result<ForgeInfo> {
    let trimmed = url.trim();
    if let Some(origin) = parse_radicle_origin(trimmed)? {
        return Ok(ForgeInfo {
            kind: ForgeKind::Radicle,
            owner: "radicle".to_string(),
            name: origin.rid,
        });
    }

    let (host, path) = parse_remote_origin(trimmed)?;
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        bail!("url does not contain owner/repo path segments: {url}");
    }
    let owner_segment = segs[segs.len() - 2];
    let owner = owner_segment.strip_prefix('@').unwrap_or(owner_segment).to_string();
    let name = segs[segs.len() - 1].to_string();

    let kind = match host.as_deref() {
        Some("github.com") => ForgeKind::GitHub,
        Some("gitlab.com") => ForgeKind::GitLab,
        Some("codeberg.org") | Some("gitea.com") | Some("code.forgejo.org") => ForgeKind::Forgejo,
        Some("tangled.org") | Some("tangled.sh") => ForgeKind::Tangled,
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

fn resolve_radicle_origin(
    origin: &str,
    configured_seed: Option<&str>,
) -> Result<Option<ResolvedRadicleOrigin>> {
    let Some(parsed) = parse_radicle_origin(origin)? else {
        return Ok(None);
    };
    let seed = match parsed.seed.as_deref().or(configured_seed) {
        Some(seed) => seed,
        None => bail!(
            "Radicle origin requires a gateway URL with a node host or [radicle] seed configuration"
        ),
    };
    let base = normalize_radicle_seed(seed)?;
    let node_host = if base.starts_with("file://") {
        None
    } else {
        let host = base
            .strip_prefix("http://")
            .or_else(|| base.strip_prefix("https://"))
            .and_then(|rest| rest.split('/').next())
            .filter(|host| !host.is_empty())
            .context("invalid Radicle seed host")?;
        Some(host.to_string())
    };
    Ok(Some(ResolvedRadicleOrigin { rid: parsed.rid, base, node_host }))
}

/// Return the node host embedded in a gateway URL or configured HTTP seed.
/// Local file seeds have no node host and return None.
pub fn radicle_node_host(origin: &str, configured_seed: Option<&str>) -> Result<Option<String>> {
    Ok(resolve_radicle_origin(origin, configured_seed)?
        .and_then(|resolved| resolved.node_host))
}

/// Resolve a Radicle origin to the public seed's git clone URL.
pub fn radicle_clone_url(origin: &str, configured_seed: Option<&str>) -> Result<String> {
    let Some(resolved) = resolve_radicle_origin(origin, configured_seed)? else {
        return Ok(origin.trim().to_string());
    };
    Ok(format!("{}/{}.git", resolved.base, resolved.rid))
}

/// Resolve a Radicle origin to the public web URL used for display and links.
pub fn radicle_web_url(origin: &str, configured_seed: Option<&str>) -> Result<String> {
    let Some(resolved) = resolve_radicle_origin(origin, configured_seed)? else {
        return Ok(origin.trim().to_string());
    };
    match resolved.node_host {
        Some(host) => Ok(format!(
            "https://radicle.network/nodes/{host}/rad:{}",
            resolved.rid
        )),
        None => Ok(format!("rad://{}", resolved.rid)),
    }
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
    fn gitea_and_forgejo_hosts_are_forgejo() {
        for url in [
            "https://gitea.com/alice/project.git",
            "git@GITEA.COM:alice/project.git",
            "https://code.forgejo.org/alice/project.git",
        ] {
            let i = detect(url).unwrap();
            assert_eq!(i.kind, ForgeKind::Forgejo, "{url}");
            assert_eq!(i.kind.id(), "forgejo");
        }
    }

    #[test]
    fn tangled_https_and_http_hosts() {
        for (url, owner, name) in [
            ("https://tangled.org/alice/project.git", "alice", "project"),
            ("http://TANGLED.SH/bob/other", "bob", "other"),
            ("https://WWW.TANGLED.ORG/group/subgroup/project.git", "subgroup", "project"),
        ] {
            let i = detect(url).unwrap();
            assert_eq!(i.kind, ForgeKind::Tangled, "{url}");
            assert_eq!(i.kind.id(), "tangled");
            assert_eq!(i.owner, owner, "{url}");
            assert_eq!(i.name, name, "{url}");
        }
    }

    #[test]
    fn tangled_ssh_strips_owner_at_and_git_suffix() {
        let i = detect("git@WWW.TANGLED.SH:@alice/ssh-project.git").unwrap();
        assert_eq!(i.kind, ForgeKind::Tangled);
        assert_eq!(i.owner, "alice");
        assert_eq!(i.name, "ssh-project");
    }

    #[test]
    fn existing_forge_hosts_normalize_case_and_www() {
        for (url, kind) in [
            ("https://WWW.GITHUB.COM/owner/repo.git", ForgeKind::GitHub),
            ("git@GITLAB.COM:owner/repo.git", ForgeKind::GitLab),
            ("https://WWW.CODEBERG.ORG/owner/repo.git", ForgeKind::Forgejo),
        ] {
            assert_eq!(detect(url).unwrap().kind, kind, "{url}");
        }
    }

    #[test]
    fn unknown_host_remains_generic() {
        let i = detect("https://example.com/owner/repo.git").unwrap();
        assert_eq!(i.kind, ForgeKind::Generic);
        assert_eq!(i.kind.id(), "generic");
    }

    #[test]
    fn tangled_invalid_and_short_paths_fail() {
        for url in [
            "https://tangled.org/onlyowner",
            "git@tangled.sh:onlyowner",
            "git@tangled.org",
            "not-a-url",
        ] {
            assert!(detect(url).is_err(), "{url}");
        }
    }

    #[test]
    fn origin_host_normalizes_hosts() {
        assert_eq!(
            origin_host("git@WWW.CODEBERG.ORG:owner/repo.git").as_deref(),
            Some("codeberg.org")
        );
        assert_eq!(
            origin_host("https://TANGLED.SH/owner/repo").as_deref(),
            Some("tangled.sh")
        );
        assert_eq!(origin_host("file:///tmp/owner/repo"), None);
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
    fn radicle_clone_url_uses_configured_seed() {
        assert_eq!(
            radicle_clone_url(&format!("rad:{RID}"), Some("seed.example.com/")).unwrap(),
            format!("https://seed.example.com/{RID}.git")
        );
        assert_eq!(
            radicle_clone_url(
                &format!("rad://{RID}"),
                Some("https://seed.example.com/base/")
            )
            .unwrap(),
            format!("https://seed.example.com/base/{RID}.git")
        );
        assert_eq!(
            radicle_clone_url(&format!("rad:{RID}"), Some("file:///tmp/seed/")).unwrap(),
            format!("file:///tmp/seed/{RID}.git")
        );
    }

    #[test]
    fn radicle_clone_url_prefers_gateway_seed() {
        let origin = format!("https://radicle.network/nodes/embedded.example.com/rad:{RID}");
        assert_eq!(
            radicle_clone_url(&origin, Some("file:///tmp/default")).unwrap(),
            format!("https://embedded.example.com/{RID}.git")
        );
    }

    #[test]
    fn radicle_clone_url_leaves_other_origins_unchanged() {
        assert_eq!(
            radicle_clone_url(" https://github.com/o/r.git ", Some("not a seed")).unwrap(),
            "https://github.com/o/r.git"
        );
    }

    #[test]
    fn radicle_urls_require_a_seed_without_a_default() {
        for origin in [format!("rad:{RID}"), format!("rad://{RID}")] {
            let clone_err = radicle_clone_url(&origin, None).unwrap_err();
            assert!(clone_err.to_string().contains("[radicle] seed"));
            let web_err = radicle_web_url(&origin, None).unwrap_err();
            assert!(web_err.to_string().contains("[radicle] seed"));
            assert!(radicle_node_host(&origin, None).is_err());
        }
    }

    #[test]
    fn radicle_node_host_uses_gateway_or_configured_seed() {
        let gateway = format!("https://radicle.network/nodes/gateway.example.com/rad:{RID}");
        assert_eq!(
            radicle_node_host(&gateway, None).unwrap().as_deref(),
            Some("gateway.example.com")
        );
        assert_eq!(
            radicle_node_host(&format!("rad:{RID}"), Some("https://seed.example.com/base/"))
                .unwrap()
                .as_deref(),
            Some("seed.example.com")
        );
        assert_eq!(
            radicle_node_host(&format!("rad:{RID}"), Some("file:///tmp/seed/")).unwrap(),
            None
        );
    }

    #[test]
    fn radicle_web_url_uses_configured_seed_host() {
        assert_eq!(
            radicle_web_url(&format!("rad:{RID}"), Some("seed.example.com/base/")).unwrap(),
            format!("https://radicle.network/nodes/seed.example.com/rad:{RID}")
        );
        assert_eq!(
            radicle_web_url(
                &format!("rad://{RID}"),
                Some("http://seed.example.com:8080/base/")
            )
            .unwrap(),
            format!("https://radicle.network/nodes/seed.example.com:8080/rad:{RID}")
        );
    }

    #[test]
    fn radicle_web_url_prefers_gateway_seed() {
        let origin = format!("https://radicle.network/nodes/gateway.example.com/rad:{RID}");
        assert_eq!(
            radicle_web_url(&origin, Some("file:///tmp/default")).unwrap(),
            format!("https://radicle.network/nodes/gateway.example.com/rad:{RID}")
        );
    }

    #[test]
    fn radicle_web_url_file_seed_stays_offline_safe() {
        assert_eq!(
            radicle_web_url(&format!("rad:{RID}"), Some("file:///tmp/seed/")).unwrap(),
            format!("rad://{RID}")
        );
    }

    #[test]
    fn radicle_web_url_leaves_other_origins_unchanged() {
        assert_eq!(
            radicle_web_url(" https://github.com/o/r.git ", Some("not a seed")).unwrap(),
            "https://github.com/o/r.git"
        );
    }

    #[test]
    fn radicle_web_url_rejects_invalid_seeds_and_hosts() {
        assert!(radicle_web_url(&format!("rad:{RID}"), Some("")).is_err());
        assert!(radicle_web_url(&format!("rad:{RID}"), Some("https://")).is_err());
        assert!(radicle_web_url(&format!("rad:{RID}"), Some("https:///missing-host")).is_err());
        assert!(radicle_web_url(&format!("rad:{RID}"), Some("ftp://seed.example.com")).is_err());
        assert!(radicle_web_url("rad:not-a-rid", Some("seed.example.com")).is_err());
    }

    #[test]
    fn invalid_radicle_rid_fails() {
        assert!(detect("rad://not-a-rid").is_err());
        assert!(detect("rad:not-a-rid").is_err());
        assert!(detect("rad:z123456789abcdefghijkmnopqrstuvwxy0").is_err());
        assert!(radicle_clone_url("rad:not-a-rid", Some("seed.example.com")).is_err());
    }

    #[test]
    fn invalid_radicle_seed_and_gateway_fail() {
        assert!(radicle_clone_url(&format!("rad:{RID}"), Some("")).is_err());
        assert!(radicle_clone_url(&format!("rad:{RID}"), Some("https://")).is_err());
        assert!(radicle_clone_url(&format!("rad:{RID}"), Some("ftp://seed.example.com")).is_err());
        assert!(detect("https://radicle.network/nodes/seed.example.com/not-rad:id").is_err());
        assert!(detect("https://radicle.network/nodes//rad:id").is_err());
        assert!(radicle_clone_url(
            &format!("https://radicle.network/nodes/seed.example.com/rad:not-a-rid"),
            Some("seed.example.com")
        )
        .is_err());
    }
}
