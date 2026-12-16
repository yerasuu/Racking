//! `crew install --system` (decision #101, phase 6): a separate worker user whose mode, policy,
//! programs, unit and sudoers it cannot write. Linux only.
//!
//! `SystemFacts::gather` reads the machine; `refusal` decides from those facts alone whether to go
//! on; `plan` is pure. The steps run through the same executors as the user install, with a `Ctx`
//! that resolves owners from the account files and runs `groupadd`, `useradd`, `usermod`,
//! `userdel`, `groupdel`, `visudo` and `systemctl` through its `Runner`. Every fixed path lies under
//! the `--root` prefix when there is one; the text written (unit, `install.toml`) names the real
//! paths, since that is what the installed machine sees.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use crew::client::{CrewError, Result};
use crew::layout::{
    AGENT_GUIDE_FILE, CREW_CONF, ENVIRONMENTS_FILE, INSTALL_FILE, Layout, MODE_FILE, POLICY_FILE, SYSTEM_SUDOERS, Sudo,
    SystemRoot, Trust, WORKER_HOME, parse_install,
};
use crew::platform;
use crew::policy::Policy;

use super::accounts::Accounts;
use super::migration::{self, OldInstall};
use super::runner::Runner;
use super::source::Program;
use super::{Content, Ctx, Goal, Owner, Step, When, claude_md, files, local, updater};

pub(crate) const WORKER_USER: &str = "crew-worker";
pub(crate) const WORKER_GROUP: &str = "crew";
/// Starts with `crew`, so the protected set of `auto` covers it (`Layout::protected_sources`).
pub(crate) const UNIT_NAME: &str = "crew-daemon.service";
const UNIT_DIR: &str = "/etc/systemd/system";
pub(crate) const POLICY_DIR: &str = "/etc/crew";
pub(crate) const STATE_DIR: &str = "/var/lib/crew";
pub(crate) const BIN_DIR: &str = "/usr/local/bin";
/// The worker's Claude Code settings (`crew policy settings` for this install), root's.
pub(crate) const WORKER_SETTINGS: &str = "worker-settings.json";
/// The first line of every sudoers file crew writes: a file without it is someone else's.
const SUDOERS_MARKER: &str = "# crew install --system: the sudoers drop-in of the worker";
const NOLOGIN: &[&str] = &["/usr/sbin/nologin", "/sbin/nologin", "/usr/bin/nologin"];

/// What `install.toml` will say; the worker's uid is filled in when it is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InstallSpec {
    pub(crate) sudo: Sudo,
    pub(crate) environment: Option<String>,
    /// RFC 3339, UTC.
    pub(crate) installed_at: String,
    pub(crate) installer_version: String,
}

impl InstallSpec {
    pub(crate) fn render(&self, worker_uid: u32) -> String {
        let env = self
            .environment
            .as_deref()
            .map_or_else(String::new, |e| format!("environment = \"{e}\"\n"));
        format!(
            "# Written by `crew install --system`; it makes this machine a system install (docs/layout.md).\n\
             # Remove it only with `sudo crew install --system --uninstall`.\n\
             version = 1\n\
             mode = \"system\"\n\
             worker_user = \"{WORKER_USER}\"\n\
             worker_uid = {worker_uid}\n\
             sudo = \"{}\"\n\
             {env}installed_at = {}\n\
             installer_version = \"{}\"\n",
            self.sudo.as_str(),
            self.installed_at,
            self.installer_version
        )
    }
}

/// Every place of the system install, under the prefix.
#[derive(Clone, Debug)]
pub(crate) struct Places {
    prefix: Option<PathBuf>,
}

impl Places {
    /// The `--root` prefix of a staged root.
    pub(crate) fn prefix(&self) -> Option<&Path> {
        self.prefix.as_deref()
    }
    pub(crate) fn at(&self, fixed: &str) -> PathBuf {
        match &self.prefix {
            None => PathBuf::from(fixed),
            Some(p) => p.join(fixed.trim_start_matches('/')),
        }
    }
    fn policy_dir(&self) -> PathBuf {
        self.at(POLICY_DIR)
    }
    fn owner_file(&self, name: &str) -> PathBuf {
        self.policy_dir().join(name)
    }
    fn state_dir(&self) -> PathBuf {
        self.at(STATE_DIR)
    }
    fn home(&self) -> PathBuf {
        self.state_dir().join(WORKER_HOME)
    }
    pub(crate) fn exe(&self, name: &str) -> PathBuf {
        self.at(BIN_DIR).join(name)
    }
    fn unit(&self) -> PathBuf {
        self.unit_named(UNIT_NAME)
    }
    pub(crate) fn unit_named(&self, name: &str) -> PathBuf {
        self.at(UNIT_DIR).join(name)
    }
    /// A `--root` prefix: `systemctl` runs offline, with no `--now` and no `daemon-reload`.
    pub(crate) fn is_staged(&self) -> bool {
        self.prefix.is_some()
    }
    fn sudoers(&self) -> PathBuf {
        self.at(SYSTEM_SUDOERS)
    }
    fn install_toml(&self) -> PathBuf {
        self.at(INSTALL_FILE)
    }
    pub(crate) fn details(&self) -> PathBuf {
        self.owner_file(AGENT_GUIDE_FILE)
    }
    /// The worker's global Claude Code instructions, in its home (never root's).
    pub(crate) fn claude_md(&self) -> PathBuf {
        crew::layout::claude_md(&self.home())
    }
}

/// Everything `refusal` and `plan` need to know about the machine.
#[derive(Clone, Debug)]
pub(crate) struct SystemFacts {
    pub(crate) places: Places,
    /// Whether this system can have a system install at all (`platform::SYSTEM_INSTALL`).
    pub(crate) supported: bool,
    pub(crate) euid: Option<u32>,
    /// 0, or a debug build's `CREW_TEST_ROOT_UID`.
    pub(crate) root_uid: u32,
    /// Why this runs inside a Claude Code session, if it does.
    pub(crate) claude: Option<String>,
    /// The programs the goal needs that are not on `PATH`.
    pub(crate) missing: Vec<&'static str>,
    pub(crate) accounts: Accounts,
    /// The grant asked for.
    pub(crate) sudo: Sudo,
    /// With `Sudo::Full`: the environment of `environments.toml` declaring this machine, or why
    /// none does.
    pub(crate) environment: Option<std::result::Result<String, String>>,
    /// The body of the sudoers file for `actions` from `/etc/crew/policy.toml`, or its problems.
    pub(crate) actions: std::result::Result<String, String>,
    /// The worker's Claude Code settings, or the policy's problems.
    pub(crate) settings: std::result::Result<String, String>,
    /// The sudoers file already there.
    pub(crate) existing_sudoers: Option<String>,
    /// A user-level daemon of the same agent holds its lock: why that blocks the install.
    pub(crate) user_daemon: Option<String>,
    /// The running `crew` and the `crewwire-mcp` beside it, read once: what the plan shows and what
    /// root installs are the same bytes.
    pub(crate) crew_src: Program,
    pub(crate) mcp_src: Option<Program>,
    pub(crate) has_crew_conf: bool,
    pub(crate) has_policy: bool,
    pub(crate) shell: String,
    pub(crate) installed_at: String,
    pub(crate) installer_version: String,
    /// Whether the worker's global instructions get the Crewwire section (not `--no-claude-md`).
    pub(crate) claude_md: bool,
    /// `--update-key FILE`: the text `update.pub` gets (minisign's format), or why FILE is no key.
    pub(crate) new_key: Option<std::result::Result<String, String>>,
    /// `/etc/crew/update.pub` is there already: the root updater stays installed.
    pub(crate) has_update_key: bool,
    /// What is left of a system install from before the rename, which the plan moves first.
    pub(crate) old: OldInstall,
}

/// What the owner asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Task {
    Install,
    Verify,
    Uninstall { purge: bool },
}

impl Task {
    fn programs(self) -> &'static [&'static str] {
        match self {
            Self::Install => &["groupadd", "useradd", "usermod", "visudo", "systemctl"],
            Self::Verify | Self::Uninstall { purge: false } => &["systemctl"],
            Self::Uninstall { purge: true } => &["systemctl", "userdel", "groupdel"],
        }
    }
}

/// The uid that stands for root: 0, or in a debug build `CREW_TEST_ROOT_UID` (as for the system
/// install's checks, `docs/layout.md`), so tests can play root.
pub(crate) fn root_uid(env_uid: Option<&str>) -> u32 {
    if cfg!(debug_assertions) {
        env_uid.and_then(|v| v.parse().ok()).unwrap_or(0)
    } else {
        0
    }
}

impl SystemFacts {
    /// Reads this machine (under `root`'s prefix) for `task` with the grant `sudo`.
    ///
    /// # Errors
    ///
    /// The running program cannot be found.
    pub(crate) fn gather(
        root: &SystemRoot,
        task: Task,
        sudo: Sudo,
        runner: &dyn Runner,
        claude_md: bool,
        update_key: Option<&Path>,
    ) -> Result<Self> {
        let prefix = root.prefix().map(Path::to_path_buf);
        let places = Places { prefix };
        let accounts = Accounts::read(root.prefix());
        // Before a migration has run, the owner's files are still in the old directory.
        let owner_dir = migration::owner_dir(&places);
        let mut old = OldInstall::gather(&places, &accounts);
        // A migration also renames the old group.
        let renames: &[&'static str] = if old.found && task == Task::Install {
            &["groupmod"]
        } else {
            &[]
        };
        let policy_path = owner_dir.join(POLICY_FILE);
        // The policy as this run leaves it: its paths from before the rename rewritten.
        let (loaded, pending) = migration::load_policy(
            &policy_path,
            &places.state_dir(),
            &Trust::Root(root.clone()),
            &crew::renamed::system(places.prefix()),
        );
        old.policy_pending = pending;
        let environment = (sudo == Sudo::Full).then(|| Layout::this_machine_environment(root));
        let crew_path = std::env::current_exe().map_err(|e| local("cannot find the running crew", e))?;
        let owner_uid = std::env::var("SUDO_UID").ok().and_then(|v| v.parse().ok());
        let trusted: Vec<u32> = [Some(root.uid()), owner_uid].into_iter().flatten().collect();
        let crew_src = Program::read(&crew_path, &trusted)?;
        let mcp_src = crew_path
            .parent()
            .map(|d| d.join("crewwire-mcp"))
            .filter(|p| p.is_file())
            .map(|p| Program::read(&p, &trusted))
            .transpose()?;
        Ok(Self {
            supported: platform::SYSTEM_INSTALL,
            euid: platform::effective_uid(),
            root_uid: root.uid(),
            claude: crate::mode_cmd::claude_session(),
            missing: task
                .programs()
                .iter()
                .chain(renames)
                .copied()
                .filter(|p| runner.find(p).is_none())
                .collect(),
            sudo,
            environment,
            actions: loaded
                .as_ref()
                .map(|p| {
                    p.as_ref()
                        .map(|p| crate::root_cmd::sudoers_actions(p, WORKER_USER))
                        .unwrap_or_default()
                })
                .map_err(Clone::clone),
            settings: loaded
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|p| settings(p.as_ref(), sudo)),
            existing_sudoers: fs::read_to_string(places.sudoers()).ok(),
            user_daemon: user_daemon(&places, &accounts, owner_uid),
            crew_src,
            mcp_src,
            has_crew_conf: migration::conf_in(&owner_dir).exists(),
            has_policy: policy_path.exists(),
            shell: NOLOGIN
                .iter()
                .find(|p| Path::new(p).is_file())
                .unwrap_or(&NOLOGIN[0])
                .to_string(),
            installed_at: rfc3339(crew::policy::journal::now()),
            installer_version: env!("CARGO_PKG_VERSION").to_owned(),
            claude_md,
            new_key: update_key.map(|path| {
                crate::update::read_key(path)
                    .map(|k| k.file_text())
                    .map_err(|e| e.to_string())
            }),
            has_update_key: updater::key_present(&owner_dir.join(crew::layout::UPDATE_KEY_FILE)),
            old,
            accounts,
            places,
        })
    }

    /// The environment `install.toml` names: only with `full`, and only a declared one.
    fn environment_name(&self) -> Option<String> {
        match &self.environment {
            Some(Ok(name)) => Some(name.clone()),
            _ => None,
        }
    }

    pub(crate) fn sudoers_text(&self) -> String {
        let head = format!(
            "{SUDOERS_MARKER} {WORKER_USER} (decision #101).\n\
             # Regenerate it with `sudo crew install --system`, remove it with `--uninstall`; never edit it by hand.\n"
        );
        match (self.sudo, self.environment_name()) {
            (Sudo::Full, Some(env)) => format!(
                "{head}# grant: full, for the environment {env} of /etc/crew/environments.toml: the worker may run\n\
                 # any command as root. Only on a disposable machine with nothing of the owner's on it.\n\
                 {WORKER_USER} ALL=(ALL:ALL) NOPASSWD: ALL\n"
            ),
            _ => format!(
                "{head}# grant: actions: only the root actions of /etc/crew/policy.toml, one exact argv per line\n\
                 # (crew root list). After changing them, run `sudo crew install --system` again.\n{}",
                self.actions.as_deref().unwrap_or_default()
            ),
        }
    }

    pub(crate) fn unit_text(&self) -> String {
        let hardening = if self.sudo == Sudo::Actions {
            "# The grant is actions: nothing the daemon starts needs to gain privileges.\nNoNewPrivileges=yes\n"
        } else {
            "# The grant is full: NoNewPrivileges would stop sudo, so it is not set.\n"
        };
        format!(
            "# Written by `crew install --system`; remove it with `sudo crew install --system --uninstall`.\n\
             [Unit]\n\
             Description=Crewwire delivery daemon of the worker {WORKER_USER} (crew daemon, system install)\n\
             After=network-online.target\n\
             Wants=network-online.target\n\
             \n\
             [Service]\n\
             # crew daemon sends READY=1 once its spool is open and WATCHDOG=1 every loop pass.\n\
             Type=notify\n\
             WatchdogSec=120\n\
             User={WORKER_USER}\n\
             Group={WORKER_GROUP}\n\
             Environment=HOME={STATE_DIR}/{WORKER_HOME}\n\
             WorkingDirectory={STATE_DIR}/{WORKER_HOME}\n\
             ExecStart={BIN_DIR}/crew daemon\n\
             Restart=on-failure\n\
             RestartSec=10\n\
             # SIGTERM goes to crew daemon alone, which lets its child's turn finish (up to 60 s), then\n\
             # stops the child and exits 0; the rest of the group is killed only after that.\n\
             KillMode=mixed\n\
             TimeoutStopSec=120\n\
             # Exit 1 (a 401 or 403, a server without receipts) needs the owner, not a restart loop;\n\
             # a local error that may heal exits 75 and is restarted.\n\
             RestartPreventExitStatus=1\n\
             UMask=0077\n\
             {hardening}\
             \n\
             [Install]\n\
             WantedBy=multi-user.target\n"
        )
    }

    fn prefix_args(&self) -> Vec<String> {
        self.places
            .prefix
            .as_ref()
            .map(|p| vec!["--prefix".to_owned(), p.display().to_string()])
            .unwrap_or_default()
    }

    /// `systemctl` for `verb UNIT`: offline (`--root=DIR`) on a staged root, where only `enable`,
    /// `disable` and `is-enabled` make sense.
    pub(crate) fn systemctl(&self, verb: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = self
            .places
            .prefix
            .as_ref()
            .map(|p| vec![format!("--root={}", p.display())])
            .unwrap_or_default();
        args.extend(verb.iter().map(|s| (*s).to_owned()));
        args
    }
}

/// `SystemFacts::systemctl`, for the updater's steps.
pub(crate) fn systemctl_args(f: &SystemFacts, verb: &[&str]) -> Vec<String> {
    f.systemctl(verb)
}

fn settings(policy: Option<&Policy>, sudo: Sudo) -> std::result::Result<String, String> {
    let json = crew::policy::hook::settings_in(policy, &format!("{BIN_DIR}/crew"), sudo);
    serde_json::to_string_pretty(&json)
        .map(|t| format!("{t}\n"))
        .map_err(|e| e.to_string())
}

/// `2026-12-15T18:00:00Z`.
fn rfc3339(secs: u64) -> String {
    crew::policy::mode::utc(secs).replacen(' ', "T", 1).replace(" UTC", "Z")
}

/// Whether another process holds the lock file at `path` (a running `crew daemon`). A missing
/// file is no daemon; the file is opened for reading only, never created.
pub(crate) fn lock_held(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

/// Why a user-level `crew daemon` of the owner (`SUDO_UID`) blocks the install: it runs (holds
/// its lock in the owner's config directory) and serves the same agent (server and token) as
/// the system install's `crew.conf`, so both would confirm the same jobs into two spools.
fn user_daemon(places: &Places, accounts: &Accounts, owner_uid: Option<u32>) -> Option<String> {
    let owner = accounts.user_by_uid(owner_uid?)?;
    let home = places.at(&owner.home.to_string_lossy());
    // The owner's daemon may still be the one from before the rename, in the old directory.
    let (dir, lock) = ["crew", crew::legacy::CONFIG_DIR].iter().find_map(|name| {
        let dir = home.join(".config").join(name);
        let lock = Layout::user_in(&dir).daemon_lock().ok()?;
        lock_held(&lock).then_some((dir, lock))
    })?;
    let mine = credentials_in(&dir)?;
    let system = credentials_in(&migration::owner_dir(places))?;
    (mine == system).then(|| {
        format!(
            "{}'s own crew daemon runs (it holds {}) for the same agent as {}: stop it first (systemctl --user \
             stop crew-daemon), or the two would deliver the same jobs",
            owner.name,
            lock.display(),
            places.owner_file(CREW_CONF).display()
        )
    })
}

/// The server and token of the `crew.conf` (or the old `rack.conf`) in `dir`.
fn credentials_in(dir: &Path) -> Option<(String, String)> {
    crew::config::file_credentials(&migration::conf_in(dir))
}

/// Why `task` must not go on, from the facts alone. Every refusal is a usage error (exit 2) except
/// a policy with problems (exit 1).
pub(crate) fn refusal(f: &SystemFacts, task: Task, force: bool) -> Option<CrewError> {
    let usage = |m: String| Some(CrewError::Usage(m));
    if !f.supported {
        return usage(
            "crew install --system is for Linux only (it needs useradd, visudo and systemd); use --user".to_owned(),
        );
    }
    if f.euid != Some(f.root_uid) {
        return usage(
            "crew install --system must run as root: sudo crew install --system ... from your own terminal".to_owned(),
        );
    }
    if let (Task::Install | Task::Uninstall { .. }, Some(why)) = (task, &f.claude) {
        return usage(format!(
            "crew install --system refuses to run inside a Claude Code session ({why}): the owner runs it from a \
             terminal of their own"
        ));
    }
    if !f.missing.is_empty() {
        return usage(format!(
            "crew install --system needs {} on PATH; install them (or run it where they are) first",
            f.missing.join(", ")
        ));
    }
    if task != Task::Install {
        return None;
    }
    if !f.old.conflicts.is_empty() {
        return usage(format!(
            "the install from before the rename cannot be moved: {}; merge them by hand (keep the new ones), then \
             run it again",
            f.old.conflicts.join("; ")
        ));
    }
    if let Some(why) = &f.old.suspicious {
        return usage(format!("the install from before the rename cannot be moved: {why}"));
    }
    if let Some(Err(why)) = &f.environment {
        return usage(format!(
            "--sudo full needs this machine declared in {ENVIRONMENTS_FILE} (root's, by hostname and machine id, \
             not expired): {why}"
        ));
    }
    if let Some(why) = f.accounts.suspicious(
        WORKER_USER,
        Path::new(&format!("{STATE_DIR}/{WORKER_HOME}")),
        WORKER_GROUP,
    ) {
        return usage(why);
    }
    let intruders = f.accounts.group_intruders(WORKER_GROUP, WORKER_USER);
    if f.accounts.user(WORKER_USER).is_some() && !intruders.is_empty() {
        return usage(format!(
            "the group {WORKER_GROUP} has other members ({}): they would read /etc/crew and the worker's token; \
             take them out of it first",
            intruders.join(", ")
        ));
    }
    if let Some(group) = f.accounts.group(WORKER_GROUP)
        && f.accounts.user(WORKER_USER).is_none()
        && !group.members.is_empty()
    {
        return usage(format!(
            "the group {WORKER_GROUP} already exists with members ({}); crew will not take it over",
            group.members.join(", ")
        ));
    }
    if let Some(existing) = &f.existing_sudoers
        && *existing != f.sudoers_text()
        && !existing.starts_with(SUDOERS_MARKER)
        && !force
    {
        return usage(format!(
            "{} exists and crew did not write it; read it, then remove it or pass --force to replace it",
            f.places.sudoers().display()
        ));
    }
    if let Some(why) = &f.user_daemon {
        return usage(why.clone());
    }
    if let Some(Err(why)) = &f.new_key {
        return usage(format!("--update-key {why}"));
    }
    if let Some(why) = std::iter::once(&f.crew_src)
        .chain(&f.mcp_src)
        .find_map(|p| p.problem.as_ref())
    {
        return usage(format!(
            "{why}; root will not install it. Copy the programs somewhere only root or you can write (or reinstall \
             crew there) and run that copy"
        ));
    }
    for problems in [&f.actions, &f.settings] {
        if let Err(why) = problems {
            return Some(CrewError::Local(format!(
                "{why}; fix the policy (sudo crew policy check) before installing"
            )));
        }
    }
    None
}

/// The first steps of an install plan: the migration from before the rename, then the rewrite of
/// the paths in the owner's files. `plan` starts with exactly these, so a run that does them first
/// (`policy_pending`) skips as many steps of the plan it makes afterwards.
pub(crate) fn migration_plan(f: &SystemFacts) -> Vec<Step> {
    let prefix = f.prefix_args();
    let with_prefix = |mut args: Vec<String>| {
        let mut out = prefix.clone();
        out.append(&mut args);
        out
    };
    let mut steps = migration::steps(f, &with_prefix);
    steps.extend(migration::rename_steps(f));
    steps
}

/// The steps for `goal`. Pure: the same facts give the same steps.
pub(crate) fn plan(f: &SystemFacts, goal: Goal) -> Vec<Step> {
    let p = &f.places;
    let prefix = f.prefix_args();
    let with_prefix = |mut args: Vec<String>| {
        let mut out = prefix.clone();
        out.append(&mut args);
        out
    };
    let owned = |path: PathBuf, content: Content, owner: Owner, mode: u32| Step::OwnedFile {
        path,
        content,
        owner,
        mode,
    };
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    let mut programs = vec![("crew", &f.crew_src)];
    if let Some(mcp) = &f.mcp_src {
        programs.push(("crewwire-mcp", mcp));
    }
    match goal {
        Goal::Install => {
            let mut steps = migration_plan(f);
            steps.extend([
                Step::Run {
                    program: "groupadd",
                    args: with_prefix(s(&["--system", WORKER_GROUP])),
                    when: When::GroupMissing(WORKER_GROUP),
                },
                Step::Run {
                    program: "useradd",
                    args: with_prefix(vec![
                        "--system".to_owned(),
                        "--gid".to_owned(),
                        WORKER_GROUP.to_owned(),
                        "--home-dir".to_owned(),
                        format!("{STATE_DIR}/{WORKER_HOME}"),
                        "--no-create-home".to_owned(),
                        "--shell".to_owned(),
                        f.shell.clone(),
                        "--comment".to_owned(),
                        "Crewwire worker".to_owned(),
                        WORKER_USER.to_owned(),
                    ]),
                    when: When::UserMissing(WORKER_USER),
                },
                Step::Run {
                    program: "usermod",
                    args: with_prefix(s(&["--gid", WORKER_GROUP, WORKER_USER])),
                    when: When::UserNotIn {
                        user: WORKER_USER,
                        group: WORKER_GROUP,
                    },
                },
                Step::OwnedDir {
                    path: p.policy_dir(),
                    owner: Owner::Root,
                    mode: 0o755,
                },
                Step::OwnedDir {
                    path: p.state_dir(),
                    owner: Owner::Worker,
                    mode: 0o750,
                },
                Step::OwnedDir {
                    path: p.home(),
                    owner: Owner::Worker,
                    mode: 0o700,
                },
            ]);
            for (name, from) in &programs {
                steps.push(owned(
                    p.exe(name),
                    Content::Program((*from).clone()),
                    Owner::Root,
                    0o755,
                ));
            }
            steps.extend(migration::alias_steps(f));
            for (name, owner, mode) in [
                (POLICY_FILE, Owner::RootGroup, 0o640),
                (CREW_CONF, Owner::RootGroup, 0o640),
                (MODE_FILE, Owner::Root, 0o644),
            ] {
                steps.push(Step::FixMeta {
                    path: p.owner_file(name),
                    owner,
                    mode,
                });
            }
            steps.push(Step::FixMeta {
                path: p.at(ENVIRONMENTS_FILE),
                owner: Owner::Root,
                mode: 0o644,
            });
            steps.push(owned(
                p.owner_file(WORKER_SETTINGS),
                Content::Text(f.settings.clone().unwrap_or_default()),
                Owner::Root,
                0o644,
            ));
            // The details file is root's, so the worker cannot rewrite what its instructions send it
            // to read; its global instructions stay its own file, in its home.
            steps.push(owned(
                p.details(),
                Content::Text(crew::guide::details()),
                Owner::Root,
                0o644,
            ));
            if f.claude_md {
                steps.push(Step::ClaudeMd {
                    path: p.claude_md(),
                    block: claude_md::system_block(),
                    anchor: Some(p.state_dir()),
                });
            }
            steps.extend(updater::install_steps(f));
            steps.push(owned(p.unit(), Content::Text(f.unit_text()), Owner::Root, 0o644));
            if p.prefix.is_none() {
                steps.push(Step::Run {
                    program: "systemctl",
                    args: s(&["daemon-reload"]),
                    when: When::Always,
                });
            }
            steps.push(Step::Run {
                program: "systemctl",
                args: f.systemctl(&["enable", UNIT_NAME]),
                when: When::Always,
            });
            steps.extend(updater::enable_steps(f));
            // The grant goes in last but one, right before install.toml, so that every step that can
            // fail has run before it; `execute` takes it out again if install.toml then fails.
            steps.push(Step::Sudoers {
                path: p.sudoers(),
                content: f.sudoers_text(),
            });
            steps.push(Step::InstallToml {
                path: p.install_toml(),
                spec: InstallSpec {
                    sudo: f.sudo,
                    environment: f.environment_name(),
                    installed_at: f.installed_at.clone(),
                    installer_version: f.installer_version.clone(),
                },
            });
            steps.extend(migration::restart_steps(f));
            if !f.has_crew_conf {
                steps.push(Step::Note {
                    text: format!(
                        "give the worker its agent: sudo crew join CODE --server URL --config-dir {POLICY_DIR}, then \
                         sudo crew install --system again to set crew.conf's owner"
                    ),
                });
            }
            if !f.has_policy {
                steps.push(Step::Note {
                    text: format!(
                        "no {POLICY_DIR}/{POLICY_FILE}: the worker gets no root action until you write one (sudo crew \
                         policy init) and run sudo crew install --system again"
                    ),
                });
            }
            steps.push(Step::Note {
                text: format!("start the daemon when crew.conf is in place: sudo systemctl start {UNIT_NAME}"),
            });
            steps.extend(updater::notes(f).into_iter().map(|text| Step::Note { text }));
            steps.extend(migration::notes(f).into_iter().map(|text| Step::Note { text }));
            steps.extend(migration::trust_todo(f).map(|text| Step::Note { text }));
            steps
        }
        Goal::Uninstall { purge } => {
            let mut steps = vec![Step::RemoveFile {
                path: p.sudoers(),
                only_if_content: None,
            }];
            let disable: &[&str] = if p.prefix.is_none() {
                &["disable", "--now", UNIT_NAME]
            } else {
                &["disable", UNIT_NAME]
            };
            steps.push(Step::Run {
                program: "systemctl",
                args: f.systemctl(disable),
                when: When::Exists(p.unit()),
            });
            steps.push(Step::RemoveFile {
                path: p.unit(),
                only_if_content: None,
            });
            steps.extend(updater::uninstall_steps(f));
            if p.prefix.is_none() {
                steps.push(Step::Run {
                    program: "systemctl",
                    args: s(&["daemon-reload"]),
                    when: When::Always,
                });
            }
            steps.push(Step::RemoveFile {
                path: p.install_toml(),
                only_if_content: None,
            });
            steps.push(Step::RemoveFile {
                path: p.owner_file(WORKER_SETTINGS),
                only_if_content: None,
            });
            steps.push(Step::RemoveFile {
                path: p.details(),
                only_if_content: None,
            });
            if f.claude_md {
                steps.push(Step::RemoveClaudeMd {
                    path: p.claude_md(),
                    anchor: Some(p.state_dir()),
                });
            }
            for name in ["crew", "crewwire-mcp"] {
                steps.push(Step::RemoveFile {
                    path: p.exe(name),
                    only_if_content: None,
                });
            }
            if purge {
                steps.push(Step::RemoveTree { path: p.state_dir() });
                steps.push(updater::purge_step(f));
                steps.push(Step::Run {
                    program: "userdel",
                    args: with_prefix(s(&[WORKER_USER])),
                    when: When::UserPresent(WORKER_USER),
                });
                steps.push(Step::Run {
                    program: "groupdel",
                    args: with_prefix(s(&[WORKER_GROUP])),
                    when: When::GroupPresent(WORKER_GROUP),
                });
            }
            steps.push(Step::Note {
                text: format!(
                    "{POLICY_DIR} stays (policy, crew.conf with the token, mode, environments): remove it yourself if \
                     you want it gone"
                ),
            });
            steps
        }
    }
}

/// What `--verify` finds beyond the steps: the unit not enabled, the worker account turned
/// suspicious, and root's files that fail the root-file check `crew` itself applies (a link, not
/// root's, writable by group or others, or in a directory that is).
pub(crate) fn verify_extra(f: &SystemFacts, root: &SystemRoot, runner: &dyn Runner) -> Result<Vec<String>> {
    let mut drift = Vec::new();
    let ran = runner.run("systemctl", &f.systemctl(&["is-enabled", UNIT_NAME]))?;
    if ran.stdout.trim() != "enabled" {
        drift.push(format!("{UNIT_NAME} is not enabled ({})", ran.said()));
    }
    if updater::wanted(f) {
        let ran = runner.run("systemctl", &f.systemctl(&["is-enabled", updater::PATH_UNIT]))?;
        let said = if ran.stdout.trim().is_empty() {
            ran.said()
        } else {
            ran.stdout.clone()
        };
        drift.extend(updater::drift(f, Some(&said)));
    }
    if let Some(why) = f.accounts.suspicious(
        WORKER_USER,
        Path::new(&format!("{STATE_DIR}/{WORKER_HOME}")),
        WORKER_GROUP,
    ) {
        drift.push(why);
    }
    let intruders = f.accounts.group_intruders(WORKER_GROUP, WORKER_USER);
    if !intruders.is_empty() {
        drift.push(format!(
            "the group {WORKER_GROUP} has other members: {}",
            intruders.join(", ")
        ));
    }
    let p = &f.places;
    let mut root_files = vec![
        p.install_toml(),
        p.sudoers(),
        p.unit(),
        p.exe("crew"),
        p.owner_file(WORKER_SETTINGS),
        p.details(),
        p.owner_file(POLICY_FILE),
        p.owner_file(CREW_CONF),
        p.owner_file(MODE_FILE),
        p.at(ENVIRONMENTS_FILE),
    ];
    if f.mcp_src.is_some() {
        root_files.push(p.exe("crewwire-mcp"));
    }
    root_files.extend(updater::root_files(f));
    let trust = Trust::Root(root.clone());
    drift.extend(root_files.iter().filter_map(|path| trust.check(path)));
    Ok(drift)
}

fn owner_drift(path: &Path, meta: &fs::Metadata, want: (u32, u32), mode: u32) -> Option<String> {
    let uid = platform::file_uid(meta);
    let gid = platform::file_gid(meta);
    let got = platform::file_mode(meta).map(|m| m & 0o7777);
    if (uid, gid) != (Some(want.0), Some(want.1)) {
        return Some(format!(
            "{} is owned by {}:{}, not {}:{}",
            path.display(),
            uid.map_or_else(|| "?".to_owned(), |u| u.to_string()),
            gid.map_or_else(|| "?".to_owned(), |g| g.to_string()),
            want.0,
            want.1
        ));
    }
    (got != Some(mode)).then(|| {
        format!(
            "{} has mode {}, not {mode:o}",
            path.display(),
            got.map_or_else(|| "?".to_owned(), |m| format!("{m:o}"))
        )
    })
}

/// Why a file or directory at `path` is not as wanted, or `None`. A link is never as wanted.
fn node_drift(
    path: &Path,
    dir: bool,
    ids: std::result::Result<(u32, u32), String>,
    mode: u32,
) -> Result<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Some(format!("missing: {}", path.display()))),
        Err(e) => return Err(local(path.display(), e)),
    };
    let kind_ok = if dir { meta.is_dir() } else { meta.is_file() };
    if !kind_ok {
        let what = if dir { "a directory" } else { "a regular file" };
        return Ok(Some(format!("{} is not {what}", path.display())));
    }
    Ok(match ids {
        Err(why) => Some(format!("{}: {why}", path.display())),
        Ok(ids) => owner_drift(path, &meta, ids, mode),
    })
}

fn content_drift(path: &Path, bytes: &[u8]) -> Result<Option<String>> {
    match fs::read(path) {
        Ok(got) if got == bytes => Ok(None),
        Ok(_) => Ok(Some(format!("different content: {}", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Some(format!("missing: {}", path.display()))),
        Err(e) => Err(local(path.display(), e)),
    }
}

fn bytes_of(content: &Content) -> &[u8] {
    match content {
        Content::Text(t) => t.as_bytes(),
        Content::Program(p) => &p.bytes,
    }
}

/// `pending` for the system install's steps.
pub(crate) fn pending(step: &Step, ctx: &Ctx) -> Result<Option<String>> {
    match step {
        Step::Run { program, args, when } => Ok(run_pending(program, args, when, ctx)),
        Step::OwnedDir { path, owner, mode } => node_drift(path, true, ctx.ids(*owner), *mode),
        Step::OwnedFile {
            path,
            content,
            owner,
            mode,
        } => match content_drift(path, bytes_of(content))? {
            Some(why) => Ok(Some(why)),
            None => node_drift(path, false, ctx.ids(*owner), *mode),
        },
        Step::FixMeta { path, owner, mode } => match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            _ => node_drift(path, false, ctx.ids(*owner), *mode),
        },
        Step::Move { from, to } => Ok(fs::symlink_metadata(from).is_ok().then(|| {
            if fs::symlink_metadata(to).is_ok() {
                format!("both {} and {} exist", from.display(), to.display())
            } else {
                format!("still at the old place: {}", from.display())
            }
        })),
        Step::Sudoers { path, content } => match content_drift(path, content.as_bytes())? {
            Some(why) => Ok(Some(why)),
            None => node_drift(path, false, ctx.ids(Owner::Root), 0o440),
        },
        Step::InstallToml { path, spec } => {
            let text = match fs::read_to_string(path) {
                Ok(t) => t,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok(Some(format!("missing: {}", path.display())));
                }
                Err(e) => return Err(local(path.display(), e)),
            };
            let worker = ctx.ids(Owner::Worker).map(|(uid, _)| uid);
            let differs = match (parse_install(&text), worker) {
                (Err(why), _) => Some(format!("{}: {why}", path.display())),
                (_, Err(why)) => Some(why),
                (Ok(i), Ok(uid)) => {
                    let same = i.worker_user == WORKER_USER
                        && i.worker_uid == uid
                        && i.sudo == spec.sudo
                        && i.environment == spec.environment
                        && i.policy_dir == Path::new(POLICY_DIR)
                        && i.state_dir == Path::new(STATE_DIR)
                        && i.bin_dir == Path::new(BIN_DIR);
                    (!same).then(|| format!("{} says another install than this one", path.display()))
                }
            };
            match differs {
                Some(why) => Ok(Some(why)),
                None => node_drift(path, false, ctx.ids(Owner::Root), 0o644),
            }
        }
        _ => Ok(None),
    }
}

fn run_pending(program: &str, args: &[String], when: &When, ctx: &Ctx) -> Option<String> {
    let accounts = ctx.accounts();
    match when {
        When::Always => Some(format!("{program} {}", args.join(" "))),
        When::GroupMissing(g) => accounts.group(g).is_none().then(|| format!("no group {g}")),
        When::UserMissing(u) => accounts.user(u).is_none().then(|| format!("no user {u}")),
        When::UserNotIn { user, group } => match (accounts.user(user), accounts.group(group)) {
            (Some(u), Some(g)) if u.gid != g.gid => Some(format!("{user}'s primary group is not {group}")),
            _ => None,
        },
        When::UserPresent(u) => accounts.user(u).is_some().then(|| format!("user {u} still there")),
        When::GroupPresent(g) => accounts.group(g).is_some().then(|| format!("group {g} still there")),
        When::Exists(path) => path.exists().then(|| format!("{} still there", path.display())),
        When::GroupRenamed { from, to } => (accounts.group(from).is_some() && accounts.group(to).is_none())
            .then(|| format!("the group {from} is not renamed {to} yet")),
        When::UserRenamed { from, to } => (accounts.user(from).is_some() && accounts.user(to).is_none())
            .then(|| format!("the user {from} is not renamed {to} yet")),
        When::HomeNot { user, home } => accounts
            .user(user)
            .filter(|u| u.home != Path::new(home))
            .map(|u| format!("{user}'s home is {}, not {home}", u.home.display())),
    }
}

fn io_err(path: &Path) -> impl Fn(io::Error) -> CrewError + '_ {
    move |e| local(path.display(), e)
}

fn ids(ctx: &Ctx, owner: Owner) -> Result<(u32, u32)> {
    ctx.ids(owner).map_err(CrewError::Local)
}

/// Refuses to change what is a link (or not the kind wanted): the installer runs as root, so
/// following a link planted in its way would hand another file to someone.
fn refuse_link(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(CrewError::Local(format!(
            "{} is a link; crew will not write through it as root (remove it first)",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// `perform` for the system install's steps.
pub(crate) fn perform(step: &Step, ctx: &Ctx) -> Result<()> {
    match step {
        Step::Run { program, args, .. } => {
            let ran = ctx.runner.run(program, args)?;
            if ran.ok() {
                Ok(())
            } else {
                Err(CrewError::Local(format!(
                    "{program} {} failed ({}): {}",
                    args.join(" "),
                    ran.code.map_or_else(|| "signal".to_owned(), |c| format!("exit {c}")),
                    ran.said()
                )))
            }
        }
        Step::OwnedDir { path, owner, mode } => {
            refuse_link(path)?;
            if !path.is_dir() {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).map_err(io_err(parent))?;
                }
                fs::create_dir(path).map_err(io_err(path))?;
            }
            let (uid, gid) = ids(ctx, *owner)?;
            // Through one descriptor: the worker can swap a link in for its home after the check.
            platform::set_owner_and_mode(path, uid, gid, *mode).map_err(io_err(path))
        }
        Step::OwnedFile {
            path,
            content,
            owner,
            mode,
        } => write_owned(path, bytes_of(content), ids(ctx, *owner)?, *mode),
        Step::FixMeta { path, owner, mode } => {
            let meta = fs::symlink_metadata(path).map_err(io_err(path))?;
            if !meta.is_file() {
                return Err(CrewError::Local(format!(
                    "{} is not a regular file; crew will not change its owner (fix it by hand)",
                    path.display()
                )));
            }
            let (uid, gid) = ids(ctx, *owner)?;
            platform::set_owner_and_mode(path, uid, gid, *mode).map_err(io_err(path))
        }
        Step::Sudoers { path, content } => {
            refuse_link(path)?;
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir).map_err(io_err(dir))?;
            }
            let tmp =
                files::stage(path, content.as_bytes(), 0o440, Some(ids(ctx, Owner::Root)?)).map_err(io_err(path))?;
            let checked = ctx.runner.run("visudo", &["-cf".to_owned(), tmp.display().to_string()]);
            match checked {
                Ok(ran) if ran.ok() => files::commit(&tmp, path).map_err(io_err(path)),
                Ok(ran) => {
                    let _ = fs::remove_file(&tmp);
                    Err(CrewError::Local(format!(
                        "visudo -cf refused the sudoers file for {}, so nothing was installed: {}",
                        path.display(),
                        ran.said()
                    )))
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    Err(e)
                }
            }
        }
        Step::Move { from, to } => move_into(from, to),
        Step::InstallToml { path, spec } => {
            let (uid, _) = ids(ctx, Owner::Worker)?;
            let text = spec.render(uid);
            // What crew would read back must parse, or the machine would become a broken install.
            parse_install(&text).map_err(|why| {
                CrewError::Local(format!("internal: the install.toml crew made does not parse: {why}"))
            })?;
            write_owned(path, text.as_bytes(), ids(ctx, Owner::Root)?, 0o644)
        }
        _ => Ok(()),
    }
}

/// The migration's rename: never through a link, never over something, never a copy (which would
/// have to recreate every owner and mode by hand).
fn move_into(from: &Path, to: &Path) -> Result<()> {
    refuse_link(from)?;
    if fs::symlink_metadata(to).is_ok() {
        return Err(CrewError::Local(format!(
            "both {} and {} exist; merge them by hand (keep the new one), then run the install again",
            from.display(),
            to.display()
        )));
    }
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => Err(CrewError::Local(format!(
            "{} and {} are on different file systems, and crew moves the old install only by renaming, which keeps \
             every owner and mode; move it yourself keeping them (sudo cp -a {} {}, then remove the old one) and run \
             the install again",
            from.display(),
            to.display(),
            from.display(),
            to.display()
        ))),
        Err(e) => Err(local(format!("move {} to {}", from.display(), to.display()), e)),
    }
}

fn write_owned(path: &Path, bytes: &[u8], owner: (u32, u32), mode: u32) -> Result<()> {
    refuse_link(path)?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io_err(dir))?;
    }
    let tmp = files::stage(path, bytes, mode, Some(owner)).map_err(io_err(path))?;
    files::commit(&tmp, path).map_err(io_err(path))
}

#[cfg(test)]
#[path = "system_tests.rs"]
mod tests;
