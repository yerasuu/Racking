//! The system install of decision #101: `/etc/crew/install.toml`, root's, says that `crew` serves
//! a separate worker user whose mode and policy live where that user cannot write. This module
//! reads it and `/etc/crew/environments.toml` (the machines where the worker may get full sudo),
//! strictly: an unknown key, a relative path or a loose owner is refused, never guessed around.
//! Both paths are fixed (moved only by a debug build's `CREW_TEST_ROOT`), never taken from the
//! environment or a job. Nothing here writes; `crew install --system` writes `install.toml` and
//! checks it with `parse_install` and `this_machine` before it does.

use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use toml::value::Datetime;

use super::Sudo;
use super::facts::{Facts, Kind, SystemRoot};

pub const INSTALL_FILE: &str = "/etc/crew/install.toml";
pub const ENVIRONMENTS_FILE: &str = "/etc/crew/environments.toml";
const DEFAULT_POLICY_DIR: &str = "/etc/crew";
const DEFAULT_STATE_DIR: &str = "/var/lib/crew";
const DEFAULT_BIN_DIR: &str = "/usr/local/bin";

/// `install.toml`, checked. Paths are as written (absolute, no `..`); `Layout` puts them under the
/// test root when there is one.
#[derive(Debug, PartialEq, Eq)]
pub struct SystemInstall {
    pub worker_user: String,
    /// Never 0: the worker is never root.
    pub worker_uid: u32,
    /// What the file asks; `grant` decides what this machine gets.
    pub sudo: Sudo,
    /// Always set when `sudo` is `Full`.
    pub environment: Option<String>,
    pub policy_dir: PathBuf,
    pub state_dir: PathBuf,
    pub bin_dir: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// No `install.toml`: the user install.
    Absent,
    /// It exists but fails a check or does not parse: why.
    Broken(String),
    Install(SystemInstall),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawInstall {
    version: u32,
    mode: String,
    worker_user: String,
    worker_uid: u32,
    sudo: String,
    #[serde(default)]
    environment: Option<String>,
    installed_at: Datetime,
    #[serde(default)]
    bin_dir: Option<PathBuf>,
    #[serde(default)]
    policy_dir: Option<PathBuf>,
    #[serde(default)]
    state_dir: Option<PathBuf>,
    installer_version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEnvironments {
    #[serde(default)]
    environment: Vec<RawEnvironment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEnvironment {
    name: String,
    hostname: String,
    machine_id: String,
    purpose: String,
    #[serde(default)]
    expires: Option<Datetime>,
}

/// One machine of `environments.toml`, checked.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Environment {
    pub(crate) name: String,
    pub(crate) hostname: String,
    pub(crate) machine_id: String,
    /// The first second (Unix, UTC) it no longer counts: the day after `expires`.
    pub(crate) expires_at: Option<u64>,
    /// `expires` as written, for messages.
    expires: Option<String>,
}

/// Reads `install.toml` under `root`: absent, broken (why), or the install. The file must be a
/// regular file (not a link) owned by root, not writable by group or others, in directories that
/// are root's and not writable by group or others up to `/`, since whoever can replace it decides
/// which user is the worker and where its mode lives.
pub(crate) fn read_install(facts: &dyn Facts, root: &SystemRoot) -> Found {
    let path = root.path(Path::new(INSTALL_FILE));
    match facts.lstat(&path) {
        // A system install from before the rename to crewwire that `crew install --system` has not
        // moved yet (an old root updater may have installed this binary as `rack`): its worker must
        // not take the machine for a user install, where it would own its policy and mode.
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && facts
                    .lstat(&root.path(Path::new(crate::legacy::system::INSTALL_FILE)))
                    .is_ok() =>
        {
            return Found::Broken(format!(
                "the system install from before the rename to crewwire ({}) is not migrated yet: run \
                 sudo crew install --system",
                crate::legacy::system::INSTALL_FILE
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Found::Absent,
        Err(e) => return Found::Broken(format!("cannot inspect {}: {e}", path.display())),
        Ok(_) => {}
    }
    if let Err(why) = root_owned(facts, root, &path) {
        return Found::Broken(why);
    }
    match facts.read(&path) {
        Ok(text) => parse_install(&text).map_or_else(
            |why| Found::Broken(format!("{}: {why}", path.display())),
            Found::Install,
        ),
        Err(e) => Found::Broken(format!("cannot read {}: {e}", path.display())),
    }
}

/// Why `path` is not a root file the worker may obey, if it is not: a link or not a regular file,
/// another owner than `root.uid()`, group or other write permission, or a directory above it (up
/// to `root.top()`) that is not root's or that group or others may write. Group read is fine: the
/// worker reads its policy through its group.
///
/// # Errors
///
/// The first problem found, naming the file or directory.
pub(crate) fn root_owned(facts: &dyn Facts, root: &SystemRoot, path: &Path) -> Result<(), String> {
    let uid = root.uid();
    let meta = facts
        .lstat(path)
        .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
    match meta.kind {
        Kind::File => {}
        Kind::Link => {
            return Err(format!(
                "{} is a link: a root file must be a regular file",
                path.display()
            ));
        }
        Kind::Dir | Kind::Other => return Err(format!("{} is not a regular file", path.display())),
    }
    if meta.uid != uid {
        return Err(format!(
            "{} is owned by uid {}, not root (uid {uid})",
            path.display(),
            meta.uid
        ));
    }
    if meta.mode & 0o022 != 0 {
        return Err(format!(
            "{} has mode {:o}: group and others may not write it (chmod go-w)",
            path.display(),
            meta.mode
        ));
    }
    for dir in path.ancestors().skip(1) {
        let m = facts
            .stat(dir)
            .map_err(|e| format!("cannot inspect {}: {e}", dir.display()))?;
        if m.kind != Kind::Dir {
            return Err(format!("{} is not a directory", dir.display()));
        }
        if m.uid != uid {
            return Err(format!(
                "{}, above {}, is owned by uid {}, not root (uid {uid}), so its owner could replace the file",
                dir.display(),
                path.display(),
                m.uid
            ));
        }
        if m.mode & 0o022 != 0 {
            return Err(format!(
                "{}, above {}, has mode {:o}: group and others may not write it, or they could replace \
                 the file",
                dir.display(),
                path.display(),
                m.mode
            ));
        }
        if dir == root.top() {
            break;
        }
    }
    Ok(())
}

/// What the worker gets: `install.sudo`, except that `full` needs this machine (hostname and
/// machine id) declared under `install.environment` in `environments.toml`, root's, and not
/// expired at `facts.now()`; otherwise `actions` and why. Never the reverse: `actions` stays
/// `actions` whatever the file says.
pub(crate) fn grant(facts: &dyn Facts, root: &SystemRoot, install: &SystemInstall) -> (Sudo, Option<String>) {
    match (install.sudo, install.environment.as_deref()) {
        (Sudo::Full, Some(name)) => match declared(facts, root, name) {
            Ok(()) => (Sudo::Full, None),
            Err(why) => (Sudo::Actions, Some(why)),
        },
        // `parse_install` refuses full without an environment; kept to actions all the same.
        (Sudo::Full, None) => (
            Sudo::Actions,
            Some("install.toml asks for sudo full without an environment".to_owned()),
        ),
        (Sudo::Actions, _) => (Sudo::Actions, None),
    }
}

fn declared(facts: &dyn Facts, root: &SystemRoot, name: &str) -> Result<(), String> {
    let (path, envs) = environments(facts, root)?;
    let env = envs
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| format!("{} declares no environment `{name}`", path.display()))?;
    let host = facts
        .hostname()
        .ok_or_else(|| "cannot read this machine's hostname".to_owned())?;
    if host != env.hostname {
        return Err(format!(
            "environment `{name}` is the host `{}`, and this machine is `{host}`",
            env.hostname
        ));
    }
    let id = facts
        .machine_id()
        .ok_or_else(|| "cannot read this machine's /etc/machine-id".to_owned())?;
    if id != env.machine_id {
        return Err(format!(
            "environment `{name}` has another machine id than this machine (hostname matches, machine-id does not)"
        ));
    }
    unexpired(facts, env)
}

/// `environments.toml` under `root`, after the root-file checks, and its entries.
fn environments(facts: &dyn Facts, root: &SystemRoot) -> Result<(PathBuf, Vec<Environment>), String> {
    let path = root.path(Path::new(ENVIRONMENTS_FILE));
    if let Err(e) = facts.lstat(&path) {
        return Err(format!("cannot inspect {}: {e}", path.display()));
    }
    root_owned(facts, root, &path)?;
    let text = facts
        .read(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let envs = parse_environments(&text).map_err(|why| format!("{}: {why}", path.display()))?;
    Ok((path, envs))
}

fn unexpired(facts: &dyn Facts, env: &Environment) -> Result<(), String> {
    match (env.expires_at, env.expires.as_deref()) {
        (Some(at), Some(day)) if facts.now() >= at => Err(format!("environment `{}` expired after {day}", env.name)),
        _ => Ok(()),
    }
}

/// The name of the entry of `environments.toml` (root's, as `grant` wants it) that declares this
/// machine by hostname and machine id and has not expired: what `crew install --system --sudo
/// full` writes as `environment`, so `grant` honours it at once.
///
/// # Errors
///
/// The file is missing, not root's, does not parse, no entry has both this hostname and this
/// machine id, or the one that does has expired.
pub(crate) fn this_machine(facts: &dyn Facts, root: &SystemRoot) -> Result<String, String> {
    let (path, envs) = environments(facts, root)?;
    let host = facts
        .hostname()
        .ok_or_else(|| "cannot read this machine's hostname".to_owned())?;
    let id = facts
        .machine_id()
        .ok_or_else(|| "cannot read this machine's /etc/machine-id".to_owned())?;
    let env = envs
        .iter()
        .find(|e| e.hostname == host && e.machine_id == id)
        .ok_or_else(|| {
            format!(
                "{} declares no environment with this machine's hostname `{host}` and machine id together",
                path.display()
            )
        })?;
    unexpired(facts, env)?;
    Ok(env.name.clone())
}

/// # Errors
///
/// The first problem: TOML, an unknown or missing key, or a bad value.
pub fn parse_install(text: &str) -> Result<SystemInstall, String> {
    let raw: RawInstall = toml::from_str(text).map_err(|e| e.message().to_owned())?;
    if raw.version != 1 {
        return Err(format!("version {} is not supported (only 1)", raw.version));
    }
    if raw.mode != "system" {
        return Err(format!("mode must be \"system\", not `{}`", printable(&raw.mode)));
    }
    if !is_user_name(&raw.worker_user) {
        return Err(format!(
            "worker_user `{}` is not a user name (a-z, 0-9, _ and -, at most 32)",
            printable(&raw.worker_user)
        ));
    }
    if raw.worker_uid == 0 {
        return Err("worker_uid is 0: the worker is never root".to_owned());
    }
    let sudo = match raw.sudo.as_str() {
        "actions" => Sudo::Actions,
        "full" => Sudo::Full,
        other => {
            return Err(format!(
                "sudo must be \"actions\" or \"full\", not `{}`",
                printable(other)
            ));
        }
    };
    if let Some(e) = &raw.environment
        && !is_name(e)
    {
        return Err(format!(
            "environment `{}` is not a name (letters, digits, ., _ and -, at most 64)",
            printable(e)
        ));
    }
    if sudo == Sudo::Full && raw.environment.is_none() {
        return Err("sudo = \"full\" needs environment, the name of this machine in environments.toml".to_owned());
    }
    let dt = raw.installed_at;
    if dt.date.is_none() || dt.time.is_none() || dt.offset.is_none() {
        return Err(format!(
            "installed_at `{dt}` must be a full RFC 3339 date and time with offset"
        ));
    }
    if raw.installer_version.trim().is_empty() || raw.installer_version.chars().any(char::is_control) {
        return Err("installer_version must be a non-empty version".to_owned());
    }
    let dir = |value: Option<PathBuf>, default: &str, key: &str| -> Result<PathBuf, String> {
        let p = value.unwrap_or_else(|| PathBuf::from(default));
        let plain = p
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        if p.is_absolute() && plain && p.parent().is_some() {
            Ok(p)
        } else {
            Err(format!(
                "{key} `{}` must be an absolute path below / with no `.` or `..`",
                p.display()
            ))
        }
    };
    let policy_dir = dir(raw.policy_dir, DEFAULT_POLICY_DIR, "policy_dir")?;
    let state_dir = dir(raw.state_dir, DEFAULT_STATE_DIR, "state_dir")?;
    let bin_dir = dir(raw.bin_dir, DEFAULT_BIN_DIR, "bin_dir")?;
    if policy_dir == state_dir {
        return Err(format!(
            "policy_dir and state_dir are both {}: the worker writes one and must not write the other",
            policy_dir.display()
        ));
    }
    Ok(SystemInstall {
        worker_user: raw.worker_user,
        worker_uid: raw.worker_uid,
        sudo,
        environment: raw.environment,
        policy_dir,
        state_dir,
        bin_dir,
    })
}

/// # Errors
///
/// The first problem: TOML, an unknown or missing key, a bad value, or a name used twice.
pub(crate) fn parse_environments(text: &str) -> Result<Vec<Environment>, String> {
    let raw: RawEnvironments = toml::from_str(text).map_err(|e| e.message().to_owned())?;
    let mut out: Vec<Environment> = Vec::with_capacity(raw.environment.len());
    for e in raw.environment {
        if !is_name(&e.name) {
            return Err(format!("environment name `{}` is not a name", printable(&e.name)));
        }
        if out.iter().any(|o| o.name == e.name) {
            return Err(format!("environment `{}` is declared twice", e.name));
        }
        if !is_hostname(&e.hostname) {
            return Err(format!(
                "environment `{}`: hostname `{}` is not a hostname",
                e.name,
                printable(&e.hostname)
            ));
        }
        if e.machine_id.len() != 32 || !e.machine_id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(format!(
                "environment `{}`: machine_id must be the 32 lowercase hex digits of /etc/machine-id",
                e.name
            ));
        }
        if e.purpose.trim().is_empty() || e.purpose.chars().any(char::is_control) {
            return Err(format!(
                "environment `{}`: purpose must say what the machine is for, on one line",
                e.name
            ));
        }
        let expires_at = match &e.expires {
            None => None,
            Some(dt) => Some(day_after(dt).ok_or_else(|| {
                format!(
                    "environment `{}`: expires `{dt}` must be an RFC 3339 date (YYYY-MM-DD), no time",
                    e.name
                )
            })?),
        };
        out.push(Environment {
            name: e.name,
            hostname: e.hostname,
            machine_id: e.machine_id,
            expires_at,
            expires: e.expires.map(|d| d.to_string()),
        });
    }
    Ok(out)
}

/// The Unix second at which the day after a date-only `dt` starts (UTC): an entry is good through
/// the whole of its `expires` day.
fn day_after(dt: &Datetime) -> Option<u64> {
    if dt.time.is_some() || dt.offset.is_some() {
        return None;
    }
    let d = dt.date?;
    let days = days_from_civil(i64::from(d.year), i64::from(d.month), i64::from(d.day));
    u64::try_from(days + 1).ok().map(|n| n * 86_400)
}

/// Howard Hinnant's civil-to-days: days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_user_name(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && s.len() <= 32
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn is_name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_hostname(s: &str) -> bool {
    (1..=253).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

/// A value from the file in a message, with control characters escaped so it cannot forge a line.
fn printable(s: &str) -> String {
    s.chars().take(80).flat_map(char::escape_debug).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::io;

    use super::super::facts::Meta;
    use super::*;

    pub(crate) const MACHINE_ID: &str = "0123456789abcdef0123456789abcdef";
    pub(crate) const WORKER: u32 = 990;

    /// A machine in memory: files and directories with owners and modes, a uid, a host, a clock.
    pub(crate) struct Fake {
        pub(crate) euid: Option<u32>,
        pub(crate) files: HashMap<PathBuf, (Meta, String)>,
        pub(crate) hostname: Option<String>,
        pub(crate) machine_id: Option<String>,
        pub(crate) now: u64,
    }

    impl Fake {
        /// `/`, `/etc` and `/etc/crew` root's 755, `install.toml` root's 644 with `install`.
        pub(crate) fn with_install(install: &str) -> Self {
            let mut f = Self {
                euid: Some(WORKER),
                files: HashMap::new(),
                hostname: Some("rtx".to_owned()),
                machine_id: Some(MACHINE_ID.to_owned()),
                // 2026-12-15 12:00 UTC.
                now: 1_797_336_000,
            };
            for d in ["/", "/etc", "/etc/crew"] {
                f.dir(d, 0, 0o755);
            }
            f.file(INSTALL_FILE, 0, 0o644, install);
            f
        }

        pub(crate) fn dir(&mut self, path: &str, uid: u32, mode: u32) {
            let meta = Meta {
                kind: Kind::Dir,
                uid,
                mode,
            };
            self.files.insert(PathBuf::from(path), (meta, String::new()));
        }

        pub(crate) fn file(&mut self, path: &str, uid: u32, mode: u32, text: &str) {
            let meta = Meta {
                kind: Kind::File,
                uid,
                mode,
            };
            self.files.insert(PathBuf::from(path), (meta, text.to_owned()));
        }

        pub(crate) fn link(&mut self, path: &str) {
            let meta = Meta {
                kind: Kind::Link,
                uid: 0,
                mode: 0o777,
            };
            self.files.insert(PathBuf::from(path), (meta, String::new()));
        }

        fn get(&self, path: &Path) -> io::Result<&(Meta, String)> {
            self.files
                .get(path)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
    }

    impl Facts for Fake {
        fn euid(&self) -> Option<u32> {
            self.euid
        }
        fn lstat(&self, path: &Path) -> io::Result<Meta> {
            self.get(path).map(|(m, _)| *m)
        }
        fn stat(&self, path: &Path) -> io::Result<Meta> {
            self.get(path).map(|(m, _)| *m)
        }
        fn read(&self, path: &Path) -> io::Result<String> {
            self.get(path).map(|(_, t)| t.clone())
        }
        fn hostname(&self) -> Option<String> {
            self.hostname.clone()
        }
        fn machine_id(&self) -> Option<String> {
            self.machine_id.clone()
        }
        fn now(&self) -> u64 {
            self.now
        }
    }

    pub(crate) fn install_toml(sudo: &str, extra: &str) -> String {
        format!(
            "version = 1\nmode = \"system\"\nworker_user = \"crew-worker\"\nworker_uid = {WORKER}\nsudo = \"{sudo}\"\n\
             installed_at = 2026-12-15T18:00:00Z\ninstaller_version = \"0.3.0\"\n{extra}"
        )
    }

    pub(crate) fn environments(expires: &str) -> String {
        format!(
            "[[environment]]\nname = \"rtx\"\nhostname = \"rtx\"\nmachine_id = \"{MACHINE_ID}\"\n\
             purpose = \"disposable test bench\"\n{expires}"
        )
    }

    #[test]
    fn install_parses_with_defaults_and_refuses_what_it_does_not_know() {
        let i = parse_install(&install_toml("actions", "")).expect("valid");
        assert_eq!(i.worker_user, "crew-worker");
        assert_eq!(i.worker_uid, WORKER);
        assert_eq!(i.sudo, Sudo::Actions);
        assert_eq!(i.policy_dir, Path::new("/etc/crew"));
        assert_eq!(i.state_dir, Path::new("/var/lib/crew"));
        assert_eq!(i.bin_dir, Path::new("/usr/local/bin"));
        let i = parse_install(&install_toml(
            "full",
            "environment = \"rtx\"\npolicy_dir = \"/etc/crew2\"\nstate_dir = \"/srv/crew\"\n",
        ))
        .expect("full");
        assert_eq!((i.sudo, i.environment.as_deref()), (Sudo::Full, Some("rtx")));
        assert_eq!(i.state_dir, Path::new("/srv/crew"));
        for (bad, why) in [
            (install_toml("actions", "colour = \"red\"\n"), "unknown field"),
            (install_toml("full", ""), "needs environment"),
            (install_toml("root", ""), "sudo must be"),
            (install_toml("actions", "state_dir = \"var/lib\"\n"), "absolute"),
            (install_toml("actions", "state_dir = \"/var/../etc\"\n"), "absolute"),
            (install_toml("actions", "state_dir = \"/etc/crew\"\n"), "both"),
            (
                install_toml("actions", "").replace("version = 1", "version = 2"),
                "version 2",
            ),
            (
                install_toml("actions", "").replace("\"system\"", "\"user\""),
                "mode must be",
            ),
            (install_toml("actions", "").replace("990", "0"), "never root"),
            (
                install_toml("actions", "").replace("crew-worker", "Crew Worker"),
                "user name",
            ),
            (
                install_toml("actions", "").replace("2026-12-15T18:00:00Z", "2026-12-15"),
                "installed_at",
            ),
            (
                install_toml("actions", "").replace("installer_version = \"0.3.0\"\n", ""),
                "installer_version",
            ),
            ("version = 1\n".to_owned(), "missing field"),
        ] {
            let err = parse_install(&bad).expect_err(why);
            assert!(err.contains(why), "{why}: {err}");
        }
    }

    #[test]
    fn environments_parse_and_refuse_bad_entries() {
        let envs = parse_environments(&environments("expires = 2027-06-30\n")).expect("valid");
        assert_eq!(envs.len(), 1);
        assert_eq!(envs[0].expires_at, Some((days_from_civil(2027, 7, 1) as u64) * 86_400));
        assert_eq!(parse_environments("").expect("empty"), Vec::new());
        for (bad, why) in [
            (environments("colour = 1\n"), "unknown field"),
            (environments("expires = 2027-06-30T00:00:00Z\n"), "RFC 3339 date"),
            (environments("").replace(MACHINE_ID, "XYZ"), "machine_id"),
            (environments("").replace("disposable test bench", " "), "purpose"),
            (format!("{}\n{}", environments(""), environments("")), "twice"),
        ] {
            let err = parse_environments(&bad).expect_err(why);
            assert!(err.contains(why), "{why}: {err}");
        }
    }

    #[test]
    fn this_machine_needs_hostname_and_machine_id_together_and_unexpired() {
        let root = SystemRoot::real();
        let mut f = Fake::with_install("x");
        let err = this_machine(&f, &root).expect_err("missing");
        assert!(err.contains("cannot inspect"), "{err}");
        f.file(ENVIRONMENTS_FILE, 0, 0o644, &environments("expires = 2027-06-30\n"));
        assert_eq!(this_machine(&f, &root).as_deref(), Ok("rtx"));
        f.file(ENVIRONMENTS_FILE, 1000, 0o644, &environments(""));
        assert!(
            this_machine(&f, &root)
                .expect_err("owner")
                .contains("owned by uid 1000")
        );
        f.file(ENVIRONMENTS_FILE, 0, 0o666, &environments(""));
        assert!(this_machine(&f, &root).expect_err("mode").contains("mode 666"));
        f.file(ENVIRONMENTS_FILE, 0, 0o644, &environments(""));
        f.machine_id = Some("f".repeat(32));
        assert!(
            this_machine(&f, &root)
                .expect_err("id")
                .contains("declares no environment")
        );
        f.machine_id = Some(MACHINE_ID.to_owned());
        f.hostname = Some("other".to_owned());
        assert!(this_machine(&f, &root).expect_err("host").contains("`other`"));
        f.hostname = Some("rtx".to_owned());
        f.file(ENVIRONMENTS_FILE, 0, 0o644, &environments("expires = 2026-12-14\n"));
        assert!(
            this_machine(&f, &root)
                .expect_err("expired")
                .contains("expired after 2026-12-14")
        );
    }

    #[test]
    fn civil_days_match_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2026, 12, 15), 20_802);
    }

    #[test]
    fn root_files_need_root_owners_all_the_way_up() {
        let root = SystemRoot::real();
        let path = Path::new(INSTALL_FILE);
        let ok = Fake::with_install("x");
        assert_eq!(root_owned(&ok, &root, path), Ok(()));
        let mut group_read = Fake::with_install("x");
        group_read.file(INSTALL_FILE, 0, 0o640, "x");
        assert_eq!(root_owned(&group_read, &root, path), Ok(()), "group read is allowed");
        type Spoil = fn(&mut Fake);
        let cases: [(&str, Spoil); 6] = [
            ("is a link", |f| f.link(INSTALL_FILE)),
            ("not a regular file", |f| f.dir(INSTALL_FILE, 0, 0o755)),
            ("owned by uid 1000", |f| f.file(INSTALL_FILE, 1000, 0o644, "x")),
            ("has mode 664", |f| f.file(INSTALL_FILE, 0, 0o664, "x")),
            ("/etc/crew, above", |f| f.dir("/etc/crew", 0, 0o775)),
            ("/etc, above", |f| f.dir("/etc", 1000, 0o755)),
        ];
        for (want, spoil) in cases {
            let mut f = Fake::with_install("x");
            spoil(&mut f);
            let err = root_owned(&f, &root, path).expect_err(want);
            assert!(err.contains(want), "{want}: {err}");
        }
    }
}
