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

use std::path::{Path, PathBuf};

use crew::layout::{INSTALL_FILE, Sudo, parse_install};
use crew::legacy::system as old;

use super::accounts::Accounts;
use super::system::{BIN_DIR, Places, SystemFacts, UNIT_NAME, WORKER_GROUP, WORKER_USER};
use super::{OLD_PROGRAMS, Step, When, updater};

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
            return Self::default();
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
