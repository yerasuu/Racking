//! Updates the server announces (decision #128, task #130): `/whoami` and every
//! `/deliveries/wait` answer may carry `update: {version, target_known}` when the server holds a
//! newer `crew` for this machine's target (`X-Crew-Target`). The notice is only a version: what
//! gets installed is decided here and checked by `crew update`'s own machinery
//! (`update::update_at`), with the pinned key required.
//!
//! Applied only in a user install, only when the owner opted in (`[update] auto = true`), only
//! with a pinned key, only for a version newer than this build (a test build only with
//! `[update] pre = true`), never while the `claude` child runs a turn, and at most once an hour,
//! a failed attempt included (`EVERY_SECS`, kept in `UPDATE_STATE_FILE` across restarts). Once
//! `crew` is replaced the daemon drains as on a stop signal and starts the new binary
//! (`Ended::Updated`).
//!
//! A system install's binaries are root's (task #131): there the daemon never downloads or replaces
//! anything. Under the same rules (`auto`, strictly newer, a test build only with `[update] pre =
//! true`, not during a turn, once an hour) and only when root's updater is installed (a key at
//! `/etc/crew/update.pub`), it writes a request, `{version, requested_at}` and nothing else, to `UPDATE_REQUEST_FILE` in its
//! state directory and keeps working. Root's `crew root-update` (started by `crew-update.path`)
//! treats it as a hint, decides from its own crew.conf (a test build only with `pre` there too),
//! verifies and installs the signed release itself, then restarts this unit,
//! which drains through the SIGTERM path: the daemon is never down while it waits, and no job is
//! lost.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crew::client::Client;
use crew::config::UpdateSettings;
use crew::layout::{Install, Layout};
use crew::policy::journal;

use crate::update::{self, Channel, Signing, Version};

/// At most one attempt per this long, successful or not.
pub const EVERY_SECS: u64 = 3600;

/// The `update` field of `/whoami` and `/deliveries/wait`.
#[derive(Clone, Deserialize)]
pub struct Notice {
    pub version: String,
    #[serde(default)]
    pub target_known: bool,
}

/// What `UPDATE_STATE_FILE` keeps: the last attempt and how it went.
#[derive(Serialize, Deserialize)]
struct State {
    last_attempt: u64,
    version: String,
    result: String,
}

/// The update request of a system install's daemon: only what root needs as a hint. Root trusts
/// none of it (`root_update::request`).
#[derive(Serialize)]
struct Request<'a> {
    version: &'a str,
    requested_at: u64,
}

/// What the daemon does about one notice.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// Not newer than this build: nothing to say.
    Ignore,
    /// Not applied, for the reason given; said once per version and reason.
    Skip(String),
    /// Applied at a later pass: under an hour since the last attempt, or a turn runs.
    Later(String),
    Apply,
    /// A system install: ask root's updater for this version (`UPDATE_REQUEST_FILE`).
    Request,
}

/// What the decision depends on, apart from the notice.
pub struct Facts<'a> {
    pub install: Install,
    pub settings: UpdateSettings,
    /// Why no usable key is pinned, if none is.
    pub key: Result<(), &'a str>,
    pub own: &'a Version,
    pub last_attempt: Option<u64>,
    /// The daemon's `claude` child runs a turn.
    pub busy: bool,
    pub now: u64,
    /// A system install whose root updater is installed (`/etc/crew/update.pub` exists).
    pub root_updater: bool,
}

/// The rules of the module doc, in order. Pure, so each one is tested.
pub fn decide(f: &Facts<'_>, notice: &Notice) -> Decision {
    let Ok(version) = notice.version.parse::<Version>() else {
        return Decision::Skip(format!(
            "the server announced an update with an invalid version `{}`; ignored",
            notice.version.chars().take(64).collect::<String>().escape_debug()
        ));
    };
    if version <= *f.own {
        return Decision::Ignore;
    }
    if f.install == Install::Broken {
        return Decision::Skip(format!(
            "update {version} available; the root updater applies it (a system install's binaries are root's)"
        ));
    }
    if f.install == Install::System {
        return decide_system(f, notice, &version);
    }
    if !notice.target_known {
        return Decision::Skip(format!(
            "update {version} available, but the server does not know this machine's target; run `crew update`"
        ));
    }
    if version.is_prerelease() && !f.settings.pre {
        return Decision::Skip(format!(
            "test build {version} available; the daemon leaves it, since [update] pre is off"
        ));
    }
    if !f.settings.auto {
        return Decision::Skip(format!(
            "update {version} available; [update] auto is off, so the owner runs `crew update`"
        ));
    }
    if let Err(why) = f.key {
        return Decision::Skip(format!("update {version} available, not applied: {why}"));
    }
    if let Some(last) = f.last_attempt
        && f.now < last.saturating_add(EVERY_SECS)
    {
        return Decision::Later(format!(
            "update {version} available; the last attempt was less than an hour ago, next try from unix time {}",
            last.saturating_add(EVERY_SECS)
        ));
    }
    if f.busy {
        return Decision::Later(format!(
            "update {version} available; it waits for the claude child's turn to end"
        ));
    }
    Decision::Apply
}

/// `decide` in a system install: a request for root's updater, or why none.
fn decide_system(f: &Facts<'_>, notice: &Notice, version: &Version) -> Decision {
    if !f.root_updater {
        return Decision::Skip(format!(
            "update {version} available; no root updater is installed here (the owner runs sudo crew install \
             --system --update-key FILE, or installs the new crew with sudo crew install --system)"
        ));
    }
    if !notice.target_known {
        return Decision::Skip(format!(
            "update {version} available, but the server does not know this machine's target; not requested"
        ));
    }
    if version.is_prerelease() && !f.settings.pre {
        return Decision::Skip(format!(
            "test build {version} available; [update] pre is off, so the root updater is not asked for it"
        ));
    }
    if !f.settings.auto {
        return Decision::Skip(format!(
            "update {version} available; [update] auto is off, so the owner installs it (sudo crew install --system)"
        ));
    }
    if let Some(last) = f.last_attempt
        && f.now < last.saturating_add(EVERY_SECS)
    {
        return Decision::Later(format!(
            "update {version} available; the last request was less than an hour ago, next from unix time {}",
            last.saturating_add(EVERY_SECS)
        ));
    }
    if f.busy {
        return Decision::Later(format!(
            "update {version} available; the request waits for the claude child's turn to end"
        ));
    }
    Decision::Request
}

/// What the daemon's loop does next.
pub enum Next {
    Stay,
    /// `crew` was replaced by `version`: drain, then start it.
    Restart {
        version: String,
    },
}

pub struct AutoUpdate {
    install: Install,
    settings: UpdateSettings,
    /// Always `require: Some(true)`: the daemon installs only what the pinned key signed.
    signing: Signing,
    /// Why `signing` has no key: none pinned, or the pinned one cannot be used.
    no_key: Option<String>,
    state: Option<PathBuf>,
    /// The running binary, found at start (before any update renames a file over it).
    exe: Option<PathBuf>,
    /// The last line said, so a notice repeated every round is reported once.
    said: Option<String>,
    /// A system install: where the request for root's updater goes.
    request: Option<PathBuf>,
    /// A system install whose root updater is installed.
    root_updater: bool,
}

impl AutoUpdate {
    /// In a system install no key is read: the daemon there never updates, it only asks root.
    pub fn new(layout: &Layout, settings: UpdateSettings, exe: Option<PathBuf>) -> Self {
        let install = layout.install();
        let system = install == Install::System;
        // Root installs `crew-update.path` exactly when it installs the key, so the key's presence
        // says whether a request has a reader; root checks the key itself before using it.
        let root_updater = system && layout.update_key().is_ok_and(|p| p.is_file());
        let (key, no_key) = if install != Install::User || !settings.auto {
            (None, Some("no update key is used".to_owned()))
        } else {
            match update::pinned_key(layout) {
                Ok(Some(key)) => (Some(key), None),
                Ok(None) => (
                    None,
                    Some("[update] auto needs a pinned update key (crew update --set-key FILE)".to_owned()),
                ),
                Err(e) => (None, Some(format!("the pinned update key cannot be used ({e})"))),
            }
        };
        Self {
            install,
            settings,
            signing: Signing {
                key,
                require: Some(true),
            },
            no_key,
            state: layout.update_state().ok(),
            exe,
            said: None,
            request: if system { layout.update_request().ok() } else { None },
            root_updater,
        }
    }

    /// Looks at the latest notice (`None`: the server announced nothing) and applies it when the
    /// rules allow; `Restart` once `crew` itself was replaced.
    pub fn consider(&mut self, client: &Client, notice: Option<&Notice>, busy: bool) -> Next {
        let Some(notice) = notice else {
            return Next::Stay;
        };
        let Ok(own) = env!("CARGO_PKG_VERSION").parse::<Version>() else {
            return Next::Stay;
        };
        let now = journal::now();
        let no_key = match (&self.exe, &self.no_key) {
            (None, _) => Some("the running crew cannot be located"),
            (Some(_), why) => why.as_deref(),
        };
        let facts = Facts {
            install: self.install,
            settings: self.settings,
            key: no_key.map_or(Ok(()), Err),
            own: &own,
            last_attempt: self.last_attempt(),
            busy,
            now,
            root_updater: self.root_updater,
        };
        match decide(&facts, notice) {
            Decision::Ignore => Next::Stay,
            Decision::Skip(line) | Decision::Later(line) => {
                self.say_once(line);
                Next::Stay
            }
            Decision::Apply => self.apply(client, notice, &own, now),
            Decision::Request => {
                self.request(&notice.version, now);
                Next::Stay
            }
        }
    }

    /// Writes the request for root's updater (atomically, mode 600, the worker's) and keeps going:
    /// root restarts this daemon once the new binaries are in place.
    fn request(&mut self, version: &str, now: u64) {
        let Some(path) = self.request.as_deref() else {
            return;
        };
        let text = serde_json::to_string(&Request {
            version,
            requested_at: now,
        })
        .map_err(|e| e.to_string());
        match text.and_then(|t| journal::write_private(path, &t)) {
            Ok(()) => {
                self.save(now, version, "requested from the root updater");
                eprintln!(
                    "crew: daemon: update {version} available; asked the root updater for it ({}); this daemon \
                     keeps running until root restarts it",
                    path.display()
                );
            }
            Err(why) => {
                self.save(now, version, "the request could not be written");
                eprintln!("crew: daemon: update {version} available, but the request for root failed: {why}");
            }
        }
    }

    fn apply(&mut self, client: &Client, notice: &Notice, own: &Version, now: u64) -> Next {
        let Some(exe) = self.exe.clone() else {
            return Next::Stay;
        };
        // Recorded first, so a crash in the middle still counts as the hour's attempt.
        self.save(now, &notice.version, "started");
        eprintln!(
            "crew: daemon: applying update {} (this is {own}) announced by the server",
            notice.version
        );
        let channel = if self.settings.pre {
            Channel::Pre
        } else {
            Channel::Stable
        };
        let said = update::update_at(client, channel, &self.signing, &exe, &mut |line| {
            eprintln!("crew: daemon: {line}");
        });
        match said {
            Ok(update::Outcome {
                crew: Some(version),
                mcp,
            }) => {
                if let Err(e) = mcp {
                    eprintln!("crew: daemon: {e}");
                }
                self.save(now, &version, "updated");
                Next::Restart { version }
            }
            Ok(update::Outcome { crew: None, .. }) => {
                self.save(now, &notice.version, "nothing newer in the manifest");
                eprintln!(
                    "crew: daemon: the server announced {} but its manifest offers nothing newer for this machine; \
                     next try in an hour",
                    notice.version
                );
                Next::Stay
            }
            Err(e) => {
                let why = e.to_string().replace('\n', "; ");
                self.save(
                    now,
                    &notice.version,
                    &format!("failed: {}", why.chars().take(300).collect::<String>()),
                );
                eprintln!("crew: daemon: {why}; the daemon keeps running this crew, next try in an hour");
                Next::Stay
            }
        }
    }

    fn say_once(&mut self, line: String) {
        if self.said.as_ref() != Some(&line) {
            eprintln!("crew: daemon: {line}");
            self.said = Some(line);
        }
    }

    /// A missing or damaged record means no attempt is known.
    fn last_attempt(&self) -> Option<u64> {
        let text = std::fs::read_to_string(self.state.as_deref()?).ok()?;
        serde_json::from_str::<State>(&text).ok().map(|s| s.last_attempt)
    }

    fn save(&self, now: u64, version: &str, result: &str) {
        let Some(path) = self.state.as_deref() else {
            return;
        };
        let state = State {
            last_attempt: now,
            version: version.to_owned(),
            result: result.to_owned(),
        };
        let written = serde_json::to_string(&state)
            .map_err(|e| e.to_string())
            .and_then(|text| journal::write_private(path, &text));
        if let Err(why) = written {
            eprintln!("crew: daemon: cannot record the update attempt ({why})");
        }
    }
}

/// The running binary, before anything replaces it: `crew daemon` starts it again after an update.
pub fn running_exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e: String| panic!("{e}"))
    }

    fn notice(version: &str) -> Notice {
        Notice {
            version: version.to_owned(),
            target_known: true,
        }
    }

    fn opted_in() -> UpdateSettings {
        UpdateSettings {
            auto: true,
            pre: false,
            require_signature: None,
        }
    }

    fn facts(own: &Version) -> Facts<'_> {
        Facts {
            install: Install::User,
            settings: opted_in(),
            key: Ok(()),
            own,
            last_attempt: None,
            busy: false,
            now: 10_000,
            root_updater: false,
        }
    }

    #[test]
    fn only_a_newer_version_with_auto_and_a_key_is_applied() {
        let own = v("0.2.2");
        let f = facts(&own);
        assert_eq!(decide(&f, &notice("0.2.3")), Decision::Apply);
        assert_eq!(decide(&f, &notice("0.2.2")), Decision::Ignore, "equal");
        assert_eq!(decide(&f, &notice("0.2.1")), Decision::Ignore, "lower");
        assert_eq!(
            decide(&f, &notice("0.2.2-1")),
            Decision::Ignore,
            "a test build of this release"
        );
        assert!(matches!(decide(&f, &notice("latest")), Decision::Skip(l) if l.contains("invalid version")));

        let off = Facts {
            settings: UpdateSettings::default(),
            ..facts(&own)
        };
        assert!(matches!(decide(&off, &notice("0.2.3")), Decision::Skip(l) if l.contains("auto is off")));
        let no_key = Facts {
            key: Err("[update] auto needs a pinned update key"),
            ..facts(&own)
        };
        assert!(matches!(decide(&no_key, &notice("0.2.3")), Decision::Skip(l) if l.contains("needs a pinned")));
        let unknown = Notice {
            target_known: false,
            ..notice("0.2.3")
        };
        assert!(matches!(decide(&f, &unknown), Decision::Skip(l) if l.contains("target")));
    }

    #[test]
    fn test_builds_only_with_pre() {
        let own = v("0.2.2");
        assert!(matches!(decide(&facts(&own), &notice("0.2.3-1")), Decision::Skip(l) if l.contains("pre is off")));
        let pre = Facts {
            settings: UpdateSettings {
                pre: true,
                ..opted_in()
            },
            ..facts(&own)
        };
        assert_eq!(decide(&pre, &notice("0.2.3-1")), Decision::Apply);
        // A test build moves on to its stable release without `pre`.
        let testing = v("0.2.3-1");
        assert_eq!(decide(&facts(&testing), &notice("0.2.3")), Decision::Apply);
    }

    #[test]
    fn a_system_install_only_says_so() {
        let own = v("0.2.2");
        let broken = Facts {
            install: Install::Broken,
            root_updater: true,
            ..facts(&own)
        };
        match decide(&broken, &notice("0.3.0")) {
            Decision::Skip(line) => {
                assert_eq!(
                    line,
                    "update 0.3.0 available; the root updater applies it (a system install's binaries are root's)"
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(decide(&broken, &notice("0.2.2")), Decision::Ignore);
        // A system install with no root updater: said, never applied by the worker.
        let system = Facts {
            install: Install::System,
            ..facts(&own)
        };
        assert!(
            matches!(decide(&system, &notice("0.3.0")), Decision::Skip(l) if l.contains("no root updater is installed"))
        );
        assert_eq!(decide(&system, &notice("0.2.2")), Decision::Ignore);
    }

    #[test]
    fn a_system_install_with_the_root_updater_requests_and_never_applies() {
        let own = v("0.2.2");
        let f = Facts {
            install: Install::System,
            root_updater: true,
            ..facts(&own)
        };
        assert_eq!(decide(&f, &notice("0.3.0")), Decision::Request);
        assert_eq!(decide(&f, &notice("0.2.2")), Decision::Ignore, "not newer");
        assert!(matches!(decide(&f, &notice("0.3.0-1")), Decision::Skip(l) if l.contains("pre is off")));
        let off = Facts {
            settings: UpdateSettings::default(),
            ..f
        };
        assert!(matches!(decide(&off, &notice("0.3.0")), Decision::Skip(l) if l.contains("auto is off")));
        let f = Facts {
            install: Install::System,
            root_updater: true,
            ..facts(&own)
        };
        let unknown = Notice {
            target_known: false,
            ..notice("0.3.0")
        };
        assert!(matches!(decide(&f, &unknown), Decision::Skip(l) if l.contains("target")));
        let busy = Facts { busy: true, ..f };
        assert!(matches!(decide(&busy, &notice("0.3.0")), Decision::Later(l) if l.contains("turn")));
        let recent = Facts {
            install: Install::System,
            root_updater: true,
            last_attempt: Some(9_000),
            ..facts(&own)
        };
        assert!(matches!(decide(&recent, &notice("0.3.0")), Decision::Later(l) if l.contains("less than an hour")));
        // The key the worker cannot read is no reason: root checks its own key.
        let no_key = Facts {
            install: Install::System,
            root_updater: true,
            key: Err("no update key is used"),
            ..facts(&own)
        };
        assert_eq!(decide(&no_key, &notice("0.3.0")), Decision::Request);
    }

    #[test]
    fn a_system_install_requests_a_test_build_only_with_pre() {
        let own = v("0.2.2");
        let stable_only = Facts {
            install: Install::System,
            root_updater: true,
            ..facts(&own)
        };
        assert!(matches!(decide(&stable_only, &notice("0.3.0-1")), Decision::Skip(l) if l.contains("pre is off")));
        assert_eq!(decide(&stable_only, &notice("0.3.0")), Decision::Request);
        let pre = Facts {
            settings: UpdateSettings {
                pre: true,
                ..opted_in()
            },
            install: Install::System,
            root_updater: true,
            ..facts(&own)
        };
        assert_eq!(decide(&pre, &notice("0.3.0-1")), Decision::Request);
        assert_eq!(decide(&pre, &notice("0.3.0")), Decision::Request);
        assert_eq!(decide(&pre, &notice("0.2.2-1")), Decision::Ignore, "not newer");
        // `pre` changes nothing else: no root updater, auto off, a turn running.
        let no_root = Facts {
            root_updater: false,
            ..pre
        };
        assert!(matches!(decide(&no_root, &notice("0.3.0-1")), Decision::Skip(l) if l.contains("no root updater")));
        let off = Facts {
            settings: UpdateSettings {
                pre: true,
                ..UpdateSettings::default()
            },
            ..pre
        };
        assert!(matches!(decide(&off, &notice("0.3.0-1")), Decision::Skip(l) if l.contains("auto is off")));
        let busy = Facts { busy: true, ..pre };
        assert!(matches!(decide(&busy, &notice("0.3.0-1")), Decision::Later(l) if l.contains("turn")));
        // An installed test build moves on to its stable release without `pre`.
        let testing = v("0.3.0-1");
        let f = Facts {
            install: Install::System,
            root_updater: true,
            ..facts(&testing)
        };
        assert_eq!(decide(&f, &notice("0.3.0")), Decision::Request);
    }

    #[test]
    fn the_request_holds_the_version_and_time_only() {
        let dir = std::env::temp_dir().join(format!("crew-autoupdate-request-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let layout = Layout::user_in(&dir);
        let mut updater = AutoUpdate::new(&layout, opted_in(), None);
        assert!(
            updater.request.is_none() && !updater.root_updater,
            "a user install never requests"
        );
        let path = dir.join(crew::layout::UPDATE_REQUEST_FILE);
        updater.request = Some(path.clone());
        updater.request("0.3.0", 1234);
        let text = std::fs::read_to_string(&path).expect("request");
        assert_eq!(text, r#"{"version":"0.3.0","requested_at":1234}"#);
        updater.request("0.3.1-2", 1234);
        let text = std::fs::read_to_string(&path).expect("request");
        assert_eq!(
            text, r#"{"version":"0.3.1-2","requested_at":1234}"#,
            "the same two fields"
        );
        let meta = std::fs::metadata(&path).expect("meta");
        assert_eq!(
            crew::platform::file_mode(&meta).map(|m| m & 0o777).unwrap_or(0o600),
            0o600
        );
        assert_eq!(updater.last_attempt(), Some(1234), "counts as the hour's attempt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn at_most_one_attempt_an_hour_and_never_during_a_turn() {
        let own = v("0.2.2");
        let tried = |last: u64, now: u64| Facts {
            last_attempt: Some(last),
            now,
            ..facts(&own)
        };
        assert!(matches!(decide(&tried(10_000, 10_001), &notice("0.2.3")), Decision::Later(l) if l.contains("13600")));
        assert!(matches!(
            decide(&tried(10_000, 13_599), &notice("0.2.3")),
            Decision::Later(_)
        ));
        assert_eq!(decide(&tried(10_000, 13_600), &notice("0.2.3")), Decision::Apply);
        // A clock set back does not unlock it.
        assert!(matches!(
            decide(&tried(10_000, 5), &notice("0.2.3")),
            Decision::Later(_)
        ));
        let busy = Facts {
            busy: true,
            ..facts(&own)
        };
        assert!(matches!(decide(&busy, &notice("0.2.3")), Decision::Later(l) if l.contains("turn")));
    }

    #[test]
    fn no_key_means_no_update_and_the_record_survives_restarts() {
        let dir = std::env::temp_dir().join(format!("crew-autoupdate-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let layout = Layout::user_in(&dir);
        let updater = AutoUpdate::new(&layout, opted_in(), Some(dir.join("crew")));
        assert!(updater.signing.key.is_none());
        assert!(
            updater
                .no_key
                .as_deref()
                .is_some_and(|w| w.contains("needs a pinned update key"))
        );
        assert_eq!(updater.last_attempt(), None);
        updater.save(1234, "0.3.0", "failed: x");
        let again = AutoUpdate::new(&layout, opted_in(), None);
        assert_eq!(again.last_attempt(), Some(1234), "kept across restarts");
        std::fs::write(dir.join(crew::layout::UPDATE_STATE_FILE), "{").expect("damage");
        assert_eq!(again.last_attempt(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
