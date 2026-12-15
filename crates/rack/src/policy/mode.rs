//! The worker's mode (`rack mode`): one switch, read by the hook on every tool call and by
//! `rack policy decide` on every task, that says how much this machine's agent does on its own.
//! It lives in `mode.json` in the config directory; only `rack mode` writes it, and the hook
//! denies `rack mode` to the agent (`super::protected`). See `docs/commands/mode.md`.
//!
//! Reading fails closed: a file that exists but cannot be read or is invalid is `off`.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::journal;
use super::limits::Limit;

/// The longest `open` may last: it allows everything, so it never outlives a day.
pub const OPEN_MAX_SECS: u64 = 24 * 3600;
/// The longest any other mode may be set for with `--for`.
pub const FOR_MAX_SECS: u64 = 365 * 24 * 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// No task is accepted; the hook allows only the read-only `rack` protocol.
    Off,
    /// The profiles of `policy.toml`, with its own `no_profile`.
    Profile,
    /// `Profile` with `no_profile = "ask"`: outside a profile the owner is asked.
    Supervised,
    /// The default: everything except the protected set, no prompts, no policy needed.
    Auto,
    /// Everything, for a limited time; then `Auto`.
    Open,
}

impl Mode {
    pub const ALL: [Mode; 5] = [Mode::Off, Mode::Profile, Mode::Supervised, Mode::Auto, Mode::Open];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Profile => "profile",
            Mode::Supervised => "supervised",
            Mode::Auto => "auto",
            Mode::Open => "open",
        }
    }

    /// One line for `rack mode list`.
    #[must_use]
    pub fn summary(self) -> &'static str {
        match self {
            Mode::Off => "accept no task; deny every tool call but the read-only rack protocol",
            Mode::Profile => "only what the active profile of policy.toml allows; outside it, its no_profile",
            Mode::Supervised => "like profile, but outside a profile the owner is asked",
            Mode::Auto => "the default: allow every tool call except the protected set, no prompts",
            Mode::Open => "allow everything (still audited), for at most 24h with --for; then auto",
        }
    }

    /// Whether `self` allows at most what `than` allows, whatever the policy says. Modes are only
    /// partly ordered: `off` narrows every mode and every mode narrows `open`; `profile` narrows
    /// `supervised` (the same profiles, with `no_profile` its own instead of `ask`). `auto` and the
    /// profile modes do not narrow each other: a profile may allow what `auto`'s protected set
    /// denies, and `auto` allows what no profile names.
    #[must_use]
    pub fn narrows(self, than: Mode) -> bool {
        self == than || self == Mode::Off || than == Mode::Open || (self == Mode::Profile && than == Mode::Supervised)
    }

    /// Whether the mode works from the profiles of `policy.toml`.
    #[must_use]
    pub fn uses_profiles(self) -> bool {
        matches!(self, Mode::Profile | Mode::Supervised)
    }
}

impl FromStr for Mode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        Mode::ALL
            .into_iter()
            .find(|m| m.as_str() == s)
            .ok_or_else(|| format!("unknown mode `{s}`; modes: off, profile, supervised, auto, open"))
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `mode.json` as `rack mode set` writes it. Times are Unix seconds.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stored {
    pub mode: Mode,
    pub set_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// The mode after `expires_at`; absent means `auto`. Never `open`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub then: Option<Mode>,
    /// The owner's limits (`super::limits`), layered on whatever mode is in force, the one after
    /// `expires_at` included; they stay until removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<Limit>,
    /// The `[modes.NAME]` recipe of `policy.toml` the mode and limits came from, for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<String>,
}

/// How far in the future `set_at` may lie (clock skew) before the file counts as forged.
pub(crate) const SKEW_SECS: u64 = 300;

/// The mode in force now, and why when it is not the one stored.
#[derive(Debug, PartialEq, Eq)]
pub struct Effective {
    pub mode: Mode,
    /// When the owner set it; `None` for the default and for a fallback.
    pub set_at: Option<u64>,
    pub expires_at: Option<u64>,
    /// The mode after `expires_at` (`auto` when `None`).
    pub then: Option<Mode>,
    /// Why this is not what `mode.json` says (expired, damaged...); `None` when it is.
    pub fallback: Option<String>,
    /// The owner's limits in force; none when the file is absent or unusable.
    pub limits: Vec<Limit>,
    pub recipe: Option<String>,
}

impl Effective {
    fn plain(mode: Mode) -> Self {
        Self {
            mode,
            set_at: None,
            expires_at: None,
            then: None,
            fallback: None,
            limits: Vec::new(),
            recipe: None,
        }
    }

    pub(crate) fn fallback(mode: Mode, why: String) -> Self {
        Self {
            fallback: Some(why),
            ..Self::plain(mode)
        }
    }
}

pub fn mode_path(dir: &Path) -> PathBuf {
    dir.join(crate::layout::MODE_FILE)
}

/// The effective mode at `now`: absent file `auto`; expired the mode it names for after (`auto`
/// by default); a link, an unreadable, damaged or invalid file, or one set in the future `off`,
/// since then nobody can tell what the owner chose (`rack mode` writes a plain file, never a link).
/// The owner's limits hold in every case but the last, where `off` already denies what they could.
#[must_use]
pub fn read(path: &Path, now: u64) -> Effective {
    let stored = match load(path, now) {
        Ok(Some(s)) => s,
        Ok(None) => return Effective::plain(Mode::Auto),
        Err(why) => return Effective::fallback(Mode::Off, why),
    };
    match stored.expires_at {
        Some(at) if at <= now => {
            let then = stored.then.unwrap_or(Mode::Auto);
            Effective {
                limits: stored.limits,
                recipe: stored.recipe,
                ..Effective::fallback(then, format!("mode {} expired at {}; now {then}", stored.mode, utc(at)))
            }
        }
        expires_at => Effective {
            mode: stored.mode,
            set_at: Some(stored.set_at),
            expires_at,
            then: stored.then,
            fallback: None,
            limits: stored.limits,
            recipe: stored.recipe,
        },
    }
}

/// `mode.json` as stored, `None` when there is none.
///
/// # Errors
///
/// Why the file is unusable (which `read` turns into `off`): a link, unreadable, damaged, invalid,
/// or set in the future.
pub fn load(path: &Path, now: u64) -> Result<Option<Stored>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        Ok(meta) if !meta.is_file() => {
            return Err(format!(
                "{} is not a plain file (a link?); set the mode again with rack mode set",
                path.display()
            ));
        }
        Ok(_) => {}
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let stored: Stored = serde_json::from_str(&text).map_err(|e| {
        format!(
            "{} is damaged ({e}); set the mode again with rack mode set",
            path.display()
        )
    })?;
    validate(&stored).map_err(|e| format!("{} is invalid: {e}", path.display()))?;
    if stored.set_at > now.saturating_add(SKEW_SECS) {
        return Err(format!(
            "{} is invalid: it was set in the future ({})",
            path.display(),
            utc(stored.set_at)
        ));
    }
    Ok(Some(stored))
}

fn validate(s: &Stored) -> Result<(), String> {
    for l in &s.limits {
        l.validate()?;
    }
    if let Some(r) = &s.recipe {
        super::recipe_name(r)?;
    }
    if s.then == Some(Mode::Open) {
        return Err("open is never what a mode falls back to".to_owned());
    }
    match (s.mode, s.expires_at) {
        (Mode::Open, None) => Err("open needs an expiry (--for)".to_owned()),
        (Mode::Open, Some(at)) if at.saturating_sub(s.set_at) > OPEN_MAX_SECS => {
            Err("open may last 24h at most".to_owned())
        }
        (_, Some(at)) if at <= s.set_at => Err("expires_at is not after set_at".to_owned()),
        _ => Ok(()),
    }
}

/// What `rack mode set MODE [--for SECS]` stores at `now`, while `before` is in force. A stricter
/// mode (`off`, `profile`, `supervised`) set for a while falls back to `before` (`auto` if that was
/// `open`), so a pause does not loosen anything when it ends; `auto` and `open` fall back to `auto`.
///
/// # Errors
///
/// `open` without a duration or for more than 24h, a zero duration, or one beyond a year.
pub fn plan(mode: Mode, for_secs: Option<u64>, now: u64, before: Mode) -> Result<Stored, String> {
    let limit = if mode == Mode::Open {
        OPEN_MAX_SECS
    } else {
        FOR_MAX_SECS
    };
    match for_secs {
        None if mode == Mode::Open => {
            return Err("open allows everything, so it needs --for DURATION (at most 24h)".to_owned());
        }
        Some(0) => return Err("--for must be above 0".to_owned()),
        Some(s) if s > limit => {
            return Err(format!("{mode} may be set for {} at most", duration(limit)));
        }
        _ => {}
    }
    let stricter = matches!(mode, Mode::Off | Mode::Profile | Mode::Supervised);
    let then = (for_secs.is_some() && stricter && before != Mode::Open && before != Mode::Auto).then_some(before);
    let stored = Stored {
        mode,
        set_at: now,
        expires_at: for_secs.map(|s| now + s),
        then,
        limits: Vec::new(),
        recipe: None,
    };
    validate(&stored)?;
    Ok(stored)
}

/// `list` plus `more`, without repeating a limit already there.
#[must_use]
pub fn merge(mut list: Vec<Limit>, more: Vec<Limit>) -> Vec<Limit> {
    for l in more {
        if !list.iter().any(|old| old.same(&l)) {
            list.push(l);
        }
    }
    list
}

/// How long a writer of `mode.json` waits for another one to finish.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Takes the exclusive lock every writer of `mode.json` holds across its whole read, decision
/// and write (`mode.json.lock` next to it, mode 600), so a concurrent `limit add` can never write
/// back a state read before the owner's `off`. Released when the file is dropped.
///
/// # Errors
///
/// The lock file cannot be opened or locked, or another writer held it for `LOCK_WAIT`: then
/// nothing may be written.
pub fn lock(dir: &Path) -> Result<std::fs::File, String> {
    let path = dir.join(crate::layout::MODE_LOCK);
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    crate::platform::private_mode(&mut opts);
    let file = opts
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    wait_lock(file, &path)
}

/// Locks `file` (standing for `path` in messages), waiting `LOCK_WAIT` for another holder.
///
/// # Errors
///
/// Another writer held it for `LOCK_WAIT`, or it cannot be locked.
pub(crate) fn wait_lock(file: std::fs::File, path: &Path) -> Result<std::fs::File, String> {
    let start = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < LOCK_WAIT => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(format!(
                    "{} is held by another rack mode for over {}s; nothing was written, try again",
                    path.display(),
                    LOCK_WAIT.as_secs()
                ));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(format!("cannot lock {}: {e}; nothing was written", path.display()));
            }
        }
    }
}

/// Writes `mode.json` atomically, mode 600. Callers hold `lock`.
///
/// # Errors
///
/// The file could not be written.
pub fn write(path: &Path, stored: &Stored) -> Result<(), String> {
    let text = serde_json::to_string(stored).map_err(|e| e.to_string())?;
    journal::write_private(path, &text)
}

/// Writes the system install's `mode.json` (as root): a temp file next to it, synced, made mode
/// 644 so the worker can read it, renamed over it and the directory synced, so a reader never sees
/// half a file and a crash leaves the old one or the new one. Root writes it, so root owns it.
/// Callers hold the lock.
///
/// # Errors
///
/// The file could not be written.
pub fn write_shared(path: &Path, stored: &Stored) -> Result<(), String> {
    let text = serde_json::to_string(stored).map_err(|e| e.to_string())?;
    journal::write_atomic(path, &text, 0o644)?;
    match path.parent() {
        Some(dir) => crate::platform::sync_dir(dir).map_err(|e| format!("cannot sync {}: {e}", dir.display())),
        None => Ok(()),
    }
}

/// `30m`, `2h`, `1d`, `90s`: a positive whole number and one unit.
///
/// # Errors
///
/// Anything else.
pub fn parse_duration(text: &str) -> Result<u64, String> {
    let bad = || format!("`{text}` is not a duration like 30m, 2h or 1d");
    let unit_at = text.len().checked_sub(1).ok_or_else(bad)?;
    let (number, unit) = text.split_at(unit_at);
    let scale = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err(bad()),
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|n| *n > 0)
        .ok_or_else(bad)
}

/// `1d 2h 3m`, for what is left of a mode.
#[must_use]
pub fn duration(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60, secs % 60);
    let parts: Vec<String> = [(d, "d"), (h, "h"), (m, "m")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, u)| format!("{n}{u}"))
        .collect();
    if parts.is_empty() {
        format!("{s}s")
    } else {
        parts.join(" ")
    }
}

/// `2026-12-12 10:30:00 UTC` for Unix seconds (proleptic Gregorian calendar).
#[must_use]
pub fn utc(secs: u64) -> String {
    let days = secs / 86400;
    let rem = secs % 86400;
    // Howard Hinnant's days-to-civil, for days since 1970-01-01.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::policy::tests::Fixture;

    #[test]
    fn no_file_is_auto_and_damage_is_off() {
        let f = Fixture::new("mode-read");
        let path = mode_path(&f.conf);
        assert_eq!(read(&path, 10), Effective::plain(Mode::Auto));
        fs::write(&path, "{").expect("damage");
        let e = read(&path, 10);
        assert_eq!(e.mode, Mode::Off);
        assert!(e.fallback.as_deref().is_some_and(|r| r.contains("damaged")), "{e:?}");
        fs::write(&path, r#"{"mode":"sideways","set_at":1}"#).expect("unknown");
        assert_eq!(read(&path, 10).mode, Mode::Off);
        fs::write(&path, r#"{"mode":"open","set_at":1}"#).expect("open without ttl");
        let e = read(&path, 10);
        assert_eq!(e.mode, Mode::Off);
        assert!(e.fallback.as_deref().is_some_and(|r| r.contains("expiry")), "{e:?}");
        fs::write(&path, r#"{"mode":"open","set_at":1,"expires_at":999999}"#).expect("open too long");
        assert_eq!(read(&path, 10).mode, Mode::Off);
    }

    #[test]
    fn written_modes_read_back_and_expire_to_auto() {
        let f = Fixture::new("mode-write");
        let path = mode_path(&f.conf);
        let open = plan(Mode::Open, Some(3600), 100, Mode::Auto).expect("open");
        write(&path, &open).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).expect("mode").permissions().mode() & 0o777, 0o600);
        }
        let now = read(&path, 200);
        assert_eq!(
            (now.mode, now.set_at, now.expires_at),
            (Mode::Open, Some(100), Some(3700))
        );
        assert_eq!(read(&path, 200).mode, Mode::Open);
        let later = read(&path, 3700);
        assert_eq!(later.mode, Mode::Auto);
        assert!(
            later.fallback.as_deref().is_some_and(|r| r.contains("open expired")),
            "{later:?}"
        );
        write(&path, &plan(Mode::Profile, None, 5, Mode::Auto).expect("profile")).expect("write");
        assert_eq!(read(&path, u64::MAX).mode, Mode::Profile, "no expiry, no end");
    }

    #[test]
    fn links_future_times_and_fallbacks() {
        let f = Fixture::new("mode-links");
        let path = mode_path(&f.conf);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(f.conf.join("nowhere.json"), &path).expect("dangling");
            assert_eq!(read(&path, 10).mode, Mode::Off, "a dangling link is not an absent file");
            fs::write(f.conf.join("real.json"), r#"{"mode":"auto","set_at":1}"#).expect("real");
            fs::remove_file(&path).expect("unlink");
            std::os::unix::fs::symlink(f.conf.join("real.json"), &path).expect("link");
            assert_eq!(read(&path, 10).mode, Mode::Off, "rack mode never writes a link");
            fs::remove_file(&path).expect("unlink");
        }
        fs::write(&path, r#"{"mode":"open","set_at":100000,"expires_at":100100}"#).expect("future");
        let e = read(&path, 10);
        assert_eq!(e.mode, Mode::Off);
        assert!(e.fallback.as_deref().is_some_and(|r| r.contains("future")), "{e:?}");
        let pause = plan(Mode::Off, Some(60), 10, Mode::Supervised).expect("off for a minute");
        assert_eq!(pause.then, Some(Mode::Supervised));
        write(&path, &pause).expect("write");
        assert_eq!(read(&path, 20).mode, Mode::Off);
        assert_eq!(read(&path, 70).mode, Mode::Supervised, "back to what it was");
        assert_eq!(
            plan(Mode::Off, Some(60), 10, Mode::Open).expect("off").then,
            None,
            "never back to open"
        );
        assert_eq!(plan(Mode::Auto, Some(60), 10, Mode::Off).expect("auto").then, None);
        fs::write(&path, r#"{"mode":"off","set_at":1,"expires_at":5,"then":"open"}"#).expect("then open");
        assert_eq!(
            read(&path, 10).mode,
            Mode::Off,
            "a file asking for open later is invalid"
        );
    }

    #[test]
    fn expiry_and_skew_boundaries() {
        let f = Fixture::new("mode-edges");
        let path = mode_path(&f.conf);
        let day = OPEN_MAX_SECS;
        fs::write(
            &path,
            format!(r#"{{"mode":"open","set_at":1000,"expires_at":{}}}"#, 1000 + day),
        )
        .expect("day");
        assert_eq!(
            read(&path, 1000 + day - 1).mode,
            Mode::Open,
            "the last second is still open"
        );
        assert_eq!(read(&path, 1000 + day).mode, Mode::Auto, "expires_at itself is past");
        fs::write(
            &path,
            format!(r#"{{"mode":"open","set_at":1000,"expires_at":{}}}"#, 1001 + day),
        )
        .expect("day+1");
        assert_eq!(read(&path, 1000).mode, Mode::Off, "a second over a day is invalid");
        fs::write(&path, r#"{"mode":"auto","set_at":1000,"expires_at":1000}"#).expect("empty span");
        assert_eq!(read(&path, 1000).mode, Mode::Off);
        fs::write(&path, format!(r#"{{"mode":"auto","set_at":{}}}"#, 1000 + SKEW_SECS)).expect("skew");
        assert_eq!(read(&path, 1000).mode, Mode::Auto, "clock skew within the margin");
        fs::write(&path, format!(r#"{{"mode":"auto","set_at":{}}}"#, 1001 + SKEW_SECS)).expect("future");
        assert_eq!(read(&path, 1000).mode, Mode::Off);
        fs::write(
            &path,
            format!(r#"{{"mode":"off","set_at":1,"expires_at":{}}}"#, u64::MAX),
        )
        .expect("max");
        assert_eq!(
            read(&path, u64::MAX - 1).mode,
            Mode::Off,
            "no overflow at the end of time"
        );
    }

    #[test]
    fn open_needs_a_ttl_of_at_most_a_day() {
        assert!(plan(Mode::Open, None, 0, Mode::Auto).is_err());
        assert!(plan(Mode::Open, Some(OPEN_MAX_SECS + 1), 0, Mode::Auto).is_err());
        assert!(plan(Mode::Open, Some(OPEN_MAX_SECS), 0, Mode::Auto).is_ok());
        assert!(plan(Mode::Off, Some(0), 0, Mode::Auto).is_err());
        assert!(plan(Mode::Auto, Some(OPEN_MAX_SECS * 3), 0, Mode::Auto).is_ok());
        assert!(plan(Mode::Auto, Some(FOR_MAX_SECS + 1), 0, Mode::Auto).is_err());
    }

    #[test]
    fn limits_and_recipe_round_trip_and_bad_limits_mean_off() {
        let dir = std::env::temp_dir().join(format!("rack-mode-limits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = mode_path(&dir);
        let mut stored = plan(Mode::Supervised, Some(60), 1000, Mode::Profile).expect("plan");
        stored.limits = vec![
            "fs-write=/srv/p,/tmp".parse().expect("l"),
            "net=none".parse().expect("l"),
        ];
        stored.recipe = Some("dev".to_owned());
        write(&path, &stored).expect("write");
        assert_eq!(load(&path, 1000).expect("load"), Some(stored));
        let m = read(&path, 1000);
        assert_eq!(
            (m.mode, m.limits.len(), m.recipe.as_deref()),
            (Mode::Supervised, 2, Some("dev"))
        );
        let later = read(&path, 2000);
        assert_eq!(
            (later.mode, later.limits.len()),
            (Mode::Profile, 2),
            "limits outlive the expiry"
        );
        let text = std::fs::read_to_string(&path).expect("text");
        assert!(
            text.contains(r#""limits":[{"kind":"fs-write","values":["/srv/p","/tmp"]}"#),
            "{text}"
        );
        for bad in [
            r#"{"mode":"auto","set_at":1,"limits":[{"kind":"fs-write","values":["rel"]}]}"#,
            r#"{"mode":"auto","set_at":1,"limits":[{"kind":"teleport","values":[]}]}"#,
            r#"{"mode":"auto","set_at":1,"limits":[{"kind":"net","values":["none"],"x":1}]}"#,
            r#"{"mode":"auto","set_at":1,"recipe":"auto"}"#,
        ] {
            std::fs::write(&path, bad).expect("bad");
            let m = read(&path, 1000);
            assert_eq!((m.mode, m.limits.len()), (Mode::Off, 0), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn durations_and_names() {
        assert_eq!(parse_duration("30m"), Ok(1800));
        assert_eq!(parse_duration("2h"), Ok(7200));
        assert_eq!(parse_duration("1d"), Ok(86400));
        for bad in ["", "h", "0h", "2", "-2h", "2 h", "1.5h", "2w", "99999999999999999999d"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
        assert_eq!(duration(90061), "1d 1h 1m");
        assert_eq!(duration(42), "42s");
        assert_eq!("supervised".parse(), Ok(Mode::Supervised));
        assert!("Auto".parse::<Mode>().is_err());
        assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc(1_798_761_600 + 3661), "2027-01-01 01:01:01 UTC");
    }
}
