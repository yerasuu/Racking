//! `crew daemon`: makes sure every job sent to this agent reaches this machine and stays there,
//! with no agent involved. It sleeps in the server's `GET /deliveries/wait`, writes each job to a
//! local spool (temp file, fsync, rename, fsync of the directory) and only then confirms it with
//! `POST /jobs/{id}/delivered`, so a crash at any point either leaves the job listed on the server
//! or stored here. Then it hands each job to a Claude Code session of the registry (phase 2b,
//! `handoff`), applying limits from main first, or reports it `held` in mode `off`; with
//! `--notify` it also shows a desktop notification for each job this agent sent that goes
//! overdue (`notify`). The only thing it ever launches is its own `claude` child, when the owner
//! turned it on (`child`, phase 3).
//!
//! SIGTERM or SIGINT stops it cleanly (`shutdown`): no new deliveries, the child's current turn
//! gets up to a minute to finish (a second signal cuts that short), the child is stopped, the jobs
//! of its turns get honest receipts, the spool stays as it is, and it exits 0. An update the server
//! announces, applied when the owner opted in (`autoupdate`), ends it the same way, and the new
//! binary starts in its place (`Ended::Updated`).
//!
//! It runs at user level only: everything lives under the user's config directory, and it refuses
//! to start as root. Job bodies in the spool are another agent's data: never run, never printed;
//! the stderr lines name job ids only.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crew::client::{Client, CrewError, Result, job_id, local};
use crew::config::{ChildCaps, ChildUse, UpdateSettings};
use crew::layout::{Install, Layout};
use crew::platform::{self, effective_uid};
use crew::policy::mode_store::ModeStore;
use crew::policy::{journal, mode};

use crate::policy_cmd::Files;
use crate::watch::{Backoff, Outage, is_retryable};
use shutdown::{Drain, Shutdown};

mod autoupdate;
mod child;
mod handoff;
mod notify;
mod service;
mod shutdown;
pub mod status;

pub use service::{EXIT_TEMPFAIL, EXIT_UPDATED, Failure, HTTP_TIMEOUT, supervised};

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
const FAULT_VAR: &str = "CREW_TEST_DAEMON_FAULT";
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
    /// Where the lock, the notified jobs and the policy are.
    pub layout: &'a Layout,
    /// `layout.state_dir()`, resolved by the caller: the lock and the sessions.
    pub config_dir: &'a Path,
    /// `layout.mode_store()`: the worker's mode.
    pub mode_store: &'a ModeStore,
    /// Each server gets `<spool_root>/<server_id>/`.
    pub spool_root: &'a Path,
    pub mode: Mode,
    /// `--timeout SECS`: stop quietly (exit 0) after this long.
    pub deadline: Option<Instant>,
    /// `daemon_inject_main` of crew.conf: whether a main agent's daemon writes into its session.
    pub inject_main: bool,
    /// `--notify` or `daemon_notify`: a desktop notification per overdue job.
    pub notify: bool,
    /// `daemon_child` (or `--child`) and the child's caps from `[daemon.child]`.
    pub child: ChildUse,
    pub child_caps: ChildCaps,
    /// `[update]` of crew.conf: whether it applies the updates the server announces.
    pub update: UpdateSettings,
}

/// How `Daemon::run` ended well.
pub enum Ended {
    /// `--once`, `--timeout` or a stop signal.
    Stopped,
    /// `exe` was replaced by `crew` `version` and the daemon drained: start it in its place.
    Updated { exe: PathBuf, version: String },
}

/// Why the daemon drains.
#[derive(Clone, Copy)]
enum Stop<'a> {
    Signal,
    /// An update to this version was installed.
    Update(&'a str),
}

/// One answer of `GET /deliveries/wait`. Jobs stay raw JSON so the spool keeps every field the
/// server sent, including ones this version does not know.
#[derive(Deserialize)]
struct Batch {
    jobs: Vec<Value>,
    #[serde(default)]
    server_id: Option<String>,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    update: Option<autoupdate::Notice>,
}

#[derive(Deserialize)]
struct WhoAmI {
    #[serde(default)]
    agent: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    admin: bool,
    #[serde(default)]
    server_id: Option<String>,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    update: Option<autoupdate::Notice>,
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
        eprintln!("crew: daemon: {FAULT_VAR} stops the process here");
        std::process::exit(FAULT_EXIT);
    }
}

impl Daemon<'_> {
    /// Runs until `--once`, `--timeout`, a stop signal or a failure; the failure carries the exit
    /// code the service manager sees (`service::Failure`).
    pub fn run(&self) -> std::result::Result<Ended, Failure> {
        refuse_root(effective_uid()).map_err(Failure::fatal)?;
        self.layout.dirs().check(self.config_dir)?;
        // Held until the process ends; the OS releases it even on a kill.
        let _lock = lock(self.config_dir, &self.layout.daemon_lock()?)?;
        if let Some(warning) = self.layout.sudoers_overgrant() {
            eprintln!("crew: daemon: {warning}");
        }
        status::started(self.config_dir, self.record_mode(), journal::now());
        let ran = self.serve();
        if let Err(f) = &ran {
            status::error(
                self.config_dir,
                self.record_mode(),
                &f.error.to_string(),
                journal::now(),
            );
        }
        ran
    }

    /// The files the owner reads (`status`, the turn records): 640 in a system install.
    fn record_mode(&self) -> u32 {
        status::record_mode(self.layout)
    }

    /// `run` once the lock is held.
    fn serve(&self) -> std::result::Result<Ended, Failure> {
        let shutdown = Shutdown::install();
        let mut service = service::Notify::from_env();
        let mut backoff = Backoff::new();
        let mut outage = Outage::default();
        // A machine often boots before its network or the server: wait for it instead of exiting.
        let me = loop {
            service.starting();
            match self.interruptible::<WhoAmI>("/whoami".to_owned(), &shutdown) {
                // Nothing is spooled or running yet: nothing to drain.
                None => {
                    eprintln!("crew: daemon: stopped by a signal before it started");
                    return Ok(Ended::Stopped);
                }
                Some(Ok(me)) => break me,
                Some(Err(e)) if is_retryable(&e) => {
                    if !self.pause(&e, &mut backoff, &mut outage, &shutdown) {
                        if shutdown.requested() {
                            eprintln!("crew: daemon: stopped by a signal before it started");
                        }
                        return Ok(Ended::Stopped);
                    }
                }
                Some(Err(e)) => return Err(e.into()),
            }
        };
        if let Some(missing) = self.lacks(&me) {
            return Err(Failure::fatal(missing));
        }
        let server_id = me
            .server_id
            .clone()
            .ok_or_else(|| CrewError::Local(format!("the server at {} sent no server_id", self.client.base())))?;
        let mut spool = Spool::open(self.spool_root, &server_id)?;
        eprintln!("crew: daemon: receiving jobs into {}", spool.dir.display());
        service.ready();
        let injected = fault();
        let mut pruner = Pruner::default();
        let mut handoff = handoff::Handoff::new(
            Files::locate(self.layout).ok(),
            self.child,
            self.child_slot()?,
            self.child_caps.ack_secs,
        );
        let notified = self.layout.notified_file()?;
        let mut notify = self
            .notify
            .then(|| notify::Notify::new(notified, me.admin || me.role.as_deref() == Some("main")));
        let mut paused = false;
        let exe = autoupdate::running_exe();
        let mut updater = autoupdate::AutoUpdate::new(self.layout, self.update, exe.clone());
        let mut notice = me.update.clone();
        // Jobs a previous run spooled but did not hand off go first, before the first wait.
        let mut next_due = self.after_round(&mut handoff, notify.as_mut(), &me, paused, &spool);
        loop {
            if shutdown.requested() {
                let ctx = self.ctx(&me, paused);
                self.drain(&mut handoff, &mut service, &ctx, &spool, &shutdown, Stop::Signal);
                return Ok(Ended::Stopped);
            }
            if let autoupdate::Next::Restart { version } =
                updater.consider(self.client, notice.as_ref(), handoff.busy())
                && let Some(exe) = &exe
            {
                let ctx = self.ctx(&me, paused);
                self.drain(
                    &mut handoff,
                    &mut service,
                    &ctx,
                    &spool,
                    &shutdown,
                    Stop::Update(&version),
                );
                return Ok(Ended::Updated {
                    exe: exe.clone(),
                    version,
                });
            }
            service.alive();
            pruner.maybe_pass(self.client, &spool);
            let Some(timeout) = self.wait_secs(next_due) else {
                return Ok(Ended::Stopped);
            };
            // A signal during the long poll leaves it behind: the jobs it would bring are not
            // confirmed, so the server keeps listing them for the next start.
            let Some(batch) = self.interruptible::<Batch>(format!("/deliveries/wait?timeout={timeout}"), &shutdown)
            else {
                continue;
            };
            let round = batch.and_then(|batch| {
                paused = batch.paused;
                notice.clone_from(&batch.update);
                self.store_all(&mut spool, &batch, injected)
            });
            match round {
                Ok(()) => {
                    backoff = Backoff::new();
                    outage = Outage::default();
                }
                Err(e) if is_retryable(&e) => {
                    self.pause(&e, &mut backoff, &mut outage, &shutdown);
                    continue;
                }
                // A bad token (401) or a refusal (403) will not heal by waiting: the service manager sees
                // the exit, which restarts only what may heal (`Failure`).
                Err(e) => return Err(e.into()),
            }
            next_due = self.after_round(&mut handoff, notify.as_mut(), &me, paused, &spool);
            if self.mode == Mode::Once {
                return Ok(Ended::Stopped);
            }
        }
    }

    /// The stop on SIGTERM or SIGINT, or after an update: no new deliveries; the child's current
    /// turn gets up to `shutdown::DRAIN` to finish, a (further) signal or the turn deadline ending
    /// the wait sooner, with `WATCHDOG=1` all along; then the child is stopped (its guard first,
    /// then its process group), the jobs its turns named get their receipts, and the spool is left
    /// as it is.
    fn drain(
        &self,
        handoff: &mut handoff::Handoff,
        service: &mut service::Notify,
        ctx: &handoff::Ctx,
        spool: &Spool,
        shutdown: &Shutdown,
        stop: Stop<'_>,
    ) {
        service.stopping();
        let started = Instant::now();
        // The stop's requests must not hold it for the usual 75 s each.
        let quick = self.client.clone().with_timeout(shutdown::REQUEST_LIMIT);
        let ctx = handoff::Ctx { client: &quick, ..*ctx };
        let (stopping, cut_by, reasons, stopped) = match stop {
            Stop::Signal => (
                "stopping on a signal".to_owned(),
                "a second signal",
                [
                    "the daemon stops on a signal",
                    "the daemon stops on a second signal, its turn cut short",
                    "the daemon stops on a signal, its turn still running after the drain",
                ],
                "stopped on a signal".to_owned(),
            ),
            Stop::Update(version) => (
                format!("stopping for the update to crew {version}"),
                "a signal",
                [
                    "the daemon stops for an update",
                    "the daemon stops for an update and a signal, its turn cut short",
                    "the daemon stops for an update, its turn still running after the drain",
                ],
                format!("stopped for the update to crew {version}"),
            ),
        };
        if handoff.busy() {
            eprintln!(
                "crew: daemon: {stopping}: no new deliveries; the child's turn gets up to {} s to finish ({cut_by} \
                 cuts it short)",
                shutdown::DRAIN.as_secs()
            );
        } else {
            eprintln!("crew: daemon: {stopping}: no new deliveries");
        }
        // An update's drain was asked by no signal, so its first signal counts as a stop's second.
        let asked = u32::from(matches!(stop, Stop::Update(_)));
        let why = loop {
            service.alive();
            handoff.watch_child(&ctx, spool, journal::now());
            match shutdown::decide(shutdown.requests() + asked, started.elapsed(), handoff.busy()) {
                Drain::Wait => std::thread::sleep(shutdown::SLICE),
                Drain::Idle => break reasons[0],
                Drain::Cut => break reasons[1],
                Drain::TimedOut => break reasons[2],
            }
        };
        handoff.shut_down(&ctx, spool, why, shutdown::SETTLE);
        eprintln!("crew: daemon: {stopped}; the spool is kept");
    }

    /// `GET path` on a thread of its own, so a stop signal is seen within `shutdown::SLICE`
    /// whatever the request waits for. `None` on a signal: the request is left behind, and ends
    /// with the process.
    fn interruptible<T: DeserializeOwned + Send + 'static>(
        &self,
        path: String,
        shutdown: &Shutdown,
    ) -> Option<Result<T>> {
        let client = self.client.clone();
        let (tx, rx) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("crew-daemon-request".to_owned())
            .spawn(move || {
                let _ = tx.send(client.get::<T>(&path));
            });
        if let Err(e) = started {
            return Some(Err(local("start a request thread", e)));
        }
        loop {
            match rx.recv_timeout(shutdown::SLICE) {
                Ok(answer) => return Some(answer),
                Err(RecvTimeoutError::Timeout) if shutdown.requested() => return None,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Some(Err(CrewError::Local(
                        "a request's thread ended without an answer".to_owned(),
                    )));
                }
            }
        }
    }

    /// The hand-off pass, then the overdue poll when it is due; returns when the next of either
    /// falls due (unix seconds), so the next wait ends in time.
    fn after_round(
        &self,
        handoff: &mut handoff::Handoff,
        notify: Option<&mut notify::Notify>,
        me: &WhoAmI,
        paused: bool,
        spool: &Spool,
    ) -> Option<u64> {
        let next = handoff.pass(&self.ctx(me, paused), spool, journal::now());
        match notify {
            Some(n) => {
                let at = n.maybe_poll(self.client, journal::now());
                Some(next.map_or(at, |d| d.min(at)))
            }
            None => next,
        }
    }

    /// The `claude` child's slot, when `daemon_child` asks for one; nothing starts until a job
    /// needs it.
    fn child_slot(&self) -> Result<Option<child::ChildSlot>> {
        if self.child == ChildUse::Never {
            return Ok(None);
        }
        // A system install's hook is its installed binary; the user install's is the one running.
        let exe = match self.layout.bin_dir() {
            Some(dir) => dir.join("crew"),
            None => std::env::current_exe().map_err(|e| local("find the crew binary", e))?,
        };
        let crew_exe = exe
            .to_str()
            .ok_or_else(|| CrewError::Local("the path of the crew binary is not UTF-8".to_owned()))?
            .to_owned();
        eprintln!(
            "crew: daemon: jobs go to a claude child{} (model {})",
            if self.child == ChildUse::Fallback {
                " when no session can take them"
            } else {
                ""
            },
            self.child_caps.model
        );
        Ok(Some(child::ChildSlot::new(child::Setup {
            caps: self.child_caps.clone(),
            state_dir: self.config_dir.to_path_buf(),
            crew_exe,
            sudo: self.layout.sudo(),
            broken: self.layout.install() == Install::Broken,
            installed_settings: self
                .layout
                .worker_settings()
                .map(|path| (path, self.layout.owner_writes().clone())),
            program: None,
            record_mode: self.record_mode(),
        })))
    }

    fn ctx<'a>(&'a self, me: &'a WhoAmI, paused: bool) -> handoff::Ctx<'a> {
        handoff::Ctx {
            client: self.client,
            config_dir: self.config_dir,
            mode_store: self.mode_store,
            me: &me.agent,
            role: me.role.as_deref(),
            inject_main: self.inject_main,
            paused,
        }
    }

    /// Reports `e` when the trouble starts and every 5 minutes, then sleeps the next backoff
    /// delay, cut at the deadline or a stop signal. `false` once the deadline has passed or a
    /// signal came.
    fn pause(&self, e: &CrewError, backoff: &mut Backoff, outage: &mut Outage, shutdown: &Shutdown) -> bool {
        if outage.should_report(Instant::now()) {
            eprintln!("crew: daemon: {e}; retrying");
            status::error(
                self.config_dir,
                self.record_mode(),
                &format!("{e}; retrying"),
                journal::now(),
            );
        }
        let delay = backoff.next_delay();
        let until = Instant::now()
            + self
                .deadline
                .map_or(delay, |d| delay.min(d.saturating_duration_since(Instant::now())));
        while !shutdown.requested() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(shutdown::SLICE));
        }
        self.deadline.is_none_or(|d| Instant::now() < d) && !shutdown.requested()
    }

    /// Who this agent is and the server's id.
    fn whoami(&self) -> Result<WhoAmI> {
        self.client.get("/whoami")
    }

    /// Why the server cannot serve the daemon: it lacks a route the daemon needs. Waiting will not
    /// fix that, so it is fatal.
    fn lacks(&self, me: &WhoAmI) -> Option<CrewError> {
        let missing: Vec<&str> = FEATURES
            .into_iter()
            .filter(|f| !me.features.iter().any(|g| g == f))
            .collect();
        if missing.is_empty() {
            return None;
        }
        Some(CrewError::Local(format!(
            "the server at {} (crewwire-server {}) lacks {} (GET /whoami `features`), so crew daemon cannot \
                 run; it needs crewwire-server {} or newer",
            self.client.base(),
            me.version.as_deref().unwrap_or("of unknown version"),
            missing.join(" and "),
            env!("CARGO_PKG_VERSION")
        )))
    }

    /// The server's id, for a spool that may belong to another database.
    fn server_id(&self) -> Result<String> {
        self.whoami()?
            .server_id
            .ok_or_else(|| CrewError::Local(format!("the server at {} sent no server_id", self.client.base())))
    }

    /// Stores, then confirms, every job of one answer. The hand-off pass that follows reports
    /// `held` in mode `off`.
    fn store_all(&self, spool: &mut Spool, batch: &Batch, injected: Option<Fault>) -> Result<()> {
        if let Some(id) = batch.server_id.as_deref()
            && id != spool.server_id
        {
            self.switch(spool, id)?;
        }
        if batch.jobs.is_empty() {
            return Ok(());
        }
        let held = mode_is_off(self.mode_store);
        for job in &batch.jobs {
            let id = job["id"]
                .as_str()
                .and_then(|i| job_id(i).ok())
                .ok_or_else(|| CrewError::Local("the server sent a job without a valid id".to_owned()))?;
            crash_at(Fault::BeforeWrite, injected);
            let new = spool.store(id, job)?;
            if new {
                crash_at(Fault::AfterWrite, injected);
            }
            if !self.confirm(spool, id)? {
                continue;
            }
            let how = match (new, held) {
                (true, false) => "stored and confirmed",
                (false, false) => "already in the spool, confirmed",
                (true, true) => "stored and confirmed, held: mode off",
                (false, true) => "already in the spool, confirmed, held: mode off",
            };
            eprintln!("crew: daemon: {id} {how}");
        }
        Ok(())
    }

    /// `POST /jobs/{id}/delivered`. `false` when the job is gone (cancelled meanwhile) or the
    /// server turned out to be another one: the next round lists what is still to deliver.
    fn confirm(&self, spool: &mut Spool, id: &str) -> Result<bool> {
        let body = json!({"server_id": spool.server_id});
        match self.client.post::<Value>(&format!("/jobs/{id}/delivered"), Some(&body)) {
            Ok(_) => Ok(true),
            Err(CrewError::Api { status: 404, .. }) => {
                eprintln!("crew: daemon: {id} is gone from the server (cancelled); the spool keeps it until pruned");
                Ok(false)
            }
            Err(CrewError::Api { status: 409, code, .. }) if code == "conflict" => {
                let now = self.server_id()?;
                if now == spool.server_id {
                    return Err(CrewError::Local(format!(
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
            "crew: daemon: the server is now {server_id} (was {}); new spool {}, the old one is kept",
            spool.server_id,
            next.dir.display()
        );
        *spool = next;
        Ok(())
    }

    /// Seconds for the next server wait, cut so a hand-off retry or a notification poll due at
    /// `soonest` (unix seconds) is not late; `None` once the deadline has passed.
    fn wait_secs(&self, soonest: Option<u64>) -> Option<u64> {
        let most = soonest.map_or(WAIT_SECS, |t| t.saturating_sub(journal::now()).clamp(1, WAIT_SECS));
        match self.deadline {
            None => Some(most),
            Some(d) => {
                // Rounded up, so a last fraction of a second still makes one round.
                let left = d.checked_duration_since(Instant::now()).filter(|l| !l.is_zero())?;
                Some(left.as_secs() + u64::from(left.subsec_nanos() > 0)).map(|s| s.min(most))
            }
        }
    }
}

/// `crew daemon --trust-instructions`: the owner vouches for the worker folder's instruction files
/// as they are now; a `claude` child starts only while they stay so. Refused inside a Claude Code
/// session, where an agent could vouch for a file it just rewrote.
pub fn trust_instructions(layout: &Layout) -> Result<()> {
    // The record lies in the worker's state directory: root would write it as root, through
    // whatever the worker put there. The owner runs it as the worker (sudo -u crew-worker).
    if layout.runs_as_root() {
        return Err(CrewError::Local(
            "crew daemon --trust-instructions does not run as root in a system install: run it as the worker, \
             sudo -u crew-worker crew daemon --trust-instructions"
                .to_owned(),
        ));
    }
    refuse_root(effective_uid())?;
    if let Some(why) = crate::mode_cmd::claude_session() {
        return Err(CrewError::Local(format!(
            "crew daemon --trust-instructions is the owner's, run from a terminal, not inside a Claude Code session \
             ({why})"
        )));
    }
    let config_dir = layout.state_dir()?;
    layout.dirs().check(config_dir)?;
    let files = Files::locate(layout)?;
    let policy = files.load_optional().ok().flatten().ok_or_else(|| {
        CrewError::Local(
            "no valid policy.toml names the worker folder: run crew policy init --workdir DIR first".to_owned(),
        )
    })?;
    let workdir = Path::new(policy.workdir.as_str());
    let record =
        child::trust::trust(&config_dir.join(child::TRUST_FILE), workdir, journal::now()).map_err(CrewError::Local)?;
    crew::outln!("trusted the instruction files of {}:", record.workdir);
    for (name, hash) in &record.files {
        match hash {
            Some(h) => crew::outln!("  {name} sha256 {h}"),
            None => crew::outln!("  {name} absent"),
        }
    }
    Ok(())
}

/// Whether the worker's mode (`Layout::mode_store`) is `off`.
pub(crate) fn mode_is_off(store: &ModeStore) -> bool {
    store.read(journal::now()).mode == mode::Mode::Off
}

/// The daemon must run as the user whose jobs it keeps, never as root: a root daemon would write
/// root-owned files into the user's directories and hold the agent's token with every right.
fn refuse_root(uid: Option<u32>) -> Result<()> {
    if uid == Some(0) {
        return Err(CrewError::Local(
            "crew daemon refuses to run as root: run it as the user whose agent it serves (a systemd user unit, \
             see `crew guide daemon`)"
                .to_owned(),
        ));
    }
    Ok(())
}

/// One daemon per config directory: two would confirm the same jobs into one spool. Another daemon
/// holding the lock is the owner's to sort out (fatal); a lock that cannot be taken may heal.
fn lock(config_dir: &Path, path: &Path) -> std::result::Result<File, Failure> {
    create_private_dir(config_dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| local(&format!("open {}", path.display()), e))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Failure::fatal(CrewError::Local(format!(
            "another crew daemon already runs for {} (it holds {}); stop it first",
            config_dir.display(),
            path.display()
        )))),
        Err(TryLockError::Error(e)) => Err(local(&format!("lock {}", path.display()), e).into()),
    }
}

/// Creates `dir` and its missing parents, readable by the owner only where the OS has modes.
pub(crate) fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    platform::private_dir_mode(&mut builder);
    builder
        .create(dir)
        .map_err(|e| local(&format!("create {}", dir.display()), e))
}

/// The jobs of one server on this machine: `<root>/<server_id>/<job id>.json`, one file per job,
/// written once and never changed, and its hand-off sidecar `<job id>.attempts.json`.
pub(crate) struct Spool {
    dir: PathBuf,
    server_id: String,
}

impl Spool {
    fn open(root: &Path, server_id: &str) -> Result<Self> {
        // It names a directory, and comes from the network.
        let valid = (1..=64).contains(&server_id.len()) && server_id.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid {
            return Err(CrewError::Local(format!(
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

    fn attempts_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.attempts.json"))
    }

    /// The ids of the spooled jobs, oldest first.
    fn job_ids(&self) -> Vec<String> {
        let mut ids: Vec<(u64, String)> = fs::read_dir(&self.dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        let id = name.strip_suffix(".json").filter(|i| job_id(i).is_ok())?;
                        Some((id[1..].parse().ok()?, id.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        ids.sort_unstable();
        ids.into_iter().map(|(_, id)| id).collect()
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
        platform::private_mode(&mut options);
        let written = options
            .open(&tmp)
            .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()))
            .and_then(|()| fs::rename(&tmp, &path))
            .and_then(|()| platform::sync_dir(&self.dir));
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(local(&format!("store {}", path.display()), e));
        }
        Ok(true)
    }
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
            Ok(n) => eprintln!("crew: daemon: pruned {n} job(s) from the spool"),
            Err(e) => eprintln!("crew: daemon: pruning the spool: {e}; trying again later"),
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
            if name.starts_with('.') && name.contains(".tmp") {
                if age(&meta).is_some_and(|a| a > STALE_TMP) && fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
                continue;
            }
            // A sidecar goes with its job; one whose job is gone is left over and removed quietly.
            if let Some(id) = name.strip_suffix(".attempts.json") {
                if !spool.path(id).exists() {
                    let _ = fs::remove_file(entry.path());
                }
                continue;
            }
            let Some(id) = name.strip_suffix(".json").filter(|i| job_id(i).is_ok()) else {
                continue;
            };
            if age(&meta).is_some_and(|a| a > RETENTION) {
                if fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                    let _ = fs::remove_file(spool.attempts_path(id));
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
                Err(CrewError::Api { status: 404, .. }) => true,
                Err(e) if is_retryable(&e) => return Err(e),
                Err(_) => false,
            };
            if gone && fs::remove_file(spool.path(id)).is_ok() {
                removed += 1;
                let _ = fs::remove_file(spool.attempts_path(id));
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
        let root = std::env::temp_dir().join(format!("crew-spool-unit-{}", std::process::id()));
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
