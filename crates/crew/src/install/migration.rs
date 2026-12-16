//! `sudo crew install --system` on a machine with a system install from before the rename to
//! crewwire (decision #135): the old install (`/etc/rack/install.toml`, the account `rack-worker`
//! and its group `rack`, `/etc/rack`, `/var/lib/rack`, `/var/lib/rack-update`, the units
//! `rack-daemon.service` and `rack-update.*`, the sudoers drop-in `50-rack-worker`) becomes the
//! new one in place, with the same uid, gid, files, owners and modes.
//!
//! The steps run before the install's own and through the same executors, so `--dry-run` prints
//! them and `--verify` reports every one still to do as drift. Each checks its own precondition
//! (`pending`), so a run cut short anywhere is finished by the next one: the old units are stopped
//! and disabled first and the old grant removed before anything moves, the old install record is
//! set aside so nothing resolves a half-moved install, then the group and user are renamed
//! (`groupmod -n`, `usermod -l`), the directories renamed (same file system only: a rename keeps
//! every owner and mode; across file systems the step refuses and says how), the worker's home
//! set (`usermod -d`), `rack.conf` renamed `crew.conf`, and the old unit files removed. The
//! install's own steps then write the new units, sudoers drop-in and `install.toml`, and the
//! daemon is started again. The old programs in `/usr/local/bin` are never deleted: they become
//! links to the new ones for the alias release.
//!
//! The owner's files keep the paths they held: a moved `policy.toml` whose workdir is
//! `/var/lib/rack/home/work` would stop validating. Right after the moves (and on any install whose
//! files still hold such paths) `RenamePaths` rewrites them in `policy.toml` and `mode.json`
//! (`crew::renamed`: string values only, owner and mode kept, the file as it was kept once as
//! `*.before-crew`), before the policy is read for the worker's settings and sudoers drop-in.
//! The daemon's record of trusted instructions is never rewritten: a `todo:` names the command.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crew::client::{CrewError, Result};
use crew::layout::{
    CHILD_TRUST_FILE, INSTALL_FILE, MODE_FILE, POLICY_FILE, SYSTEM_TRUST_COMMAND, Sudo, Trust, parse_install,
};
use crew::legacy::system as old;
use crew::platform;
use crew::policy::{self, Policy};
use crew::renamed::{self, Rename};

use super::accounts::Accounts;
use super::system::{BIN_DIR, Places, SystemFacts, UNIT_NAME, WORKER_GROUP, WORKER_USER};
use super::{OLD_PROGRAMS, Step, When, files, local, updater};

/// The owner's files that can hold paths (`crew.conf` and `environments.toml` hold none).
const PATH_FILES: [&str; 2] = [POLICY_FILE, MODE_FILE];

/// Where the old install record is set aside, in the owner's directory: kept as the record of
/// what was migrated, read by nothing.
pub(crate) const OLD_RECORD: &str = "install.toml.before-crew";

/// What is left of an install from before the rename, under the plan's prefix.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OldInstall {
    /// Something of it is left: the migration steps are planned.
    pub(crate) found: bool,
    /// The grant its record names, while it can still be read.
    pub(crate) sudo: Option<Sudo>,
    /// Old and new both exist where one must be renamed into the other: the owner merges by hand.
    pub(crate) conflicts: Vec<String>,
    /// Why the old worker account cannot become the new one, if it cannot.
    pub(crate) suspicious: Option<String>,
    /// The owner's files that hold paths from before the rename now (an install migrated by a
    /// version that did not rewrite them): their `RenamePaths` steps are planned even with nothing
    /// else left of the old install.
    pub(crate) stale: Vec<&'static str>,
    /// The policy validates only as it is now, with paths into directories the moves have not
    /// renamed yet: the settings and the sudoers drop-in are made again once they have run.
    pub(crate) policy_pending: bool,
    /// The folder the daemon's record of trusted instructions names, when it is from before the
    /// rename: the owner pins them again as the worker.
    pub(crate) stale_trust: Option<String>,
}

impl OldInstall {
    pub(crate) fn gather(places: &Places, accounts: &Accounts) -> Self {
        let exists = |fixed: &str| std::fs::symlink_metadata(places.at(fixed)).is_ok();
        let record = [
            places.at(old::INSTALL_FILE),
            places.at(old::POLICY_DIR).join(OLD_RECORD),
            places.at(super::system::POLICY_DIR).join(OLD_RECORD),
        ]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| parse_install(&t).ok());
        let renames = renamed::system(places.prefix());
        let stale = stale_files(&owner_dir(places), &renames);
        let state = state_dir(places);
        let stale_trust = renamed::stale_trust(&state.join(CHILD_TRUST_FILE), &renames);
        let found = exists(old::INSTALL_FILE)
            || exists(old::POLICY_DIR)
            || exists(old::STATE_DIR)
            || exists(old::ROOT_UPDATE_DIR)
            || exists(old::SUDOERS)
            || [old::UNIT, old::PATH_UNIT, old::SERVICE_UNIT]
                .iter()
                .any(|u| places.unit_named(u).exists())
            || accounts.user(old::WORKER_USER).is_some()
            || accounts.group(old::WORKER_GROUP).is_some()
            || std::fs::symlink_metadata(places.at(super::system::POLICY_DIR).join(old_conf())).is_ok();
        if !found {
            return Self {
                stale,
                stale_trust,
                ..Self::default()
            };
        }
        let mut conflicts = Vec::new();
        for (from, to) in dir_moves() {
            if exists(from) && exists(to) {
                conflicts.push(format!("both {from} and {to} exist"));
            }
        }
        if accounts.user(old::WORKER_USER).is_some() && accounts.user(WORKER_USER).is_some() {
            conflicts.push(format!("both users {} and {WORKER_USER} exist", old::WORKER_USER));
        }
        if accounts.group(old::WORKER_GROUP).is_some() && accounts.group(WORKER_GROUP).is_some() {
            conflicts.push(format!("both groups {} and {WORKER_GROUP} exist", old::WORKER_GROUP));
        }
        let suspicious = accounts.suspicious(
            old::WORKER_USER,
            Path::new(&format!("{}/home", old::STATE_DIR)),
            old::WORKER_GROUP,
        );
        Self {
            found,
            sudo: record.map(|i| i.sudo),
            conflicts,
            suspicious,
            stale,
            policy_pending: false,
            stale_trust,
        }
    }
}

fn old_conf() -> &'static str {
    crew::legacy::CONF
}

/// The directories renamed into the new ones.
fn dir_moves() -> [(&'static str, &'static str); 3] {
    [
        (old::POLICY_DIR, super::system::POLICY_DIR),
        (old::STATE_DIR, super::system::STATE_DIR),
        (old::ROOT_UPDATE_DIR, crew::layout::ROOT_UPDATE_DIR),
    ]
}

/// Where the owner's files are read from before the migration has run: the old directory while
/// the new one does not exist yet (the policy, the server's file, the update key).
pub(crate) fn owner_dir(places: &Places) -> PathBuf {
    let new = places.at(super::system::POLICY_DIR);
    let was = places.at(old::POLICY_DIR);
    if !new.exists() && was.is_dir() { was } else { new }
}

/// The worker's state directory as `owner_dir` finds the owner's: the old one until it is moved.
fn state_dir(places: &Places) -> PathBuf {
    let new = places.at(super::system::STATE_DIR);
    let was = places.at(old::STATE_DIR);
    if !new.exists() && was.is_dir() { was } else { new }
}

/// The names of the files in `dir` (of `PATH_FILES`) that hold paths `renames` rewrites.
pub(crate) fn stale_files(dir: &Path, renames: &[Rename]) -> Vec<&'static str> {
    PATH_FILES
        .into_iter()
        .filter(|name| {
            let path = dir.join(name);
            fs::read_to_string(&path).is_ok_and(|t| renamed::file_text(&path, &t, renames).count > 0)
        })
        .collect()
}

/// The policy at `path` as the install will leave it: with its paths from before the rename
/// rewritten when that validates. While the moves have not run, those paths still point at the
/// old directories, so the policy validates only as it is: then it is that, and `true` says the
/// settings made from it are made again after the moves. When neither validates, the problems are
/// those of the rewritten policy, the one the owner will have to fix.
pub(crate) fn load_policy(
    path: &Path,
    state_dir: &Path,
    trust: &Trust,
    renames: &[Rename],
) -> (std::result::Result<Option<Policy>, String>, bool) {
    let problems = |p: policy::Problems| format!("{} has problems: {}", path.display(), p.0.join("; "));
    let text = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (Ok(None), false),
        _ => match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                return (
                    Err(format!("{} has problems: cannot read it: {e}", path.display())),
                    false,
                );
            }
        },
    };
    let after = renamed::toml(&text, renames);
    if after.count == 0 {
        return (
            policy::load_text(&text, path, state_dir, trust)
                .map(Some)
                .map_err(problems),
            false,
        );
    }
    match policy::load_text(&after.text, path, state_dir, trust) {
        Ok(p) => (Ok(Some(p)), false),
        Err(why) => match policy::load_text(&text, path, state_dir, trust) {
            Ok(p) => (Ok(Some(p)), true),
            Err(_) => (Err(problems(why)), false),
        },
    }
}

/// The server's file in `owner_dir`: `crew.conf`, or the old `rack.conf` beside it.
pub(crate) fn conf_in(dir: &Path) -> PathBuf {
    let new = dir.join(crew::layout::CREW_CONF);
    if new.exists() { new } else { dir.join(old_conf()) }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_owned()).collect()
}

/// The steps before the install's own: everything that turns the old install into the new one.
pub(crate) fn steps(f: &SystemFacts, with_prefix: &dyn Fn(Vec<String>) -> Vec<String>) -> Vec<Step> {
    if !f.old.found {
        return Vec::new();
    }
    let p = &f.places;
    let mut steps = Vec::new();
    for unit in [old::PATH_UNIT, old::SERVICE_UNIT, old::UNIT] {
        let verb: &[&str] = if p.is_staged() {
            &["disable", unit]
        } else {
            &["disable", "--now", unit]
        };
        steps.push(Step::Run {
            program: "systemctl",
            args: f.systemctl(verb),
            when: When::Exists(p.unit_named(unit)),
        });
    }
    // The old grant goes before anything moves: it names an account that is about to be renamed.
    steps.push(Step::RemoveFile {
        path: p.at(old::SUDOERS),
        only_if_content: None,
    });
    steps.push(Step::Move {
        from: p.at(old::INSTALL_FILE),
        to: p.at(old::POLICY_DIR).join(OLD_RECORD),
    });
    steps.push(Step::Run {
        program: "groupmod",
        args: with_prefix(s(&["--new-name", WORKER_GROUP, old::WORKER_GROUP])),
        when: When::GroupRenamed {
            from: old::WORKER_GROUP,
            to: WORKER_GROUP,
        },
    });
    steps.push(Step::Run {
        program: "usermod",
        args: with_prefix(s(&["--login", WORKER_USER, old::WORKER_USER])),
        when: When::UserRenamed {
            from: old::WORKER_USER,
            to: WORKER_USER,
        },
    });
    for (from, to) in dir_moves() {
        steps.push(Step::Move {
            from: p.at(from),
            to: p.at(to),
        });
    }
    let home = format!("{}/{}", super::system::STATE_DIR, crew::layout::WORKER_HOME);
    steps.push(Step::Run {
        program: "usermod",
        args: with_prefix(vec![
            "--home".to_owned(),
            home.clone(),
            "--comment".to_owned(),
            "Crewwire worker".to_owned(),
            WORKER_USER.to_owned(),
        ]),
        when: When::HomeNot {
            user: WORKER_USER,
            home: format!("{}/{}", super::system::STATE_DIR, crew::layout::WORKER_HOME),
        },
    });
    let owner = p.at(super::system::POLICY_DIR);
    steps.push(Step::Move {
        from: owner.join(old_conf()),
        to: owner.join(crew::layout::CREW_CONF),
    });
    for unit in [old::UNIT, old::PATH_UNIT, old::SERVICE_UNIT] {
        steps.push(Step::RemoveFile {
            path: p.unit_named(unit),
            only_if_content: None,
        });
    }
    steps
}

/// The rewrites of the owner's files, right after the moves: every file a migration moved, or
/// those that hold paths from before the rename now.
pub(crate) fn rename_steps(f: &SystemFacts) -> Vec<Step> {
    let renames = renamed::system(f.places.prefix());
    let names: Vec<&str> = if f.old.found {
        PATH_FILES.to_vec()
    } else {
        f.old.stale.clone()
    };
    names
        .into_iter()
        .map(|name| Step::RenamePaths {
            path: f.places.at(super::system::POLICY_DIR).join(name),
            before: Some(f.places.at(old::POLICY_DIR).join(name)),
            renames: renames.clone(),
        })
        .collect()
}

/// What the owner must do when the daemon's trusted instructions name a folder from before the
/// rename: pin them again, as the worker. Never done for them (root must not approve for the
/// worker, and the approval is the owner's).
pub(crate) fn trust_todo(f: &SystemFacts) -> Option<String> {
    let renames = renamed::system(f.places.prefix());
    f.old
        .stale_trust
        .as_deref()
        .map(|w| renamed::trust_todo(&unstaged(f, w), &renames, SYSTEM_TRUST_COMMAND))
}

/// A path as the machine names it: without the `--root` prefix of a staged root.
fn unstaged(f: &SystemFacts, path: &str) -> String {
    f.places
        .prefix()
        .and_then(|p| Path::new(path).strip_prefix(p).ok())
        .map_or_else(|| path.to_owned(), |rest| format!("/{}", rest.display()))
}

/// `RenamePaths`' condition: how many paths from before the rename `path` holds (or, while the
/// moves have not run, the file at `before` that becomes it).
pub(crate) fn rename_pending(path: &Path, before: Option<&Path>, renames: &[Rename]) -> Result<Option<String>> {
    let read = |p: &Path| match fs::read_to_string(p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(local(p.display(), e)),
    };
    let text = match read(path)? {
        Some(t) => t,
        None => match before
            .filter(|_| fs::symlink_metadata(path).is_err())
            .map(read)
            .transpose()?
        {
            Some(Some(t)) => t,
            _ => return Ok(None),
        },
    };
    let n = renamed::file_text(path, &text, renames).count;
    Ok((n > 0).then(|| format!("{n} path(s) from before the rename in {}", path.display())))
}

/// `RenamePaths`: the rewrite through a staged file renamed over the old one, with its owner and
/// mode; the file as it was copied once beside it, with the same. `mode.json` only under its lock,
/// so a `crew mode` change made meanwhile is not lost.
pub(crate) fn rename_paths(path: &Path, renames: &[Rename]) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(local(path.display(), e)),
    };
    if !meta.is_file() {
        return Err(CrewError::Local(format!(
            "{} is not a regular file (a link?); crew will not rewrite it: replace its paths from before the rename \
             by hand (rack to crew)",
            path.display()
        )));
    }
    let _lock = match path.parent() {
        Some(dir) if path.file_name().is_some_and(|n| n == MODE_FILE) => {
            Some(policy::mode::lock(dir).map_err(CrewError::Local)?)
        }
        _ => None,
    };
    let text = fs::read_to_string(path).map_err(|e| local(path.display(), e))?;
    let out = renamed::file_text(path, &text, renames);
    if out.count == 0 {
        return Ok(());
    }
    let mode = platform::file_mode(&meta).map_or(0o600, |m| m & 0o7777);
    // Root gives both files the owner the file had; anyone else writes only their own files, and a
    // chown to themselves could fail for a group they are not in.
    let owner = platform::file_uid(&meta)
        .zip(platform::file_gid(&meta))
        .filter(|(uid, _)| platform::effective_uid().is_some_and(|me| me == 0 || me != *uid));
    let mut name = path.as_os_str().to_owned();
    name.push(renamed::BACKUP_SUFFIX);
    let backup = PathBuf::from(name);
    let write = |to: &Path, bytes: &[u8]| {
        files::stage(to, bytes, mode, owner)
            .and_then(|tmp| files::commit(&tmp, to))
            .map_err(|e| local(to.display(), e))
    };
    if fs::symlink_metadata(&backup).is_err() {
        write(&backup, text.as_bytes())?;
    }
    write(path, out.text.as_bytes())?;
    crew::outln!(
        "rewrote {} path(s) in {} (as it was: {})",
        out.count,
        path.display(),
        backup.display()
    );
    Ok(())
}

/// After the programs are installed: the old programs in the bin directory become aliases of
/// the new ones, never deleted (an alias of `crewwire-mcp` only when it is installed).
pub(crate) fn alias_steps(f: &SystemFacts) -> Vec<Step> {
    OLD_PROGRAMS
        .iter()
        .filter(|(_, new)| *new == "crew" || f.mcp_src.is_some())
        .map(|(was, new)| (f.places.exe(was), f.places.exe(new)))
        .filter(|(link, _)| std::fs::symlink_metadata(link).is_ok())
        .map(|(link, target)| Step::Alias { link, target })
        .collect()
}

/// After `install.toml`: a migrated install was running, so its daemon (and root updater) start
/// again, on the real root only and once the server's file is in place.
pub(crate) fn restart_steps(f: &SystemFacts) -> Vec<Step> {
    if !f.old.found || f.places.is_staged() || !f.has_crew_conf {
        return Vec::new();
    }
    let mut units = vec![UNIT_NAME];
    if updater::wanted(f) {
        units.push(updater::PATH_UNIT);
    }
    units
        .into_iter()
        .map(|unit| Step::Run {
            program: "systemctl",
            args: s(&["start", unit]),
            when: When::Always,
        })
        .collect()
}

/// What the owner should know after a migration.
pub(crate) fn notes(f: &SystemFacts) -> Vec<String> {
    if !f.old.found {
        return Vec::new();
    }
    let mut notes = vec![format!(
        "the install from before the rename is moved: {} and {} are links to crew and crewwire-mcp for this \
         release; the old record is kept as {}/{OLD_RECORD}",
        Path::new(BIN_DIR).join(crew::legacy::PROGRAM).display(),
        Path::new(BIN_DIR).join(crew::legacy::MCP_PROGRAM).display(),
        super::system::POLICY_DIR
    )];
    if f.old.sudo == Some(Sudo::Full) && f.sudo != Sudo::Full {
        notes.push(
            "the old install granted sudo full; this one grants actions: run sudo crew install --system --sudo \
             full again to keep the full grant"
                .to_owned(),
        );
    }
    notes
}

/// The install file the new install reads, for `--verify`'s default grant: the new one, or while
/// the migration has not run, the old record.
pub(crate) fn installed_record(root: &crew::layout::SystemRoot) -> Option<String> {
    [
        INSTALL_FILE,
        old::INSTALL_FILE,
        &format!("{}/{OLD_RECORD}", old::POLICY_DIR),
    ]
    .iter()
    .find_map(|p| std::fs::read_to_string(root.path(Path::new(p))).ok())
}
