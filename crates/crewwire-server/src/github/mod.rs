//! The GitHub release sync (decision #167): with `[updates] github_repo` the server reads the
//! releases published on GitHub every `sync_minutes` and publishes the newest stable release and
//! the `PRE_TAKEN` newest test builds into its dist slots, through `Dist::publish`, the path
//! `crew publish` takes, so storage, `signed_only` and the manifest stay one code path.
//!
//! A binary is published only with its `.minisig` beside it on the release (the owner uploads it
//! after signing offline): until then the binary is skipped and tried again next cycle. The same
//! binary goes to the slot of the program's old name with its `.legacy.minisig`. A stored version
//! is never replaced by an older or equal one, and nothing a `crew publish` stored is removed but
//! by the pre slot's retention. When the release has a `SHA256SUMS`, every binary must match it.
//!
//! One thread, one cycle at a time. A failed cycle (the list cannot be read) waits longer before
//! the next, up to 8 times `sync_minutes`; a failed asset is logged and the others go on.

mod fetch;
mod releases;

use std::cell::Cell;
use std::cmp::Ordering;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use sha2::{Digest, Sha256};

use self::fetch::{Http, Origins};
use self::releases::{AssetName, Kind, Release};
use crate::config::{GithubRepo, GithubSync};
use crate::dist::{Dist, Slot};
use crate::store::limits;
use crate::types::{Minisig, Program, Sha256Hex, Target};

/// The release list: 30 releases with their assets and notes stay well under it.
const LIST_BYTES: u64 = 8 * 1024 * 1024;
const SUMS_BYTES: u64 = 64 * 1024;
/// After failed cycles the wait doubles, at most this many times (8 times `sync_minutes`).
const MAX_DOUBLINGS: u32 = 3;

/// Where the sync reads releases from: GitHub, or for tests a fake on a loopback address. It is
/// chosen in code only, never by an environment variable, so a release build talks to GitHub alone.
#[derive(Clone, Debug)]
pub struct Source {
    api_base: String,
    api: Origins,
    downloads: Origins,
    https_only: bool,
}

impl Source {
    /// `https://api.github.com`, with downloads from `github.com` and its storage hosts.
    pub fn github() -> Self {
        Self {
            api_base: "https://api.github.com".to_owned(),
            api: Origins::github_api(),
            downloads: Origins::github_downloads(),
            https_only: true,
        }
    }

    /// A fake GitHub on `addr` over plain HTTP, serving the API and the assets: for tests.
    ///
    /// # Panics
    ///
    /// When `addr` is not a loopback address: nothing but a test should ever call this.
    #[doc(hidden)]
    pub fn local(addr: SocketAddr) -> Self {
        assert!(addr.ip().is_loopback(), "a local sync source must be on loopback");
        Self {
            api_base: format!("http://{addr}"),
            api: Origins::local(addr.to_string()),
            downloads: Origins::local(addr.to_string()),
            https_only: false,
        }
    }
}

/// Starts the sync thread. Sending on, or dropping, the returned sender stops it at its next wait
/// or between two assets.
///
/// # Errors
///
/// When the thread cannot be started.
pub fn spawn(sync: &GithubSync, source: Source, dist: Arc<Dist>) -> Result<Sender<()>, String> {
    let (tx, rx) = mpsc::channel();
    let syncer = Syncer::new(sync.repo.clone(), source, dist, rx);
    let every = sync.every;
    tracing::info!(target: "crewwire::github", repo = syncer.repo.as_str(), every_minutes = every.as_secs() / 60, "syncing releases from GitHub");
    std::thread::Builder::new()
        .name("github-sync".to_owned())
        .spawn(move || syncer.run(every))
        .map_err(|e| format!("cannot start the GitHub sync thread: {e}"))?;
    Ok(tx)
}

struct Stop {
    rx: Receiver<()>,
    stopped: Cell<bool>,
}

impl Stop {
    /// Waits up to `d`; true once a stop was asked for (a message, or every sender gone).
    fn wait(&self, d: Duration) -> bool {
        if !self.stopped.get() && !matches!(self.rx.recv_timeout(d), Err(RecvTimeoutError::Timeout)) {
            self.stopped.set(true);
        }
        self.stopped.get()
    }

    fn requested(&self) -> bool {
        self.wait(Duration::ZERO)
    }
}

/// What a cycle did, for its log line and the tests.
#[derive(Debug, Default, PartialEq, Eq)]
struct Report {
    stored: usize,
    skipped: usize,
    failed: usize,
}

struct Syncer {
    repo: GithubRepo,
    source: Source,
    http: Http,
    dist: Arc<Dist>,
    stop: Stop,
}

impl Syncer {
    fn new(repo: GithubRepo, source: Source, dist: Arc<Dist>, rx: Receiver<()>) -> Self {
        Self {
            repo,
            http: Http::new(source.https_only),
            source,
            dist,
            stop: Stop {
                rx,
                stopped: Cell::new(false),
            },
        }
    }

    fn run(&self, every: Duration) {
        let mut failures = 0u32;
        loop {
            match self.cycle() {
                Ok(report) => {
                    failures = 0;
                    tracing::info!(target: "crewwire::github", repo = self.repo.as_str(), stored = report.stored, skipped = report.skipped, failed = report.failed, "sync cycle done");
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
                    tracing::warn!(target: "crewwire::github", repo = self.repo.as_str(), error = %e, failures, "sync cycle failed; waiting longer before the next");
                }
            }
            let factor = 1u32 << failures.min(MAX_DOUBLINGS);
            if self.stop.wait(every * factor) {
                tracing::info!(target: "crewwire::github", "GitHub sync stopped");
                return;
            }
        }
    }

    fn cycle(&self) -> Result<Report, String> {
        let url = format!(
            "{}/repos/{}/releases?per_page=30",
            self.source.api_base,
            self.repo.as_str()
        );
        let body = self.http.get(&self.source.api, &url, fetch::API_ACCEPT, LIST_BYTES)?;
        let releases = releases::select(releases::parse_releases(&body, &self.source.downloads)?);
        let found: Vec<&str> = releases.iter().map(|r| r.version.as_str()).collect();
        tracing::info!(target: "crewwire::github", repo = self.repo.as_str(), releases = ?found, "found releases to sync");
        let mut report = Report::default();
        for release in &releases {
            if self.stop.requested() {
                break;
            }
            self.sync_release(release, &mut report);
        }
        Ok(report)
    }

    fn sync_release(&self, release: &Release, report: &mut Report) {
        let version = release.version.as_str();
        let slot = Slot::of(&release.version);
        // Each binary on the release with the slots that still want it and the signature for each.
        let mut work = Vec::new();
        for program in AssetName::PROGRAMS {
            for target in Target::ALL {
                let Some(binary) = release.asset(AssetName::File {
                    program,
                    target,
                    kind: Kind::Binary,
                }) else {
                    continue;
                };
                let wants: Vec<(Program, &releases::Asset)> = [(program, Kind::Sig), (old_name(program), Kind::LegacySig)]
                    .into_iter()
                    .filter_map(|(slot_program, kind)| {
                        if !self.wants(slot_program, slot, target, release) {
                            return None;
                        }
                        let sig = release.asset(AssetName::File { program, target, kind });
                        if sig.is_none() {
                            report.skipped += 1;
                            // A release without legacy signatures (once the rename's transition is over) would
                            // say so for every target on every cycle: worth a debug line only.
                            if kind == Kind::LegacySig {
                                tracing::debug!(target: "crewwire::github", version, program = %slot_program, %target, "no legacy signature on the release");
                            } else {
                                tracing::info!(target: "crewwire::github", version, program = %slot_program, %target, "no signature on the release yet; trying again next cycle");
                            }
                        }
                        sig.map(|s| (slot_program, s))
                    })
                    .collect();
                if !wants.is_empty() {
                    work.push((target, binary, wants));
                }
            }
        }
        if work.is_empty() {
            tracing::debug!(target: "crewwire::github", version, "nothing to store from this release");
            return;
        }
        let sums = match release.asset(AssetName::Sums) {
            Some(asset) => match self
                .http
                .get(
                    &self.source.downloads,
                    &asset.url,
                    "application/octet-stream",
                    SUMS_BYTES,
                )
                .and_then(|body| releases::parse_sums(&body))
            {
                Ok(sums) => Some(sums),
                Err(e) => {
                    report.failed += 1;
                    tracing::warn!(target: "crewwire::github", version, error = %e, "cannot read SHA256SUMS; the release is tried again next cycle");
                    return;
                }
            },
            None => {
                tracing::info!(target: "crewwire::github", version, "the release has no SHA256SUMS; only the signatures vouch for its binaries");
                None
            }
        };
        for (target, binary, wants) in work {
            if self.stop.requested() {
                return;
            }
            let bytes = match self.http.get(
                &self.source.downloads,
                &binary.url,
                "application/octet-stream",
                limits::DIST_BYTES,
            ) {
                Ok(bytes) => bytes,
                Err(e) => {
                    report.failed += 1;
                    tracing::warn!(target: "crewwire::github", version, asset = binary.file, error = %e, "cannot download the binary");
                    continue;
                }
            };
            let sha = Sha256Hex::of_digest(&Sha256::digest(&bytes));
            if let Some(sums) = &sums {
                match sums.get(&binary.file) {
                    Some(listed) if *listed == sha => {}
                    Some(_) => {
                        report.failed += 1;
                        tracing::warn!(target: "crewwire::github", version, asset = binary.file, sha256 = sha.as_str(), "the binary does not match SHA256SUMS; not stored");
                        continue;
                    }
                    None => {
                        report.failed += 1;
                        tracing::warn!(target: "crewwire::github", version, asset = binary.file, "the binary is not in SHA256SUMS; not stored");
                        continue;
                    }
                }
            }
            for (program, sig) in wants {
                match self.store(program, target, release, &bytes, &sha, sig) {
                    Ok(()) => {
                        report.stored += 1;
                        tracing::info!(target: "crewwire::github", version, %program, %target, slot = slot.as_str(), sha256 = sha.as_str(), "stored a release binary from GitHub");
                    }
                    Err(e) => {
                        report.failed += 1;
                        tracing::warn!(target: "crewwire::github", version, %program, %target, error = %e, "cannot store the release binary");
                    }
                }
            }
        }
    }

    /// Whether `program`'s slot for `target` holds nothing, or an older version than `release`.
    fn wants(&self, program: Program, slot: Slot, target: Target, release: &Release) -> bool {
        match self.dist.stored_version(program, slot, target) {
            Ok(Some(stored)) => stored.precedence(&release.version) == Ordering::Less,
            Ok(None) => true,
            Err(e) => {
                tracing::warn!(target: "crewwire::github", %program, %target, error = %e.message, "cannot read the slot; skipped");
                false
            }
        }
    }

    fn store(
        &self,
        program: Program,
        target: Target,
        release: &Release,
        bytes: &[u8],
        sha: &Sha256Hex,
        sig: &releases::Asset,
    ) -> Result<(), String> {
        let limit = u64::try_from(Minisig::MAX_BYTES).unwrap_or(u64::MAX);
        let text = self
            .http
            .get(&self.source.downloads, &sig.url, "application/octet-stream", limit)?;
        let signature = Minisig::from_bytes(&text).map_err(|e| format!("{}: {e}", sig.file))?;
        self.dist
            .publish(
                program,
                target,
                &release.version,
                Some(&signature),
                &mut &bytes[..],
                sha,
            )
            .map(drop)
            .map_err(|e| e.message)
    }
}

/// The program whose slot clients from before the rename update from (decision #135).
fn old_name(program: Program) -> Program {
    match program {
        Program::Crew | Program::Rack => Program::Rack,
        Program::CrewwireMcp | Program::RackingMcp => Program::RackingMcp,
    }
}

#[cfg(test)]
mod tests;
