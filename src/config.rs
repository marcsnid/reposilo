//! Plain-TOML configuration

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerCfg,
    pub archive: ArchiveCfg,
    pub ui: UiCfg,
    pub scheduler: SchedulerCfg,
    pub retention: RetentionCfg,
    pub notifications: NotificationsCfg,
    pub git: GitCfg,
    pub github: GithubCfg,
    pub gitlab: ForgeTokenCfg,
    pub forgejo: ForgeTokenCfg,
    pub radicle: RadicleCfg,
    pub releases: ReleasesCfg,
    pub remote: RemoteCfg,
    pub cache: CacheCfg,
    pub verify: VerifyCfg,
    pub llm: LlmCfg,
    pub otel: OtelCfg,
    pub tags: TagsCfg,
    pub icons: IconsCfg,
}

/// Tag-related behavior.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TagsCfg {
    /// When true, forge-suggested tags (e.g. GitHub topics) are applied to a
    /// repo's normal tag list automatically, alongside any manual tags.
    pub take_suggested: bool,
    /// When true, the folder a repo is placed in contributes its path segments
    /// as tags: `games/tools` adds the tags `games` and `tools`.
    pub folders: bool,
}

/// Repository icon (forge avatar) downloading.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IconsCfg {
    /// Download forge avatars and store them as repo icons. `None` falls back
    /// to the legacy `[github] fetch_avatars` key.
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerCfg {
    pub bind: String,
}

impl Default for ServerCfg {
    fn default() -> Self {
        Self { bind: "127.0.0.1:8765".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchiveCfg {
    /// Root of the archive tree
    pub root: String,
    /// Snapshot format: "zip" (default, universally unzip-able) or "tar.zst"
    /// (better compression for big repos).
    pub format: String,
    /// zstd compression level for tar.zst snapshots (1-22; default 10).
    pub zstd_level: i32,
}

impl Default for ArchiveCfg {
    fn default() -> Self {
        Self { root: ".".into(), format: "zip".into(), zstd_level: 10 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiCfg {
    /// Tint cards, panels and notification markers with each repo's color.
    /// Turn off to give every card the same theme color.
    pub color: bool,
}

impl Default for UiCfg {
    fn default() -> Self {
        Self { color: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SchedulerCfg {
    /// Default automatic check interval for branches and releases.
    pub default_interval_days: u32,
    /// Archive immediately when a repo is added.
    pub run_on_add: bool,
    /// Whether the background scheduler runs when serving.
    pub enabled: bool,
    /// How often (seconds) the scheduler loop looks for due repos.
    pub poll_every_secs: u32,
    /// Max concurrent background refreshes.
    pub max_concurrent: usize,
    /// Consecutive unavailability (days) before a remote is considered dead
    /// and the scheduler stops checking it. 0 = never declare dead.
    pub dead_after_days: u32,
}

impl Default for SchedulerCfg {
    fn default() -> Self {
        Self {
            default_interval_days: 7,
            run_on_add: true,
            enabled: true,
            poll_every_secs: 900,
            max_concurrent: 2,
            dead_after_days: 21,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionCfg {
    /// Newest N default-branch snapshots to keep. -1 = keep all.
    pub keep_branch_snapshots: i64,
    /// Newest N releases to keep. -1 = keep all.
    pub keep_releases: i64,
    /// Per-tag overrides: the first rule whose tag matches a repo's tags
    /// overrides the global defaults (manifest overrides still win).
    pub tag_rules: Vec<TagRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct TagRule {
    pub tag: String,
    pub keep_branch_snapshots: Option<i64>,
    pub keep_releases: Option<i64>,
}


impl Default for RetentionCfg {
    fn default() -> Self {
        Self { keep_branch_snapshots: 1, keep_releases: 1, tag_rules: Vec::new() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationsCfg {
    /// Optional webhook URL notified on new releases / dead remotes.
    pub webhook_url: Option<String>,
    /// Drop notifications older than this many days. 0 keeps everything.
    /// Notifications are alerts, not a log; history lives in metrics and OTLP.
    pub keep_days: u32,
}

impl Default for NotificationsCfg {
    fn default() -> Self {
        Self { webhook_url: None, keep_days: 14 }
    }
}

/// Optional OpenTelemetry OTLP export (logs + metrics).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OtelCfg {
    pub enabled: bool,
    /// Collector base URL, e.g. http://localhost:4318 (the signal path,
    /// /v1/logs or /v1/metrics, is appended automatically).
    pub endpoint: String,
    pub service_name: String,
    /// Export interval for metrics, in seconds.
    pub interval_secs: u64,
    /// Export logs (via the tracing bridge).
    pub logs: bool,
    /// Export metrics.
    pub metrics: bool,
    /// Export traces (spans) over OTLP.
    pub traces: bool,
}

impl Default for OtelCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: "http://localhost:4318".into(),
            service_name: "reposilo".into(),
            interval_secs: 60,
            logs: true,
            metrics: true,
            traces: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GitCfg {
    /// Fetch depth. 1 = shallow (default). 0 = full mirror clone.
    pub depth: u32,
    /// Extra args passed to `git clone`.
    pub extra_args: Vec<String>,
    /// Hard timeout (seconds) for each git subprocess. A hung network must not
    /// hold a repo lock or a scheduler slot forever. Default 10 min.
    pub timeout_secs: u64,
}

impl Default for GitCfg {
    fn default() -> Self {
        Self { depth: 1, extra_args: Vec::new(), timeout_secs: 600 }
    }
}

/// Resolve a token that may use the `env:VAR` indirection, so secrets never
/// have to live in the config file. A missing `env:VAR` resolves to `None`
/// rather than sending the literal string as a credential.
pub fn resolve_token(token: Option<&str>) -> Option<String> {
    let t = token?;
    let resolved = if let Some(var) = t.strip_prefix("env:") {
        std::env::var(var).ok()?
    } else {
        t.to_string()
    };
    (!resolved.is_empty()).then_some(resolved)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GithubCfg {
    /// Token for GitHub API suggestions. Supports "env:VAR" indirection
    /// so the secret never has to live in this file.
    pub token: Option<String>,
    /// Download the repo owner's avatar and store it as the repo icon.
    /// Disable to avoid the extra API call / storage (true by default).
    pub fetch_avatars: bool,
}

impl Default for GithubCfg {
    fn default() -> Self {
        Self { token: None, fetch_avatars: true }
    }
}

impl GithubCfg {
    pub fn resolved_token(&self) -> Option<String> {
        resolve_token(self.token.as_deref())
    }
}

/// Token for one forge's API, with the same `env:VAR` indirection as GitHub.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeTokenCfg {
    pub token: Option<String>,
}

impl ForgeTokenCfg {
    pub fn resolved_token(&self) -> Option<String> {
        resolve_token(self.token.as_deref())
    }
}

/// Local Radicle profile and node connection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RadicleCfg {
    /// Path to the Radicle home directory (profile, keys, storage).
    /// Defaults to $RAD_HOME, then ~/.radicle.
    pub home: Option<String>,
    /// Path to the Radicle node control socket.
    /// Defaults to <home>/node/control.sock.
    pub socket: Option<String>,
}

impl RadicleCfg {
    pub fn resolved_home(&self) -> PathBuf {
        if let Some(home) = &self.home {
            return PathBuf::from(home);
        }
        if let Ok(home) = std::env::var("RAD_HOME") {
            if !home.is_empty() {
                return PathBuf::from(home);
            }
        }
        match std::env::var("HOME") {
            Ok(home) => PathBuf::from(home).join(".radicle"),
            Err(_) => PathBuf::from(".radicle"),
        }
    }

    pub fn resolved_socket(&self) -> PathBuf {
        if let Some(socket) = &self.socket {
            return PathBuf::from(socket);
        }
        if self.home.is_none() {
            if let Ok(socket) = std::env::var("RAD_SOCKET") {
                if !socket.is_empty() {
                    return PathBuf::from(socket);
                }
            }
        }
        self.resolved_home().join("node").join("control.sock")
    }
}

/// Outbound request pacing shared by every forge path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteCfg {
    /// Space outbound HTTP requests per host so a burst of repos does not trip
    /// a forge's rate limiter. `false` sends immediately.
    pub enabled: bool,
    /// Minimum spacing between requests to the same host, in milliseconds.
    pub min_interval_ms: u64,
    /// Extra random delay (0..jitter_ms) added to each spacing, to spread a
    /// fleet of repos instead of firing in lockstep.
    pub jitter_ms: u64,
    /// Honor `Retry-After` and rate-limit-reset headers by pausing the host.
    pub respect_rate_limits: bool,
    /// Never block longer than this for a paused host; requests that would
    /// wait longer are skipped and retried on the next scheduler pass.
    pub max_wait_secs: u64,
    /// Cap on a single rate-limit cooldown, in seconds.
    pub max_cooldown_secs: u64,
}

impl Default for RemoteCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            min_interval_ms: 500,
            jitter_ms: 250,
            respect_rate_limits: true,
            max_wait_secs: 30,
            max_cooldown_secs: 900,
        }
    }
}

/// Conditional-request cache for forge API responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheCfg {
    /// Revalidate API responses with `ETag` / `If-None-Match`. A 304 means the
    /// data did not change and, on GitHub, does not count against the primary
    /// rate limit. Turn off to always refetch.
    pub conditional: bool,
}

impl Default for CacheCfg {
    fn default() -> Self {
        Self { conditional: true }
    }
}

/// Scheduled archive integrity checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VerifyCfg {
    /// Run a full hash check on a schedule while serving. Off by default
    /// because hashing every stored zip is I/O heavy.
    pub enabled: bool,
    /// Minimum days between scheduled checks.
    pub interval_days: u32,
}

impl Default for VerifyCfg {
    fn default() -> Self {
        Self { enabled: false, interval_days: 7 }
    }
}

/// Release binary/asset downloading.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleasesCfg {
    /// Which platform assets to keep. Each entry is a platform slug or a loose
    /// token ("linux-x64", "arm64", "win64", "darwin", "all"). Empty means
    /// no binaries are downloaded. Filters are ANDed per asset: an asset is
    /// downloaded when its filename names both an OS and an arch and that
    /// platform matches at least one entry.
    pub platforms: Vec<String>,
    /// Skip any single asset larger than this many MiB (0 = no limit).
    pub max_asset_mb: u64,
}

/// Local llama.cpp auto-tagger configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmCfg {
    pub enabled: bool,
    /// llama-server's OpenAI-compatible endpoint, e.g. http://127.0.0.1:8080/v1
    pub url: String,
    /// Optional model name passed through to the server.
    pub model: Option<String>,
    /// Repos per chat-completion request.
    pub batch_size: usize,
    /// Cap on tags merged per repo.
    pub max_tags: usize,
    /// Disable Qwen-style thinking mode via chat_template_kwargs
    /// (thinking models on CPU can generate thousands of hidden tokens).
    pub disable_thinking: bool,
    /// Per-request timeout in seconds.
    pub request_timeout_secs: u64,
}

impl Default for LlmCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            url: "http://127.0.0.1:8080/v1".into(),
            model: None,
            batch_size: 10,
            max_tags: 5,
            disable_thinking: false,
            request_timeout_secs: 600,
        }
    }
}

impl Config {
    /// Whether forge avatars are downloaded as repo icons. The dedicated
    /// `[icons] enabled` key wins; when unset, the legacy `[github]
    /// fetch_avatars` value is honored so existing configs keep working.
    pub fn fetch_icons(&self) -> bool {
        self.icons.enabled.unwrap_or(self.github.fetch_avatars)
    }

    /// Load config from a TOML file.
    pub fn load(path: &Path) -> Result<Self> {
        let s = fs::read_to_string(path)
            .with_context(|| format!("cannot read config {} (run `reposilo init --root <path>` first)", path.display()))?;
        toml::from_str(&s).with_context(|| format!("invalid config {}", path.display()))
    }

    /// Make the archive root absolute (and canonical when it exists) so
    /// subprocess git ops that run with a different cwd resolve paths correctly.
    pub fn with_absolute_root(&mut self) {
        let mut p = PathBuf::from(&self.archive.root);
        if p.is_relative() {
            p = std::env::current_dir().unwrap_or_default().join(&p);
        }
        if let Ok(c) = p.canonicalize() {
            p = c;
        }
        self.archive.root = p.to_string_lossy().into_owned();
    }

    /// Save config to a TOML file (atomic: temp + rename).
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create config dir {}", parent.display()))?;
        }
        let s = toml::to_string_pretty(self)?;
        crate::types::write_atomic(path, s.as_bytes())?;
        Ok(())
    }
}

/// Default config path: $HOME/.config/reposilo/config.toml
pub fn default_config_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config/reposilo/config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_cfg_defaults_and_parses() {
        let d = Config::default();
        assert!(!d.verify.enabled, "scheduled checks are opt-in");
        assert_eq!(d.verify.interval_days, 7);

        let cfg: Config =
            toml::from_str("[verify]\nenabled = true\ninterval_days = 30\n").unwrap();
        assert!(cfg.verify.enabled);
        assert_eq!(cfg.verify.interval_days, 30);

        // Omitting the section keeps the defaults.
        let cfg: Config = toml::from_str("[archive]\nroot = \".\"\n").unwrap();
        assert!(!cfg.verify.enabled);
        assert_eq!(cfg.verify.interval_days, 7);
    }

    #[test]
    fn remote_cfg_defaults_and_parses() {
        let d = Config::default();
        assert!(d.remote.enabled, "pacing is on by default");
        assert_eq!(d.remote.min_interval_ms, 500);
        assert!(d.remote.respect_rate_limits);

        // A partial section keeps the other defaults.
        let cfg: Config =
            toml::from_str("[remote]\nenabled = false\nmin_interval_ms = 0\n").unwrap();
        assert!(!cfg.remote.enabled);
        assert_eq!(cfg.remote.min_interval_ms, 0);
        assert_eq!(cfg.remote.max_wait_secs, 30);
        assert_eq!(cfg.remote.max_cooldown_secs, 900);

        // Omitting the section entirely also yields the defaults (fallback).
        let cfg: Config = toml::from_str("[archive]\nroot = \".\"\n").unwrap();
        assert!(cfg.remote.enabled);
    }

    #[test]
    fn cache_cfg_defaults_and_parses() {
        assert!(Config::default().cache.conditional, "conditional requests are on by default");
        let cfg: Config = toml::from_str("[cache]\nconditional = false\n").unwrap();
        assert!(!cfg.cache.conditional);
        // Omitting the section keeps the default.
        let cfg: Config = toml::from_str("[archive]\nroot = \".\"\n").unwrap();
        assert!(cfg.cache.conditional);
    }

    #[test]
    fn otel_traces_defaults_and_parses() {
        assert!(Config::default().otel.traces, "traces are on by default within otel");
        let cfg: Config = toml::from_str("[otel]\nenabled = true\ntraces = false\n").unwrap();
        assert!(cfg.otel.enabled);
        assert!(!cfg.otel.traces);
        // Omitting [otel] keeps the defaults.
        let cfg: Config = toml::from_str("[archive]\nroot = \".\"\n").unwrap();
        assert!(cfg.otel.traces);
    }

    #[test]
    fn releases_cfg_roundtrips_toml() {
        let mut cfg = Config::default();
        cfg.releases.platforms = vec!["darwin-arm64".into(), "linux-x64".into()];
        cfg.releases.max_asset_mb = 250;
        let s = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&s).unwrap();
        assert_eq!(back.releases.platforms, cfg.releases.platforms);
        assert_eq!(back.releases.max_asset_mb, 250);
    }

    #[test]
    fn config_without_release_sections_loads_defaults() {
        let cfg: Config = toml::from_str("[archive]\nroot = \".\"\n").unwrap();
        assert!(cfg.releases.platforms.is_empty());
        assert_eq!(cfg.releases.max_asset_mb, 0);
        assert!(cfg.gitlab.token.is_none());
        assert!(cfg.forgejo.token.is_none());
    }

    #[test]
    fn github_fetch_avatars_defaults_true_and_parses_false() {
        assert!(Config::default().github.fetch_avatars);
        let cfg: Config = toml::from_str("[github]\nfetch_avatars = false\n").unwrap();
        assert!(!cfg.github.fetch_avatars);
    }

    #[test]
    fn tags_take_suggested_parses() {
        let cfg: Config = toml::from_str("[tags]\ntake_suggested = true\n").unwrap();
        assert!(cfg.tags.take_suggested);
        assert!(!Config::default().tags.take_suggested);
    }

    #[test]
    fn tags_folders_parses_and_defaults_off() {
        assert!(!Config::default().tags.folders);
        let cfg: Config = toml::from_str("[tags]\nfolders = true\n").unwrap();
        assert!(cfg.tags.folders);
    }

    #[test]
    fn icons_enabled_falls_back_to_legacy_github_key() {
        // default: true via the legacy key
        assert!(Config::default().fetch_icons());
        // legacy false is honored while [icons] is absent
        let legacy: Config = toml::from_str("[github]\nfetch_avatars = false\n").unwrap();
        assert!(!legacy.fetch_icons());
        // the dedicated key wins over the legacy one
        let explicit: Config =
            toml::from_str("[icons]\nenabled = false\n[github]\nfetch_avatars = true\n").unwrap();
        assert!(!explicit.fetch_icons());
        let on: Config = toml::from_str("[icons]\nenabled = true\n").unwrap();
        assert!(on.fetch_icons());
    }

    #[test]
    fn notifications_keep_days_defaults_to_two_weeks() {
        assert_eq!(Config::default().notifications.keep_days, 14);
        let missing: Config = toml::from_str("[notifications]\n").unwrap();
        assert_eq!(missing.notifications.keep_days, 14, "missing field uses the default");
        let explicit: Config = toml::from_str("[notifications]\nkeep_days = 30\n").unwrap();
        assert_eq!(explicit.notifications.keep_days, 30);
        let off: Config = toml::from_str("[notifications]\nkeep_days = 0\n").unwrap();
        assert_eq!(off.notifications.keep_days, 0);
    }

    #[test]
    fn radicle_defaults_parse_without_section() {
        let cfg: Config = toml::from_str("").unwrap();
        assert!(cfg.radicle.home.is_none());
        assert!(cfg.radicle.socket.is_none());
    }

    #[test]
    fn radicle_home_and_socket_parse() {
        let cfg: Config = toml::from_str(
            "[radicle]\nhome = \"/tmp/radicle-home\"\nsocket = \"/tmp/radicle.sock\"\n",
        )
        .unwrap();
        assert_eq!(cfg.radicle.home.as_deref(), Some("/tmp/radicle-home"));
        assert_eq!(cfg.radicle.socket.as_deref(), Some("/tmp/radicle.sock"));
    }

    #[test]
    fn radicle_explicit_home_resolves_default_socket() {
        let cfg = RadicleCfg { home: Some("/tmp/radicle-home".into()), socket: None };
        assert_eq!(cfg.resolved_home(), PathBuf::from("/tmp/radicle-home"));
        assert_eq!(
            cfg.resolved_socket(),
            PathBuf::from("/tmp/radicle-home/node/control.sock")
        );
    }

    #[test]
    fn radicle_explicit_socket_wins() {
        let cfg = RadicleCfg {
            home: Some("/tmp/radicle-home".into()),
            socket: Some("/tmp/explicit-radicle.sock".into()),
        };
        assert_eq!(cfg.resolved_socket(), PathBuf::from("/tmp/explicit-radicle.sock"));
    }

    #[test]
    fn example_config_parses() {
        let s = include_str!("../docker/config.example.toml");
        let cfg: Config = toml::from_str(s).expect("docker/config.example.toml must parse");
        assert_eq!(cfg.notifications.keep_days, 14);
        assert!(cfg.ui.color);
    }

    #[test]
    fn ui_color_mode_defaults_on_and_parses() {
        assert!(Config::default().ui.color, "color mode is on by default");
        let off: Config = toml::from_str("[ui]\ncolor = false\n").unwrap();
        assert!(!off.ui.color);
    }

    #[test]
    fn env_token_indirection() {
        std::env::set_var("REPOSILO_TEST_TOKEN", "s3cret");
        let cfg: GithubCfg = GithubCfg { token: Some("env:REPOSILO_TEST_TOKEN".into()), ..Default::default() };
        assert_eq!(cfg.resolved_token().as_deref(), Some("s3cret"));
        let missing = GithubCfg { token: Some("env:REPOSILO_TEST_TOKEN_MISSING".into()), ..Default::default() };
        assert!(missing.resolved_token().is_none());
    }
}