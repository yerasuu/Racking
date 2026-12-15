//! Where this machine's `rack` keeps its files and who may write them, resolved once at start
//! (`main` in `rack`, startup in `racking-mcp`) and passed down, so no module derives a path or an
//! ownership rule on its own. Only the user install exists so far: everything lives in one config
//! directory owned by the user, and the environment may move it (`docs/layout.md`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::client::{RackError, Result, with_suffix};

/// The worker's policy.
pub const POLICY_FILE: &str = "policy.toml";
/// The worker's mode (`rack mode`), and the lock every writer of it holds.
pub const MODE_FILE: &str = "mode.json";
pub const MODE_LOCK: &str = "mode.json.lock";
/// The server URL and the agent's token.
pub const RACK_CONF: &str = "rack.conf";
/// Cursors and saved links of `rack` itself.
pub const STATE_FILE: &str = "state.json";
pub const AUDIT_LOG: &str = "policy-audit.log";
pub const ACTIVE_FILE: &str = "policy-active.json";
/// `rack daemon`'s jobs, one subdirectory per server.
pub const SPOOL_DIR: &str = "spool";
/// The Claude Code sessions registered by `rack session register`.
pub const SESSIONS_DIR: &str = "sessions";
pub const DAEMON_LOCK: &str = "daemon.lock";
/// The overdue jobs the daemon already notified about.
pub const NOTIFIED_FILE: &str = "daemon-notified.json";
/// Next to the state file, whichever it is: one `rack watch` or `rack listen` per cursor.
pub const WATCH_LOCK_SUFFIX: &str = ".watch.lock";

/// How `rack` is installed on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Install {
    /// Everything in the user's config directory, owned and written by the user.
    User,
}

/// What the worker may do as root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Sudo {
    /// Only the owner's root actions (`rack root run NAME`, decision #100).
    Actions,
}

/// Who must own a file the worker obeys, and how private it must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Trust {
    /// Read and written by its owner only (no group or other bits), since whoever can write it
    /// decides what the worker runs. Windows ACLs are not checked (see SECURITY.md).
    OwnerPrivate,
}

impl Trust {
    /// Why `path` cannot be trusted, if it cannot; a file that cannot be read passes here and
    /// fails where it is read.
    #[must_use]
    pub fn check(self, path: &Path) -> Option<String> {
        match self {
            Self::OwnerPrivate => owner_private(path),
        }
    }
}

fn owner_private(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
        (mode & 0o077 != 0).then(|| {
            format!(
                "{} has mode {mode:o}: only its owner may read or write it (chmod 600)",
                path.display()
            )
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The values of the environment variables that move files, read once.
#[derive(Clone, Debug, Default)]
struct Overrides {
    /// `RACK_POLICY`, when non-empty and absolute.
    policy: Option<PathBuf>,
    /// `RACK_STATE`, as set (even empty).
    state: Option<PathBuf>,
    /// `RACK_CONFIG`, as set (even empty).
    rack_config: Option<OsString>,
}

#[derive(Clone, Debug)]
pub struct Layout {
    install: Install,
    sudo: Sudo,
    /// `None` when no config directory can be found (no `HOME` or `APPDATA`): only the commands
    /// that need one fail, so `rack update` and `rack --version` work without it.
    policy_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    /// `None`: wherever the running `rack` is, which `rack update` replaces.
    bin_dir: Option<PathBuf>,
    owner_writes: Trust,
    env_overrides: bool,
    overrides: Overrides,
}

impl Layout {
    /// The user install, from this process's environment.
    #[must_use]
    pub fn user() -> Self {
        Self::user_with(&|name| std::env::var_os(name))
    }

    /// The user install, with `env` standing for the environment.
    pub(crate) fn user_with(env: &dyn Fn(&str) -> Option<OsString>) -> Self {
        let dir = user_dir(env);
        Self {
            install: Install::User,
            sudo: Sudo::Actions,
            policy_dir: dir.clone(),
            state_dir: dir,
            bin_dir: None,
            owner_writes: Trust::OwnerPrivate,
            env_overrides: true,
            overrides: Overrides {
                policy: env("RACK_POLICY")
                    .filter(|v| !v.is_empty() && Path::new(v).is_absolute())
                    .map(PathBuf::from),
                state: env("RACK_STATE").map(PathBuf::from),
                rack_config: env("RACK_CONFIG"),
            },
        }
    }

    /// The user install with every file in `dir` and no environment override, for an explicit
    /// directory (`rack join --config-dir DIR`, tests).
    #[must_use]
    pub fn user_in(dir: &Path) -> Self {
        Self {
            install: Install::User,
            sudo: Sudo::Actions,
            policy_dir: Some(dir.to_path_buf()),
            state_dir: Some(dir.to_path_buf()),
            bin_dir: None,
            owner_writes: Trust::OwnerPrivate,
            env_overrides: false,
            overrides: Overrides::default(),
        }
    }

    #[must_use]
    pub fn install(&self) -> Install {
        self.install
    }

    #[must_use]
    pub fn sudo(&self) -> Sudo {
        self.sudo
    }

    /// The rule the files the owner writes for the worker (the policy) must pass.
    #[must_use]
    pub fn owner_writes(&self) -> Trust {
        self.owner_writes
    }

    /// Whether `RACK_POLICY`, `RACK_STATE` and `RACK_CONFIG` were honoured.
    #[must_use]
    pub fn env_overrides(&self) -> bool {
        self.env_overrides
    }

    #[must_use]
    pub fn bin_dir(&self) -> Option<&Path> {
        self.bin_dir.as_deref()
    }

    /// Where the owner's files are: the policy, unless `RACK_POLICY` moves it.
    ///
    /// # Errors
    ///
    /// No config directory could be found.
    pub fn policy_dir(&self) -> Result<&Path> {
        self.policy_dir.as_deref().ok_or_else(no_dir)
    }

    /// Where the worker's own files are: mode, audit log, active profile, spool, sessions, locks,
    /// `rack.conf` and the default state file.
    ///
    /// # Errors
    ///
    /// No config directory could be found.
    pub fn state_dir(&self) -> Result<&Path> {
        self.state_dir.as_deref().ok_or_else(no_dir)
    }

    /// `RACK_POLICY` when the owner set it to an absolute path, else `policy.toml` in the policy
    /// directory. Never a path from a job or the current directory (a relative one would be).
    ///
    /// # Errors
    ///
    /// No `RACK_POLICY` and no config directory.
    pub fn policy_file(&self) -> Result<PathBuf> {
        match &self.overrides.policy {
            Some(p) => Ok(p.clone()),
            None => Ok(self.policy_dir()?.join(POLICY_FILE)),
        }
    }

    /// # Errors
    ///
    /// No config directory could be found.
    pub fn mode_file(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(MODE_FILE))
    }

    /// # Errors
    ///
    /// No config directory could be found.
    pub fn mode_lock(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(MODE_LOCK))
    }

    /// The default `rack.conf`; `RACK_CONFIG` (see `rack_config`) is read before it.
    ///
    /// # Errors
    ///
    /// No config directory could be found.
    pub fn rack_conf(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(RACK_CONF))
    }

    /// `RACK_CONFIG` when set and non-empty: the file read before the default `rack.conf`.
    #[must_use]
    pub fn rack_config(&self) -> Option<&Path> {
        self.overrides
            .rack_config
            .as_deref()
            .filter(|v| !v.is_empty())
            .map(Path::new)
    }

    /// `RACK_CONFIG` exactly as set, even empty.
    // NOTE(layout): only `rack join --resume` reads it this way: there an empty `RACK_CONFIG`
    // still counts as "not the default dir", unlike everywhere else. Kept as it was.
    #[must_use]
    pub fn rack_config_as_set(&self) -> Option<&Path> {
        self.overrides.rack_config.as_deref().map(Path::new)
    }

    /// `--state FILE` when given, else `RACK_STATE` (even empty, as before), else `state.json`.
    ///
    /// # Errors
    ///
    /// Neither is set and no config directory could be found.
    pub fn state_file(&self, flag: Option<&str>) -> Result<PathBuf> {
        match flag.map(PathBuf::from).or_else(|| self.overrides.state.clone()) {
            Some(p) => Ok(p),
            None => Ok(self.state_dir()?.join(STATE_FILE)),
        }
    }

    /// # Errors
    ///
    /// No config directory could be found.
    pub fn audit_log(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(AUDIT_LOG))
    }

    /// # Errors
    ///
    /// No config directory could be found.
    pub fn active_file(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(ACTIVE_FILE))
    }

    /// The default `rack daemon --spool`.
    ///
    /// # Errors
    ///
    /// No config directory could be found.
    pub fn spool_dir(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(SPOOL_DIR))
    }

    /// # Errors
    ///
    /// No config directory could be found.
    pub fn sessions_dir(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(SESSIONS_DIR))
    }

    /// # Errors
    ///
    /// No config directory could be found.
    pub fn daemon_lock(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(DAEMON_LOCK))
    }

    /// # Errors
    ///
    /// No config directory could be found.
    pub fn notified_file(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(NOTIFIED_FILE))
    }

    /// The lock of `rack watch` and `rack listen`: it follows the state file (`--state` moves
    /// both), not the state directory.
    #[must_use]
    pub fn watch_lock(state_file: &Path) -> PathBuf {
        with_suffix(state_file, WATCH_LOCK_SUFFIX)
    }
}

fn no_dir() -> RackError {
    RackError::Usage("cannot find a config directory; pass --state FILE".to_owned())
}

/// `~/.config/rack` on Unix (or `$XDG_CONFIG_HOME/rack`), `%APPDATA%\rack` on Windows.
fn user_dir(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let base = if cfg!(windows) {
        env("APPDATA").map(PathBuf::from)
    } else {
        // A relative value is ignored, as the XDG Base Directory spec asks.
        env("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.map(|b| b.join("rack"))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn layout(vars: &[(&str, &str)]) -> Layout {
        let map: HashMap<String, OsString> = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).into())).collect();
        Layout::user_with(&|n| map.get(n).cloned())
    }

    #[cfg(unix)]
    #[test]
    fn user_dirs_follow_xdg_then_home() {
        let l = layout(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "/x")]);
        assert_eq!(l.state_dir().expect("dir"), Path::new("/x/rack"));
        assert_eq!(l.policy_dir().expect("dir"), Path::new("/x/rack"));
        let l = layout(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "rel")]);
        assert_eq!(l.mode_file().expect("mode"), Path::new("/h/.config/rack/mode.json"));
        assert_eq!(
            l.policy_file().expect("policy"),
            Path::new("/h/.config/rack/policy.toml")
        );
        assert_eq!(
            l.state_file(None).expect("state"),
            Path::new("/h/.config/rack/state.json")
        );
    }

    #[cfg(unix)]
    #[test]
    fn overrides_win_and_a_relative_policy_is_ignored() {
        let l = layout(&[("HOME", "/h"), ("RACK_POLICY", "/p.toml"), ("RACK_STATE", "/s.json")]);
        assert_eq!(l.policy_file().expect("policy"), Path::new("/p.toml"));
        assert_eq!(l.state_file(None).expect("state"), Path::new("/s.json"));
        assert_eq!(l.state_file(Some("/f.json")).expect("flag"), Path::new("/f.json"));
        let l = layout(&[("HOME", "/h"), ("RACK_POLICY", "p.toml"), ("RACK_CONFIG", "")]);
        assert_eq!(
            l.policy_file().expect("policy"),
            Path::new("/h/.config/rack/policy.toml")
        );
        assert_eq!(l.rack_config(), None);
        assert_eq!(l.rack_config_as_set(), Some(Path::new("")));
    }

    #[test]
    fn no_config_dir_fails_only_what_needs_it() {
        let l = layout(&[]);
        let err = l.mode_file().expect_err("no dir").to_string();
        assert!(
            err.contains("cannot find a config directory; pass --state FILE"),
            "{err}"
        );
        let abs = if cfg!(windows) { r"C:\p.toml" } else { "/p.toml" };
        let l = layout(&[("RACK_POLICY", abs)]);
        assert_eq!(l.policy_file().expect("policy"), Path::new(abs));
        assert!(l.state_file(None).is_err());
    }

    #[test]
    fn user_in_ignores_the_environment() {
        let dir = std::env::temp_dir().join("rack-layout-user-in");
        let l = Layout::user_in(&dir);
        assert!(!l.env_overrides());
        assert_eq!(l.install(), Install::User);
        assert_eq!(l.sudo(), Sudo::Actions);
        assert_eq!(l.rack_conf().expect("conf"), dir.join("rack.conf"));
        assert_eq!(l.spool_dir().expect("spool"), dir.join("spool"));
        assert_eq!(l.sessions_dir().expect("sessions"), dir.join("sessions"));
        assert_eq!(l.daemon_lock().expect("lock"), dir.join("daemon.lock"));
        assert_eq!(l.notified_file().expect("notified"), dir.join("daemon-notified.json"));
        assert_eq!(l.audit_log().expect("audit"), dir.join("policy-audit.log"));
        assert_eq!(l.active_file().expect("active"), dir.join("policy-active.json"));
        assert_eq!(l.mode_lock().expect("lock"), dir.join("mode.json.lock"));
        assert_eq!(
            Layout::watch_lock(&dir.join("state.json")),
            dir.join("state.json.watch.lock")
        );
    }

    #[cfg(unix)]
    #[test]
    fn owner_private_refuses_group_and_other_bits() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("rack-layout-trust-{}", std::process::id()));
        std::fs::write(&path, "x").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert_eq!(Trust::OwnerPrivate.check(&path), None);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        let why = Trust::OwnerPrivate.check(&path).expect("loose");
        assert!(
            why.ends_with("has mode 640: only its owner may read or write it (chmod 600)"),
            "{why}"
        );
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            Trust::OwnerPrivate.check(&path),
            None,
            "a missing file fails where it is read"
        );
    }
}
