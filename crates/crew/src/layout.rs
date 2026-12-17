//! Where this machine's `crew` keeps its files and who may write them, resolved once at start
//! (`main` in `crew`, startup in `crewwire-mcp`) and passed down, so no module derives a path or an
//! ownership rule on its own (`docs/layout.md`).
//!
//! Three outcomes. The user install: everything in one config directory owned by the user, which
//! the environment may move. The system install (decision #101): `/etc/crew/install.toml`, root's,
//! names a worker user; for that uid (and root) the owner's files (policy, mode, `crew.conf`) live
//! in a root-owned directory and the worker's own in its state directory, and no environment
//! variable moves anything. A broken install: `install.toml` exists but fails a check, so nothing
//! can say where the files are; every file accessor fails and the mode reads as `off`.

pub(crate) mod facts;
pub(crate) mod system;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::client::{CrewError, Result, with_suffix};
use crate::platform::{self, ConfigBase};
use crate::policy::journal::AUDIT_KEEP;
use crate::policy::mode::Effective;
use crate::policy::mode_store::{ModeStore, Reading};
use crate::policy::protected::{self, FLAVOR, Flavor, Sources, SystemPlaces};

pub use facts::SystemRoot;
pub use system::{ENVIRONMENTS_FILE, INSTALL_FILE, SystemInstall, parse_install};

/// The worker's policy.
pub const POLICY_FILE: &str = "policy.toml";
/// The worker's mode (`crew mode`), and the lock every writer of it holds.
pub const MODE_FILE: &str = "mode.json";
pub const MODE_LOCK: &str = "mode.json.lock";
/// The worker's own narrowing of the system install's mode (`policy::mode_store`), in its state
/// directory: it may only make the owner's `mode.json` stricter.
pub const MODE_OVERLAY: &str = "limits.json";
/// The server URL and the agent's token.
pub const CREW_CONF: &str = "crew.conf";
/// Cursors and saved links of `crew` itself.
pub const STATE_FILE: &str = "state.json";
pub const AUDIT_LOG: &str = "policy-audit.log";
pub const ACTIVE_FILE: &str = "policy-active.json";
/// `crew daemon`'s jobs, one subdirectory per server.
pub const SPOOL_DIR: &str = "spool";
/// The Claude Code sessions registered by `crew session register`.
pub const SESSIONS_DIR: &str = "sessions";
pub const DAEMON_LOCK: &str = "daemon.lock";
/// The overdue jobs the daemon already notified about.
pub const NOTIFIED_FILE: &str = "daemon-notified.json";
/// Next to the state file, whichever it is: one `crew watch` or `crew listen` per cursor.
pub const WATCH_LOCK_SUFFIX: &str = ".watch.lock";
/// The worker's home in a system install, in its state directory: its Claude Code config
/// (`.claude/settings.json`, `.claude/hooks/`) lives there and is protected like any home's.
pub const WORKER_HOME: &str = "home";
/// The daemon's `claude` child: its caps' state (launches, the day's spending, a pause), the
/// instruction files the owner trusted, its `--settings` in the user install, and the marker that a
/// child's state was saved once (so a deleted state file reads as tampering, not a first start).
pub const CHILD_STATE_FILE: &str = "daemon-child.json";
pub const CHILD_TRUST_FILE: &str = "daemon-instructions.json";
pub const CHILD_SETTINGS_FILE: &str = "daemon-child-settings.json";
pub const CHILD_RAN_MARKER: &str = "daemon-child.ran";
/// The command that pins the worker folder's instruction files (`CHILD_TRUST_FILE`), in a user
/// install and in a system install, where the owner runs it as the worker (root is refused, since
/// the record lies in the worker's state directory). Only the owner runs it: nothing re-pins.
pub const TRUST_COMMAND: &str = "crew daemon --trust-instructions";
pub const SYSTEM_TRUST_COMMAND: &str = "sudo -u crew-worker crew daemon --trust-instructions";
/// The evidence of the daemon's unattended child (task #126): one JSON line per turn it ran
/// (`TURNS_LOG`, rotated as `turns.jsonl.1` ... up to `TURNS_LOG_KEEP_MAX`), each turn's raw
/// stream-json events (`TURNS_DIR/t<N>.jsonl`), and the turn running now (`CHILD_TURN_FILE`,
/// which the hook reads to attribute its audit lines). Only `crew` writes them.
pub const TURNS_LOG: &str = "turns.jsonl";
pub const TURNS_DIR: &str = "turns";
pub const CHILD_TURN_FILE: &str = "daemon-turn.json";
/// The most rotated `TURNS_LOG` files `[daemon.child] log_keep` allows.
pub const TURNS_LOG_KEEP_MAX: u32 = 20;
/// The running daemon's pid, version and start time, and the last error it met, for
/// `crew daemon --status`.
pub const DAEMON_STATUS_FILE: &str = "daemon-status.json";
/// The owner's minisign public key that updates must be signed with (decision #128), in the policy
/// directory: the user's own (`crew update --set-key`), root's `/etc/crew/update.pub` in a system
/// install. Pinned by hand, never fetched from the server.
pub const UPDATE_KEY_FILE: &str = "update.pub";
/// When the daemon last tried to apply an update the server announced, so it tries at most once an
/// hour across restarts.
pub const UPDATE_STATE_FILE: &str = "daemon-update.json";
/// A system install's update request (decision #128, task #131): the worker's daemon writes it in
/// its state directory when the server announces a newer release, and root's `crew root-update`
/// (run by `crew-update.path`) reads it as a hint only: a version, nothing root trusts.
pub const UPDATE_REQUEST_FILE: &str = "update-request.json";
/// Root's own directory for `crew root-update` (its backoff record and lock). Not in the worker's
/// state directory, whose entries the worker can rename and replace even when root owns them.
pub const ROOT_UPDATE_DIR: &str = "/var/lib/crew-update";
/// The worker's Claude Code settings in a system install's policy directory, root's: written by
/// `crew install --system`, passed to the daemon's child as `--settings`.
pub const WORKER_SETTINGS: &str = "worker-settings.json";
/// The details file the Crewwire section of the global Claude Code instructions points to
/// (`crew::guide::details`), in the policy directory: instructions an agent reads, so `crew`'s to
/// write (root's in a system install) and in the protected set.
pub const AGENT_GUIDE_FILE: &str = "agent-guide.md";
/// Claude Code's global instructions, in a home directory: `CLAUDE_DIR/CLAUDE_MD`.
pub const CLAUDE_DIR: &str = ".claude";
pub const CLAUDE_MD: &str = "CLAUDE.md";

/// The global Claude Code instructions file of the account whose home is `home` (the user's own,
/// or the worker's `worker_home`).
#[must_use]
pub fn claude_md(home: &Path) -> PathBuf {
    home.join(CLAUDE_DIR).join(CLAUDE_MD)
}

/// The system install's fixed directories the protected set of `auto` names: the owner's, and
/// those whose `crew*` entries are the install's sudoers drop-ins and service units.
const SYSTEM_OWNER_DIR: &str = "/etc/crew";
/// The worker's sudoers drop-in that `crew install --system` writes. It does not start with
/// `crew`, so the protected set names it on its own.
pub const SYSTEM_SUDOERS: &str = "/etc/sudoers.d/50-crew-worker";
const SYSTEM_CREW_NAMED: &[&str] = &[
    "/etc/sudoers.d",
    "/etc/systemd/system",
    "/usr/lib/systemd/system",
    "/lib/systemd/system",
];

/// How `crew` is installed on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Install {
    /// Everything in the user's config directory, owned and written by the user.
    User,
    /// `/etc/crew/install.toml` names this process's uid as the worker (or it runs as root).
    System,
    /// `/etc/crew/install.toml` exists but fails a check or does not parse: no file location can
    /// be trusted, so every accessor fails and the mode is `off`.
    Broken,
}

/// What the worker may do as root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Sudo {
    /// Only the owner's root actions (`crew root run NAME`, decision #100).
    Actions,
    /// Any command through `sudo`: only a system install on a machine `environments.toml`
    /// declares, and only while that entry matches and has not expired.
    Full,
}

impl Sudo {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Actions => "actions",
            Self::Full => "full",
        }
    }
}

/// Who must own a file the worker obeys, and how private it must be.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Trust {
    /// Read and written by its owner only (no group or other bits), since whoever can write it
    /// decides what the worker runs. Windows ACLs are not checked (see SECURITY.md).
    OwnerPrivate,
    /// The system install's: a regular file (not a link) owned by root, that group and others
    /// may not write (group read is how the worker reads it), in directories up to `/` that are
    /// root's and that group and others may not write either. Never built on Windows.
    Root(SystemRoot),
}

impl Trust {
    /// Why `path` cannot be trusted, if it cannot; a file that does not exist passes here and
    /// fails where it is read.
    #[must_use]
    pub fn check(&self, path: &Path) -> Option<String> {
        match self {
            Self::OwnerPrivate => owner_private(path),
            Self::Root(root) => root_owned(root, path),
        }
    }
}

/// Nothing is checked where files have no mode (`platform::FILE_MODES`, Windows).
fn owner_private(path: &Path) -> Option<String> {
    let mode = platform::file_mode(&std::fs::metadata(path).ok()?)? & 0o777;
    (mode & 0o077 != 0).then(|| {
        format!(
            "{} has mode {mode:o}: only its owner may read or write it (chmod 600)",
            path.display()
        )
    })
}

fn root_owned(root: &SystemRoot, path: &Path) -> Option<String> {
    if !platform::FILE_MODES {
        return Some(format!(
            "{}: root ownership cannot be checked on this system",
            path.display()
        ));
    }
    if std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return None;
    }
    system::root_owned(&facts::Machine { root }, root, path).err()
}

/// Whether `crew` may create the directories its layout names when they are missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dirs {
    /// The user install: callers create them as they always did.
    OnDemand,
    /// The system install: only its installer creates them, as root with their owners, so a
    /// `crew` running as root never makes one with root's by accident.
    Installed,
}

impl Dirs {
    /// Call before creating `dir`, or anything in it, on demand.
    ///
    /// # Errors
    ///
    /// In a system install, `dir` is not an existing directory: the message names the installer.
    pub fn check(self, dir: &Path) -> Result<()> {
        match self {
            Self::OnDemand => Ok(()),
            Self::Installed if dir.is_dir() => Ok(()),
            Self::Installed => Err(CrewError::Local(format!(
                "{} does not exist: in a system install only the installer creates crew's directories, as root \
                 and with their owners; reinstall (sudo crew install --system) instead of creating it by hand",
                dir.display()
            ))),
        }
    }
}

/// The values of the environment variables that move files, read once.
#[derive(Clone, Debug, Default)]
struct Overrides {
    /// `CREW_POLICY`, when non-empty and absolute.
    policy: Option<PathBuf>,
    /// `CREW_STATE`, as set (even empty).
    state: Option<PathBuf>,
    /// `CREW_CONFIG`, as set (even empty).
    crew_config: Option<OsString>,
}

/// What the `install:` line says beyond the install itself.
// The system and broken installs are resolved on Unix only; Windows always gets the user install.
#[derive(Clone, Debug)]
enum Detail {
    User,
    System {
        worker_user: String,
        worker_uid: u32,
        environment: Option<String>,
        /// Why `install.toml`'s `sudo = "full"` was cut to actions.
        refused: Option<String>,
        /// The process runs as root (uid 0, or the test root's uid): the owner's `sudo crew ...`.
        as_root: bool,
    },
    Broken(String),
}

#[derive(Clone, Debug)]
pub struct Layout {
    install: Install,
    sudo: Sudo,
    /// `None` when no config directory can be found (no `HOME` or `APPDATA`): only the commands
    /// that need one fail, so `crew update` and `crew --version` work without it. Always `None`
    /// in a broken install.
    policy_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    /// `None`: wherever the running `crew` is, which `crew update` replaces.
    bin_dir: Option<PathBuf>,
    owner_writes: Trust,
    env_overrides: bool,
    overrides: Overrides,
    detail: Detail,
    /// A system install on this machine that is not this uid's (the owner's own login): `crew`
    /// resolved the user install, whose `crew.conf` is not the worker's.
    system_elsewhere: Option<SystemElsewhere>,
}

/// The system install of this machine, seen from a uid that is neither root nor its worker.
#[derive(Clone, Debug)]
pub struct SystemElsewhere {
    pub worker_user: String,
    /// Root's `crew.conf`, the worker's server and token.
    pub crew_conf: PathBuf,
    /// Where the installer put root's `crew`, which only root's updater replaces.
    pub bin_dir: PathBuf,
}

impl SystemElsewhere {
    /// Says whose config `command` should use: printed when this uid's own credentials come from
    /// its user `crew.conf` (`used`), which may hold a token from before the worker was linked.
    #[must_use]
    pub fn warning(&self, command: &str, used: &Path) -> String {
        format!(
            "warning: this machine is a system install: the agent's config is {} (root's, readable by {}); \
             this uid is not the worker, so crew used its own {}, whose token may be stale (401 bad_token); \
             run it as the worker: sudo -u {} crew {command}",
            self.crew_conf.display(),
            self.worker_user,
            used.display(),
            self.worker_user,
        )
    }

    /// The same, appended to the error of a uid that has no credentials of its own.
    #[must_use]
    pub fn hint(&self, command: &str) -> String {
        format!(
            "this machine is a system install: the agent's config is {} (root's, readable by {}); run it as \
             the worker: sudo -u {} crew {command}",
            self.crew_conf.display(),
            self.worker_user,
            self.worker_user,
        )
    }
}

impl Layout {
    /// This machine's install, for this process: the system install when the root-owned
    /// `/etc/crew/install.toml` names this uid as the worker (or this is root), broken when that
    /// file exists but fails a check, the user install otherwise (no file, another uid, Windows).
    /// The path is fixed; only a debug build's `CREW_TEST_ROOT` moves it (`SystemRoot::from_env`).
    #[must_use]
    pub fn resolve() -> Self {
        // `RACK_*` stands in for an unset `CREW_*` for one release (`legacy::var_os`).
        let env = |name: &str| crate::legacy::var_os(name);
        // The system install's checks are file owners and modes, which only Unix has.
        if !platform::FILE_MODES {
            return Self::user_with(&env);
        }
        let root = SystemRoot::from_env(&env);
        Self::resolve_with(&facts::Machine { root: &root }, &root, &env)
    }

    pub(crate) fn resolve_with(
        facts: &dyn facts::Facts,
        root: &SystemRoot,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> Self {
        let install = match system::read_install(facts, root) {
            system::Found::Absent => return Self::user_with(env),
            system::Found::Broken(why) => return Self::broken(why, root),
            system::Found::Install(i) => i,
        };
        match facts.euid() {
            None => Self::broken(
                "cannot tell this process's uid, so not whether it is the worker".to_owned(),
                root,
            ),
            // Any other uid is a person or agent of its own (the owner's main agent on the same
            // machine): the system install is not theirs.
            Some(uid) if uid != install.worker_uid && uid != 0 => Self {
                system_elsewhere: Some(SystemElsewhere {
                    crew_conf: root.path(&install.policy_dir).join(CREW_CONF),
                    bin_dir: root.path(&install.bin_dir),
                    worker_user: install.worker_user,
                }),
                ..Self::user_with(env)
            },
            Some(uid) => {
                let (sudo, refused) = system::grant(facts, root, &install);
                Self {
                    install: Install::System,
                    sudo,
                    policy_dir: Some(root.path(&install.policy_dir)),
                    state_dir: Some(root.path(&install.state_dir)),
                    bin_dir: Some(root.path(&install.bin_dir)),
                    owner_writes: Trust::Root(root.clone()),
                    env_overrides: false,
                    overrides: Overrides::default(),
                    detail: Detail::System {
                        worker_user: install.worker_user,
                        worker_uid: install.worker_uid,
                        environment: install.environment,
                        refused,
                        as_root: uid == 0 || uid == root.uid(),
                    },
                    system_elsewhere: None,
                }
            }
        }
    }

    fn broken(why: String, root: &SystemRoot) -> Self {
        Self {
            install: Install::Broken,
            sudo: Sudo::Actions,
            policy_dir: None,
            state_dir: None,
            bin_dir: None,
            owner_writes: Trust::Root(root.clone()),
            env_overrides: false,
            overrides: Overrides::default(),
            detail: Detail::Broken(why),
            system_elsewhere: None,
        }
    }

    /// The user install, from this process's environment, whatever `/etc/crew` holds.
    #[must_use]
    pub fn user() -> Self {
        Self::user_with(&|name| crate::legacy::var_os(name))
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
                policy: env("CREW_POLICY")
                    .filter(|v| !v.is_empty() && Path::new(v).is_absolute())
                    .map(PathBuf::from),
                state: env("CREW_STATE").map(PathBuf::from),
                crew_config: env("CREW_CONFIG"),
            },
            detail: Detail::User,
            system_elsewhere: None,
        }
    }

    /// The user install with every file in `dir` and no environment override, for an explicit
    /// directory (`crew join --config-dir DIR`, tests).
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
            detail: Detail::User,
            system_elsewhere: None,
        }
    }

    /// The machine's system install when this uid resolved the user install beside it.
    #[must_use]
    pub fn system_elsewhere(&self) -> Option<&SystemElsewhere> {
        self.system_elsewhere.as_ref()
    }

    #[must_use]
    pub fn install(&self) -> Install {
        self.install
    }

    /// What the worker gets: in a system install `full` only while its machine is declared.
    #[must_use]
    pub fn sudo(&self) -> Sudo {
        self.sudo
    }

    /// Why `install.toml` asked for `sudo = "full"` and got actions (the machine is not declared,
    /// its entry expired...).
    #[must_use]
    pub fn sudo_refused(&self) -> Option<&str> {
        match &self.detail {
            Detail::System { refused, .. } => refused.as_deref(),
            Detail::User | Detail::Broken(_) => None,
        }
    }

    /// Whether this process is root in a system install (the owner's `sudo crew ...`): it may
    /// only run the owner's commands, since everything else writes into the worker's directory.
    #[must_use]
    pub fn runs_as_root(&self) -> bool {
        matches!(&self.detail, Detail::System { as_root: true, .. })
    }

    /// The loud warning for a system install cut to actions (an expired or undeclared environment)
    /// whose installed sudoers drop-in, when this process can read it (root can, the worker cannot),
    /// still grants the worker every command: `crew` only stops letting `sudo` through its own
    /// checks, while `sudo` itself keeps obeying the file until the owner reinstalls.
    #[must_use]
    pub fn sudoers_overgrant(&self) -> Option<String> {
        let (Detail::System { .. }, Trust::Root(root), Sudo::Actions) = (&self.detail, &self.owner_writes, self.sudo)
        else {
            return None;
        };
        let path = root.path(Path::new(SYSTEM_SUDOERS));
        let text = std::fs::read_to_string(&path).ok()?;
        let full = text.lines().map(str::trim).any(|l| {
            !l.starts_with('#')
                && l.split_whitespace()
                    .collect::<Vec<_>>()
                    .ends_with(&["NOPASSWD:", "ALL"])
        });
        full.then(|| {
            format!(
                "WARNING: {} still grants the worker every command as root (NOPASSWD: ALL), but this install is cut to \
                 sudo actions{}: sudo obeys the file, not crew. Revoke it: sudo crew install --system --sudo actions",
                path.display(),
                self.sudo_refused().map_or_else(String::new, |why| format!(" ({why})"))
            )
        })
    }

    /// Why the install is broken, when it is.
    #[must_use]
    pub fn broken_reason(&self) -> Option<&str> {
        match &self.detail {
            Detail::Broken(why) => Some(why),
            Detail::User | Detail::System { .. } => None,
        }
    }

    /// The `install:` line of `crew mode show` and `crew whoami`, from local files only, with
    /// control characters escaped so a reason quoting a file cannot forge a line.
    #[must_use]
    pub fn install_line(&self) -> String {
        let line = match &self.detail {
            Detail::User => "install: user".to_owned(),
            Detail::System {
                worker_user,
                environment,
                ..
            } => {
                let env = environment
                    .as_deref()
                    .map_or_else(String::new, |e| format!(", environment {e}"));
                format!(
                    "install: system (worker {worker_user}, sudo {}{env})",
                    self.sudo.as_str()
                )
            }
            Detail::Broken(why) => format!("install: BROKEN ({why}): mode off"),
        };
        line.chars()
            .map(|c| {
                if c.is_control() {
                    c.escape_debug().to_string()
                } else {
                    c.to_string()
                }
            })
            .collect()
    }

    /// The rule the files the owner writes for the worker (the policy) must pass.
    #[must_use]
    pub fn owner_writes(&self) -> &Trust {
        &self.owner_writes
    }

    /// Whether `CREW_POLICY`, `CREW_STATE`, `CREW_CONFIG`, `CREW_URL` and `CREW_TOKEN` are
    /// honoured: only by `Layout::user()`, never in a system install, where the worker could
    /// otherwise point itself at files it wrote.
    #[must_use]
    pub fn env_overrides(&self) -> bool {
        self.env_overrides
    }

    /// Whether missing directories may be created on demand.
    #[must_use]
    pub fn dirs(&self) -> Dirs {
        match self.install {
            Install::User => Dirs::OnDemand,
            Install::System | Install::Broken => Dirs::Installed,
        }
    }

    #[must_use]
    pub fn bin_dir(&self) -> Option<&Path> {
        self.bin_dir.as_deref()
    }

    /// Where the owner's files are: the policy (unless `CREW_POLICY` moves it), the mode and
    /// `crew.conf`. Root's in a system install; the config directory in the user install.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn policy_dir(&self) -> Result<&Path> {
        self.policy_dir.as_deref().ok_or_else(|| self.no_dir())
    }

    /// Where the worker's own files are: audit log, active profile, spool, sessions, locks and
    /// the default state file. The worker's in a system install; the config directory in the
    /// user install.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn state_dir(&self) -> Result<&Path> {
        self.state_dir.as_deref().ok_or_else(|| self.no_dir())
    }

    /// `CREW_POLICY` when the owner set it to an absolute path, else `policy.toml` in the policy
    /// directory. Never a path from a job or the current directory (a relative one would be).
    ///
    /// # Errors
    ///
    /// No `CREW_POLICY` and no config directory, or the install is broken.
    pub fn policy_file(&self) -> Result<PathBuf> {
        match &self.overrides.policy {
            Some(p) => Ok(p.clone()),
            None => Ok(self.policy_dir()?.join(POLICY_FILE)),
        }
    }

    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn mode_file(&self) -> Result<PathBuf> {
        Ok(self.policy_dir()?.join(MODE_FILE))
    }

    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn mode_lock(&self) -> Result<PathBuf> {
        Ok(self.policy_dir()?.join(MODE_LOCK))
    }

    /// Where the worker's mode is read and written: the user install's `mode.json` as always, or
    /// the system install's root-owned `mode.json` with the worker's narrowing overlay
    /// (`MODE_OVERLAY` in the state directory). The only way to the mode files.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn mode_store(&self) -> Result<ModeStore> {
        let file = self.mode_file()?;
        match (&self.detail, &self.owner_writes) {
            (Detail::System { worker_uid, .. }, Trust::Root(root)) => Ok(ModeStore::system(
                file,
                self.state_dir()?.join(MODE_OVERLAY),
                root.clone(),
                *worker_uid,
                platform::effective_uid(),
            )),
            _ => Ok(ModeStore::user(file)),
        }
    }

    /// The worker's mode now. A broken install is `off`, its reason the install's, as a damaged
    /// `mode.json` is (`policy::mode::read`): nobody can tell what the owner chose.
    ///
    /// # Errors
    ///
    /// The user install has no config directory (no mode was ever set there).
    pub fn mode(&self, now: u64) -> Result<Effective> {
        self.mode_reading(now).map(|r| r.effective)
    }

    /// `mode`, with what the system install's overlay did to it.
    ///
    /// # Errors
    ///
    /// The user install has no config directory (no mode was ever set there).
    pub fn mode_reading(&self, now: u64) -> Result<Reading> {
        if let Detail::Broken(why) = &self.detail {
            return Ok(Reading {
                effective: Effective::fallback(
                    crate::policy::mode::Mode::Off,
                    format!("the system install is broken ({why})"),
                ),
                overlay: None,
            });
        }
        Ok(self.mode_store()?.reading(now))
    }

    /// The default `crew.conf`; `CREW_CONFIG` (see `crew_config`) is read before it.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn crew_conf(&self) -> Result<PathBuf> {
        Ok(self.policy_dir()?.join(CREW_CONF))
    }

    /// `CREW_CONFIG` when set and non-empty: the file read before the default `crew.conf`.
    #[must_use]
    pub fn crew_config(&self) -> Option<&Path> {
        self.overrides
            .crew_config
            .as_deref()
            .filter(|v| !v.is_empty())
            .map(Path::new)
    }

    /// `CREW_CONFIG` exactly as set, even empty.
    // NOTE(layout): only `crew join --resume` reads it this way: there an empty `CREW_CONFIG`
    // still counts as "not the default dir", unlike everywhere else. Kept as it was.
    #[must_use]
    pub fn crew_config_as_set(&self) -> Option<&Path> {
        self.overrides.crew_config.as_deref().map(Path::new)
    }

    /// `--state FILE` when given, else `CREW_STATE` (even empty, as before), else `state.json`.
    ///
    /// # Errors
    ///
    /// Neither is set and no config directory could be found, or the install is broken.
    pub fn state_file(&self, flag: Option<&str>) -> Result<PathBuf> {
        match flag.map(PathBuf::from).or_else(|| self.overrides.state.clone()) {
            Some(p) => Ok(p),
            None => Ok(self.state_dir()?.join(STATE_FILE)),
        }
    }

    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn audit_log(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(AUDIT_LOG))
    }

    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn active_file(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(ACTIVE_FILE))
    }

    /// The default `crew daemon --spool`.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn spool_dir(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(SPOOL_DIR))
    }

    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn sessions_dir(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(SESSIONS_DIR))
    }

    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn daemon_lock(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(DAEMON_LOCK))
    }

    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn notified_file(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(NOTIFIED_FILE))
    }

    /// The pinned update key (`UPDATE_KEY_FILE` in the policy directory): checked with
    /// `owner_writes` before it is trusted.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn update_key(&self) -> Result<PathBuf> {
        Ok(self.policy_dir()?.join(UPDATE_KEY_FILE))
    }

    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn update_state(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(UPDATE_STATE_FILE))
    }

    /// The update request of a system install's daemon (`UPDATE_REQUEST_FILE` in the state
    /// directory), for `crew root-update`.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn update_request(&self) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(UPDATE_REQUEST_FILE))
    }

    /// The worker's uid that `install.toml` names, in a system install.
    #[must_use]
    pub fn worker_uid(&self) -> Option<u32> {
        match &self.detail {
            Detail::System { worker_uid, .. } => Some(*worker_uid),
            Detail::User | Detail::Broken(_) => None,
        }
    }

    /// The root-owned `--settings` of the daemon's child in a system install (`WORKER_SETTINGS` in
    /// the policy directory); `None` in the user install, where the daemon writes its own.
    #[must_use]
    pub fn worker_settings(&self) -> Option<PathBuf> {
        match self.install {
            Install::System => self.policy_dir.as_ref().map(|d| d.join(WORKER_SETTINGS)),
            Install::User | Install::Broken => None,
        }
    }

    /// The details file of the global instructions' Crewwire section (`AGENT_GUIDE_FILE` in the
    /// policy directory): the user's own, or root's in a system install.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn agent_guide(&self) -> Result<PathBuf> {
        Ok(self.policy_dir()?.join(AGENT_GUIDE_FILE))
    }

    /// The global Claude Code instructions of the worker of a system install (`claude_md` of
    /// `worker_home`); `None` in the user install, whose home comes from the environment.
    #[must_use]
    pub fn worker_claude_md(&self) -> Option<PathBuf> {
        self.worker_home().map(|h| claude_md(&h))
    }

    /// The worker's home: `WORKER_HOME` in the state directory of a system install, `None` in the
    /// user install (the user's own home, from the environment).
    #[must_use]
    pub fn worker_home(&self) -> Option<PathBuf> {
        match self.install {
            Install::System => self.state_dir.as_ref().map(|d| d.join(WORKER_HOME)),
            Install::User | Install::Broken => None,
        }
    }

    /// The places the protected set of `auto` guards on this install, without the owner's
    /// `[protected]` additions (`Sources::extra`, which come from the policy). The user install's
    /// are as they always were: the config directory, the policy file, `CREW_CONFIG`, the home
    /// from `HOME`/`USERPROFILE` (else the passwd entry), `APPDATA`, `CLAUDE_CONFIG_DIR` and the
    /// running binary. A system install's home is the worker's (`worker_home`), whatever `HOME`
    /// says, and it adds `SystemPlaces`: the owner's directory, the worker's own state files, the
    /// sudoers drop-ins and units named `crew*`, the overlay's name, and the sudo grant.
    ///
    /// # Errors
    ///
    /// No config directory could be found, or the install is broken.
    pub fn protected_sources(&self) -> Result<Sources> {
        self.protected_sources_with(&|name| std::env::var_os(name), FLAVOR)
    }

    pub(crate) fn protected_sources_with(
        &self,
        env: &dyn Fn(&str) -> Option<OsString>,
        flavor: Flavor,
    ) -> Result<Sources> {
        // A relative value is no place anyone meant: ignored, as the XDG spec asks for its variables.
        let var = |name: &str| {
            env(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let system = self.system_places()?;
        let home = match (&system, flavor) {
            (Some(_), _) => self.worker_home(),
            (None, Flavor::Windows) => var(platform::HOME_VAR),
            (None, Flavor::Unix) => var(platform::HOME_VAR).or_else(passwd_home),
        };
        Ok(Sources {
            config_dir: self.policy_dir()?.to_path_buf(),
            policy_file: self.policy_file()?,
            crew_config: self.crew_config().filter(|p| p.is_absolute()).map(Path::to_path_buf),
            home,
            appdata: match (&system, flavor) {
                (None, Flavor::Windows) => var("APPDATA"),
                _ => None,
            },
            claude_dir: var("CLAUDE_CONFIG_DIR"),
            exe: std::env::current_exe().ok(),
            extra: Vec::new(),
            flavor,
            system,
        })
    }

    /// `None` in the user install.
    fn system_places(&self) -> Result<Option<SystemPlaces>> {
        let root = match (&self.install, &self.owner_writes) {
            (Install::System, Trust::Root(root)) => root,
            (Install::Broken, _) => return Err(self.no_dir()),
            _ => return Ok(None),
        };
        // Under a test root the real spelling is named too: naming more only tightens.
        let fixed = |p: &str| {
            let at = root.path(Path::new(p));
            let real = PathBuf::from(p);
            if at == real { vec![at] } else { vec![at, real] }
        };
        let state = self.state_dir()?;
        // The details file is inside the owner's directory already; named on its own as well, so
        // the set says what it guards even if that directory ever moves.
        let mut places = vec![self.policy_dir()?.to_path_buf(), self.agent_guide()?];
        places.extend(fixed(SYSTEM_OWNER_DIR));
        places.extend(fixed(SYSTEM_SUDOERS));
        places.extend(fixed(ROOT_UPDATE_DIR));
        // The old system install's places, while `sudo crew install --system` has not moved them
        // (`install::migration`): the old owner directory holds a token.
        for old in [
            crate::legacy::system::POLICY_DIR,
            crate::legacy::system::SUDOERS,
            crate::legacy::system::ROOT_UPDATE_DIR,
        ] {
            places.extend(fixed(old));
        }
        // Only `crew` writes these; the agent's file tools and commands may not (`rm limits.json`
        // would undo main's limits, the log is the record of what it did, the spool and sessions
        // hold job bodies and inbox tokens).
        places.extend(
            [
                MODE_OVERLAY,
                AUDIT_LOG,
                ACTIVE_FILE,
                SPOOL_DIR,
                SESSIONS_DIR,
                DAEMON_LOCK,
                NOTIFIED_FILE,
                STATE_FILE,
                CHILD_STATE_FILE,
                CHILD_TRUST_FILE,
                CHILD_SETTINGS_FILE,
                CHILD_RAN_MARKER,
                UPDATE_STATE_FILE,
                UPDATE_REQUEST_FILE,
                TURNS_LOG,
                TURNS_DIR,
                CHILD_TURN_FILE,
                DAEMON_STATUS_FILE,
            ]
            .iter()
            .map(|name| state.join(name)),
        );
        places.extend((1..=AUDIT_KEEP).map(|n| state.join(format!("{AUDIT_LOG}.{n}"))));
        places.extend((1..=TURNS_LOG_KEEP_MAX).map(|n| state.join(format!("{TURNS_LOG}.{n}"))));
        places.sort();
        places.dedup();
        Ok(Some(SystemPlaces {
            places,
            crew_named_in: SYSTEM_CREW_NAMED.iter().flat_map(|d| fixed(d)).collect(),
            names: vec![MODE_OVERLAY.to_owned()],
            sudo: self.sudo,
        }))
    }

    /// The name of the environment of `environments.toml` under `root` that declares this machine
    /// (hostname and machine id, read under `root` too) and has not expired; for `crew install
    /// --system --sudo full`, which writes it into `install.toml`.
    ///
    /// # Errors
    ///
    /// Why no entry qualifies: the file is missing, not root's (`root.uid()`), damaged, names
    /// other machines only, or the matching entry expired. Always on a system without file owners.
    pub fn this_machine_environment(root: &SystemRoot) -> std::result::Result<String, String> {
        if !platform::FILE_MODES {
            return Err("this system has no file owners to check environments.toml with".to_owned());
        }
        system::this_machine(&facts::Machine { root }, root)
    }

    /// The lock of `crew watch` and `crew listen`: it follows the state file (`--state` moves
    /// both), not the state directory.
    #[must_use]
    pub fn watch_lock(state_file: &Path) -> PathBuf {
        with_suffix(state_file, WATCH_LOCK_SUFFIX)
    }

    fn no_dir(&self) -> CrewError {
        match &self.detail {
            Detail::Broken(why) => CrewError::Local(format!(
                "the system install is broken ({why}), so crew finds none of its files and the mode is off; \
                 fix it as root or reinstall"
            )),
            Detail::User | Detail::System { .. } => {
                CrewError::Usage("cannot find a config directory; pass --state FILE".to_owned())
            }
        }
    }
}

/// The home directory of this process's user from `/etc/passwd`, when `HOME` is unset. Linux
/// only (`platform::own_passwd`).
fn passwd_home() -> Option<PathBuf> {
    let (uid, passwd) = platform::own_passwd()?;
    protected::home_of(&passwd, uid)
}

/// `~/.config/crew` on Unix (or `$XDG_CONFIG_HOME/crew`), `%APPDATA%\crew` on Windows.
fn user_dir(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let base = match platform::CONFIG_BASE {
        ConfigBase::AppData => env("APPDATA").map(PathBuf::from),
        // A relative value is ignored, as the XDG Base Directory spec asks.
        ConfigBase::Xdg => env("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".config"))),
    };
    base.map(|b| b.join("crew"))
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
        assert_eq!(l.state_dir().expect("dir"), Path::new("/x/crew"));
        assert_eq!(l.policy_dir().expect("dir"), Path::new("/x/crew"));
        let l = layout(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "rel")]);
        assert_eq!(l.mode_file().expect("mode"), Path::new("/h/.config/crew/mode.json"));
        assert_eq!(
            l.policy_file().expect("policy"),
            Path::new("/h/.config/crew/policy.toml")
        );
        assert_eq!(
            l.state_file(None).expect("state"),
            Path::new("/h/.config/crew/state.json")
        );
    }

    #[cfg(unix)]
    #[test]
    fn overrides_win_and_a_relative_policy_is_ignored() {
        let l = layout(&[("HOME", "/h"), ("CREW_POLICY", "/p.toml"), ("CREW_STATE", "/s.json")]);
        assert_eq!(l.policy_file().expect("policy"), Path::new("/p.toml"));
        assert_eq!(l.state_file(None).expect("state"), Path::new("/s.json"));
        assert_eq!(l.state_file(Some("/f.json")).expect("flag"), Path::new("/f.json"));
        let l = layout(&[("HOME", "/h"), ("CREW_POLICY", "p.toml"), ("CREW_CONFIG", "")]);
        assert_eq!(
            l.policy_file().expect("policy"),
            Path::new("/h/.config/crew/policy.toml")
        );
        assert_eq!(l.crew_config(), None);
        assert_eq!(l.crew_config_as_set(), Some(Path::new("")));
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
        let l = layout(&[("CREW_POLICY", abs)]);
        assert_eq!(l.policy_file().expect("policy"), Path::new(abs));
        assert!(l.state_file(None).is_err());
    }

    #[test]
    fn user_in_ignores_the_environment() {
        let dir = std::env::temp_dir().join("crew-layout-user-in");
        let l = Layout::user_in(&dir);
        assert!(!l.env_overrides());
        assert_eq!(l.install(), Install::User);
        assert_eq!(l.sudo(), Sudo::Actions);
        assert_eq!(l.crew_conf().expect("conf"), dir.join("crew.conf"));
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
        let path = std::env::temp_dir().join(format!("crew-layout-trust-{}", std::process::id()));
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

    #[cfg(unix)]
    mod system {
        use super::super::facts::Facts;
        use super::super::system::tests::{Fake, MACHINE_ID, WORKER, environments, install_toml};
        use super::super::system::{ENVIRONMENTS_FILE, INSTALL_FILE};
        use super::*;

        /// Every variable `Layout::user()` honours, set, so a system layout is seen to ignore them.
        fn resolve(f: &Fake) -> Layout {
            let vars: HashMap<&str, &str> = [
                ("HOME", "/home/owner"),
                ("CREW_POLICY", "/tmp/p.toml"),
                ("CREW_STATE", "/tmp/s.json"),
                ("CREW_CONFIG", "/tmp/r.conf"),
                ("XDG_CONFIG_HOME", "/tmp/x"),
            ]
            .into_iter()
            .collect();
            Layout::resolve_with(f, &SystemRoot::real(), &|n| vars.get(n).map(OsString::from))
        }

        fn full(f: &mut Fake, envs: &str) {
            f.file(INSTALL_FILE, 0, 0o644, &install_toml("full", "environment = \"rtx\"\n"));
            f.file(ENVIRONMENTS_FILE, 0, 0o644, envs);
        }

        #[test]
        fn resolutions() {
            let actions = install_toml("actions", "");
            type Setup = fn(&mut Fake);
            // (case, setup of a machine with a valid actions install run by the worker, expected
            // install, expected sudo, a piece of `install_line()`).
            let table: [(&str, Setup, Install, Sudo, &str); 18] = [
                (
                    "no file",
                    |f| {
                        f.files.remove(Path::new(INSTALL_FILE));
                    },
                    Install::User,
                    Sudo::Actions,
                    "install: user",
                ),
                (
                    "worker",
                    |_| {},
                    Install::System,
                    Sudo::Actions,
                    "install: system (worker crew-worker, sudo actions)",
                ),
                (
                    "root",
                    |f| f.euid = Some(0),
                    Install::System,
                    Sudo::Actions,
                    "install: system",
                ),
                (
                    "another uid",
                    |f| f.euid = Some(1000),
                    Install::User,
                    Sudo::Actions,
                    "install: user",
                ),
                (
                    "uid unknown",
                    |f| f.euid = None,
                    Install::Broken,
                    Sudo::Actions,
                    "cannot tell this process's uid",
                ),
                (
                    "an old install not migrated",
                    |f| {
                        f.files.remove(Path::new(INSTALL_FILE));
                        f.file(
                            crate::legacy::system::INSTALL_FILE,
                            0,
                            0o644,
                            &install_toml("actions", ""),
                        );
                    },
                    Install::Broken,
                    Sudo::Actions,
                    "not migrated yet",
                ),
                (
                    "symlink",
                    |f| f.link(INSTALL_FILE),
                    Install::Broken,
                    Sudo::Actions,
                    "is a link",
                ),
                (
                    "wrong owner",
                    |f| {
                        f.file(INSTALL_FILE, WORKER, 0o644, &install_toml("actions", ""));
                    },
                    Install::Broken,
                    Sudo::Actions,
                    "owned by uid 990",
                ),
                (
                    "group-writable",
                    |f| {
                        f.file(INSTALL_FILE, 0, 0o664, &install_toml("actions", ""));
                    },
                    Install::Broken,
                    Sudo::Actions,
                    "has mode 664",
                ),
                (
                    "parent writable",
                    |f| f.dir("/etc/crew", 0, 0o777),
                    Install::Broken,
                    Sudo::Actions,
                    "/etc/crew, above",
                ),
                (
                    "bad parse",
                    |f| f.file(INSTALL_FILE, 0, 0o644, "version = "),
                    Install::Broken,
                    Sudo::Actions,
                    "BROKEN",
                ),
                (
                    "unknown key",
                    |f| {
                        f.file(INSTALL_FILE, 0, 0o644, &install_toml("actions", "sudoers = \"ALL\"\n"));
                    },
                    Install::Broken,
                    Sudo::Actions,
                    "unknown field",
                ),
                (
                    "full on a declared machine",
                    |f| full(f, &environments("")),
                    Install::System,
                    Sudo::Full,
                    "install: system (worker crew-worker, sudo full, environment rtx)",
                ),
                (
                    "full on an undeclared machine",
                    |f| {
                        full(f, &environments(""));
                        f.hostname = Some("laptop".to_owned());
                    },
                    Install::System,
                    Sudo::Actions,
                    "sudo actions, environment rtx",
                ),
                (
                    "full, declared but expired",
                    |f| full(f, &environments("expires = 2026-12-14\n")),
                    Install::System,
                    Sudo::Actions,
                    "sudo actions",
                ),
                (
                    "full, expiring today still counts",
                    |f| full(f, &environments("expires = 2026-12-15\n")),
                    Install::System,
                    Sudo::Full,
                    "sudo full",
                ),
                (
                    "full, hostname matches, machine id does not",
                    |f| {
                        full(f, &environments(""));
                        f.machine_id = Some("f".repeat(32));
                    },
                    Install::System,
                    Sudo::Actions,
                    "sudo actions",
                ),
                (
                    "full with a loose environments.toml",
                    |f| {
                        full(f, &environments(""));
                        f.file(ENVIRONMENTS_FILE, 0, 0o666, &environments(""));
                    },
                    Install::System,
                    Sudo::Actions,
                    "sudo actions",
                ),
            ];
            for (case, setup, install, sudo, line) in table {
                let mut f = Fake::with_install(&actions);
                setup(&mut f);
                let l = resolve(&f);
                assert_eq!((l.install(), l.sudo()), (install, sudo), "{case}: {}", l.install_line());
                assert!(l.install_line().contains(line), "{case}: {}", l.install_line());
                if install == Install::Broken {
                    assert!(
                        l.install_line().ends_with("): mode off"),
                        "{case}: {}",
                        l.install_line()
                    );
                }
            }
        }

        #[test]
        fn a_refused_full_grant_says_why() {
            let mut f = Fake::with_install("");
            full(&mut f, &environments("expires = 2026-12-14\n"));
            let why = resolve(&f).sudo_refused().expect("refused").to_owned();
            assert_eq!(why, "environment `rtx` expired after 2026-12-14");
            f.machine_id = Some("f".repeat(32));
            assert!(
                resolve(&f)
                    .sudo_refused()
                    .expect("refused")
                    .contains("machine-id does not")
            );
            f.files.remove(Path::new(ENVIRONMENTS_FILE));
            assert!(resolve(&f).sudo_refused().expect("refused").contains("cannot inspect"));
            let mut f = Fake::with_install("");
            full(&mut f, &environments(""));
            assert_eq!(resolve(&f).sudo_refused(), None);
            assert_eq!(f.machine_id().as_deref(), Some(MACHINE_ID));
        }

        #[test]
        fn the_system_layout_ignores_the_environment_and_splits_owner_from_worker() {
            let l = resolve(&Fake::with_install(&install_toml("actions", "")));
            assert!(!l.env_overrides());
            assert_eq!(l.dirs(), Dirs::Installed);
            assert_eq!(l.owner_writes(), &Trust::Root(SystemRoot::real()));
            assert_eq!(l.policy_file().expect("policy"), Path::new("/etc/crew/policy.toml"));
            assert_eq!(l.mode_file().expect("mode"), Path::new("/etc/crew/mode.json"));
            assert_eq!(l.mode_lock().expect("lock"), Path::new("/etc/crew/mode.json.lock"));
            assert_eq!(l.crew_conf().expect("conf"), Path::new("/etc/crew/crew.conf"));
            assert_eq!(l.crew_config(), None);
            assert_eq!(l.crew_config_as_set(), None);
            assert_eq!(
                l.state_file(None).expect("state"),
                Path::new("/var/lib/crew/state.json")
            );
            assert_eq!(l.state_file(Some("/f.json")).expect("flag"), Path::new("/f.json"));
            assert_eq!(
                l.audit_log().expect("audit"),
                Path::new("/var/lib/crew/policy-audit.log")
            );
            assert_eq!(
                l.active_file().expect("active"),
                Path::new("/var/lib/crew/policy-active.json")
            );
            assert_eq!(l.spool_dir().expect("spool"), Path::new("/var/lib/crew/spool"));
            assert_eq!(l.sessions_dir().expect("sessions"), Path::new("/var/lib/crew/sessions"));
            assert_eq!(l.daemon_lock().expect("lock"), Path::new("/var/lib/crew/daemon.lock"));
            assert_eq!(
                l.notified_file().expect("notified"),
                Path::new("/var/lib/crew/daemon-notified.json")
            );
            assert_eq!(l.bin_dir(), Some(Path::new("/usr/local/bin")));
            // The same variables move the user install, so the table above is not vacuous.
            let mut f = Fake::with_install("");
            f.files.remove(Path::new(INSTALL_FILE));
            let u = resolve(&f);
            assert_eq!(u.policy_file().expect("policy"), Path::new("/tmp/p.toml"));
            assert_eq!(u.crew_config(), Some(Path::new("/tmp/r.conf")));
            assert_eq!(u.state_dir().expect("dir"), Path::new("/tmp/x/crew"));
        }

        #[test]
        fn the_protected_set_comes_from_the_install() {
            let vars: HashMap<&str, &str> = [
                ("HOME", "/home/owner"),
                ("CREW_CONFIG", "/tmp/r.conf"),
                ("CLAUDE_CONFIG_DIR", "/tmp/claude"),
            ]
            .into_iter()
            .collect();
            let env = |n: &str| vars.get(n).map(OsString::from);
            let sources = |l: &Layout| l.protected_sources_with(&env, Flavor::Unix).expect("sources");
            // The user install: as before phase 4, from the environment.
            let mut f = Fake::with_install("");
            f.files.remove(Path::new(INSTALL_FILE));
            let u = sources(&Layout::resolve_with(&f, &SystemRoot::real(), &env));
            assert!(u.system.is_none());
            assert_eq!(u.home.as_deref(), Some(Path::new("/home/owner")));
            assert_eq!(u.crew_config.as_deref(), Some(Path::new("/tmp/r.conf")));
            assert_eq!(u.config_dir, Path::new("/home/owner/.config/crew"));
            // The system install: the worker's home, no variable but CLAUDE_CONFIG_DIR (which only adds).
            let s = sources(&resolve(&Fake::with_install(&install_toml("actions", ""))));
            assert_eq!(s.home.as_deref(), Some(Path::new("/var/lib/crew/home")));
            assert_eq!(s.crew_config, None);
            assert_eq!(s.claude_dir.as_deref(), Some(Path::new("/tmp/claude")));
            assert_eq!(s.config_dir, Path::new("/etc/crew"));
            assert_eq!(s.policy_file, Path::new("/etc/crew/policy.toml"));
            // The child's evidence (task #126): its tools may neither read nor edit the turn
            // records, the raw streams or the current-turn file the hook trusts.
            let p = protected::Protected::new(&s);
            for (path, access) in [
                ("/var/lib/crew/turns/t7.jsonl", protected::Access::Read),
                ("/var/lib/crew/turns/t7.jsonl", protected::Access::Write),
                ("/var/lib/crew/turns.jsonl", protected::Access::Write),
                ("/var/lib/crew/turns.jsonl.4", protected::Access::Read),
                ("/var/lib/crew/daemon-turn.json", protected::Access::Write),
                ("/var/lib/crew/daemon-status.json", protected::Access::Write),
            ] {
                assert!(p.file(path, "/var/lib/crew/home/work", access).is_some(), "{path}");
            }
            for command in [
                "cat /var/lib/crew/turns/t7.jsonl",
                "rm /var/lib/crew/turns.jsonl",
                "cd /var/lib/crew && cat daemon-turn.json",
            ] {
                assert!(p.bash(command, None).is_some(), "{command}");
            }
            assert!(p.search("/var/lib/crew/turns", "/var/lib/crew/home/work").is_some());
            let sys = s.system.expect("system places");
            assert_eq!(sys.sudo, Sudo::Actions);
            assert_eq!(sys.names, ["limits.json"]);
            for place in [
                "/etc/crew",
                "/var/lib/crew/limits.json",
                "/var/lib/crew/policy-audit.log",
                "/var/lib/crew/policy-audit.log.3",
                "/var/lib/crew/policy-active.json",
                "/var/lib/crew/spool",
                "/var/lib/crew/sessions",
                "/var/lib/crew/turns.jsonl",
                "/var/lib/crew/turns.jsonl.1",
                "/var/lib/crew/turns.jsonl.20",
                "/var/lib/crew/turns",
                "/var/lib/crew/daemon-turn.json",
                "/var/lib/crew/daemon-status.json",
            ] {
                assert!(sys.places.contains(&PathBuf::from(place)), "{place}");
            }
            assert!(!sys.places.iter().any(|p| p.starts_with("/var/lib/crew/home")));
            assert!(sys.crew_named_in.contains(&PathBuf::from("/etc/sudoers.d")));
            assert!(sys.crew_named_in.contains(&PathBuf::from("/etc/systemd/system")));
            let mut f = Fake::with_install("");
            full(&mut f, &environments(""));
            assert_eq!(sources(&resolve(&f)).system.expect("system").sudo, Sudo::Full);
            // Broken: no place can be told, so the hook gets none (it denies everything anyway).
            let mut f = Fake::with_install(&install_toml("actions", ""));
            f.file(INSTALL_FILE, 0, 0o666, &install_toml("actions", ""));
            assert!(resolve(&f).protected_sources_with(&env, Flavor::Unix).is_err());
        }

        #[test]
        fn a_test_root_names_the_real_system_paths_too() {
            let root = SystemRoot::for_test(Path::new("/t"), 1000);
            let mut f = Fake::with_install("");
            f.files.clear();
            for d in ["/t", "/t/etc", "/t/etc/crew"] {
                f.dir(d, 1000, 0o755);
            }
            f.file("/t/etc/crew/install.toml", 1000, 0o644, &install_toml("actions", ""));
            let l = Layout::resolve_with(&f, &root, &|_| None);
            let sys = l
                .protected_sources_with(&|_| None, Flavor::Unix)
                .expect("sources")
                .system
                .expect("system");
            for place in ["/t/etc/crew", "/etc/crew", "/t/var/lib/crew/limits.json"] {
                assert!(sys.places.contains(&PathBuf::from(place)), "{place}");
            }
            for dir in ["/t/etc/sudoers.d", "/etc/sudoers.d"] {
                assert!(sys.crew_named_in.contains(&PathBuf::from(dir)), "{dir}");
            }
            assert_eq!(l.worker_home(), Some(PathBuf::from("/t/var/lib/crew/home")));
        }

        #[test]
        fn a_test_root_prefixes_every_system_path() {
            let root = SystemRoot::for_test(Path::new("/t"), 1000);
            let mut f = Fake::with_install("");
            f.files.clear();
            for d in ["/t", "/t/etc", "/t/etc/crew"] {
                f.dir(d, 1000, 0o755);
            }
            f.file("/t/etc/crew/install.toml", 1000, 0o644, &install_toml("actions", ""));
            let l = Layout::resolve_with(&f, &root, &|_| None);
            assert_eq!(l.install(), Install::System, "{}", l.install_line());
            assert_eq!(l.mode_file().expect("mode"), Path::new("/t/etc/crew/mode.json"));
            assert_eq!(l.state_dir().expect("state"), Path::new("/t/var/lib/crew"));
            assert_eq!(l.bin_dir(), Some(Path::new("/t/usr/local/bin")));
            f.file("/t/etc/crew/install.toml", 0, 0o644, &install_toml("actions", ""));
            assert_eq!(
                Layout::resolve_with(&f, &root, &|_| None).install(),
                Install::Broken,
                "not the test root's owner"
            );
        }

        #[test]
        fn root_is_told_apart_from_the_worker() {
            let mut f = Fake::with_install(&install_toml("actions", ""));
            assert!(!resolve(&f).runs_as_root(), "the worker");
            f.euid = Some(0);
            assert!(resolve(&f).runs_as_root());
            f.files.remove(Path::new(INSTALL_FILE));
            assert!(
                !resolve(&f).runs_as_root(),
                "root in a user install is not the system's root"
            );
        }

        /// The child's caps, trust record and settings are `crew`'s alone, like the spool.
        #[test]
        fn the_daemon_child_files_are_protected() {
            let l = resolve(&Fake::with_install(&install_toml("actions", "")));
            let sys = l
                .protected_sources_with(&|_| None, Flavor::Unix)
                .expect("sources")
                .system
                .expect("system");
            for name in [
                "daemon-child.json",
                "daemon-instructions.json",
                "daemon-child-settings.json",
                "daemon-child.ran",
                "daemon-update.json",
                "update-request.json",
            ] {
                assert!(sys.places.contains(&Path::new("/var/lib/crew").join(name)), "{name}");
            }
            // Root's updater directory: the worker cannot write it anyway; named so no tool tries.
            assert!(sys.places.contains(&PathBuf::from(ROOT_UPDATE_DIR)));
            assert_eq!(
                l.update_request().expect("request"),
                Path::new("/var/lib/crew/update-request.json")
            );
            assert_eq!(l.worker_uid(), Some(super::super::system::tests::WORKER));
            assert_eq!(Layout::user_in(Path::new("/x")).worker_uid(), None);
            assert_eq!(
                l.worker_settings().as_deref(),
                Some(Path::new("/etc/crew/worker-settings.json"))
            );
            assert_eq!(Layout::user_in(Path::new("/x")).worker_settings(), None);
        }

        /// The details file is root's in the owner's directory and in the protected set; the
        /// worker's global instructions are in its own home, not root's.
        #[test]
        fn the_agent_guide_is_protected_and_the_worker_has_its_own_claude_md() {
            use crate::policy::protected::{Access, Protected};
            let l = resolve(&Fake::with_install(&install_toml("actions", "")));
            let guide = l.agent_guide().expect("guide");
            assert_eq!(guide, Path::new("/etc/crew/agent-guide.md"));
            assert_eq!(
                l.worker_claude_md().as_deref(),
                Some(Path::new("/var/lib/crew/home/.claude/CLAUDE.md"))
            );
            let sources = l.protected_sources_with(&|_| None, Flavor::Unix).expect("sources");
            let sys = sources.system.as_ref().expect("system");
            assert!(sys.places.contains(&guide));
            let p = Protected::new(&sources);
            assert!(
                p.file("/etc/crew/agent-guide.md", "/var/lib/crew/home", Access::Write)
                    .is_some(),
                "the worker may not edit its instructions' details"
            );
            let user = Layout::user_in(Path::new("/home/u/.config/crew"));
            assert_eq!(
                user.agent_guide().expect("guide"),
                Path::new("/home/u/.config/crew/agent-guide.md")
            );
            assert_eq!(user.worker_claude_md(), None);
            assert_eq!(claude_md(Path::new("/home/u")), Path::new("/home/u/.claude/CLAUDE.md"));
        }

        /// An install cut to actions warns, when the drop-in it can read still grants everything.
        #[test]
        fn a_full_sudoers_under_actions_is_a_loud_warning() {
            let top = std::env::temp_dir().join(format!("crew-layout-overgrant-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&top);
            std::fs::create_dir_all(top.join("etc/sudoers.d")).expect("dirs");
            let root = SystemRoot::for_test(&top, 1000);
            let mut f = Fake::with_install("");
            f.files.clear();
            for d in [top.as_path(), &top.join("etc"), &top.join("etc/crew")] {
                f.dir(&d.display().to_string(), 1000, 0o755);
            }
            let install = top.join("etc/crew/install.toml").display().to_string();
            f.file(&install, 1000, 0o644, &install_toml("full", "environment = \"rtx\"\n"));
            let l = Layout::resolve_with(&f, &root, &|_| None);
            assert_eq!((l.install(), l.sudo()), (Install::System, Sudo::Actions), "undeclared");
            assert_eq!(l.sudoers_overgrant(), None, "no drop-in readable");
            let sudoers = top.join("etc/sudoers.d/50-crew-worker");
            std::fs::write(&sudoers, "# grant: full\ncrew-worker ALL=(ALL:ALL) NOPASSWD: ALL\n").expect("sudoers");
            let warning = l.sudoers_overgrant().expect("warned");
            assert!(
                warning.starts_with("WARNING: ") && warning.contains("sudo crew install --system --sudo actions"),
                "{warning}"
            );
            std::fs::write(
                &sudoers,
                "# NOPASSWD: ALL\ncrew-worker ALL=(root) NOPASSWD: /usr/bin/apt-get update\n",
            )
            .expect("actions");
            assert_eq!(l.sudoers_overgrant(), None, "an actions drop-in");
            let _ = std::fs::remove_dir_all(&top);
        }

        #[test]
        fn a_broken_install_fails_closed_to_off() {
            let mut f = Fake::with_install(&install_toml("actions", ""));
            f.file(INSTALL_FILE, 0, 0o666, &install_toml("actions", ""));
            let l = resolve(&f);
            assert_eq!(l.install(), Install::Broken);
            let m = l.mode(0).expect("a broken install still has a mode");
            assert_eq!(m.mode, crate::policy::mode::Mode::Off);
            let why = m.fallback.expect("why");
            assert!(
                why.starts_with("the system install is broken (") && why.contains("has mode 666"),
                "{why}"
            );
            for err in [
                l.mode_file().expect_err("mode"),
                l.policy_file().expect_err("policy"),
                l.crew_conf().expect_err("conf"),
                l.state_file(None).expect_err("state"),
                l.spool_dir().expect_err("spool"),
            ] {
                let text = err.to_string();
                assert!(
                    text.contains("the system install is broken") && text.contains("mode is off"),
                    "{text}"
                );
            }
            assert!(!l.env_overrides());
            assert_eq!(l.crew_config(), None);
        }

        #[test]
        fn installed_dirs_are_never_created_on_demand() {
            let dir = std::env::temp_dir().join(format!("crew-layout-dirs-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let err = Dirs::Installed.check(&dir).expect_err("missing").to_string();
            assert!(err.contains("only the installer creates"), "{err}");
            assert!(!dir.exists());
            assert!(Dirs::OnDemand.check(&dir).is_ok());
            std::fs::create_dir_all(&dir).expect("dir");
            assert!(Dirs::Installed.check(&dir).is_ok());
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// `Trust::Root` on the real file system, under a test root owned by this test's uid.
        #[test]
        fn root_trust_on_real_files() {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let top = std::env::temp_dir().join(format!("crew-layout-root-trust-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&top);
            std::fs::create_dir_all(top.join("etc/crew")).expect("dirs");
            let top = std::fs::canonicalize(&top).expect("canonical");
            let chmod =
                |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).expect("chmod");
            for d in [&top, &top.join("etc"), &top.join("etc/crew")] {
                chmod(d, 0o755);
            }
            let me = std::fs::metadata(&top).expect("top").uid();
            let trust = Trust::Root(SystemRoot::for_test(&top, me));
            let file = top.join("etc/crew/policy.toml");
            assert_eq!(trust.check(&file), None, "absent: fails where it is read");
            std::fs::write(&file, "x").expect("write");
            chmod(&file, 0o640);
            assert_eq!(trust.check(&file), None);
            chmod(&file, 0o646);
            assert!(trust.check(&file).expect("other write").contains("chmod go-w"));
            chmod(&file, 0o644);
            chmod(&top.join("etc"), 0o775);
            assert!(trust.check(&file).expect("parent").contains("above"));
            chmod(&top.join("etc"), 0o755);
            std::os::unix::fs::symlink(&file, top.join("etc/crew/link.toml")).expect("link");
            assert!(
                trust
                    .check(&top.join("etc/crew/link.toml"))
                    .expect("link")
                    .contains("is a link")
            );
            let other = Trust::Root(SystemRoot::for_test(&top, me + 1));
            assert!(other.check(&file).expect("owner").contains("is owned by uid"));
            let _ = std::fs::remove_dir_all(&top);
        }
    }
}
