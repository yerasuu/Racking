//! `crew update` and `publish`: the `crew` binary itself, and `crewwire-mcp` beside it.

use std::path::Path;

use crew::client::{CrewError, Result};
use crew::layout::{Install, Layout, SystemElsewhere};

use crate::update;
use crate::{Opts, connect};

pub(crate) fn self_update(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["set-key"], &["check", "pre", "show-key"])?;
    opts.positionals(0, "no arguments besides options (see `crew help update`)")?;
    let key_options = [opts.value("set-key").is_some(), opts.flag("show-key")];
    if key_options.contains(&true) {
        if key_options == [true, true] || opts.flag("check") || opts.flag("pre") {
            return Err(CrewError::Usage(
                "--set-key FILE and --show-key take no other option".to_owned(),
            ));
        }
        return match opts.value("set-key") {
            Some(file) => update::set_key(layout, Path::new(file)),
            None => update::show_key(layout),
        };
    }
    let channel = if opts.flag("pre") {
        update::Channel::Pre
    } else {
        update::Channel::Stable
    };
    if let Some(why) = update_refused(layout.install(), opts.flag("check")) {
        return Err(CrewError::Usage(why.to_owned()));
    }
    if !opts.flag("check")
        && let Some(why) = owner_update_refused(layout.system_elsewhere(), std::env::current_exe().ok().as_deref())
    {
        return Err(CrewError::Usage(why));
    }
    let c = connect(layout)?;
    if opts.flag("check") {
        return update::check(&c, channel);
    }
    let signing = update::Signing {
        key: update::pinned_key(layout)?,
        require: crew::config::update_settings(layout)?.require_signature,
    };
    update::update(&c, channel, &signing)
}

/// `crew root-update`: root's updater of a system install (`crate::root_update`).
pub(crate) fn root_update(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &[], &[])?;
    opts.positionals(0, "no arguments (see `crew help root-update`)")?;
    crate::root_update::run(layout)
}

/// Why `crew update` must not replace this machine's `crew`: in a system install it would run as
/// root (or as the worker) a binary checked by sha256 only, fetched over a LAN without TLS, into
/// root's bin directory. The owner reinstalls instead (`sudo crew install --system` with the new
/// `crew`). `--check` changes nothing and stays allowed.
fn update_refused(install: Install, check: bool) -> Option<&'static str> {
    (install != Install::User && !check).then_some(
        "crew update is refused in a system install: install the new crew yourself with `sudo ./crew install \
         --system` from the new binary, or let root's updater apply signed releases (crew install --system \
         --update-key FILE); crew update --check still tells whether one exists",
    )
}

/// Why the owner's own uid (which resolves the user install beside a system install) must not
/// run `crew update` on root's `crew`: it cannot write root's bin directory, and its credentials are
/// its own user `crew.conf`, not the worker's, so it would fail late and confusingly (a stale
/// token's 401, or a refused rename). Root's updater owns that binary. A `crew` of the owner's own
/// elsewhere (a user install beside the system one) updates as before.
fn owner_update_refused(elsewhere: Option<&SystemElsewhere>, exe: Option<&Path>) -> Option<String> {
    let elsewhere = elsewhere?;
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let exe = canonical(exe?);
    (exe.parent() == Some(canonical(&elsewhere.bin_dir).as_path())).then(|| {
        format!(
            "this machine is a system install and {} is root's crew: crew update does not replace it. Its updater is \
             root's `crew root-update` (crew-update.service, set up by sudo crew install --system --update-key FILE), \
             automatic with `[update] auto = true` in {conf}; test builds (X.Y.Z-N) also need `[update] pre = true` \
             there. crew update --check still tells whether one exists",
            exe.display(),
            conf = elsewhere.crew_conf.display(),
        )
    })
}

pub(crate) fn publish(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["target", "version", "sig", "program"], &[])?;
    let [file] = opts.positionals(1, "FILE, the binary to publish")? else {
        return Err(CrewError::Usage("expected FILE".to_owned()));
    };
    let target = opts
        .value("target")
        .ok_or_else(|| CrewError::Usage("--target TRIPLE is required, e.g. x86_64-pc-windows-gnu".to_owned()))?;
    let program = match opts.value("program") {
        Some(p) => p
            .parse()
            .map_err(|e: String| CrewError::Usage(format!("--program: {e}")))?,
        None => update::Program::Crew,
    };
    let file = Path::new(file);
    if let Some(hint) = name_hint(program, opts.value("program").is_some(), file) {
        eprintln!("{hint}");
    }
    let what = update::Publish {
        program,
        target,
        version: opts.value("version"),
        sig: opts.value("sig").map(Path::new),
    };
    update::publish(&connect(layout)?, &what, file)
}

/// A note when the file's name says another program than the one being published.
/// Only a note: the program is `--program`, never guessed from a name.
fn name_hint(program: update::Program, explicit: bool, file: &Path) -> Option<String> {
    let named = update::Program::of_file_name(file.file_name()?.to_str()?)?;
    (named != program).then(|| {
        let how = if explicit {
            format!("--program {program}")
        } else {
            format!("no --program, so {program}")
        };
        format!(
            "note: {} looks like {named}, but it is published as {program} ({how}); pass --program {named} if it is {named}",
            file.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_is_refused_in_a_system_install_but_check_is_not() {
        assert!(update_refused(Install::System, false).is_some());
        assert!(update_refused(Install::Broken, false).is_some());
        assert!(update_refused(Install::System, true).is_none());
        assert!(update_refused(Install::User, false).is_none());
    }

    #[test]
    fn the_owners_uid_does_not_update_roots_crew() {
        let dir = std::env::temp_dir().join(format!("crew-owner-update-{}", std::process::id()));
        let bin = dir.join("usr/local/bin");
        std::fs::create_dir_all(&bin).expect("bin");
        let elsewhere = SystemElsewhere {
            worker_user: "crew-worker".to_owned(),
            crew_conf: "/etc/crew/crew.conf".into(),
            bin_dir: bin.clone(),
        };
        let why = owner_update_refused(Some(&elsewhere), Some(&bin.join("crew"))).expect("root's crew");
        assert!(
            why.contains("crew root-update")
                && why.contains("[update] pre = true")
                && why.contains("/etc/crew/crew.conf"),
            "{why}"
        );
        assert_eq!(
            owner_update_refused(Some(&elsewhere), Some(&dir.join("crew"))),
            None,
            "the owner's own crew"
        );
        assert_eq!(
            owner_update_refused(None, Some(&bin.join("crew"))),
            None,
            "no system install"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_name_is_only_a_hint() {
        use update::Program::{Crew, CrewwireMcp};
        let mcp = Path::new("target/release/crewwire-mcp.exe");
        assert!(name_hint(Crew, false, mcp).is_some_and(|h| h.contains("pass --program crewwire-mcp")));
        assert!(name_hint(Crew, true, Path::new("crewwire-mcp")).is_some_and(|h| h.contains("(--program crew)")));
        assert_eq!(name_hint(CrewwireMcp, true, mcp), None);
        assert_eq!(name_hint(Crew, false, Path::new("target/release/crew")), None);
        assert_eq!(name_hint(Crew, false, Path::new("crew-new")), None);
        assert!(name_hint(CrewwireMcp, true, Path::new("crew")).is_some());
    }
}
