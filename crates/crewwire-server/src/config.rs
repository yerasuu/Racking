//! Server configuration, read once at startup from a TOML file.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::net::{self, Cidr};
use crate::policy::{Role, SendRules};
use crate::types::AgentName;
use crate::update_key::UpdateKey;

/// The longest `shutdown_grace_secs`: past a minute a supervisor would kill the
/// server anyway (Docker waits 10 s unless `stop_grace_period` says otherwise).
const MAX_GRACE_SECS: u64 = 60;

/// Tokens shorter than this are refused, so a placeholder or a typo cannot become a credential.
const MIN_TOKEN_LEN: usize = 24;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default = "default_bind")]
    bind: String,
    #[serde(default)]
    allow_public_bind: bool,
    #[serde(default)]
    allow_from: Option<Vec<String>>,
    #[serde(default)]
    trusted_proxies: Vec<String>,
    #[serde(default = "default_grace")]
    shutdown_grace_secs: u64,
    data_dir: PathBuf,
    agents: BTreeMap<String, RawAgent>,
    #[serde(default)]
    permissions: Option<RawPermissions>,
    #[serde(default)]
    limits: SenderLimits,
    #[serde(default)]
    quota: Quota,
    #[serde(default)]
    delivery: Deadlines,
    #[serde(default)]
    updates: RawUpdates,
}

/// `[updates]` as written; `public_key` is checked into `Config::update_key`, `github_repo` and
/// `sync_minutes` into `Config::github_sync`.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawUpdates {
    signed_only: bool,
    public_key: Option<String>,
    github_repo: Option<String>,
    sync_minutes: Option<u64>,
}

/// `[updates] sync_minutes` when the config sets none.
const DEFAULT_SYNC_MINUTES: u64 = 10;
/// The shortest and longest `sync_minutes`: GitHub allows 60 unauthenticated API calls an hour per
/// address, and a day is the most a release should wait to reach the LAN.
const SYNC_MINUTES_RANGE: std::ops::RangeInclusive<u64> = 5..=1440;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPermissions {
    #[serde(default)]
    send: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAgent {
    token: String,
    #[serde(default)]
    admin: bool,
    #[serde(default)]
    role: Option<String>,
}

fn default_grace() -> u64 {
    10
}

fn default_bind() -> String {
    "127.0.0.1:7878".to_owned()
}

/// A checked configuration: at least two agents, valid names, distinct real tokens.
pub struct Config {
    pub bind: SocketAddr,
    /// Set when `bind` is neither loopback nor private and the owner said so with
    /// `allow_public_bind = true`; the server then warns at every start.
    pub public_bind: bool,
    /// Peers that may connect at all; any other gets 403 before authentication.
    pub allow_from: Vec<Cidr>,
    /// Reverse proxies whose `X-Forwarded-For` names the client; empty trusts no
    /// forwarded header, which is right whenever clients reach the port directly.
    pub trusted_proxies: Vec<Cidr>,
    /// How long a SIGTERM or SIGINT lets requests in flight finish before the
    /// database is checkpointed and the server exits anyway.
    pub shutdown_grace: Duration,
    pub data_dir: PathBuf,
    pub agents: Vec<Agent>,
    pub send_rules: SendRules,
    pub limits: SenderLimits,
    pub quota: Quota,
    pub delivery: Deadlines,
    pub updates: Updates,
    /// `[updates] public_key`: the owner's minisign public key, offered to a joiner once its link is
    /// confirmed (decision #153). `None` when the config sets none.
    pub update_key: Option<UpdateKey>,
    /// `[updates] github_repo` and `sync_minutes`: sync the releases published on GitHub into the
    /// dist slots (decision #167). `None` (no `github_repo`) starts no thread and opens no connection.
    pub github_sync: Option<GithubSync>,
}

/// What `[updates] github_repo` and `sync_minutes` ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubSync {
    pub repo: GithubRepo,
    /// The time between two sync cycles.
    pub every: Duration,
}

/// `owner/name` of a GitHub repository, checked so it can only name a repository under
/// `/repos/` of the API: one `/`, letters, digits, `_`, `.` and `-`, and no `.` or `..` part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubRepo(String);

impl GithubRepo {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for GithubRepo {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let part_ok = |p: &str| {
            !p.is_empty()
                && p.len() <= 100
                && p != "."
                && p != ".."
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        };
        match s.split_once('/') {
            Some((owner, name)) if part_ok(owner) && part_ok(name) => Ok(Self(s.to_owned())),
            _ => Err(format!(
                "`{}` is not owner/name of a GitHub repository (letters, digits, `_`, `.`, `-`)",
                s.chars().take(80).collect::<String>()
            )),
        }
    }
}

/// `[updates]`: what the server accepts as a `crew` binary to publish.
#[derive(Clone, Copy, Debug, Default)]
pub struct Updates {
    /// Refuse a publish without a minisign signature and list only signed
    /// binaries in the manifest. Off by default, so existing setups keep working.
    pub signed_only: bool,
}

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// The largest `max_file_bytes` a config may ask for: past it one upload holds
/// the disk for hours on a LAN, and an archive split in parts is the better tool.
pub const MAX_FILE_BYTES_CAP: u64 = 16 * GIB;
/// Chunk sizes a config may ask for: small ones for tests, at most 64 MiB so one
/// request never holds a connection for long.
const CHUNK_BYTES_RANGE: std::ops::RangeInclusive<u64> = 1024..=64 * MIB;

/// `[limits]`: per-sender guards against an agent that sends without end, and
/// the sizes of attachments sent through resumable uploads.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SenderLimits {
    /// Tasks not yet done, failed or rejected from one sender to one recipient.
    pub open_tasks_per_pair: u32,
    /// Jobs of any kind from one sender still waiting on their recipients; 0 turns it off.
    pub open_jobs_per_sender: u32,
    /// Jobs of any kind one sender may create per wall-clock minute.
    pub jobs_per_minute: u32,
    /// One file sent through `POST /jobs/{id}/uploads`; the one-request
    /// `PUT /jobs/{id}/attachments/{name}` keeps its own 64 MiB.
    pub max_file_bytes: u64,
    /// All the attachments of one job, however they were uploaded.
    pub max_job_bytes: u64,
    /// The largest chunk one `PUT /uploads/{id}` may carry.
    pub upload_chunk_bytes: u64,
}

impl Default for SenderLimits {
    fn default() -> Self {
        Self {
            open_tasks_per_pair: 20,
            open_jobs_per_sender: 200,
            jobs_per_minute: 60,
            max_file_bytes: 2 * GIB,
            max_job_bytes: 4 * GIB,
            upload_chunk_bytes: 8 * MIB,
        }
    }
}

/// `[quota]`: how much of the server's disk attachments may take.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Quota {
    /// Bytes of attachments on the jobs one agent sent, plus its open uploads.
    /// The sender is who fills the disk, so the sender pays, not the recipient.
    pub per_agent_bytes: u64,
    /// New uploads are refused (507) while the data directory's file system has
    /// less than this free, counting the upload itself. 0 turns the check off.
    pub disk_free_min_bytes: u64,
}

impl Default for Quota {
    fn default() -> Self {
        Self {
            per_agent_bytes: 8 * GIB,
            disk_free_min_bytes: GIB,
        }
    }
}

/// The longest deadline `[delivery]` or a task's `due_secs` may ask for: 30 days, the
/// retention of closed jobs, so a job cannot be due after its sender's view of it is purged.
pub const MAX_DEADLINE_SECS: u64 = 30 * 24 * 3600;

/// The longest `[delivery] retire_secs`: 10 years.
pub const MAX_RETIRE_SECS: u64 = 3650 * 24 * 3600;

/// `[delivery]`: how long a job may wait at each stage before the server marks it overdue.
/// Times run from when the job was stored.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Deadlines {
    /// Reserved for the delivery daemon (phase 2): from stored to `delivered_at`. Applies only to
    /// a recipient that has had a `delivered_at` at least once, which nothing sets yet.
    pub deliver_secs: u64,
    /// Reserved like `deliver_secs`: from stored to `handoff_at`.
    pub handoff_secs: u64,
    /// A task, notice, message or report its recipient has not read yet.
    pub read_secs: u64,
    /// A task received or accepted with no result; a task's own `due_secs` replaces it.
    pub result_secs: u64,
    /// An agent whose delivery daemon has not been seen for this long is retired: the sweep closes
    /// every open job addressed to it. 0 turns retirement off; at most 10 years.
    pub retire_secs: u64,
}

impl Default for Deadlines {
    fn default() -> Self {
        Self {
            deliver_secs: 120,
            handoff_secs: 300,
            read_secs: 900,
            result_secs: 86_400,
            retire_secs: 14 * 86_400,
        }
    }
}

impl Deadlines {
    fn check(&self) -> Result<(), String> {
        let fields = [
            ("deliver_secs", self.deliver_secs),
            ("handoff_secs", self.handoff_secs),
            ("read_secs", self.read_secs),
            ("result_secs", self.result_secs),
        ];
        if self.retire_secs > MAX_RETIRE_SECS {
            return Err(format!(
                "delivery: retire_secs must be 0 (off) or at most {MAX_RETIRE_SECS} (10 years)"
            ));
        }
        match fields.iter().find(|(_, v)| !(1..=MAX_DEADLINE_SECS).contains(v)) {
            Some((name, _)) => Err(format!("delivery: {name} must be 1 to {MAX_DEADLINE_SECS} (30 days)")),
            None => Ok(()),
        }
    }
}

pub struct Agent {
    pub name: AgentName,
    pub token: String,
    /// May publish `crew` binaries (`PUT /dist/...`); off unless the config says so.
    pub admin: bool,
    /// `worker` unless the config says `main`; at most one agent is `main`.
    pub role: Role,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: RawConfig = toml::from_str(text).map_err(|e| e.to_string())?;
        let bind: SocketAddr = raw.bind.parse().map_err(|e| format!("bind `{}`: {e}", raw.bind))?;
        let public_bind = !net::is_local(bind.ip());
        if public_bind && !raw.allow_public_bind {
            return Err(format!(
                "bind `{bind}` is not a loopback or private LAN address; Crewwire is LAN only. Bind the machine's \
                 LAN address, or set allow_public_bind = true if the owner really wants this"
            ));
        }
        let allow_from = match &raw.allow_from {
            Some(list) => list
                .iter()
                .map(String::as_str)
                .map(str::parse)
                .collect::<Result<Vec<Cidr>, String>>(),
            None => net::DEFAULT_ALLOW_FROM.iter().copied().map(str::parse).collect(),
        }
        .map_err(|e: String| format!("allow_from: {e}"))?;
        let trusted_proxies = raw
            .trusted_proxies
            .iter()
            .map(|text| {
                let block: Cidr = text.parse()?;
                if block.is_everything() {
                    return Err(format!(
                        "`{block}` would trust every peer to name its own address; list the proxy's address"
                    ));
                }
                Ok(block)
            })
            .collect::<Result<Vec<Cidr>, String>>()
            .map_err(|e| format!("trusted_proxies: {e}"))?;
        if raw.shutdown_grace_secs > MAX_GRACE_SECS {
            return Err(format!("shutdown_grace_secs must be 0 to {MAX_GRACE_SECS}"));
        }
        if raw.agents.len() < 2 {
            return Err("at least two agents are needed under [agents.NAME]".to_owned());
        }
        let mut agents = Vec::with_capacity(raw.agents.len());
        let mut any_role = false;
        for (name, agent) in raw.agents {
            let name: AgentName = name.parse()?;
            let token = agent.token;
            if token.len() < MIN_TOKEN_LEN || token.contains("CHANGE-ME") {
                return Err(format!(
                    "agents.{name}.token must be a real secret of at least {MIN_TOKEN_LEN} chars"
                ));
            }
            if token.bytes().any(|b| !b.is_ascii_graphic()) {
                return Err(format!("agents.{name}.token must be printable ASCII without spaces"));
            }
            if agents.iter().any(|a: &Agent| a.token == token) {
                return Err(format!("agents.{name}.token is shared with another agent"));
            }
            let role = match agent.role {
                Some(text) => {
                    any_role = true;
                    text.parse().map_err(|e| format!("agents.{name}.role: {e}"))?
                }
                None => Role::Worker,
            };
            if role == Role::Main
                && let Some(other) = agents.iter().find(|a: &&Agent| a.role == Role::Main)
            {
                return Err(format!(
                    "agents.{name}.role: {} is main already; only one agent may be main",
                    other.name
                ));
            }
            agents.push(Agent {
                name,
                token,
                admin: agent.admin,
                role,
            });
        }
        if raw.limits.open_tasks_per_pair == 0 || raw.limits.jobs_per_minute == 0 {
            return Err("limits: open_tasks_per_pair and jobs_per_minute must be at least 1".to_owned());
        }
        if !(1..=MAX_FILE_BYTES_CAP).contains(&raw.limits.max_file_bytes) {
            return Err(format!(
                "limits: max_file_bytes must be 1 to {MAX_FILE_BYTES_CAP} (16 GiB)"
            ));
        }
        if raw.limits.max_job_bytes == 0 {
            return Err("limits: max_job_bytes must be at least 1".to_owned());
        }
        if !CHUNK_BYTES_RANGE.contains(&raw.limits.upload_chunk_bytes) {
            return Err(format!(
                "limits: upload_chunk_bytes must be {} to {}",
                CHUNK_BYTES_RANGE.start(),
                CHUNK_BYTES_RANGE.end()
            ));
        }
        raw.delivery.check()?;
        let update_key = raw
            .updates
            .public_key
            .as_deref()
            .map(UpdateKey::parse)
            .transpose()
            .map_err(|e| format!("updates: public_key is {e}; paste the owner's .pub file (or its key line)"))?;
        let github_sync = match raw.updates.github_repo.as_deref() {
            Some(repo) => {
                let repo: GithubRepo = repo.parse().map_err(|e| format!("updates: github_repo {e}"))?;
                let minutes = raw.updates.sync_minutes.unwrap_or(DEFAULT_SYNC_MINUTES);
                if !SYNC_MINUTES_RANGE.contains(&minutes) {
                    return Err(format!(
                        "updates: sync_minutes must be {} to {}",
                        SYNC_MINUTES_RANGE.start(),
                        SYNC_MINUTES_RANGE.end()
                    ));
                }
                Some(GithubSync {
                    repo,
                    every: Duration::from_secs(minutes * 60),
                })
            }
            None if raw.updates.sync_minutes.is_some() => {
                return Err("updates: sync_minutes needs github_repo, the repository to sync from".to_owned());
            }
            None => None,
        };
        let explicit = match &raw.permissions {
            Some(p) => send_lists(&p.send)?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            bind,
            public_bind,
            allow_from,
            trusted_proxies,
            shutdown_grace: Duration::from_secs(raw.shutdown_grace_secs),
            data_dir: raw.data_dir,
            agents,
            send_rules: SendRules::new(any_role || raw.permissions.is_some(), explicit),
            limits: raw.limits,
            quota: raw.quota,
            delivery: raw.delivery,
            updates: Updates {
                signed_only: raw.updates.signed_only,
            },
            update_key,
            github_sync,
        })
    }
}

/// `[permissions] send`, with every name checked. Names that are no agent of the
/// file are kept: they may be agents added through the admin API.
fn send_lists(raw: &BTreeMap<String, Vec<String>>) -> Result<BTreeMap<AgentName, Vec<AgentName>>, String> {
    raw.iter()
        .map(|(from, to)| {
            let from: AgentName = from.parse().map_err(|e| format!("permissions.send: {e}"))?;
            let to = to
                .iter()
                .map(|n| n.parse().map_err(|e| format!("permissions.send.{from}: {e}")))
                .collect::<Result<Vec<AgentName>, String>>()?;
            Ok((from, to))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const T2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn cfg(agents: &str) -> Result<Config, String> {
        Config::parse(&format!("data_dir = \"/tmp/x\"\n{agents}"))
    }

    #[test]
    fn defaults_to_loopback() {
        let c = cfg(&format!(
            "[agents.linux]\ntoken = \"{T1}\"\n[agents.windows]\ntoken = \"{T2}\"\n"
        ));
        assert_eq!(c.map(|c| c.bind.to_string()), Ok("127.0.0.1:7878".to_owned()));
    }

    #[test]
    fn public_binds_need_the_owner_s_word() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        let at = |bind: &str, extra: &str| {
            Config::parse(&format!("bind = \"{bind}\"\n{extra}data_dir = \"/tmp/x\"\n{agents}"))
        };
        assert!(at("192.168.1.20:7878", "").is_ok_and(|c| !c.public_bind));
        assert!(at("[fe80::1]:7878", "").is_ok());
        let err = at("0.0.0.0:7878", "").err().unwrap_or_default();
        assert!(err.contains("allow_public_bind"), "{err}");
        assert!(at("203.0.113.5:7878", "").is_err());
        assert!(at("0.0.0.0:7878", "allow_public_bind = true\n").is_ok_and(|c| c.public_bind));
    }

    #[test]
    fn allow_from_defaults_to_lan_and_loopback() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        let c = cfg(&agents).expect("config");
        let allowed = |ip: &str| {
            let ip = ip.parse().unwrap_or_else(|e| panic!("{e}"));
            c.allow_from.iter().any(|b| b.contains(ip))
        };
        assert!(allowed("127.0.0.1") && allowed("192.168.4.4") && allowed("10.9.9.9") && allowed("::1"));
        assert!(allowed("fe80::abcd"));
        assert!(!allowed("8.8.8.8") && !allowed("2001:db8::1"));
        let only = Config::parse(&format!(
            "allow_from = [\"10.0.0.0/8\"]\ndata_dir = \"/tmp/x\"\n{agents}"
        ))
        .expect("config");
        assert_eq!(only.allow_from.len(), 1);
        assert!(
            Config::parse(&format!(
                "allow_from = [\"10.0.0.0/40\"]\ndata_dir = \"/tmp/x\"\n{agents}"
            ))
            .is_err()
        );
    }

    #[test]
    fn trusted_proxies_default_to_none() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        assert!(cfg(&agents).expect("config").trusted_proxies.is_empty());
        let with = |list: &str| Config::parse(&format!("trusted_proxies = {list}\ndata_dir = \"/tmp/x\"\n{agents}"));
        let c = with("[\"172.18.0.0/16\", \"fd00::1\"]").expect("config");
        assert_eq!(c.trusted_proxies.len(), 2);
        assert!(with("[\"172.18.0.0/40\"]").is_err());
        let err = with("[\"0.0.0.0/0\"]").err().unwrap_or_default();
        assert!(err.contains("trusted_proxies"), "{err}");
        assert!(with("[\"::/0\"]").is_err());
    }

    #[test]
    fn shutdown_grace_defaults_to_ten_seconds() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        assert_eq!(cfg(&agents).expect("config").shutdown_grace, Duration::from_secs(10));
        let with = |secs: &str| {
            Config::parse(&format!(
                "shutdown_grace_secs = {secs}\ndata_dir = \"/tmp/x\"\n{agents}"
            ))
        };
        assert_eq!(with("0").expect("config").shutdown_grace, Duration::ZERO);
        assert_eq!(with("60").expect("config").shutdown_grace, Duration::from_secs(60));
        assert!(with("61").is_err());
        assert!(with("-1").is_err());
    }

    #[test]
    fn the_example_config_parses_once_tokens_are_filled_in() {
        let example = include_str!("../../../config.example.toml")
            .replace("CHANGE-ME-linux-token", T1)
            .replace("CHANGE-ME-windows-token", T2);
        let c = Config::parse(&example).expect("config.example.toml");
        assert!(c.send_rules.enforced());
        assert!(!c.public_bind);
        assert!(
            Config::parse(include_str!("../../../config.example.toml")).is_err(),
            "placeholders refused"
        );
    }

    #[test]
    fn the_config_written_by_the_deploy_scripts_parses() {
        // The shape of deploy/docker/setup.sh and scripts/lan/server-docker.sh: a file main with admin, two workers.
        let c = Config::parse(&format!(
            "bind = \"0.0.0.0:7878\"\nallow_public_bind = true\nallow_from = [\"0.0.0.0/0\", \"::/0\"]\n\
             data_dir = \"/data\"\n\n\
             [agents.linux]\ntoken = \"{T1}\"\nrole = \"main\"\nadmin = true\n\n\
             [agents.ops]\ntoken = \"{T2}\"\nrole = \"worker\"\n\n\
             [agents.spare]\ntoken = \"{T3}\"\nrole = \"worker\"\n"
        ))
        .expect("config");
        let linux = c.agents.iter().find(|a| a.name.to_string() == "linux").expect("linux");
        assert!(linux.admin);
        assert_eq!(linux.role, Role::Main);
        assert_eq!(c.agents.len(), 3);
    }

    #[test]
    fn admin_is_opt_in() {
        let c = cfg(&format!(
            "[agents.linux]\ntoken = \"{T1}\"\nadmin = true\n[agents.windows]\ntoken = \"{T2}\"\n"
        ));
        let admins = c.map(|c| {
            c.agents
                .iter()
                .map(|a| (a.name.to_string(), a.admin))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            admins,
            Ok(vec![("linux".to_owned(), true), ("windows".to_owned(), false)])
        );
    }

    const T3: &str = "cccccccccccccccccccccccccccc";

    fn names(n: &[&str]) -> Vec<AgentName> {
        n.iter()
            .map(|n| n.parse().unwrap_or_else(|e: String| panic!("{e}")))
            .collect()
    }

    #[test]
    fn at_most_one_main() {
        let two = cfg(&format!(
            "[agents.a]\ntoken = \"{T1}\"\nrole = \"main\"\n[agents.b]\ntoken = \"{T2}\"\nrole = \"main\"\n"
        ));
        assert!(two.err().is_some_and(|e| e.contains("only one agent may be main")));
        let bad = cfg(&format!(
            "[agents.a]\ntoken = \"{T1}\"\nrole = \"boss\"\n[agents.b]\ntoken = \"{T2}\"\n"
        ));
        assert!(bad.is_err());
    }

    #[test]
    fn roles_turn_on_the_default_permissions() {
        let c = cfg(&format!(
            "[agents.boss]\ntoken = \"{T1}\"\nrole = \"main\"\n[agents.w1]\ntoken = \"{T2}\"\n\
             [agents.w2]\ntoken = \"{T3}\"\n"
        ))
        .expect("config");
        let [boss, w1, w2] = <[AgentName; 3]>::try_from(names(&["boss", "w1", "w2"])).expect("names");
        let role = |n: &AgentName| c.agents.iter().find(|a| &a.name == n).map(|a| a.role);
        assert_eq!(role(&w1), Some(Role::Worker), "worker is the default");
        assert!(c.send_rules.enforced());
        assert!(c.send_rules.roles_allow(&boss, Role::Main, &w1, Role::Worker));
        assert!(c.send_rules.roles_allow(&w1, Role::Worker, &boss, Role::Main));
        assert!(!c.send_rules.roles_allow(&w1, Role::Worker, &w2, Role::Worker));
    }

    #[test]
    fn no_roles_keeps_everyone_reaching_everyone() {
        let c = cfg(&format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n")).expect("config");
        assert!(!c.send_rules.enforced());
        let [a, b] = <[AgentName; 2]>::try_from(names(&["a", "b"])).expect("names");
        assert!(c.send_rules.roles_allow(&a, Role::Worker, &b, Role::Worker));
    }

    #[test]
    fn explicit_permissions() {
        let c = cfg(&format!(
            "[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n\
             [permissions]\nsend = {{ a = [\"b\"] }}\n"
        ))
        .expect("config");
        assert!(c.send_rules.enforced(), "a [permissions] section turns the rules on");
        let [a, b] = <[AgentName; 2]>::try_from(names(&["a", "b"])).expect("names");
        assert!(c.send_rules.roles_allow(&a, Role::Worker, &b, Role::Worker));
        assert!(!c.send_rules.roles_allow(&b, Role::Worker, &a, Role::Worker));
        let bad = cfg(&format!(
            "[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n\
             [permissions]\nsend = {{ a = [\"B!\"] }}\n"
        ));
        assert!(bad.is_err());
    }

    #[test]
    fn limits_default_and_override() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        let c = cfg(&agents).expect("config");
        assert_eq!((c.limits.open_tasks_per_pair, c.limits.jobs_per_minute), (20, 60));
        let c = cfg(&format!("{agents}[limits]\njobs_per_minute = 5\n")).expect("config");
        assert_eq!((c.limits.open_tasks_per_pair, c.limits.jobs_per_minute), (20, 5));
        assert_eq!(c.limits.open_jobs_per_sender, 200);
        let c = cfg(&format!("{agents}[limits]\nopen_jobs_per_sender = 0\n")).expect("0 turns it off");
        assert_eq!(c.limits.open_jobs_per_sender, 0);
        assert!(cfg(&format!("{agents}[limits]\njobs_per_minute = 0\n")).is_err());
        assert!(cfg(&format!("{agents}[limits]\nbody_bytes = 9\n")).is_err());
    }

    #[test]
    fn upload_limits_and_quota() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        let c = cfg(&agents).expect("config");
        assert_eq!(
            (
                c.limits.max_file_bytes,
                c.limits.max_job_bytes,
                c.limits.upload_chunk_bytes
            ),
            (2 * GIB, 4 * GIB, 8 * MIB)
        );
        assert_eq!((c.quota.per_agent_bytes, c.quota.disk_free_min_bytes), (8 * GIB, GIB));
        let c = cfg(&format!(
            "{agents}[limits]\nmax_file_bytes = 4096\nupload_chunk_bytes = 1024\n[quota]\nper_agent_bytes = 10\n\
             disk_free_min_bytes = 0\n"
        ))
        .expect("config");
        assert_eq!((c.limits.max_file_bytes, c.limits.upload_chunk_bytes), (4096, 1024));
        assert_eq!((c.quota.per_agent_bytes, c.quota.disk_free_min_bytes), (10, 0));
        assert!(cfg(&format!("{agents}[limits]\nmax_file_bytes = {}\n", 16 * GIB + 1)).is_err());
        assert!(cfg(&format!("{agents}[limits]\nmax_file_bytes = 0\n")).is_err());
        assert!(cfg(&format!("{agents}[limits]\nupload_chunk_bytes = 10\n")).is_err());
        assert!(cfg(&format!("{agents}[quota]\nper_agent = 10\n")).is_err());
    }

    #[test]
    fn updates_signed_only() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        assert!(!cfg(&agents).expect("config").updates.signed_only, "off by default");
        let c = cfg(&format!("{agents}[updates]\nsigned_only = true\n")).expect("config");
        assert!(c.updates.signed_only);
        assert!(cfg(&format!("{agents}[updates]\nsigned = true\n")).is_err());
    }

    #[test]
    fn updates_public_key_is_optional_and_checked_at_load() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        assert!(cfg(&agents).expect("config").update_key.is_none(), "none by default");
        let pub_file = include_str!("../../../testdata/minisign/test.pub");
        let line = pub_file.lines().nth(1).expect("key line");
        for written in [format!("\"{line}\""), format!("\"\"\"\n{pub_file}\"\"\"")] {
            let c = cfg(&format!("{agents}[updates]\npublic_key = {written}\n")).expect("config");
            let key = c.update_key.expect("key");
            assert_eq!((key.id(), key.line()), ("95546C2D8A39262F", line));
        }
        let bad = cfg(&format!("{agents}[updates]\npublic_key = \"RWQ-not-a-key\"\n"));
        assert!(bad.is_err_and(|e| e.contains("public_key") && e.contains("not a minisign public key")));
    }

    #[test]
    fn updates_github_sync_is_optional_and_checked() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        assert_eq!(cfg(&agents).expect("config").github_sync, None, "off by default");
        let with = |keys: &str| cfg(&format!("{agents}[updates]\n{keys}"));
        let sync = with("github_repo = \"yerasuu/crewwire\"\n")
            .expect("config")
            .github_sync
            .expect("sync");
        assert_eq!(
            (sync.repo.as_str(), sync.every),
            ("yerasuu/crewwire", Duration::from_secs(600))
        );
        let sync = with("github_repo = \"a-b/c_d.e\"\nsync_minutes = 5\n")
            .expect("config")
            .github_sync
            .expect("sync");
        assert_eq!(sync.every, Duration::from_secs(300));
        for bad in [
            "github_repo = \"crewwire\"\n",
            "github_repo = \"a/b/c\"\n",
            "github_repo = \"../x\"\n",
            "github_repo = \"a/..\"\n",
            "github_repo = \"a/b?x=1\"\n",
            "github_repo = \"a /b\"\n",
            "github_repo = \"/b\"\n",
            "github_repo = \"a/b\"\nsync_minutes = 4\n",
            "github_repo = \"a/b\"\nsync_minutes = 1441\n",
            "sync_minutes = 10\n",
        ] {
            assert!(with(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn delivery_deadlines_default_and_are_checked() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        let d = cfg(&agents).expect("config").delivery;
        assert_eq!(
            (d.deliver_secs, d.handoff_secs, d.read_secs, d.result_secs),
            (120, 300, 900, 86_400)
        );
        let d = cfg(&format!("{agents}[delivery]\nread_secs = 60\n"))
            .expect("config")
            .delivery;
        assert_eq!((d.read_secs, d.result_secs), (60, 86_400));
        assert!(cfg(&format!("{agents}[delivery]\nread_secs = 0\n")).is_err());
        assert!(
            cfg(&format!(
                "{agents}[delivery]\nresult_secs = {}\n",
                MAX_DEADLINE_SECS + 1
            ))
            .is_err()
        );
        assert!(
            cfg(&format!("{agents}[delivery]\nack_secs = 5\n")).is_err(),
            "unknown keys are refused"
        );
    }

    #[test]
    fn retire_secs_defaults_to_14_days_and_zero_turns_it_off() {
        let agents = format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n");
        assert_eq!(cfg(&agents).expect("config").delivery.retire_secs, 1_209_600);
        let off = cfg(&format!("{agents}[delivery]\nretire_secs = 0\n")).expect("config");
        assert_eq!(off.delivery.retire_secs, 0);
        let too_long = format!("{agents}[delivery]\nretire_secs = {}\n", MAX_RETIRE_SECS + 1);
        assert!(cfg(&too_long).is_err());
    }

    #[test]
    fn refuses_bad_tokens() {
        let placeholder = "CHANGE-ME-xxxxxxxxxxxxxxxxxxxxxxx";
        assert!(
            cfg(&format!(
                "[agents.a]\ntoken = \"{placeholder}\"\n[agents.b]\ntoken = \"{T2}\"\n"
            ))
            .is_err()
        );
        assert!(cfg(&format!("[agents.a]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T1}\"\n")).is_err());
        assert!(
            cfg(&format!(
                "[agents.a]\ntoken = \"short\"\n[agents.b]\ntoken = \"{T2}\"\n"
            ))
            .is_err()
        );
        assert!(cfg(&format!("[agents.A]\ntoken = \"{T1}\"\n[agents.b]\ntoken = \"{T2}\"\n")).is_err());
    }
}
