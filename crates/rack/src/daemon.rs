//! `rack daemon`: makes sure every job sent to this agent reaches this machine and stays there,
//! with no agent involved. It sleeps in the server's `GET /deliveries/wait`, writes each job to a
//! local spool (temp file, fsync, rename, fsync of the directory) and only then confirms it with
//! `POST /jobs/{id}/delivered`, so a crash at any point either leaves the job listed on the server
//! or stored here. It hands nothing to an agent yet (decision #92, phase 2a): in mode `off` it
//! reports the job `held`, otherwise it only stores and confirms.
//!
//! It runs at user level only: everything lives under the user's config directory, and it refuses
//! to start as root. Job bodies in the spool are another agent's data: never run, never printed;
//! the stderr lines name job ids only.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};

use rack::client::{Client, RackError, Result, job_id, local};
use rack::policy::{journal, mode};

use crate::watch::{Backoff, Outage, is_retryable};

/// What the server waits at most per call (`limits.wait_max_secs`).
const WAIT_SECS: u64 = 55;
/// A spooled job is kept until the server says it is closed, or this long.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);
/// How often the spool is pruned; each pass asks the server about `PRUNE_CHECKS` jobs at most.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);
const PRUNE_CHECKS: usize = 50;
/// A temp file older than this was left by a crash between write and rename.
const STALE_TMP: Duration = Duration::from_secs(3600);
/// What `GET /whoami` must list for the routes the daemon uses.
const FEATURES: [&str; 2] = ["receipts", "deliveries"];
/// Test-only fault injection: `before-write` or `after-write` makes the daemon exit at once with
/// `FAULT_EXIT` at that point of storing a job, as a crash would. Any other value is ignored.
const FAULT_VAR: &str = "RACK_TEST_DAEMON_FAULT";
const FAULT_EXIT: i32 = 86;

/// Whether to stop after one round (store and confirm what one wait brought) or run until killed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Once,
    Forever,
}

pub struct Daemon<'a> {
    /// Labelled `daemon`, so the server keeps these requests apart from the agent's.
    pub client: &'a Client,
    /// Where the lock, and the worker's `mode.json`, live.
    pub config_dir: &'a Path,
    /// Each server gets `<spool_root>/<server_id>/`.
    pub spool_root: &'a Path,
    pub mode: Mode,
    /// `--timeout SECS`: stop quietly (exit 0) after this long.
    pub deadline: Option<Instant>,
}

/// One answer of `GET /deliveries/wait`. Jobs stay raw JSON so the spool keeps every field the
/// server sent, including ones this version does not know.
#[derive(Deserialize)]
struct Batch {
    jobs: Vec<Value>,
    #[serde(default)]
    server_id: Option<String>,
}

#[derive(Deserialize)]
struct WhoAmI {
    #[serde(default)]
    server_id: Option<String>,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    BeforeWrite,
    AfterWrite,
}

fn fault() -> Option<Fault> {
    match std::env::var(FAULT_VAR).ok().as_deref() {
        Some("before-write") => Some(Fault::BeforeWrite),
        Some("after-write") => Some(Fault::AfterWrite),
        _ => None,
    }
}

fn crash_at(point: Fault, injected: Option<Fault>) {
    if injected == Some(point) {
        eprintln!("rack: daemon: {FAULT_VAR} stops the process here");
        std::process::exit(FAULT_EXIT);
    }
}

impl Daemon<'_> {
    pub fn run(&self) -> Result<()> {
        refuse_root(effective_uid())?;
        // Held until the process ends; the OS releases it even on a kill.
        let _lock = lock(self.config_dir)?;
        let mut backoff = Backoff::new();
        let mut outage = Outage::default();
        // A machine often boots before its network or the server: wait for it instead of exiting.
        let server_id = loop {
            match self.server_id() {
                Ok(id) => break id,
                Err(e) if is_retryable(&e) => {
                    if !self.pause(&e, &mut backoff, &mut outage) {
                        return Ok(());
                    }
                }
                Err(e) => return Err(e),
            }
        };
        let mut spool = Spool::open(self.spool_root, &server_id)?;
        eprintln!("rack: daemon: receiving jobs into {}", spool.dir.display());
        let injected = fault();
        let mut pruner = Pruner::default();
        loop {
            pruner.maybe_pass(self.client, &spool);
            let Some(timeout) = self.wait_secs() else {
                return Ok(());
            };
            let round = self
                .client
                .get::<Batch>(&format!("/deliveries/wait?timeout={timeout}"))
                .and_then(|batch| self.store_all(&mut spool, &batch, injected));
            match round {
                Ok(()) => {
                    backoff = Backoff::new();
                    outage = Outage::default();
                }
                Err(e) if is_retryable(&e) => {
                    self.pause(&e, &mut backoff, &mut outage);
                    continue;
                }
                // A bad token (401) or a refusal (403) will not heal by waiting: the service manager sees the exit.
                Err(e) => return Err(e),
            }
            if self.mode == Mode::Once {
                return Ok(());
            }
        }
    }

    /// Reports `e` when the trouble starts and every 5 minutes, then sleeps the next backoff
    /// delay, cut at the deadline. `false` once the deadline has passed.
    fn pause(&self, e: &RackError, backoff: &mut Backoff, outage: &mut Outage) -> bool {
        if outage.should_report(Instant::now()) {
            eprintln!("rack: daemon: {e}; retrying");
        }
        let delay = backoff.next_delay();
        std::thread::sleep(
            self.deadline
                .map_or(delay, |d| delay.min(d.saturating_duration_since(Instant::now()))),
        );
        self.deadline.is_none_or(|d| Instant::now() < d)
    }

    /// The server's id, after checking it has every route the daemon needs.
    fn server_id(&self) -> Result<String> {
        let me: WhoAmI = self.client.get("/whoami")?;
        let missing: Vec<&str> = FEATURES
            .into_iter()
            .filter(|f| !me.features.iter().any(|g| g == f))
            .collect();
        if !missing.is_empty() {
            return Err(RackError::Local(format!(
                "the server at {} (racking-server {}) lacks {} (GET /whoami `features`), so rack daemon cannot \
                 run; it needs racking-server {} or newer",
                self.client.base(),
                me.version.as_deref().unwrap_or("of unknown version"),
                missing.join(" and "),
                env!("CARGO_PKG_VERSION")
            )));
        }
        me.server_id
            .ok_or_else(|| RackError::Local(format!("the server at {} sent no server_id", self.client.base())))
    }

    /// Stores, then confirms, every job of one answer; in mode `off` also reports it held.
    fn store_all(&self, spool: &mut Spool, batch: &Batch, injected: Option<Fault>) -> Result<()> {
        if let Some(id) = batch.server_id.as_deref()
            && id != spool.server_id
        {
            self.switch(spool, id)?;
        }
        if batch.jobs.is_empty() {
            return Ok(());
        }
        let held = mode_is_off(self.config_dir);
        for job in &batch.jobs {
            let id = job["id"]
                .as_str()
                .and_then(|i| job_id(i).ok())
                .ok_or_else(|| RackError::Local("the server sent a job without a valid id".to_owned()))?;
            crash_at(Fault::BeforeWrite, injected);
            let new = spool.store(id, job)?;
            if new {
                crash_at(Fault::AfterWrite, injected);
            }
            if !self.confirm(spool, id)? {
                continue;
            }
            if held {
                self.report_held(id)?;
            }
            let how = match (new, held) {
                (true, false) => "stored and confirmed",
                (false, false) => "already in the spool, confirmed",
                (true, true) => "stored and confirmed, held: mode off",
                (false, true) => "already in the spool, confirmed, held: mode off",
            };
            eprintln!("rack: daemon: {id} {how}");
        }
        Ok(())
    }

    /// `POST /jobs/{id}/delivered`. `false` when the job is gone (cancelled meanwhile) or the
    /// server turned out to be another one: the next round lists what is still to deliver.
    fn confirm(&self, spool: &mut Spool, id: &str) -> Result<bool> {
        let body = json!({"server_id": spool.server_id});
        match self.client.post::<Value>(&format!("/jobs/{id}/delivered"), Some(&body)) {
            Ok(_) => Ok(true),
            Err(RackError::Api { status: 404, .. }) => {
                eprintln!("rack: daemon: {id} is gone from the server (cancelled); the spool keeps it until pruned");
                Ok(false)
            }
            Err(RackError::Api { status: 409, code, .. }) if code == "conflict" => {
                let now = self.server_id()?;
                if now == spool.server_id {
                    return Err(RackError::Local(format!(
                        "the server refuses server_id {} for {id} but GET /whoami names the same one",
                        spool.server_id
                    )));
                }
                self.switch(spool, &now)?;
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// A new database behind the same URL reuses job ids, so its jobs go to a spool of their own;
    /// the old one is left exactly as it is.
    fn switch(&self, spool: &mut Spool, server_id: &str) -> Result<()> {
        let next = Spool::open(self.spool_root, server_id)?;
        eprintln!(
            "rack: daemon: the server is now {server_id} (was {}); new spool {}, the old one is kept",
            spool.server_id,
            next.dir.display()
        );
        *spool = next;
        Ok(())
    }

    /// In mode `off` the job stays on this machine: the sender sees why through the receipt.
    fn report_held(&self, id: &str) -> Result<()> {
        let body = json!({"via": "held", "attempt": 1, "outcome": "ok", "error": "mode_off"});
        self.client
            .post::<Value>(&format!("/jobs/{id}/handoff"), Some(&body))
            .map(|_| ())
    }

    /// Seconds for the next server wait, or `None` once the deadline has passed.
    fn wait_secs(&self) -> Option<u64> {
        match self.deadline {
            None => Some(WAIT_SECS),
            Some(d) => {
                // Rounded up, so a last fraction of a second still makes one round.
                let left = d.checked_duration_since(Instant::now()).filter(|l| !l.is_zero())?;
                Some(left.as_secs() + u64::from(left.subsec_nanos() > 0)).map(|s| s.min(WAIT_SECS))
            }
        }
    }
}

/// Whether the worker's mode in `config_dir` is `off`.
fn mode_is_off(config_dir: &Path) -> bool {
    mode::read(&mode::mode_path(config_dir), journal::now()).mode == mode::Mode::Off
}

/// The daemon must run as the user whose jobs it keeps, never as root: a root daemon would write
/// root-owned files into the user's directories and hold the agent's token with every right.
fn refuse_root(uid: Option<u32>) -> Result<()> {
    if uid == Some(0) {
        return Err(RackError::Local(
            "rack daemon refuses to run as root: run it as the user whose agent it serves (a systemd user unit, \
             see `rack guide daemon`)"
                .to_owned(),
        ));
    }
    Ok(())
}

/// The process's effective uid: the owner of `/proc/self` on Linux, else of a fresh temp file.
/// `None` where there is no uid (Windows), or when neither can be read.
#[cfg(unix)]
fn effective_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = fs::metadata("/proc/self") {
        return Some(meta.uid());
    }
    let probe = std::env::temp_dir().join(format!("rack-daemon-uid-{}", std::process::id()));
    let uid = File::create(&probe).and_then(|f| f.metadata()).map(|m| m.uid()).ok();
    let _ = fs::remove_file(&probe);
    uid
}

#[cfg(not(unix))]
fn effective_uid() -> Option<u32> {
    None
}

/// One daemon per config directory: two would confirm the same jobs into one spool.
fn lock(config_dir: &Path) -> Result<File> {
    create_private_dir(config_dir)?;
    let path = config_dir.join("daemon.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| local(&format!("open {}", path.display()), e))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(RackError::Local(format!(
            "another rack daemon already runs for {} (it holds {}); stop it first",
            config_dir.display(),
            path.display()
        ))),
        Err(TryLockError::Error(e)) => Err(local(&format!("lock {}", path.display()), e)),
    }
}

/// Creates `dir` and its missing parents, readable by the owner only where the OS has modes.
fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(dir)
        .map_err(|e| local(&format!("create {}", dir.display()), e))
}

/// The jobs of one server on this machine: `<root>/<server_id>/<job id>.json`, one file per job,
/// written once and never changed.
struct Spool {
    dir: PathBuf,
    server_id: String,
}

impl Spool {
    fn open(root: &Path, server_id: &str) -> Result<Self> {
        // It names a directory, and comes from the network.
        let valid = (1..=64).contains(&server_id.len()) && server_id.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid {
            return Err(RackError::Local(format!(
                "the server's server_id `{}` is not 1 to 64 hex digits",
                server_id.chars().take(64).collect::<String>()
            )));
        }
        let dir = root.join(server_id);
        create_private_dir(&dir)?;
        Ok(Self {
            dir,
            server_id: server_id.to_owned(),
        })
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Writes the job durably unless it is there already; `true` when this call wrote it. The
    /// rename is atomic, so a file in the spool is always whole.
    fn store(&self, id: &str, job: &Value) -> Result<bool> {
        let path = self.path(id);
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(local(&format!("read {}", path.display()), e)),
        }
        let spooled_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let record = json!({"server_id": self.server_id, "spooled_at": spooled_at, "job": job});
        let bytes = serde_json::to_vec(&record).map_err(|e| local("encode a spooled job", e))?;
        let tmp = self.dir.join(format!(".{id}.json.tmp-{}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let written = options
            .open(&tmp)
            .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()))
            .and_then(|()| fs::rename(&tmp, &path))
            .and_then(|()| sync_dir(&self.dir));
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(local(&format!("store {}", path.display()), e));
        }
        Ok(true)
    }
}

/// Makes a rename in `dir` durable. Windows cannot open a directory as a file; NTFS journals the
/// rename itself.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Removes spooled jobs the server closed, or older than `RETENTION`, in bounded passes.
#[derive(Default)]
struct Pruner {
    last: Option<Instant>,
    /// The last file a pass asked the server about; the next pass goes on after it.
    after: Option<String>,
}

impl Pruner {
    fn maybe_pass(&mut self, client: &Client, spool: &Spool) {
        if self.last.is_some_and(|t| t.elapsed() < PRUNE_EVERY) {
            return;
        }
        self.last = Some(Instant::now());
        match self.pass(client, spool) {
            Ok(0) => {}
            Ok(n) => eprintln!("rack: daemon: pruned {n} job(s) from the spool"),
            Err(e) => eprintln!("rack: daemon: pruning the spool: {e}; trying again later"),
        }
    }

    /// One pass: every job past `RETENTION` (local, no request), stale temp files, and at most
    /// `PRUNE_CHECKS` jobs asked about with `GET /jobs/{id}?peek=1`, which reads nothing.
    fn pass(&mut self, client: &Client, spool: &Spool) -> Result<usize> {
        let entries = fs::read_dir(&spool.dir).map_err(|e| local(&format!("read {}", spool.dir.display()), e))?;
        let now = SystemTime::now();
        let age = |meta: &fs::Metadata| meta.modified().ok().and_then(|m| now.duration_since(m).ok());
        let mut removed = 0;
        let mut ids = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            if name.starts_with('.') && name.contains(".tmp-") {
                if age(&meta).is_some_and(|a| a > STALE_TMP) && fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
                continue;
            }
            let Some(id) = name.strip_suffix(".json").filter(|i| job_id(i).is_ok()) else {
                continue;
            };
            if age(&meta).is_some_and(|a| a > RETENTION) {
                if fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
                continue;
            }
            ids.push(id.to_owned());
        }
        ids.sort();
        let start = self
            .after
            .as_ref()
            .map_or(0, |after| ids.partition_point(|i| i <= after));
        let batch = &ids[start..ids.len().min(start + PRUNE_CHECKS)];
        self.after = if start + batch.len() >= ids.len() {
            None
        } else {
            batch.last().cloned()
        };
        for id in batch {
            let gone = match client.get::<Value>(&format!("/jobs/{id}?peek=1")) {
                Ok(job) => closed(&job),
                Err(RackError::Api { status: 404, .. }) => true,
                Err(e) if is_retryable(&e) => return Err(e),
                Err(_) => false,
            };
            if gone && fs::remove_file(spool.path(id)).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Whether the server considers the job closed, the same rule as its own purge: finished, closed
/// with `POST /jobs/{id}/close`, or a notice, message or report read that expects no reply.
fn closed(job: &Value) -> bool {
    let state = job["state"].as_str().unwrap_or_default();
    let kind = job["kind"].as_str().unwrap_or_default();
    matches!(state, "done" | "failed" | "rejected" | "answered")
        || job["delivery"]["dead_at"].is_string()
        || (matches!(kind, "notice" | "message" | "report") && state == "received" && job["expects_reply"] != true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_is_refused() {
        let err = refuse_root(Some(0)).expect_err("root");
        assert!(err.to_string().contains("refuses to run as root"), "{err}");
        refuse_root(Some(1000)).expect("a user");
        refuse_root(None).expect("no uid (Windows)");
        assert_ne!(effective_uid(), Some(0), "the tests themselves never run as root");
    }

    #[test]
    fn closed_follows_the_server_s_purge_rule() {
        let job = |text: &str| serde_json::from_str::<Value>(text).expect("json");
        assert!(closed(&job(r#"{"kind":"task","state":"done"}"#)));
        assert!(closed(&job(
            r#"{"kind":"task","state":"accepted","delivery":{"dead_at":"T"}}"#
        )));
        assert!(closed(&job(
            r#"{"kind":"message","state":"received","expects_reply":false}"#
        )));
        assert!(!closed(&job(
            r#"{"kind":"message","state":"received","expects_reply":true}"#
        )));
        assert!(!closed(&job(
            r#"{"kind":"task","state":"received","delivery":{"dead_at":null}}"#
        )));
        assert!(!closed(&job(r#"{"kind":"notice","state":"sent"}"#)));
    }

    #[test]
    fn the_spool_writes_once_and_refuses_odd_server_ids() {
        let root = std::env::temp_dir().join(format!("rack-spool-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for bad in ["", "../x", "ABCDEFG", &"a".repeat(65)] {
            assert!(Spool::open(&root, bad).is_err(), "{bad}");
        }
        let spool = Spool::open(&root, "00ff").expect("spool");
        assert!(spool.store("j1", &json!({"id": "j1", "body": "first"})).expect("store"));
        assert!(
            !spool
                .store("j1", &json!({"id": "j1", "body": "second"}))
                .expect("again")
        );
        let kept: Value = serde_json::from_slice(&fs::read(spool.path("j1")).expect("read")).expect("json");
        assert_eq!(kept["job"]["body"], "first", "never overwritten");
        assert_eq!(kept["server_id"], "00ff");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&spool.path("j1")), 0o600);
            assert_eq!(mode(&spool.dir), 0o700);
        }
        assert_eq!(fs::read_dir(&spool.dir).expect("dir").count(), 1, "no temp file left");
        let _ = fs::remove_dir_all(&root);
    }
}
