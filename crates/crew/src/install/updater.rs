//! The root updater of a system install (decision #128, task #131): the owner's update key
//! `/etc/crew/update.pub`, root's directory `ROOT_UPDATE_DIR`, and the units `crew-update.path`
//! (watching the worker's request) and `crew-update.service` (running `crew root-update` as root).
//! Installed only together with a key, since without one root would have nothing to check a
//! binary against; `--uninstall` takes the units away. Steps for `system::plan`, nothing more.

use std::path::{Path, PathBuf};

use crew::layout::{ROOT_UPDATE_DIR, UPDATE_KEY_FILE, UPDATE_REQUEST_FILE};

use super::system::{BIN_DIR, POLICY_DIR, STATE_DIR, SystemFacts, UNIT_NAME, systemctl_args};
use super::{Content, Owner, Step, When};

/// Both start with `crew`, so the protected set of `auto` covers them (`Layout::protected_sources`).
pub(crate) const PATH_UNIT: &str = "crew-update.path";
pub(crate) const SERVICE_UNIT: &str = "crew-update.service";

pub(crate) fn path_unit_text() -> String {
    format!(
        "# Written by `crew install --system --update-key FILE`; remove it with `sudo crew install --system \
         --uninstall`.\n\
         [Unit]\n\
         Description=Crewwire root updater: watch the worker's update request\n\
         \n\
         [Path]\n\
         # The worker's daemon writes it (atomically) when the server announces a newer release.\n\
         PathChanged={STATE_DIR}/{UPDATE_REQUEST_FILE}\n\
         Unit={SERVICE_UNIT}\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

pub(crate) fn service_unit_text() -> String {
    format!(
        "# Written by `crew install --system --update-key FILE`; remove it with `sudo crew install --system \
         --uninstall`.\n\
         [Unit]\n\
         Description=Crewwire root updater: apply the signed crew release the worker asked for (crew root-update)\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         # No `User=root`: a system service runs as root anyway, and with `User=` set systemd takes away\n\
         # the process's right to `setuid` (the probe of the new binary runs as the worker and got EPERM).\n\
         ExecStart={BIN_DIR}/crew root-update\n\
         # Download, checks and the restart of {UNIT_NAME} (which drains for up to 120 s).\n\
         TimeoutStartSec=600\n\
         UMask=0022\n\
         # It writes the binaries, the worker's request directory, its own record, the details file\n\
         # (crew guide --refresh, through a temporary file in {POLICY_DIR}) and talks to systemd in /run.\n\
         # No network restriction: it downloads from the Crewwire server on the LAN.\n\
         ProtectSystem=strict\n\
         ReadWritePaths={BIN_DIR} {STATE_DIR} {ROOT_UPDATE_DIR} {POLICY_DIR} /run\n\
         ProtectHome=yes\n\
         PrivateTmp=yes\n\
         NoNewPrivileges=yes\n\
         ProtectKernelTunables=yes\n\
         ProtectKernelModules=yes\n\
         ProtectControlGroups=yes\n\
         RestrictSUIDSGID=yes\n\
         LockPersonality=yes\n"
    )
}

/// Where the updater's files are, under the plan's prefix.
pub(crate) struct Paths {
    pub(crate) key: PathBuf,
    pub(crate) dir: PathBuf,
    pub(crate) path_unit: PathBuf,
    pub(crate) service_unit: PathBuf,
    pub(crate) old: [PathBuf; 2],
}

pub(crate) fn paths(f: &SystemFacts) -> Paths {
    let p = &f.places;
    Paths {
        key: p.at(POLICY_DIR).join(UPDATE_KEY_FILE),
        dir: p.at(ROOT_UPDATE_DIR),
        path_unit: p.unit_named(PATH_UNIT),
        service_unit: p.unit_named(SERVICE_UNIT),
        old: [p.exe("crew.old"), p.exe("crewwire-mcp.old")],
    }
}

/// Whether this install gets the root updater: a key given now, or one already installed.
pub(crate) fn wanted(f: &SystemFacts) -> bool {
    matches!(f.new_key, Some(Ok(_))) || f.has_update_key
}

/// The install's updater steps, before `daemon-reload`, with a key: the key (when given now; a key
/// already there keeps its text and gets its owner and mode), root's directory and both units.
pub(crate) fn install_steps(f: &SystemFacts) -> Vec<Step> {
    if !wanted(f) {
        return Vec::new();
    }
    let u = paths(f);
    let mut steps = Vec::with_capacity(4);
    match &f.new_key {
        Some(Ok(text)) => steps.push(Step::OwnedFile {
            path: u.key.clone(),
            content: Content::Text(text.clone()),
            owner: Owner::Root,
            mode: 0o644,
        }),
        _ => steps.push(Step::FixMeta {
            path: u.key.clone(),
            owner: Owner::Root,
            mode: 0o644,
        }),
    }
    steps.push(Step::OwnedDir {
        path: u.dir,
        owner: Owner::Root,
        mode: 0o755,
    });
    for (path, text) in [(u.service_unit, service_unit_text()), (u.path_unit, path_unit_text())] {
        steps.push(Step::OwnedFile {
            path,
            content: Content::Text(text),
            owner: Owner::Root,
            mode: 0o644,
        });
    }
    steps
}

/// After the daemon's unit is enabled: with a key, the path unit enabled, and started on the real
/// root so it watches now; without one, the units of an earlier install disabled and taken away.
pub(crate) fn enable_steps(f: &SystemFacts) -> Vec<Step> {
    if !wanted(f) {
        return remove_units(f, &paths(f));
    }
    let verb: &[&str] = if f.places.is_staged() {
        &["enable", PATH_UNIT]
    } else {
        &["enable", "--now", PATH_UNIT]
    };
    vec![Step::Run {
        program: "systemctl",
        args: systemctl_args(f, verb),
        when: When::Always,
    }]
}

fn remove_units(f: &SystemFacts, u: &Paths) -> Vec<Step> {
    let verb: &[&str] = if f.places.is_staged() {
        &["disable", PATH_UNIT]
    } else {
        &["disable", "--now", PATH_UNIT]
    };
    vec![
        Step::Run {
            program: "systemctl",
            args: systemctl_args(f, verb),
            when: When::Exists(u.path_unit.clone()),
        },
        Step::RemoveFile {
            path: u.path_unit.clone(),
            only_if_content: None,
        },
        Step::RemoveFile {
            path: u.service_unit.clone(),
            only_if_content: None,
        },
    ]
}

/// The uninstall's updater steps, before `daemon-reload`: the units, and the previous binaries the
/// updater kept. The key stays with the rest of `/etc/crew`; root's directory goes with `--purge`.
pub(crate) fn uninstall_steps(f: &SystemFacts) -> Vec<Step> {
    let u = paths(f);
    let mut steps = remove_units(f, &u);
    steps.extend(u.old.into_iter().map(|path| Step::RemoveFile {
        path,
        only_if_content: None,
    }));
    steps
}

/// `--purge`: root's updater directory with its record.
pub(crate) fn purge_step(f: &SystemFacts) -> Step {
    Step::RemoveTree { path: paths(f).dir }
}

/// What `--verify` says about the updater that is not drift.
pub(crate) fn notes(f: &SystemFacts) -> Vec<String> {
    if wanted(f) {
        return Vec::new();
    }
    vec![format!(
        "no update key ({POLICY_DIR}/{UPDATE_KEY_FILE}): the root updater ({PATH_UNIT}, {SERVICE_UNIT}) is not \
         installed, so updates the server announces are only logged; sudo crew install --system --update-key FILE \
         installs it"
    )]
}

/// The updater's part of `--verify` beyond the steps: the path unit enabled and the key a minisign
/// public key. `is_enabled` is what `systemctl is-enabled crew-update.path` answered.
pub(crate) fn drift(f: &SystemFacts, is_enabled: Option<&str>) -> Vec<String> {
    if !wanted(f) {
        return Vec::new();
    }
    let mut drift = Vec::new();
    if let Some(said) = is_enabled.filter(|s| s.trim() != "enabled") {
        drift.push(format!("{PATH_UNIT} is not enabled ({})", said.trim()));
    }
    let key = paths(f).key;
    if let Err(e) = crate::update::read_key(&key) {
        drift.push(format!("the update key: {e}"));
    }
    drift
}

/// Root's files of the updater that the root-file check must pass, when it is installed.
pub(crate) fn root_files(f: &SystemFacts) -> Vec<PathBuf> {
    if !wanted(f) {
        return Vec::new();
    }
    let u = paths(f);
    vec![u.key, u.path_unit, u.service_unit]
}

/// Whether a key file is at `path` (anything there counts: the checks say what is wrong with it).
pub(crate) fn key_present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}
