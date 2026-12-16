//! `crew install --user`: puts `crew`, `crewwire-mcp` and the wake and stop-guard hooks where
//! Claude Code and the shell find them, and registers the hooks in `~/.claude/settings.json`.
//! `crew install --system` (`system.rs`): the worker user, root's files in `/etc/crew`, the
//! programs, a system unit and a validated sudoers drop-in, `install.toml` last.
//!
//! `plan` is pure: facts in, steps out. An `Executor` applies the steps: `Real` changes the
//! machine, `DryRun` says what it would change, `Recorder` keeps the steps for tests. Whether a
//! step still has work to do is `pending`, which `Real` (to stay idempotent), `DryRun` and
//! `--verify` all share. Nothing here reads the environment except `Facts::gather`,
//! `system::SystemFacts::gather` and `refresh::section` (the home of a user install); every path
//! comes from the `Layout` or the `--root` prefix. Other programs run only through a
//! `runner::Runner` held by the `Ctx`.

pub(crate) mod accounts;
pub(crate) mod claude_md;
mod files;
mod json;
pub(crate) mod migration;
pub(crate) mod refresh;
pub(crate) mod runner;
pub(crate) mod shell_env;
mod source;
pub(crate) mod system;
mod updater;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crew::client::{CrewError, Result};
use crew::layout::{AGENT_GUIDE_FILE, Layout, SystemRoot};
use crew::platform;

use accounts::Accounts;
use json::HookEntry;
use runner::Runner;

const WAKE_SH: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hooks/wake.sh"));
const STOP_GUARD_SH: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hooks/stop-guard.sh"));
const WAKE_PS1: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hooks/wake.ps1"));
const STOP_GUARD_PS1: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hooks/stop-guard.ps1"));

/// The suffix of the backup of a settings file, written once before the first change.
const BACKUP_SUFFIX: &str = ".bak-crewwire";

fn local(what: impl std::fmt::Display, e: impl std::fmt::Display) -> CrewError {
    CrewError::Local(format!("{what}: {e}"))
}

/// Everything `plan` needs to know about this machine.
#[derive(Clone, Debug)]
pub(crate) struct Facts {
    pub(crate) config_dir: PathBuf,
    pub(crate) hooks_dir: PathBuf,
    pub(crate) bin_dir: PathBuf,
    /// Claude Code's user settings file.
    pub(crate) settings: PathBuf,
    /// The `crew` being run: what gets installed.
    pub(crate) crew_src: PathBuf,
    /// `crewwire-mcp` next to it, if there is one.
    pub(crate) mcp_src: Option<PathBuf>,
    /// The details file the Crewwire section points to (`AGENT_GUIDE_FILE` in the config directory).
    pub(crate) details: PathBuf,
    /// Claude Code's global instructions, which get the Crewwire section; `None` with
    /// `--no-claude-md`.
    pub(crate) claude_md: Option<PathBuf>,
    /// What an install from before the rename left (decision #135).
    pub(crate) legacy: Legacy,
}

/// What a user install from before the rename to crewwire left that the install takes over: the
/// old hook entries in Claude Code's settings, the old programs, the old MCP registration. Empty
/// on a machine that never had one, so the plan is then what it always was.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Legacy {
    /// The old hook scripts' directory (`~/.config/rack/hooks`), when the settings file still has
    /// hook entries that run its scripts: the install takes them out.
    pub(crate) hooks_dir: Option<PathBuf>,
    /// The old programs in the bin directory: their old name, the current one, and whether the old
    /// one already is an alias of the current one. The install makes them aliases (never deletes
    /// them), an uninstall removes the aliases it made.
    pub(crate) bins: Vec<OldBin>,
    /// Claude Code still lists the MCP server under its old name (`~/.claude.json`).
    pub(crate) mcp_registered: bool,
    /// The owner's files (`policy.toml`, `mode.json`) that hold paths into the old config
    /// directory, and what to rewrite them with.
    pub(crate) stale: Vec<PathBuf>,
    pub(crate) renames: Vec<crew::renamed::Rename>,
    /// The folder the daemon's record of trusted instructions names, when it is under the old
    /// directory: only the owner can pin them again.
    pub(crate) stale_trust: Option<String>,
    /// The home directory whose shell startup files are looked at.
    pub(crate) home: PathBuf,
    /// The shell startup files with old `RACK_*` assignments the install renames (`shell_env`).
    pub(crate) shell: Vec<PathBuf>,
    /// What the owner must change by hand in them: one line each.
    pub(crate) shell_todo: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OldBin {
    /// The old program, in the old bin directory (the bin directory itself but on Windows).
    pub(crate) link: PathBuf,
    pub(crate) old: &'static str,
    pub(crate) new: &'static str,
    pub(crate) alias: bool,
}

/// The old programs and the names they became.
pub(crate) const OLD_PROGRAMS: [(&str, &str); 2] = [
    (crew::legacy::PROGRAM, "crew"),
    (crew::legacy::MCP_PROGRAM, "crewwire-mcp"),
];

impl Facts {
    /// The facts of this machine for a user install; with `root`, a prefix standing for the home
    /// directory (tests, a staging directory), so nothing outside it is read or planned.
    ///
    /// # Errors
    ///
    /// No home directory, no config directory, or the running program cannot be found.
    pub(crate) fn gather(root: Option<&Path>, claude_md: bool) -> Result<Self> {
        let home = match root {
            Some(r) => r.to_path_buf(),
            None => std::env::var_os(platform::HOME_VAR)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .ok_or_else(|| {
                    CrewError::Local(format!(
                        "cannot find the home directory: {} is not set",
                        platform::HOME_VAR
                    ))
                })?,
        };
        let layout = match root {
            Some(r) => Layout::user_in(&r.join(".config").join("crew")),
            None => Layout::user(),
        };
        let config_dir = layout
            .policy_dir()
            .map_err(|e| CrewError::Local(e.to_string()))?
            .to_path_buf();
        let old_bin_dir = layout
            .bin_dir()
            .map_or_else(|| home.join(platform::OLD_USER_BIN), Path::to_path_buf);
        let bin_dir = layout
            .bin_dir()
            .map_or_else(|| home.join(platform::USER_BIN), Path::to_path_buf);
        let crew_src = std::env::current_exe().map_err(|e| local("cannot find the running crew", e))?;
        let mcp_src = crew_src
            .parent()
            .map(|d| d.join(format!("crewwire-mcp{}", std::env::consts::EXE_SUFFIX)))
            .filter(|p| p.is_file());
        let mut facts = Self {
            hooks_dir: config_dir.join("hooks"),
            details: config_dir.join(AGENT_GUIDE_FILE),
            claude_md: claude_md.then(|| crew::layout::claude_md(&home)),
            config_dir,
            bin_dir,
            settings: home.join(".claude").join("settings.json"),
            crew_src,
            mcp_src,
            legacy: Legacy::default(),
        };
        facts.legacy = facts.gather_legacy(&home, &old_bin_dir);
        Ok(facts)
    }

    /// What an install from before the rename left. Reads only; an unreadable settings file or
    /// `~/.claude.json` counts as nothing left (the steps that need the settings file say why).
    fn gather_legacy(&self, home: &Path, old_bin_dir: &Path) -> Legacy {
        let hooks_dir = (self.config_dir.file_name().is_some_and(|n| n == "crew"))
            .then(|| self.config_dir.with_file_name(crew::legacy::CONFIG_DIR).join("hooks"))
            .filter(|old| {
                let entries = hook_entries_in(old);
                settings_doc(&self.settings)
                    .ok()
                    .flatten()
                    .is_some_and(|doc| entries.iter().any(|e| json::has(&doc, e)))
            });
        let bins = OLD_PROGRAMS
            .iter()
            .map(|&(old, new)| {
                (
                    old_bin_dir.join(format!("{old}{}", std::env::consts::EXE_SUFFIX)),
                    old,
                    new,
                )
            })
            .filter(|(link, _, _)| fs::symlink_metadata(link).is_ok())
            .map(|(link, old, new)| OldBin {
                alias: platform::is_alias(&link, &self.exe(new)),
                link,
                old,
                new,
            })
            .collect();
        let mcp_registered = read_text(&home.join(".claude.json"))
            .ok()
            .flatten()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .is_some_and(|doc| {
                doc.get("mcpServers")
                    .and_then(|m| m.get(crew::legacy::MCP_SERVER))
                    .is_some()
            });
        let old_dir = (self.config_dir.file_name().is_some_and(|n| n == "crew"))
            .then(|| self.config_dir.with_file_name(crew::legacy::CONFIG_DIR));
        let renames = crew::renamed::user(old_dir.as_deref());
        let stale = migration::stale_files(&self.config_dir, &renames)
            .into_iter()
            .map(|name| self.config_dir.join(name))
            .collect();
        let stale_trust = crew::renamed::stale_trust(&self.config_dir.join(crew::layout::CHILD_TRUST_FILE), &renames);
        let (shell, shell_todo) = shell_env::gather(home);
        Legacy {
            hooks_dir,
            bins,
            mcp_registered,
            stale,
            renames,
            stale_trust,
            home: home.to_path_buf(),
            shell,
            shell_todo,
        }
    }

    fn exe(&self, name: &str) -> PathBuf {
        self.bin_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    fn hook_path(&self, name: &str) -> PathBuf {
        hook_path_in(&self.hooks_dir, name)
    }
}

/// What to do about one thing on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    CreateDir {
        path: PathBuf,
        private: bool,
    },
    /// Copy a program through a temporary file and a rename, mode 755.
    CopyBinary {
        from: PathBuf,
        to: PathBuf,
    },
    WriteFile {
        path: PathBuf,
        content: String,
        mode: u32,
    },
    /// Add hook entries to a settings file; additions only, with a backup written once.
    MergeHooks {
        path: PathBuf,
        entries: Vec<HookEntry>,
    },
    /// Something only the user's `claude` can do: printed, never run.
    RegisterMcp {
        command: String,
    },
    /// Remove a file; with `only_if_content`, only while it still holds that text.
    RemoveFile {
        path: PathBuf,
        only_if_content: Option<String>,
    },
    RemoveHooks {
        path: PathBuf,
        entries: Vec<HookEntry>,
    },
    RemoveDirIfEmpty {
        path: PathBuf,
    },
    /// `--purge`: the config directory with everything in it.
    RemoveTree {
        path: PathBuf,
    },
    /// The system install's: run a program (through the `Ctx`'s runner) when `when` holds.
    Run {
        program: &'static str,
        args: Vec<String>,
        when: When,
    },
    /// A directory with exactly this owner and mode.
    OwnedDir {
        path: PathBuf,
        owner: Owner,
        mode: u32,
    },
    /// A file written through a temporary file and a rename, with exactly this owner and mode.
    OwnedFile {
        path: PathBuf,
        content: Content,
        owner: Owner,
        mode: u32,
    },
    /// One of the owner's files (policy, `crew.conf`...): its owner and mode set when it exists, its
    /// content never read or changed; nothing when it does not exist.
    FixMeta {
        path: PathBuf,
        owner: Owner,
        mode: u32,
    },
    /// A sudoers drop-in, root's and mode 440, renamed into place only after `visudo -cf` accepts
    /// it, since a broken file there can break `sudo` for everyone.
    Sudoers {
        path: PathBuf,
        content: String,
    },
    /// `install.toml`, the last step of an install: once it is there, `crew` resolves the system
    /// install. It needs the worker's uid, which exists only once `useradd` has run, so it is
    /// rendered when it is written.
    InstallToml {
        path: PathBuf,
        spec: system::InstallSpec,
    },
    /// Something for the owner to do or know; printed, never run.
    Note {
        text: String,
    },
    /// Put the Crewwire section `block` into a global instructions file, in place of the one there
    /// or after its text (`claude_md`). With `anchor`, the worker's file, written by root through
    /// a walk from that directory.
    ClaudeMd {
        path: PathBuf,
        block: String,
        anchor: Option<PathBuf>,
    },
    /// Take the Crewwire section out of a global instructions file again.
    RemoveClaudeMd {
        path: PathBuf,
        anchor: Option<PathBuf>,
    },
    /// The system install's migration (`migration`): rename `from` to `to`, same file system only,
    /// so owners and modes stay; nothing when `from` is gone, refused when both exist.
    Move {
        from: PathBuf,
        to: PathBuf,
    },
    /// Rewrite the paths from before the rename in the string values of one of the owner's files
    /// (`crew::renamed`), keeping its owner and mode and, once, a copy of it as it was
    /// (`*.before-crew`); nothing when it holds none (or does not exist).
    RenamePaths {
        path: PathBuf,
        /// Where the file is until the migration's moves have run, for a dry run to look at.
        before: Option<PathBuf>,
        renames: Vec<crew::renamed::Rename>,
    },
    /// Rename the old `RACK_*` variables a shell startup file of the user sets (`shell_env`), keeping
    /// it once as it was (`*.before-crew`); nothing when none is left there to rename.
    ShellEnv {
        path: PathBuf,
        home: PathBuf,
    },
    /// Make the old program `link` an alias of `target` beside it for the release after the rename
    /// (`platform::make_alias`): replaced, never deleted, so whatever runs the old name keeps working.
    Alias {
        link: PathBuf,
        target: PathBuf,
    },
}

/// Who owns a file of the system install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    /// root:root.
    Root,
    /// root and the worker's group: root's files the worker reads through its group.
    RootGroup,
    /// The worker and its group.
    Worker,
}

impl std::fmt::Display for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Root => write!(f, "root:root"),
            Self::RootGroup => write!(f, "root:{}", system::WORKER_GROUP),
            Self::Worker => write!(f, "{}:{}", system::WORKER_USER, system::WORKER_GROUP),
        }
    }
}

/// What an `OwnedFile` holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Content {
    Text(String),
    /// A program being installed, read once by `SystemFacts::gather`.
    Program(source::Program),
}

/// When a `Run` step has work to do. `--verify` reports the account conditions as drift and skips
/// `Always`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum When {
    Always,
    /// `useradd`'s `groupadd`: the group does not exist.
    GroupMissing(&'static str),
    UserMissing(&'static str),
    /// The user exists with another primary group than this one.
    UserNotIn {
        user: &'static str,
        group: &'static str,
    },
    UserPresent(&'static str),
    GroupPresent(&'static str),
    /// A file exists (a unit to disable).
    Exists(PathBuf),
    /// The migration's `groupmod -n`: the old group exists and the new one does not.
    GroupRenamed {
        from: &'static str,
        to: &'static str,
    },
    /// The migration's `usermod -l`: the old user exists and the new one does not.
    UserRenamed {
        from: &'static str,
        to: &'static str,
    },
    /// The migration's `usermod -d`: the user exists with another home.
    HomeNot {
        user: &'static str,
        home: String,
    },
}

/// What the executors need beyond the steps: where the system's account files are, who root is,
/// and the runner for other programs. The user install never consults it.
pub(crate) struct Ctx<'a> {
    /// The `--root` prefix of a staged system install; `None` is `/`.
    pub(crate) prefix: Option<PathBuf>,
    /// 0 and 0, except under a debug build's `CREW_TEST_ROOT_UID` (a test cannot make root's files).
    pub(crate) root_uid: u32,
    pub(crate) root_gid: u32,
    pub(crate) runner: &'a dyn Runner,
}

impl<'a> Ctx<'a> {
    /// For the user install, whose steps never run a program or name an owner.
    pub(crate) fn user(runner: &'a dyn Runner) -> Self {
        Self {
            prefix: None,
            root_uid: 0,
            root_gid: 0,
            runner,
        }
    }

    /// For root's own steps on the system install at `root`: its prefix, root's uid, and root's
    /// gid from the prefix's `/etc/group` (0 on the real `/`).
    pub(crate) fn for_root(root: &SystemRoot, runner: &'a dyn Runner) -> Self {
        let root_gid = root
            .prefix()
            .and_then(|p| fs::read_to_string(p.join("etc/group")).ok())
            .and_then(|text| {
                text.lines().find_map(|l| {
                    let f: Vec<&str> = l.split(':').collect();
                    (f.len() >= 3 && f[0] == "root").then(|| f[2].parse().ok())?
                })
            })
            .unwrap_or(0);
        Self {
            prefix: root.prefix().map(Path::to_path_buf),
            root_uid: root.uid(),
            root_gid,
            runner,
        }
    }

    pub(crate) fn accounts(&self) -> Accounts {
        Accounts::read(self.prefix.as_deref())
    }

    /// The uid and gid of `owner` now.
    ///
    /// # Errors
    ///
    /// The worker user or its group does not exist (yet).
    pub(crate) fn ids(&self, owner: Owner) -> std::result::Result<(u32, u32), String> {
        let accounts = self.accounts();
        let gid = || {
            accounts
                .group(system::WORKER_GROUP)
                .map(|g| g.gid)
                .ok_or_else(|| format!("the group {} does not exist", system::WORKER_GROUP))
        };
        match owner {
            Owner::Root => Ok((self.root_uid, self.root_gid)),
            Owner::RootGroup => Ok((self.root_uid, gid()?)),
            Owner::Worker => {
                let uid = accounts
                    .user(system::WORKER_USER)
                    .map(|u| u.uid)
                    .ok_or_else(|| format!("the user {} does not exist", system::WORKER_USER))?;
                Ok((uid, gid()?))
            }
        }
    }
}

impl Step {
    pub(crate) fn describe(&self) -> String {
        match self {
            Step::CreateDir { path, .. } => format!("create directory {}", path.display()),
            Step::CopyBinary { from, to } => format!("install {} from {}", to.display(), from.display()),
            Step::WriteFile { path, mode, .. } => format!("write {} (mode {mode:o})", path.display()),
            Step::MergeHooks { path, entries } => {
                format!("add {} hook entries to {}", entries.len(), path.display())
            }
            Step::RegisterMcp { command } => format!("register the MCP server yourself: {command}"),
            Step::RemoveFile { path, .. } => format!("remove {}", path.display()),
            Step::RemoveHooks { path, .. } => format!("remove the hook entries crew added to {}", path.display()),
            Step::RemoveDirIfEmpty { path } => format!("remove {} if it is empty", path.display()),
            Step::RemoveTree { path } => format!("remove {} and everything in it (--purge)", path.display()),
            Step::Run { program, args, .. } => format!("run {program} {}", args.join(" ")),
            Step::OwnedDir { path, owner, mode } => {
                format!("create directory {} ({owner}, mode {mode:o})", path.display())
            }
            Step::OwnedFile {
                path,
                content: Content::Program(program),
                owner,
                mode,
            } => format!(
                "install {} from {}, sha256 {} ({owner}, mode {mode:o})",
                path.display(),
                program.from.display(),
                program.sha256
            ),
            Step::OwnedFile { path, owner, mode, .. } => format!("write {} ({owner}, mode {mode:o})", path.display()),
            Step::FixMeta { path, owner, mode } => {
                format!("set {} to {owner}, mode {mode:o}, if it exists", path.display())
            }
            Step::Sudoers { path, .. } => format!(
                "write {} (root:root, mode 440) once visudo -cf accepts it",
                path.display()
            ),
            Step::InstallToml { path, .. } => format!(
                "write {} (root:root, mode 644) last: from now on this machine is a system install",
                path.display()
            ),
            Step::Note { text } => text.clone(),
            Step::ClaudeMd { path, anchor, .. } => format!(
                "add the Crewwire section to {}{}",
                path.display(),
                if anchor.is_some() {
                    " (the worker's, as the worker's file)"
                } else {
                    ""
                }
            ),
            Step::RemoveClaudeMd { path, .. } => format!("remove the Crewwire section from {}", path.display()),
            Step::Move { from, to } => format!(
                "move {} to {} (the install from before the rename; owners and modes kept)",
                from.display(),
                to.display()
            ),
            Step::RenamePaths { path, .. } => format!(
                "rewrite the paths from before the rename (rack to crew) in the values of {}, keeping it as it was \
                 in {}{}",
                path.display(),
                path.display(),
                crew::renamed::BACKUP_SUFFIX
            ),
            Step::ShellEnv { path, .. } => format!(
                "rename the old RACK_* variables set in {} to their CREW_* names (as it was: {}{})",
                path.display(),
                path.display(),
                shell_env::BACKUP_SUFFIX
            ),
            Step::Alias { link, target } => format!(
                "make {} an alias of {} (its old name, kept for one release)",
                link.display(),
                target.display()
            ),
        }
    }
}

/// Whether `plan` builds the install or takes it away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Goal {
    Install,
    Uninstall { purge: bool },
}

fn hook_path_in(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.{}", platform::HOOK_EXT))
}

/// The hook entries crew adds to the user's settings.
fn hook_entries(facts: &Facts) -> Vec<HookEntry> {
    hook_entries_in(&facts.hooks_dir)
}

/// The hook entries that run the scripts in `dir`: the current ones, or an old install's.
fn hook_entries_in(dir: &Path) -> Vec<HookEntry> {
    let wake = platform::hook_command(&hook_path_in(dir, "wake").to_string_lossy());
    let guard = platform::hook_command(&hook_path_in(dir, "stop-guard").to_string_lossy());
    let entry = |event, command: &String, async_rewake, timeout| HookEntry {
        event,
        command: command.clone(),
        shell: platform::HOOK_SHELL,
        async_rewake,
        timeout,
    };
    vec![
        entry("SessionStart", &wake, true, 3600),
        entry("Stop", &wake, true, 3600),
        entry("Stop", &guard, false, 30),
    ]
}

fn hook_scripts() -> [(&'static str, &'static str); 2] {
    if platform::HOOK_EXT == "ps1" {
        [("wake", WAKE_PS1), ("stop-guard", STOP_GUARD_PS1)]
    } else {
        [("wake", WAKE_SH), ("stop-guard", STOP_GUARD_SH)]
    }
}

fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    let plain = text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-:\\+@%".contains(c));
    if plain {
        text.into_owned()
    } else {
        format!("\"{}\"", text.replace('"', "\\\""))
    }
}

/// The steps for `goal` on a machine described by `facts`. Pure: no I/O, the same facts give the
/// same steps.
pub(crate) fn plan(facts: &Facts, goal: Goal) -> Vec<Step> {
    let entries = hook_entries(facts);
    let scripts = hook_scripts();
    let mcp_dest = facts.mcp_src.as_ref().map(|_| facts.exe("crewwire-mcp"));
    match goal {
        Goal::Install => {
            let mut steps = vec![
                Step::CreateDir {
                    path: facts.bin_dir.clone(),
                    private: false,
                },
                Step::CopyBinary {
                    from: facts.crew_src.clone(),
                    to: facts.exe("crew"),
                },
            ];
            if let (Some(from), Some(to)) = (&facts.mcp_src, &mcp_dest) {
                steps.push(Step::CopyBinary {
                    from: from.clone(),
                    to: to.clone(),
                });
            }
            for bin in &facts.legacy.bins {
                // An old crewwire-mcp is left alone when no new one is installed beside it.
                if bin.new == "crew" || mcp_dest.is_some() {
                    steps.push(Step::Alias {
                        link: bin.link.clone(),
                        target: facts.exe(bin.new),
                    });
                }
            }
            steps.push(Step::CreateDir {
                path: facts.config_dir.clone(),
                private: true,
            });
            steps.push(Step::CreateDir {
                path: facts.hooks_dir.clone(),
                private: true,
            });
            steps.extend(facts.legacy.stale.iter().map(|path| Step::RenamePaths {
                path: path.clone(),
                before: None,
                renames: facts.legacy.renames.clone(),
            }));
            steps.extend(facts.legacy.shell.iter().map(|path| Step::ShellEnv {
                path: path.clone(),
                home: facts.legacy.home.clone(),
            }));
            for (name, content) in scripts {
                steps.push(Step::WriteFile {
                    path: facts.hook_path(name),
                    content: content.to_owned(),
                    mode: 0o755,
                });
            }
            if let Some(dir) = facts.settings.parent() {
                steps.push(Step::CreateDir {
                    path: dir.to_path_buf(),
                    private: true,
                });
            }
            if let Some(old) = &facts.legacy.hooks_dir {
                steps.push(Step::RemoveHooks {
                    path: facts.settings.clone(),
                    entries: hook_entries_in(old),
                });
            }
            steps.push(Step::MergeHooks {
                path: facts.settings.clone(),
                entries,
            });
            steps.push(Step::WriteFile {
                path: facts.details.clone(),
                content: crew::guide::details(),
                mode: 0o600,
            });
            if let Some(path) = &facts.claude_md {
                steps.push(Step::ClaudeMd {
                    path: path.clone(),
                    block: claude_md::block(&facts.details),
                    anchor: None,
                });
            }
            if facts.legacy.mcp_registered {
                steps.push(Step::RegisterMcp {
                    command: format!("claude mcp remove --scope user {}", crew::legacy::MCP_SERVER),
                });
            }
            if let Some(to) = &mcp_dest {
                steps.push(Step::RegisterMcp {
                    command: format!("claude mcp add --scope user crewwire -- {}", shell_word(to)),
                });
            }
            steps.extend(trust_todo(facts).map(|text| Step::Note { text }));
            steps.extend(
                facts
                    .legacy
                    .shell_todo
                    .iter()
                    .map(|text| Step::Note { text: text.clone() }),
            );
            steps
        }
        Goal::Uninstall { purge } => {
            let mut steps = vec![Step::RemoveHooks {
                path: facts.settings.clone(),
                entries,
            }];
            if let Some(old) = &facts.legacy.hooks_dir {
                steps.push(Step::RemoveHooks {
                    path: facts.settings.clone(),
                    entries: hook_entries_in(old),
                });
            }
            if let Some(path) = &facts.claude_md {
                steps.push(Step::RemoveClaudeMd {
                    path: path.clone(),
                    anchor: None,
                });
            }
            steps.push(Step::RemoveFile {
                path: facts.details.clone(),
                only_if_content: None,
            });
            for (name, content) in scripts {
                steps.push(Step::RemoveFile {
                    path: facts.hook_path(name),
                    only_if_content: Some(content.to_owned()),
                });
            }
            steps.push(Step::RemoveDirIfEmpty {
                path: facts.hooks_dir.clone(),
            });
            for name in ["crew", "crewwire-mcp"] {
                steps.push(Step::RemoveFile {
                    path: facts.exe(name),
                    only_if_content: None,
                });
            }
            // The aliases this install made would point at nothing; an old program that is no alias
            // is not crew's to remove.
            for bin in facts.legacy.bins.iter().filter(|b| b.alias) {
                steps.push(Step::RemoveFile {
                    path: bin.link.clone(),
                    only_if_content: None,
                });
            }
            steps.push(Step::RegisterMcp {
                command: "claude mcp remove --scope user crewwire".to_owned(),
            });
            if purge {
                steps.push(Step::RemoveTree {
                    path: facts.config_dir.clone(),
                });
            }
            steps
        }
    }
}

/// What the owner must do when the daemon's trusted instructions name a folder under the old
/// config directory: run the command; never done for them.
pub(crate) fn trust_todo(facts: &Facts) -> Option<String> {
    facts
        .legacy
        .stale_trust
        .as_deref()
        .map(|w| crew::renamed::trust_todo(w, &facts.legacy.renames, crew::layout::TRUST_COMMAND))
}

fn read_text(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(local(path.display(), e)),
    }
}

fn parse_settings(path: &Path, text: &str) -> Result<serde_json::Value> {
    if text.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(text).map_err(|e| {
        CrewError::Local(format!(
            "{} is not valid JSON ({e}); fix or remove it, crew will not overwrite it",
            path.display()
        ))
    })
}

fn settings_doc(path: &Path) -> Result<Option<serde_json::Value>> {
    read_text(path)?.map(|t| parse_settings(path, &t)).transpose()
}

/// Why `step` still has work to do, or `None` when the machine already is as the step wants.
/// Reads only (a `Run` step's condition may ask the runner nothing: it reads the account files).
pub(crate) fn pending(step: &Step, ctx: &Ctx) -> Result<Option<String>> {
    let missing = |what: &str, path: &Path| Some(format!("{what}: {}", path.display()));
    Ok(match step {
        Step::CreateDir { path, .. } => (!path.is_dir()).then(|| format!("missing directory: {}", path.display())),
        Step::CopyBinary { from, to } => {
            let bytes = fs::read(from).map_err(|e| local(from.display(), e))?;
            let same = files::is_file_with(to, &bytes, 0o755).map_err(|e| local(to.display(), e))?;
            (!same).then(|| format!("missing or different: {}", to.display()))
        }
        Step::WriteFile { path, content, mode } => {
            let same = files::is_file_with(path, content.as_bytes(), *mode).map_err(|e| local(path.display(), e))?;
            (!same).then(|| format!("missing or different: {}", path.display()))
        }
        Step::MergeHooks { path, entries } => match settings_doc(path)? {
            None => missing("missing settings file", path),
            Some(doc) => {
                let absent: Vec<&str> = entries
                    .iter()
                    .filter(|e| !json::has(&doc, e))
                    .map(|e| e.event)
                    .collect();
                (!absent.is_empty())
                    .then(|| format!("hook entries missing from {} ({})", path.display(), absent.join(", ")))
            }
        },
        Step::RegisterMcp { .. } => None,
        Step::RemoveFile { path, only_if_content } => {
            let ours = match only_if_content {
                _ if path.symlink_metadata().is_err() => false,
                None => true,
                Some(expected) => read_text(path)?.is_some_and(|t| t == *expected),
            };
            ours.then(|| format!("still there: {}", path.display()))
        }
        Step::RemoveHooks { path, entries } => match settings_doc(path)? {
            Some(doc) if entries.iter().any(|e| json::has(&doc, e)) => {
                Some(format!("hook entries still in {}", path.display()))
            }
            _ => None,
        },
        Step::RemoveDirIfEmpty { path } => match fs::read_dir(path) {
            Ok(mut it) => it
                .next()
                .is_none()
                .then(|| format!("empty directory: {}", path.display())),
            Err(_) => None,
        },
        Step::RemoveTree { path } => path.exists().then(|| format!("still there: {}", path.display())),
        Step::Note { .. } => None,
        Step::ClaudeMd { path, block, anchor } => claude_md::pending_add(
            claude_md::Place {
                path,
                anchor: anchor.as_deref(),
            },
            block,
            ctx,
        )?,
        Step::RemoveClaudeMd { path, anchor } => claude_md::pending_remove(
            claude_md::Place {
                path,
                anchor: anchor.as_deref(),
            },
            ctx,
        )?,
        Step::Alias { link, target } => (!platform::is_alias(link, target))
            .then(|| format!("not an alias of {}: {}", target.display(), link.display())),
        Step::RenamePaths { path, before, renames } => migration::rename_pending(path, before.as_deref(), renames)?,
        Step::ShellEnv { path, home } => shell_env::pending(path, home),
        Step::Run { .. }
        | Step::OwnedDir { .. }
        | Step::OwnedFile { .. }
        | Step::FixMeta { .. }
        | Step::Sudoers { .. }
        | Step::InstallToml { .. }
        | Step::Move { .. } => system::pending(step, ctx)?,
    })
}

/// What an executor did with a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Changed,
    Unchanged,
    /// A dry run: it would change this.
    Would,
    /// For the user to do.
    Note,
}

pub(crate) trait Executor {
    /// # Errors
    ///
    /// The step failed; the machine may hold the steps before it.
    fn apply(&mut self, step: &Step) -> Result<Outcome>;
}

fn is_note(step: &Step) -> bool {
    matches!(step, Step::RegisterMcp { .. } | Step::Note { .. })
}

/// Prints the plan and changes nothing.
pub(crate) struct DryRun<'a>(pub(crate) &'a Ctx<'a>);

impl Executor for DryRun<'_> {
    fn apply(&mut self, step: &Step) -> Result<Outcome> {
        if is_note(step) {
            return Ok(Outcome::Note);
        }
        Ok(if pending(step, self.0)?.is_some() {
            Outcome::Would
        } else {
            Outcome::Unchanged
        })
    }
}

/// Keeps every step it is given, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Recorder {
    pub(crate) steps: Vec<Step>,
}

#[cfg(test)]
impl Executor for Recorder {
    fn apply(&mut self, step: &Step) -> Result<Outcome> {
        self.steps.push(step.clone());
        Ok(Outcome::Changed)
    }
}

/// Changes the machine, skipping what is already done.
pub(crate) struct Real<'a>(pub(crate) &'a Ctx<'a>);

impl Executor for Real<'_> {
    fn apply(&mut self, step: &Step) -> Result<Outcome> {
        if is_note(step) {
            return Ok(Outcome::Note);
        }
        if pending(step, self.0)?.is_none() {
            return Ok(Outcome::Unchanged);
        }
        perform(step, self.0)?;
        Ok(Outcome::Changed)
    }
}

fn perform(step: &Step, ctx: &Ctx) -> Result<()> {
    match step {
        Step::CreateDir { path, private } => files::create_dir(path, *private).map_err(|e| local(path.display(), e)),
        Step::CopyBinary { from, to } => {
            let bytes = fs::read(from).map_err(|e| local(from.display(), e))?;
            files::write_atomic(to, &bytes, 0o755).map_err(|e| local(to.display(), e))
        }
        Step::WriteFile { path, content, mode } => {
            files::write_atomic(path, content.as_bytes(), *mode).map_err(|e| local(path.display(), e))
        }
        Step::MergeHooks { path, entries } => rewrite_settings(path, |doc| json::add(doc, entries)),
        Step::RemoveHooks { path, entries } => rewrite_settings(path, |doc| json::remove(doc, entries)),
        Step::RegisterMcp { .. } => Ok(()),
        Step::RemoveFile { path, .. } => remove(fs::remove_file(path), path),
        Step::RemoveDirIfEmpty { path } => remove(fs::remove_dir(path), path),
        Step::RemoveTree { path } => {
            // A purge is the config directory and nothing shallower: never a root or a home.
            if !path.is_absolute() || path.components().count() < 3 {
                return Err(CrewError::Local(format!("refusing to remove {}", path.display())));
            }
            remove(fs::remove_dir_all(path), path)
        }
        Step::Note { .. } => Ok(()),
        Step::ClaudeMd { path, block, anchor } => claude_md::add(
            claude_md::Place {
                path,
                anchor: anchor.as_deref(),
            },
            block,
            ctx,
        ),
        Step::RemoveClaudeMd { path, anchor } => claude_md::remove(
            claude_md::Place {
                path,
                anchor: anchor.as_deref(),
            },
            ctx,
        ),
        Step::Alias { link, target } => {
            platform::make_alias(link, target).map_err(|e| local(format!("alias {}", link.display()), e))
        }
        Step::RenamePaths { path, renames, .. } => migration::rename_paths(path, renames),
        Step::ShellEnv { path, home } => shell_env::rewrite(path, home).map(|_| ()),
        Step::Run { .. }
        | Step::OwnedDir { .. }
        | Step::OwnedFile { .. }
        | Step::FixMeta { .. }
        | Step::Sudoers { .. }
        | Step::InstallToml { .. }
        | Step::Move { .. } => system::perform(step, ctx),
    }
}

fn remove(result: io::Result<()>, path: &Path) -> Result<()> {
    match result {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(local(path.display(), e)),
        _ => Ok(()),
    }
}

/// Reads the settings file (an absent one is `{}`), lets `edit` change it, and when it did, writes
/// it back through a temporary file with the file's own mode, after a one-time backup.
fn rewrite_settings(
    path: &Path,
    edit: impl FnOnce(&mut serde_json::Value) -> std::result::Result<bool, String>,
) -> Result<()> {
    let existing = read_text(path)?;
    let mut doc = match &existing {
        Some(t) => parse_settings(path, t)?,
        None => serde_json::json!({}),
    };
    if !edit(&mut doc).map_err(|e| CrewError::Local(format!("{}: {e}", path.display())))? {
        return Ok(());
    }
    let mode = fs::metadata(path)
        .ok()
        .and_then(|m| platform::file_mode(&m))
        .map_or(0o600, |m| m & 0o777);
    if let Some(text) = &existing {
        let mut name = path.as_os_str().to_owned();
        name.push(BACKUP_SUFFIX);
        let backup = PathBuf::from(name);
        if !backup.exists() {
            files::write_atomic(&backup, text.as_bytes(), mode).map_err(|e| local(backup.display(), e))?;
        }
    }
    let mut out = serde_json::to_string_pretty(&doc).map_err(|e| local(path.display(), e))?;
    out.push('\n');
    files::write_atomic(path, out.as_bytes(), mode).map_err(|e| local(path.display(), e))
}

/// Refuses, before any step runs, a plan whose instructions file has a Crewwire section with no
/// end marker: the install would stop there half done, and crew never guesses where it ends.
///
/// # Errors
///
/// That file, or the file cannot be read.
pub(crate) fn precheck(steps: &[Step], ctx: &Ctx) -> Result<()> {
    for step in steps {
        if matches!(step, Step::ClaudeMd { .. } | Step::RemoveClaudeMd { .. }) {
            pending(step, ctx)?;
        }
    }
    Ok(())
}

/// The Crewwire section a plan puts into an instructions file, for a dry run to show.
pub(crate) fn planned_block(steps: &[Step]) -> Option<(&Path, &str)> {
    steps.iter().find_map(|s| match s {
        Step::ClaudeMd { path, block, .. } => Some((path.as_path(), block.as_str())),
        _ => None,
    })
}

/// Applies `steps` in order, printing one line each; the first failure stops it.
pub(crate) fn execute(steps: &[Step], exec: &mut dyn Executor) -> Result<()> {
    let (mut changed, mut kept) = (0, 0);
    let mut granted: Option<&Path> = None;
    for step in steps {
        let outcome = match exec.apply(step) {
            Ok(o) => o,
            Err(e) => {
                return Err(match granted {
                    Some(path) => revoke(path, &e),
                    None => e,
                });
            }
        };
        if let (Step::Sudoers { path, .. }, Outcome::Changed) = (step, &outcome) {
            granted = Some(path);
        }
        let label = match outcome {
            Outcome::Changed => {
                changed += 1;
                "done"
            }
            Outcome::Unchanged => {
                kept += 1;
                "ok"
            }
            Outcome::Would => {
                changed += 1;
                "would"
            }
            Outcome::Note => "todo",
        };
        crew::outln!("{label}: {}", step.describe());
    }
    crew::outln!("{changed} to change or changed, {kept} already as wanted");
    Ok(())
}

/// A run cut short after it wrote a sudoers drop-in: the grant must not outlive the install it
/// belongs to, so it is removed (best effort) and the error says what happened to it.
fn revoke(path: &Path, cause: &CrewError) -> CrewError {
    let what = match std::fs::remove_file(path) {
        Ok(()) => format!(
            "removed {}, written by this run, so the cut-short install grants nothing",
            path.display()
        ),
        Err(e) => format!(
            "could not remove {} ({e}), written by this run: remove it yourself (sudo rm {})",
            path.display(),
            path.display()
        ),
    };
    CrewError::Local(format!("{cause}; {what}"))
}

/// What `crew install --system --verify` says about the root updater that is not drift (no key, so
/// no updater).
pub(crate) fn updater_notes(f: &system::SystemFacts) -> Vec<String> {
    updater::notes(f)
}

/// Re-reads everything `steps` (an install plan) made and returns what differs. Steps that run a
/// program every time (`When::Always`) say nothing about the machine and are skipped.
///
/// # Errors
///
/// A file could not be read, or a settings file is not valid JSON.
pub(crate) fn verify(steps: &[Step], ctx: &Ctx) -> Result<Vec<String>> {
    let mut drift = Vec::new();
    for step in steps {
        if matches!(step, Step::Run { when: When::Always, .. }) {
            continue;
        }
        if let Some(why) = pending(step, ctx)? {
            drift.push(why);
        }
    }
    Ok(drift)
}

#[cfg(test)]
mod tests;
