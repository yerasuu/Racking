//! `crew root-update` (decision #128, task #131): root's updater of a system install. The worker's
//! daemon never replaces a binary there (they are root's, in `/usr/local/bin`); when the server
//! announces a newer release (a test build `X.Y.Z-N` only with `[update] pre = true`) and the owner
//! opted in, it only writes a request, a version and a time, to `UPDATE_REQUEST_FILE` in its state
//! directory. `crew-update.path` starts
//! `crew-update.service`, which runs this as root.
//!
//! What root does, strictly: reads the request through the checked walk (`request`), as a hint;
//! decides from its own files (`decide`: newer than the installed crew, `[update] auto` in root's
//! crew.conf, a test build only with `[update] pre = true` there, `backoff`); downloads and checks
//! the release with `crew update`'s machinery in its root mode, on the channel root's `pre` picks
//! (`update::update_as_root`: the pinned `/etc/crew/update.pub` and a valid signature
//! always, a version not below the requested one, `--version` run as the worker, the previous
//! binaries kept as `.old`); then restarts `crew-daemon.service`, whose SIGTERM drains the running
//! turn, and removes the request. Every step goes to stderr, which is the journal under systemd.
//! Nothing from the request or the manifest is ever run except the verified binary's `--version`
//! (as the worker) and its `guide --refresh` (as root, to rewrite root's details file and the
//! Crewwire section of the worker's `CLAUDE.md`, through the installer's checked walk).

mod backoff;
mod request;

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

use crew::client::{CrewError, Result};
use crew::config::UpdateSettings;
use crew::layout::{Install, Layout, ROOT_UPDATE_DIR, SystemRoot, Trust};
use crew::policy::journal;

use crate::install::accounts::Accounts;
use crate::install::runner::{PathRunner, Runner};
use crate::install::system::{UNIT_NAME, WORKER_USER};
use crate::update::{self, AsRoot, Channel, Signing, Version};
use backoff::State;
use request::Request;

const STATE_FILE: &str = "state.json";
const LOCK_FILE: &str = "root-update.lock";

/// Where root's updater reads and writes, resolved once.
struct Places {
    state_dir: PathBuf,
    request: PathBuf,
    crew: PathBuf,
    record: PathBuf,
    lock: PathBuf,
    /// The `--root` of a staged machine (a debug build's `CREW_TEST_ROOT`): `systemctl` runs offline.
    prefix: Option<PathBuf>,
}

impl Places {
    fn of(layout: &Layout, root: &SystemRoot) -> Result<Self> {
        let dir = root.path(Path::new(ROOT_UPDATE_DIR));
        let bin = layout
            .bin_dir()
            .ok_or_else(|| CrewError::Local("the system install names no bin directory".to_owned()))?;
        Ok(Self {
            state_dir: layout.state_dir()?.to_path_buf(),
            request: layout.update_request()?,
            crew: bin.join("crew"),
            record: dir.join(STATE_FILE),
            lock: dir.join(LOCK_FILE),
            prefix: root.prefix().map(Path::to_path_buf),
        })
    }
}

/// Why this process may not run the root updater: it is root's, in a system install.
fn refusal(install: Install, as_root: bool) -> Option<CrewError> {
    if install != Install::System {
        return Some(CrewError::Usage(
            "crew root-update runs only in a system install (crew install --system), as root".to_owned(),
        ));
    }
    (!as_root).then(|| {
        CrewError::Usage(
            "crew root-update is root's (the unit crew-update.service runs it); the worker's daemon only writes \
             an update request"
                .to_owned(),
        )
    })
}

/// What root does about one request.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Nothing to install, for this reason; the request is done with.
    Done(String),
    /// Not now (the backoff); the request stays, and the daemon's next request starts the unit again.
    Wait(String),
    /// Install from this channel: `Pre` only with `[update] pre = true` in root's crew.conf.
    Apply(Channel),
}

/// The rules, from root's own files only (`settings` is root's `/etc/crew/crew.conf`; the worker's
/// request never decides whether a test build is taken). Pure, so each is tested.
fn decide(req: &Request, own: &Version, settings: UpdateSettings, last: Option<&State>, now: u64) -> Verdict {
    if req.version <= *own {
        return Verdict::Done(format!(
            "crew {own} is installed, not older than the requested {}; nothing to do",
            req.version
        ));
    }
    if req.version.is_prerelease() && !settings.pre {
        return Verdict::Done(format!(
            "{} is a test build; [update] pre is off in /etc/crew/crew.conf, so the root updater applies stable \
             releases only",
            req.version
        ));
    }
    if !settings.auto {
        return Verdict::Done(
            "[update] auto is off in /etc/crew/crew.conf: the owner installs updates (sudo crew install --system)"
                .to_owned(),
        );
    }
    if let Some(until) = backoff::next_allowed(last)
        && now < until
    {
        let after = if last.is_some_and(|s| s.ok) {
            "an update less than 10 minutes ago"
        } else {
            "a failed attempt less than an hour ago"
        };
        return Verdict::Wait(format!(
            "{after}; the request for {} waits until unix time {until}",
            req.version
        ));
    }
    Verdict::Apply(if settings.pre { Channel::Pre } else { Channel::Stable })
}

/// `crew root-update`.
///
/// # Errors
///
/// Refused (not root, not a system install), the request or root's record cannot be trusted, or
/// the update failed; the old binaries stay and the reason is in the journal.
pub(crate) fn run(layout: &Layout) -> Result<()> {
    if let Some(refused) = refusal(layout.install(), layout.runs_as_root()) {
        return Err(refused);
    }
    let root = SystemRoot::from_env(&|name| std::env::var_os(name));
    let places = Places::of(layout, &root)?;
    let worker = worker_ids(layout, &root)?;
    let mut say = |line: &str| eprintln!("crew: root-update: {line}");
    let _lock = lock(&places.lock)?;
    let Some(req) = request::read(&places.state_dir, &places.request, worker)? else {
        say("no update request; nothing to do");
        return Ok(());
    };
    say(&format!(
        "the worker asks for crew {} (requested at unix time {})",
        req.version, req.requested_at
    ));
    let now = journal::now();
    let last = backoff::read(&places.record, &Trust::Root(root.clone()), now)?;
    let settings = crew::config::update_settings(layout)?;
    let own: Version = env!("CARGO_PKG_VERSION")
        .parse()
        .map_err(|e: String| CrewError::Local(format!("this build's own version: {e}")))?;
    match decide(&req, &own, settings, last.as_ref(), now) {
        Verdict::Wait(why) => {
            say(&why);
            Ok(())
        }
        Verdict::Done(why) => {
            say(&why);
            request::remove(&places.state_dir, &places.request, worker)
        }
        Verdict::Apply(channel) => {
            let runner = PathRunner::for_root(root.uid());
            let as_root = AsRoot {
                at_least: req.version,
                run_as: worker,
                channel,
            };
            apply(layout, &places, as_root, now, &runner, &mut say)
        }
    }
}

/// The worker's uid (from `install.toml`) and its primary group (from the account files).
fn worker_ids(layout: &Layout, root: &SystemRoot) -> Result<(u32, u32)> {
    let uid = layout
        .worker_uid()
        .ok_or_else(|| CrewError::Local("install.toml names no worker".to_owned()))?;
    let accounts = Accounts::read(root.prefix());
    match accounts.user(WORKER_USER) {
        Some(u) if u.uid == uid => Ok((uid, u.gid)),
        _ => Err(CrewError::Local(format!(
            "the account {WORKER_USER} is not the worker uid {uid} that install.toml names; repair the install \
             (sudo crew install --system)"
        ))),
    }
}

/// One updater at a time, whoever starts it (the unit, or the owner by hand).
fn lock(path: &Path) -> Result<File> {
    if !path.parent().is_some_and(Path::is_dir) {
        return Err(CrewError::Local(format!(
            "{ROOT_UPDATE_DIR} does not exist: the root updater is not installed; sudo crew install --system \
             --update-key FILE"
        )));
    }
    let file = File::create(path).map_err(|e| CrewError::Local(format!("{}: {e}", path.display())))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(CrewError::Local(
            "another crew root-update runs; this one stops".to_owned(),
        )),
        Err(TryLockError::Error(e)) => Err(CrewError::Local(format!("{}: {e}", path.display()))),
    }
}

fn apply(
    layout: &Layout,
    places: &Places,
    as_root: AsRoot,
    now: u64,
    runner: &dyn Runner,
    say: &mut dyn FnMut(&str),
) -> Result<()> {
    let worker = as_root.run_as;
    let version = as_root.at_least.to_string();
    let record = |ok: bool, result: &str| State {
        last_attempt: now,
        ok,
        version: version.clone(),
        result: result.chars().take(300).collect(),
    };
    // Recorded first: an attempt cut short counts as a failed one.
    backoff::write(&places.record, &record(false, "started"))?;
    let outcome = (|| {
        let key = update::pinned_key(layout)?.ok_or_else(|| {
            CrewError::Local(
                "no update key at /etc/crew/update.pub: the root updater installs only what the owner signed \
                 (sudo crew install --system --update-key FILE)"
                    .to_owned(),
            )
        })?;
        say(&format!("checking against the pinned update key {}", key.id()));
        let client = crate::connect(layout)?;
        let signing = Signing {
            key: Some(key),
            require: Some(true),
        };
        update::update_as_root(&client, &signing, &places.crew, &as_root, say)
    })();
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            let why = e.to_string().replace('\n', "; ");
            say(&format!(
                "{why}; the old binaries stay; next attempt in an hour at the earliest"
            ));
            backoff::write(&places.record, &record(false, &format!("failed: {why}")))?;
            request::remove(&places.state_dir, &places.request, worker)?;
            return Err(e);
        }
    };
    if let Err(e) = &outcome.mcp {
        say(&e.to_string());
    }
    let Some(installed) = outcome.crew else {
        backoff::write(&places.record, &record(true, "nothing newer in the manifest"))?;
        return request::remove(&places.state_dir, &places.request, worker);
    };
    backoff::write(&places.record, &record(true, &format!("updated to {installed}")))?;
    finish(runner, places, worker, say)
}

/// After the binaries are replaced: restart the worker's daemon (its SIGTERM drains the running
/// turn; the unit's KillMode=mixed and TimeoutStopSec=120 bound it), then remove the request.
fn finish(runner: &dyn Runner, places: &Places, worker: (u32, u32), say: &mut dyn FnMut(&str)) -> Result<()> {
    let mut args: Vec<String> = places
        .prefix
        .as_ref()
        .map(|p| vec![format!("--root={}", p.display())])
        .unwrap_or_default();
    args.extend(["restart".to_owned(), UNIT_NAME.to_owned()]);
    say(&format!("restarting {UNIT_NAME}"));
    let restarted = match runner.run("systemctl", &args) {
        Ok(ran) if ran.ok() => Ok(()),
        Ok(ran) => Err(CrewError::Local(format!(
            "the binaries are updated, but systemctl restart {UNIT_NAME} failed ({}); the daemon runs the old one \
             until it restarts: sudo systemctl restart {UNIT_NAME}",
            ran.said()
        ))),
        Err(e) => Err(e),
    };
    let removed = request::remove(&places.state_dir, &places.request, worker);
    restarted?;
    removed?;
    say("done");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::runner::{Ran, Recording};

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e: String| panic!("{e}"))
    }

    fn req(version: &str) -> Request {
        Request {
            version: v(version),
            requested_at: 1,
        }
    }

    fn last(at: u64, ok: bool) -> State {
        State {
            last_attempt: at,
            ok,
            version: "0.3.0".to_owned(),
            result: String::new(),
        }
    }

    #[test]
    fn only_root_in_a_system_install() {
        assert!(refusal(Install::System, true).is_none());
        for (install, as_root, want) in [
            (Install::System, false, "is root's"),
            (Install::User, true, "only in a system install"),
            (Install::User, false, "only in a system install"),
            (Install::Broken, true, "only in a system install"),
        ] {
            let err = refusal(install, as_root).expect("refused");
            assert!(matches!(&err, CrewError::Usage(m) if m.contains(want)), "{err}");
        }
    }

    /// Root's `[update]`: `auto = true`, and `pre` as given.
    fn conf(pre: bool) -> UpdateSettings {
        UpdateSettings {
            auto: true,
            pre,
            require_signature: None,
        }
    }

    const STABLE: Verdict = Verdict::Apply(Channel::Stable);

    #[test]
    fn the_request_is_a_hint_root_checks_against_its_own_files() {
        let own = v("0.2.2");
        assert_eq!(decide(&req("0.3.0"), &own, conf(false), None, 10), STABLE);
        for (version, why) in [
            ("0.2.2", "not older than the requested"),
            ("0.2.1", "not older than the requested"),
            ("0.2.2-1", "not older than the requested"),
            ("0.3.0-1", "[update] pre is off in /etc/crew/crew.conf"),
        ] {
            assert!(
                matches!(decide(&req(version), &own, conf(false), None, 10), Verdict::Done(w) if w.contains(why)),
                "{version}"
            );
        }
        let off = UpdateSettings::default();
        assert!(matches!(decide(&req("0.3.0"), &own, off, None, 10), Verdict::Done(w) if w.contains("auto is off")));
    }

    #[test]
    fn a_test_build_only_with_pre_in_roots_own_conf() {
        let own = v("0.2.2");
        let pre = Verdict::Apply(Channel::Pre);
        assert_eq!(decide(&req("0.3.0-1"), &own, conf(true), None, 10), pre);
        // With `pre` the channel is `Pre` for a stable request too: `pick` takes the higher slot.
        assert_eq!(decide(&req("0.3.0"), &own, conf(true), None, 10), pre);
        // Every other rule still holds for a test build.
        for (version, why) in [
            ("0.2.2-1", "not older than the requested"),
            ("0.2.1-9", "not older than the requested"),
        ] {
            assert!(
                matches!(decide(&req(version), &own, conf(true), None, 10), Verdict::Done(w) if w.contains(why)),
                "{version}"
            );
        }
        let no_auto = UpdateSettings {
            auto: false,
            ..conf(true)
        };
        assert!(
            matches!(decide(&req("0.3.0-1"), &own, no_auto, None, 10), Verdict::Done(w) if w.contains("auto is off"))
        );
        let ok = last(1000, true);
        assert!(matches!(
            decide(&req("0.3.0-1"), &own, conf(true), Some(&ok), 1599),
            Verdict::Wait(_)
        ));
        // An installed test build moves on to its stable release, with `pre` or without.
        let testing = v("0.3.0-1");
        assert_eq!(decide(&req("0.3.0"), &testing, conf(false), None, 10), STABLE);
        assert_eq!(decide(&req("0.3.0"), &testing, conf(true), None, 10), pre);
        assert_eq!(decide(&req("0.3.0-2"), &testing, conf(true), None, 10), pre);
        assert!(matches!(
            decide(&req("0.3.0-1"), &testing, conf(true), None, 10),
            Verdict::Done(w) if w.contains("not older than the requested")
        ));
    }

    #[test]
    fn one_update_per_ten_minutes_and_an_hour_after_a_failure() {
        let own = v("0.2.2");
        let r = req("0.3.0");
        let on = conf(false);
        let ok = last(1000, true);
        assert!(matches!(decide(&r, &own, on, Some(&ok), 1599), Verdict::Wait(w) if w.contains("10 minutes")));
        assert_eq!(decide(&r, &own, on, Some(&ok), 1600), STABLE);
        let failed = last(1000, false);
        assert!(matches!(decide(&r, &own, on, Some(&failed), 4599), Verdict::Wait(w) if w.contains("4600")));
        assert_eq!(decide(&r, &own, on, Some(&failed), 4600), STABLE);
        assert!(
            matches!(decide(&r, &own, on, Some(&failed), 5), Verdict::Wait(_)),
            "a clock set back"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finish_restarts_the_daemon_and_removes_the_request() {
        let dir = std::env::temp_dir().join(format!("crew-root-update-finish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let meta = std::fs::metadata(&dir).expect("meta");
        let me = (
            crew::platform::file_uid(&meta).expect("uid"),
            crew::platform::file_gid(&meta).expect("gid"),
        );
        let request = dir.join(crew::layout::UPDATE_REQUEST_FILE);
        let mut places = Places {
            state_dir: dir.clone(),
            request: request.clone(),
            crew: dir.join("crew"),
            record: dir.join("state.json"),
            lock: dir.join("lock"),
            prefix: None,
        };
        std::fs::write(&request, "{}").expect("request");
        let runner = Recording::default();
        let mut said = Vec::new();
        finish(&runner, &places, me, &mut |l| said.push(l.to_owned())).expect("finish");
        assert_eq!(runner.calls.borrow().clone(), ["systemctl restart crew-daemon.service"]);
        assert!(!request.exists(), "the request is gone");
        assert!(said.iter().any(|l| l == "restarting crew-daemon.service"), "{said:?}");

        // A staged root restarts offline; a failed restart is an error, and the request still goes.
        places.prefix = Some(PathBuf::from("/stage"));
        std::fs::write(&request, "{}").expect("request");
        let failing = Recording {
            answers: vec![(
                "systemctl",
                Ran {
                    code: Some(1),
                    stdout: String::new(),
                    stderr: "unit not found".to_owned(),
                },
            )],
            ..Recording::default()
        };
        let err = finish(&failing, &places, me, &mut |_| {}).expect_err("restart failed");
        assert!(err.to_string().contains("unit not found"), "{err}");
        assert_eq!(
            failing.calls.borrow().clone(),
            ["systemctl --root=/stage restart crew-daemon.service"]
        );
        assert!(!request.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
