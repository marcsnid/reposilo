//! Local Radicle profile access and repository synchronization.

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use radicle::identity::RepoId;
use radicle::node::address::Store as _;
use radicle::node::policy::Scope;
use radicle::node::sync::fetch::Candidate;
use radicle::node::sync::{Fetcher, FetcherConfig, PrivateNetwork, ReplicationFactor};
use radicle::node::{ConnectOptions, ConnectResult, FetchResult, Handle as _};
use radicle::storage::ReadRepository as _;
use radicle::storage::ReadStorage as _;

use crate::config::Config;
use crate::forge::{ForgeKind, detect};

const SYNC_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct RadicleProject {
    pub rid: String,
    pub name: String,
    pub description: String,
    pub default_branch: String,
    pub remote_path: PathBuf,
}

#[derive(Debug)]
pub struct RadicleStatus {
    pub did: String,
    pub alias: String,
}

/// Read the local profile without opening storage or any node databases.
pub fn status(cfg: &Config) -> Option<RadicleStatus> {
    let home = radicle::profile::Home::load(cfg.radicle.resolved_home()).ok()?;
    let keystore = radicle::crypto::ssh::Keystore::new(&home.keys());
    let public_key = keystore.public_key().ok()??;
    let config = radicle::profile::Config::load(&home.config()).ok()?;

    Some(RadicleStatus {
        did: radicle::identity::Did::from(public_key).to_string(),
        alias: config.alias().to_string(),
    })
}

// `Profile::load()` reads only ambient `RAD_HOME`/`HOME`, so build the profile
// from `cfg.radicle.resolved_home()` to honor `[radicle] home`.
fn open_profile(cfg: &Config) -> Result<radicle::Profile> {
    let home_path = cfg.radicle.resolved_home();
    let home = radicle::profile::Home::load(&home_path).with_context(|| {
        format!(
            "cannot load Radicle profile at {}; run `rad auth` first",
            home_path.display()
        )
    })?;
    let keystore = radicle::crypto::ssh::Keystore::new(&home.keys());
    let public_key = keystore
        .public_key()
        .context("cannot read the Radicle public key; run `rad auth`")?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no Radicle public key found at {}; run `rad auth`",
                home.keys().display()
            )
        })?;
    let config = radicle::profile::Config::load(&home.config()).with_context(|| {
        format!(
            "cannot load Radicle config at {}; run `rad auth` first",
            home.config().display()
        )
    })?;
    let storage = radicle::Storage::open(
        home.storage(),
        radicle::git::UserInfo {
            alias: config.alias().clone(),
            key: public_key,
        },
    )
    .context("cannot open Radicle storage")?;

    Ok(radicle::Profile {
        home,
        storage,
        keystore,
        public_key,
        config,
    })
}

fn stored_repository(
    profile: &radicle::Profile,
    rid: RepoId,
) -> Result<Option<radicle::storage::git::Repository>> {
    match profile.storage.repository(rid) {
        Ok(repo) => Ok(Some(repo)),
        Err(err) if err.is_not_found() => Ok(None),
        Err(err) => Err(err).with_context(|| format!("cannot open Radicle repository {rid}")),
    }
}

// Fetch one replica through the running node into local storage; offline
// refreshes fall back to that local copy.
fn fetch_from_node(
    profile: &radicle::Profile,
    node: &mut radicle::Node,
    rid: RepoId,
    doc: Option<&radicle::identity::Doc>,
) -> Result<()> {
    let local = node.nid().context("cannot get the Radicle node id")?;
    let seeds = node
        .seeds_for(rid, [*profile.id()])
        .context("cannot get Radicle seeds")?;
    let (connected, disconnected) = seeds.partition();
    let candidates = connected
        .iter()
        .chain(disconnected.iter())
        .map(|seed| Candidate::new(seed.nid))
        .collect::<Vec<_>>();
    let replicas = ReplicationFactor::must_reach(1);
    let config = match doc.and_then(PrivateNetwork::private_repo) {
        Some(private) => FetcherConfig::private(private, replicas, local),
        None => {
            let seed_ids = seeds
                .iter()
                .map(|seed| seed.nid)
                .filter(|nid| *nid != local)
                .collect::<BTreeSet<_>>();
            FetcherConfig::public(seed_ids, replicas, local).with_candidates(candidates)
        }
    };
    let mut fetcher = Fetcher::new(config).context("no Radicle seed candidates")?;

    while let Some(nid) = fetcher.next_node() {
        let session = match node.session(nid) {
            Ok(session) => session,
            Err(err) => {
                tracing::warn!("cannot query Radicle session for {nid}: {err}");
                None
            }
        };
        let connected_addr = session
            .filter(|session| session.is_connected())
            .map(|session| session.addr);
        let has_connected_addr = connected_addr.is_some();
        let mut addresses = if let Some(addr) = connected_addr {
            vec![addr]
        } else {
            match profile.database() {
                Ok(database) => match database.addresses_of(&nid) {
                    Ok(addresses) => addresses.into_iter().map(|address| address.addr).collect(),
                    Err(err) => {
                        tracing::warn!("cannot read Radicle addresses for {nid}: {err}");
                        Vec::new()
                    }
                },
                Err(err) => {
                    tracing::warn!("cannot open Radicle address database: {err}");
                    Vec::new()
                }
            }
        };
        if !has_connected_addr {
            if let Some(seed) = seeds.iter().find(|seed| seed.nid == nid) {
                addresses.extend(seed.addrs.iter().map(|address| address.addr.clone()));
            }
        }

        if addresses.is_empty() {
            fetcher.fetch_failed(nid, "no known addresses");
            continue;
        }

        let mut last_error = "connection failed".to_string();
        let mut ready_addr = None;
        for addr in addresses.drain(..) {
            if !has_connected_addr {
                match node.connect(
                    nid,
                    addr.clone(),
                    ConnectOptions {
                        persistent: false,
                        timeout: SYNC_TIMEOUT,
                    },
                ) {
                    Ok(ConnectResult::Connected) => {}
                    Ok(ConnectResult::Disconnected { reason }) => {
                        last_error = reason;
                        continue;
                    }
                    Err(err) => {
                        last_error = err.to_string();
                        continue;
                    }
                }
            }
            ready_addr = Some(addr);
            break;
        }

        let Some(addr) = ready_addr else {
            fetcher.fetch_failed(nid, last_error);
            continue;
        };
        fetcher.ready_to_fetch(nid, addr);

        while let Some((nid, _)) = fetcher.next_fetch() {
            let result = match node.fetch(rid, nid, SYNC_TIMEOUT, None) {
                Ok(result) => result,
                Err(err) => FetchResult::Failed {
                    reason: err.to_string(),
                },
            };
            if let ControlFlow::Break(_) = fetcher.fetch_complete(nid, result) {
                return Ok(());
            }
        }
    }

    let result = fetcher.finish();
    let progress = result.progress();
    bail!(
        "Radicle sync did not reach one replica ({} succeeded, {} failed)",
        progress.succeeded(),
        progress.failed()
    )
}

pub fn prepare(cfg: &Config, origin: &str, sync: bool) -> Result<RadicleProject> {
    let info = detect(origin)?;
    if info.kind != ForgeKind::Radicle {
        bail!("origin is not a Radicle repository: {origin}");
    }
    let rid = RepoId::from_urn(&info.name)
        .with_context(|| format!("invalid Radicle repository id: {}", info.name))?;
    let profile = open_profile(cfg)?;
    let local = stored_repository(&profile, rid)?;
    let doc = local
        .as_ref()
        .and_then(|repo| match repo.identity_doc() {
            Ok(doc) => Some(doc.into()),
            Err(err) => {
                tracing::warn!("cannot read Radicle identity document for {rid}: {err}");
                None
            }
        });

    let mut sync_error = None;
    if sync {
        let socket = cfg.radicle.resolved_socket();
        let mut node = radicle::Node::new(&socket);
        if node.is_running() {
            let scope = profile
                .policies()
                .ok()
                .and_then(|policies| policies.seed_policy(&rid).ok())
                .and_then(|policy| policy.policy.scope())
                .unwrap_or(Scope::Followed);
            if let Err(err) = node.seed(rid, scope) {
                tracing::warn!("cannot seed Radicle repository {rid}: {err}");
            }
            if let Err(err) = fetch_from_node(&profile, &mut node, rid, doc.as_ref()) {
                tracing::warn!("Radicle node sync failed for {rid}: {err}");
                sync_error = Some(err);
            }
        } else {
            sync_error = Some(anyhow::anyhow!(
                "Radicle node is not running at {}",
                socket.display()
            ));
        }
    }

    let mut local = local;
    if sync && local.is_none() {
        local = stored_repository(&profile, rid)?;
    }
    let Some(repo) = local else {
        if sync {
            let reason = sync_error
                .map(|err| err.to_string())
                .unwrap_or_else(|| "node sync did not run".to_string());
            bail!(
                "Radicle repository {rid} is not in local storage and sync failed: {reason}; \
                 start the node with `rad node start` and check [radicle] home/socket \
                 ({} and {})",
                cfg.radicle.resolved_home().display(),
                cfg.radicle.resolved_socket().display()
            );
        }
        bail!("Radicle repository {rid} is not in local storage");
    };

    if let Some(err) = sync_error.as_ref() {
        tracing::warn!("Radicle sync unavailable for {rid}: {err}; using the local copy");
    }

    let project = repo.project().with_context(|| {
        format!("cannot read Radicle project metadata for {rid}")
    })?;
    let remote_path = radicle::storage::git::paths::repository(&profile.storage, &rid);
    if !remote_path.exists() {
        bail!("Radicle repository path does not exist: {}", remote_path.display());
    }

    Ok(RadicleProject {
        rid: rid.canonical(),
        name: project.name().to_string(),
        description: project.description().to_string(),
        default_branch: project.default_branch().to_string(),
        remote_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RadicleCfg;

    const UNKNOWN_RID: &str = "z2w8RArM3gaBXZxXhQUswE3hhLcss";

    fn fixture() -> (tempfile::TempDir, Config, RepoId) {
        let tmp = tempfile::tempdir().unwrap();
        let home_path = tmp.path().join("radicle");
        let home = radicle::profile::Home::new(&home_path).unwrap();
        let profile = radicle::Profile::init(
            home,
            radicle::node::Alias::new("tester"),
            None,
            radicle::crypto::Seed::new([7u8; 32]),
        )
        .unwrap();
        let signer = profile.signer().unwrap();
        let (rid, _, _, _) = radicle::test::fixtures::project(
            tmp.path().join("work"),
            &profile.storage,
            &signer,
        )
        .unwrap();
        let cfg = Config {
            radicle: RadicleCfg {
                home: Some(home_path.to_string_lossy().into_owned()),
                socket: Some(tmp.path().join("no-node.sock").to_string_lossy().into_owned()),
            },
            ..Default::default()
        };
        (tmp, cfg, rid)
    }

    #[test]
    fn prepare_uses_local_storage_when_node_is_offline() {
        let (_tmp, cfg, rid) = fixture();
        let project = prepare(&cfg, &format!("rad://{}", rid.canonical()), true).unwrap();

        assert_eq!(project.rid, rid.canonical());
        assert_eq!(project.name, "acme");
        assert_eq!(project.description, "Acme's repository");
        assert_eq!(project.default_branch, "master");
        assert!(project.remote_path.exists());
    }

    #[test]
    fn status_reads_profile_identity() {
        let (_tmp, cfg, _rid) = fixture();
        let status = status(&cfg).unwrap();

        assert!(status.did.starts_with("did:key:"));
        assert_eq!(status.alias, "tester");
    }

    #[test]
    fn prepare_rejects_other_forges_and_missing_repositories() {
        let (_tmp, cfg, _rid) = fixture();
        assert!(prepare(&cfg, "https://github.com/o/r", true).is_err());

        let err = prepare(&cfg, &format!("rad://{UNKNOWN_RID}"), true).err().unwrap();
        let message = err.to_string();
        assert!(message.contains("rad node start"));
        assert!(message.contains("[radicle] home/socket"));
    }

    #[test]
    fn prepare_without_sync_requires_local_storage() {
        let (_tmp, cfg, rid) = fixture();
        assert!(prepare(&cfg, &format!("rad://{}", rid.canonical()), false).is_ok());
        assert!(prepare(&cfg, &format!("rad://{UNKNOWN_RID}"), false).is_err());
    }
}
