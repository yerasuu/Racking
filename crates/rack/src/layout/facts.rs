//! What resolving the system install learns from the machine: the process's uid, file owners and
//! modes, the hostname, the machine id and the clock. Behind one trait so the unit tests drive
//! every refusal (a link, a wrong owner, another uid, an expired machine) without root and without
//! the real `/etc`; production uses `Machine`.

use std::io;
use std::path::{Path, PathBuf};

/// The fixed system paths, and the uid that must own them: `/` and 0, except in a debug build
/// run with `RACK_TEST_ROOT` (see `SystemRoot::from_env`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemRoot {
    /// `None`: the real `/`.
    prefix: Option<PathBuf>,
    /// The owner every root file must have: 0, or `RACK_TEST_ROOT_UID` under a test root, since a
    /// test cannot make files owned by root.
    uid: u32,
}

impl SystemRoot {
    /// The real machine: `/`, owned by uid 0.
    #[must_use]
    pub fn real() -> Self {
        Self { prefix: None, uid: 0 }
    }

    /// The real machine, unless this is a debug build and `RACK_TEST_ROOT` names an absolute
    /// directory: then every fixed system path lies under it, owned by `RACK_TEST_ROOT_UID` (0 when
    /// unset). A release build never reads either variable, so no environment can move the
    /// system install or fake its owner there.
    #[must_use]
    pub fn from_env(env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        test_root::<{ cfg!(debug_assertions) }>(env).unwrap_or_else(Self::real)
    }

    /// `fixed` (an absolute system path such as `/etc/rack/install.toml`) on this machine.
    #[must_use]
    pub fn path(&self, fixed: &Path) -> PathBuf {
        match &self.prefix {
            None => fixed.to_path_buf(),
            Some(p) => p.join(fixed.strip_prefix("/").unwrap_or(fixed)),
        }
    }

    /// The prefix every fixed path lies under, or `None` for the real `/`.
    #[must_use]
    pub fn prefix(&self) -> Option<&Path> {
        self.prefix.as_deref()
    }

    /// Where the walk up a root file's directories stops (inclusive): `/`, or the test root.
    #[must_use]
    pub fn top(&self) -> &Path {
        self.prefix.as_deref().unwrap_or(Path::new("/"))
    }

    #[must_use]
    pub fn uid(&self) -> u32 {
        self.uid
    }

    /// Every fixed system path under `prefix`, owned by `uid`: the staging root of `rack install
    /// --system --root DIR`. `Layout` never builds one of these; it resolves through `from_env`.
    #[must_use]
    pub fn under(prefix: &Path, uid: u32) -> Self {
        Self {
            prefix: Some(prefix.to_path_buf()),
            uid,
        }
    }

    /// A test root at `prefix` owned by `uid`, for unit tests that cannot make root's files.
    #[cfg(test)]
    pub(crate) fn for_test(prefix: &Path, uid: u32) -> Self {
        Self {
            prefix: Some(prefix.to_path_buf()),
            uid,
        }
    }
}

/// Where the walk up from `program` (a canonical path) to prove it root's stops: `/` with uid 0,
/// except in a debug build run with `RACK_TEST_WALK_TOP=DIR` (absolute) and `program` under `DIR`:
/// then the walk stops at `DIR`, still owned by uid 0. That lets the integration tests use a real
/// root program such as `/usr/bin/true` on a host whose `/usr` belongs to someone else (a Steam
/// Deck's, uid 1001); a release build never reads the variable.
#[must_use]
pub(crate) fn program_walk_root(program: &Path, env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> SystemRoot {
    walk_top::<{ cfg!(debug_assertions) }>(env)
        .filter(|top| program.starts_with(top))
        .map_or_else(SystemRoot::real, |top| SystemRoot::under(&top, 0))
}

fn walk_top<const HONOURED: bool>(env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    if !HONOURED {
        return None;
    }
    env("RACK_TEST_WALK_TOP").map(PathBuf::from).filter(|p| p.is_absolute())
}

/// `RACK_TEST_ROOT` and `RACK_TEST_ROOT_UID`, only when `HONOURED`; `from_env` passes
/// `cfg!(debug_assertions)`, so the release answer is fixed at compile time and testable here.
fn test_root<const HONOURED: bool>(env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Option<SystemRoot> {
    if !HONOURED {
        return None;
    }
    let prefix = env("RACK_TEST_ROOT").map(PathBuf::from).filter(|p| p.is_absolute())?;
    let uid = env("RACK_TEST_ROOT_UID")
        .and_then(|v| v.to_str()?.parse().ok())
        .unwrap_or(0);
    Some(SystemRoot {
        prefix: Some(prefix),
        uid,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    Link,
    Other,
}

/// The part of a file's metadata the trust checks read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Meta {
    pub(crate) kind: Kind,
    pub(crate) uid: u32,
    /// Permission bits (`& 0o7777`).
    pub(crate) mode: u32,
}

pub(crate) trait Facts {
    /// `None` when it cannot be told, which resolution treats as a broken install.
    fn euid(&self) -> Option<u32>;
    /// Never follows a final link, so a link reads as `Kind::Link`.
    fn lstat(&self, path: &Path) -> io::Result<Meta>;
    /// Follows links: for the directories above a file.
    fn stat(&self, path: &Path) -> io::Result<Meta>;
    fn read(&self, path: &Path) -> io::Result<String>;
    fn hostname(&self) -> Option<String>;
    /// `/etc/machine-id`, trimmed.
    fn machine_id(&self) -> Option<String>;
    /// Unix seconds.
    fn now(&self) -> u64;
}

/// The real machine, under `root`'s prefix for the fixed paths it reads itself. Only used where
/// files have owners (`platform::FILE_MODES`); elsewhere every stat is `Unsupported`.
pub(crate) struct Machine<'a> {
    pub(crate) root: &'a SystemRoot,
}

impl Machine<'_> {
    fn meta(m: &std::fs::Metadata) -> io::Result<Meta> {
        let t = m.file_type();
        let kind = if t.is_symlink() {
            Kind::Link
        } else if t.is_file() {
            Kind::File
        } else if t.is_dir() {
            Kind::Dir
        } else {
            Kind::Other
        };
        match (crate::platform::file_uid(m), crate::platform::file_mode(m)) {
            (Some(uid), Some(mode)) => Ok(Meta {
                kind,
                uid,
                mode: mode & 0o7777,
            }),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "files have no owner uid on this system",
            )),
        }
    }

    fn first_line(&self, fixed: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.root.path(Path::new(fixed))).ok()?;
        Some(text.trim().to_owned()).filter(|t| !t.is_empty())
    }
}

impl Facts for Machine<'_> {
    fn euid(&self) -> Option<u32> {
        crate::platform::effective_uid()
    }

    fn lstat(&self, path: &Path) -> io::Result<Meta> {
        Self::meta(&std::fs::symlink_metadata(path)?)
    }

    fn stat(&self, path: &Path) -> io::Result<Meta> {
        Self::meta(&std::fs::metadata(path)?)
    }

    fn read(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn hostname(&self) -> Option<String> {
        // The kernel's name is what `hostname` prints; /etc/hostname is only what boot set it from.
        self.first_line("/proc/sys/kernel/hostname")
            .or_else(|| self.first_line("/etc/hostname"))
    }

    fn machine_id(&self) -> Option<String> {
        self.first_line("/etc/machine-id")
    }

    fn now(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).into())).collect();
        move |n| map.get(n).cloned()
    }

    #[test]
    fn a_release_build_ignores_the_test_root() {
        let vars = env(&[("RACK_TEST_ROOT", "/tmp/t"), ("RACK_TEST_ROOT_UID", "1000")]);
        assert_eq!(test_root::<false>(&vars), None, "what a release build computes");
        let root = test_root::<true>(&vars).expect("debug honours it");
        assert_eq!(root.uid(), 1000);
        assert_eq!(
            root.path(Path::new("/etc/rack/install.toml")),
            Path::new("/tmp/t/etc/rack/install.toml")
        );
        assert_eq!(root.top(), Path::new("/tmp/t"));
        assert_eq!(test_root::<true>(&env(&[("RACK_TEST_ROOT", "rel")])), None, "relative");
        assert_eq!(
            test_root::<true>(&env(&[("RACK_TEST_ROOT_UID", "1000")])),
            None,
            "the uid alone moves nothing"
        );
        assert_eq!(
            test_root::<true>(&env(&[("RACK_TEST_ROOT", "/t")])).map(|r| r.uid()),
            Some(0)
        );
        let real = SystemRoot::real();
        assert_eq!(real.path(Path::new("/etc/machine-id")), Path::new("/etc/machine-id"));
    }

    #[test]
    fn a_release_build_walks_to_the_real_top() {
        let vars = env(&[("RACK_TEST_WALK_TOP", "/usr/bin")]);
        assert_eq!(walk_top::<false>(&vars), None, "what a release build computes");
        assert_eq!(walk_top::<true>(&vars), Some(PathBuf::from("/usr/bin")));
        assert_eq!(
            walk_top::<true>(&env(&[("RACK_TEST_WALK_TOP", "usr")])),
            None,
            "relative"
        );
        let got = program_walk_root(Path::new("/usr/bin/true"), &vars);
        if cfg!(debug_assertions) {
            assert_eq!((got.top(), got.uid()), (Path::new("/usr/bin"), 0));
        } else {
            assert_eq!(got, SystemRoot::real());
        }
        assert_eq!(
            program_walk_root(Path::new("/opt/x"), &vars),
            SystemRoot::real(),
            "a program outside the top"
        );
    }

    /// The same through `from_env`, for whichever build runs it: `cargo test --release` takes the
    /// release branch.
    #[test]
    fn from_env_follows_the_build() {
        let vars = env(&[("RACK_TEST_ROOT", "/tmp/t")]);
        let got = SystemRoot::from_env(&vars);
        if cfg!(debug_assertions) {
            assert_eq!(got.top(), Path::new("/tmp/t"));
        } else {
            assert_eq!(got, SystemRoot::real());
        }
    }
}
