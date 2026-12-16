//! Updates the server announces (decision #128, task #130): `/whoami` and every
//! `/deliveries/wait` answer may carry `update: {version, target_known}` when the server holds a
//! newer `rack` for this machine's target (`X-Rack-Target`). The notice is only a version: what
//! gets installed is decided here and checked by `rack update`'s own machinery
//! (`update::update_at`), with the pinned key required.
//!
//! Applied only in a user install, only when the owner opted in (`[update] auto = true`), only
//! with a pinned key, only for a version newer than this build (a test build only with
//! `[update] pre = true`), never while the `claude` child runs a turn, and at most once an hour,
//! a failed attempt included (`EVERY_SECS`, kept in `UPDATE_STATE_FILE` across restarts). Once
//! `rack` is replaced the daemon drains as on a stop signal and starts the new binary
//! (`Ended::Updated`). A system install's binaries are root's: there the daemon only says that
//! an update is available, and does nothing else.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use rack::client::Client;
use rack::config::UpdateSettings;
use rack::layout::{Install, Layout};
use rack::policy::journal;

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
    if f.install != Install::User {
        return Decision::Skip(format!(
            "update {version} available; the root updater applies it (a system install's binaries are root's)"
        ));
    }
    if !notice.target_known {
        return Decision::Skip(format!(
            "update {version} available, but the server does not know this machine's target; run `rack update`"
        ));
    }
    if version.is_prerelease() && !f.settings.pre {
        return Decision::Skip(format!(
            "test build {version} available; the daemon leaves it, since [update] pre is off"
        ));
    }
    if !f.settings.auto {
        return Decision::Skip(format!(
            "update {version} available; [update] auto is off, so the owner runs `rack update`"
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

/// What the daemon's loop does next.
pub enum Next {
    Stay,
    /// `rack` was replaced by `version`: drain, then start it.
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
}

impl AutoUpdate {
    /// In a system install nothing is read: the daemon there never updates.
    pub fn new(layout: &Layout, settings: UpdateSettings, exe: Option<PathBuf>) -> Self {
        let install = layout.install();
        let (key, no_key) = if install != Install::User || !settings.auto {
            (None, Some("no update key is used".to_owned()))
        } else {
            match update::pinned_key(layout) {
                Ok(Some(key)) => (Some(key), None),
                Ok(None) => (
                    None,
                    Some("[update] auto needs a pinned update key (rack update --set-key FILE)".to_owned()),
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
        }
    }

    /// Looks at the latest notice (`None`: the server announced nothing) and applies it when the
    /// rules allow; `Restart` once `rack` itself was replaced.
    pub fn consider(&mut self, client: &Client, notice: Option<&Notice>, busy: bool) -> Next {
        let Some(notice) = notice else {
            return Next::Stay;
        };
        let Ok(own) = env!("CARGO_PKG_VERSION").parse::<Version>() else {
            return Next::Stay;
        };
        let now = journal::now();
        let no_key = match (&self.exe, &self.no_key) {
            (None, _) => Some("the running rack cannot be located"),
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
        };
        match decide(&facts, notice) {
            Decision::Ignore => Next::Stay,
            Decision::Skip(line) | Decision::Later(line) => {
                self.say_once(line);
                Next::Stay
            }
            Decision::Apply => self.apply(client, notice, &own, now),
        }
    }

    fn apply(&mut self, client: &Client, notice: &Notice, own: &Version, now: u64) -> Next {
        let Some(exe) = self.exe.clone() else {
            return Next::Stay;
        };
        // Recorded first, so a crash in the middle still counts as the hour's attempt.
        self.save(now, &notice.version, "started");
        eprintln!(
            "rack: daemon: applying update {} (this is {own}) announced by the server",
            notice.version
        );
        let channel = if self.settings.pre {
            Channel::Pre
        } else {
            Channel::Stable
        };
        let said = update::update_at(client, channel, &self.signing, &exe, &mut |line| {
            eprintln!("rack: daemon: {line}");
        });
        match said {
            Ok(update::Outcome {
                rack: Some(version),
                mcp,
            }) => {
                if let Err(e) = mcp {
                    eprintln!("rack: daemon: {e}");
                }
                self.save(now, &version, "updated");
                Next::Restart { version }
            }
            Ok(update::Outcome { rack: None, .. }) => {
                self.save(now, &notice.version, "nothing newer in the manifest");
                eprintln!(
                    "rack: daemon: the server announced {} but its manifest offers nothing newer for this machine; \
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
                eprintln!("rack: daemon: {why}; the daemon keeps running this rack, next try in an hour");
                Next::Stay
            }
        }
    }

    fn say_once(&mut self, line: String) {
        if self.said.as_ref() != Some(&line) {
            eprintln!("rack: daemon: {line}");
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
            eprintln!("rack: daemon: cannot record the update attempt ({why})");
        }
    }
}

/// The running binary, before anything replaces it: `rack daemon` starts it again after an update.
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
        for install in [Install::System, Install::Broken] {
            let f = Facts { install, ..facts(&own) };
            match decide(&f, &notice("0.3.0")) {
                Decision::Skip(line) => {
                    assert_eq!(
                        line,
                        "update 0.3.0 available; the root updater applies it (a system install's binaries are root's)"
                    );
                }
                other => panic!("{other:?}"),
            }
            assert_eq!(decide(&f, &notice("0.2.2")), Decision::Ignore);
        }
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
        let dir = std::env::temp_dir().join(format!("rack-autoupdate-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let layout = Layout::user_in(&dir);
        let updater = AutoUpdate::new(&layout, opted_in(), Some(dir.join("rack")));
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
        std::fs::write(dir.join(rack::layout::UPDATE_STATE_FILE), "{").expect("damage");
        assert_eq!(again.last_attempt(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
