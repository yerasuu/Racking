//! `crew install`: this machine's client install, for the user (`--user`) or for a separate worker
//! user set up by root (`--system`); `crate::install` does the work.

use std::path::Path;

use crew::client::{CrewError, Result};
use crew::layout::{Sudo, SystemRoot};
use crew::platform;

use crate::Opts;
use crate::install::runner::PathRunner;
use crate::install::system::{self, SystemFacts, Task};
use crate::install::{self, Ctx, DryRun, Facts, Goal, Real};

/// The uid `crew install --user` refuses: root's, which is 0, or in a debug build whatever
/// `CREW_TEST_ROOT_UID` says (as for the system install's checks, `docs/layout.md`).
fn refuses(euid: Option<u32>, env_uid: Option<&str>) -> bool {
    let root_uid = if cfg!(debug_assertions) {
        env_uid.and_then(|v| v.parse().ok()).unwrap_or(0)
    } else {
        0
    };
    euid == Some(root_uid)
}

pub(crate) fn install(args: &[String]) -> Result<()> {
    let opts = Opts::parse(
        args,
        &["root", "sudo", "update-key"],
        &[
            "user",
            "system",
            "dry-run",
            "verify",
            "uninstall",
            "purge",
            "force",
            "no-claude-md",
        ],
    )?;
    opts.positionals(0, "no arguments, only options (see `crew help install`)")?;
    let (verify, uninstall, dry) = (opts.flag("verify"), opts.flag("uninstall"), opts.flag("dry-run"));
    if opts.flag("purge") && !uninstall {
        return Err(CrewError::Usage("--purge goes with --uninstall".to_owned()));
    }
    if verify && (uninstall || dry) {
        return Err(CrewError::Usage(
            "--verify cannot be combined with --uninstall or --dry-run".to_owned(),
        ));
    }
    match (opts.flag("user"), opts.flag("system")) {
        (true, false) => {}
        (false, true) => return system(&opts),
        _ => {
            return Err(CrewError::Usage(
                "choose one install: --user (for you) or --system (a separate worker user, as root)".to_owned(),
            ));
        }
    }
    if opts.value("sudo").is_some() || opts.flag("force") || opts.value("update-key").is_some() {
        return Err(CrewError::Usage(
            "--sudo, --force and --update-key go with --system (a user install pins its key with crew update \
             --set-key FILE)"
                .to_owned(),
        ));
    }
    let env_uid = std::env::var("CREW_TEST_ROOT_UID").ok();
    if refuses(platform::effective_uid(), env_uid.as_deref()) {
        return Err(CrewError::Local(
            "crew install --user refuses to run as root: run it as the user whose tools these are".to_owned(),
        ));
    }
    // A staged home gets the copy of an old config directory that `main` makes for the real one.
    if let Some(home) = opts.value("root").map(Path::new)
        && !(verify || uninstall || dry)
    {
        let config = home.join(".config");
        match crew::migrate::copy_config(&config.join(crew::legacy::CONFIG_DIR), &config.join("crew")) {
            Ok(Some(copied)) => copied.lines().iter().for_each(|l| eprintln!("{l}")),
            Ok(None) => {}
            Err(e) => return Err(CrewError::Local(format!("copy the old config directory: {e}"))),
        }
    }
    let facts = Facts::gather(opts.value("root").map(Path::new), !opts.flag("no-claude-md"))?;
    let runner = PathRunner::from_env();
    let ctx = Ctx::user(&runner);
    if verify {
        refresh(&facts.details, 0o600);
        let drift = install::verify(&install::plan(&facts, Goal::Install), &ctx)?;
        if let Some(todo) = install::trust_todo(&facts) {
            crew::outln!("note: {todo}");
        }
        for todo in &facts.legacy.shell_todo {
            crew::outln!("note: {todo}");
        }
        return report_drift(&drift, "user", "crew install --user");
    }
    let goal = if uninstall {
        Goal::Uninstall {
            purge: opts.flag("purge"),
        }
    } else {
        Goal::Install
    };
    let steps = install::plan(&facts, goal);
    if facts.mcp_src.is_none() && !uninstall {
        crew::outln!("note: no crewwire-mcp next to this crew, so the MCP server is not installed");
    }
    install::precheck(&steps, &ctx)?;
    if dry {
        install::execute(&steps, &mut DryRun(&ctx))?;
        show_block(&steps);
        Ok(())
    } else {
        install::execute(&steps, &mut Real(&ctx))
    }
}

/// `--verify` first brings a details file left by another version up to this one's (what `crew
/// update` and the daemon do too), so only a real difference is reported as drift.
fn refresh(path: &Path, mode: u32) {
    match crew::guide::refresh_details_file(path, mode, true) {
        Ok(r @ crew::guide::Refresh::Rewritten { .. }) => crew::outln!("{}", r.line(path)),
        Ok(_) => {}
        Err(why) => crew::outln!("note: {why}"),
    }
}

/// A dry run prints the section it would put into the global instructions, line by line.
fn show_block(steps: &[install::Step]) {
    if let Some((path, block)) = install::planned_block(steps) {
        crew::outln!("the Crewwire section for {}:", path.display());
        for line in block.lines() {
            crew::outln!("  | {line}");
        }
    }
}

fn report_drift(drift: &[String], which: &str, repair: &str) -> Result<()> {
    if drift.is_empty() {
        crew::outln!("ok: the {which} install is as `{repair}` makes it");
        return Ok(());
    }
    for line in drift {
        crew::outln!("drift: {line}");
    }
    Err(CrewError::Local(format!(
        "{} difference(s) from the {which} install; run `{repair}` to repair it",
        drift.len()
    )))
}

/// `--sudo actions|full`; absent, `default`.
fn grant(value: Option<&str>, default: Sudo) -> Result<Sudo> {
    match value {
        None => Ok(default),
        Some("actions") => Ok(Sudo::Actions),
        Some("full") => Ok(Sudo::Full),
        Some(other) => Err(CrewError::Usage(format!(
            "--sudo takes actions or full, not `{}`",
            other.escape_debug()
        ))),
    }
}

/// `crew install --system`: decision #101's separate worker (`install::system`).
fn system(opts: &Opts) -> Result<()> {
    let (verify, uninstall, dry) = (opts.flag("verify"), opts.flag("uninstall"), opts.flag("dry-run"));
    if uninstall && opts.value("sudo").is_some() {
        return Err(CrewError::Usage(
            "--sudo goes with an install, not --uninstall".to_owned(),
        ));
    }
    let update_key = opts.value("update-key").map(Path::new);
    if update_key.is_some() && (uninstall || verify) {
        return Err(CrewError::Usage(
            "--update-key goes with an install (or --dry-run), not --verify or --uninstall".to_owned(),
        ));
    }
    let env_uid = std::env::var("CREW_TEST_ROOT_UID").ok();
    let root = match opts.value("root") {
        Some(dir) if Path::new(dir).is_absolute() => {
            SystemRoot::under(Path::new(dir), system::root_uid(env_uid.as_deref()))
        }
        Some(_) => return Err(CrewError::Usage("--root takes an absolute directory".to_owned())),
        None => SystemRoot::from_env(&|name| std::env::var_os(name)),
    };
    let task = match (verify, uninstall) {
        (true, _) => Task::Verify,
        (_, true) => Task::Uninstall {
            purge: opts.flag("purge"),
        },
        _ => Task::Install,
    };
    // --verify checks the grant the install made, unless told which.
    // Before a migration from the old name has run, its record says what was installed.
    let installed = crate::install::migration::installed_record(&root)
        .and_then(|t| crew::layout::parse_install(&t).ok())
        .map(|i| i.sudo);
    let default = if verify {
        installed.unwrap_or(Sudo::Actions)
    } else {
        Sudo::Actions
    };
    let sudo = grant(opts.value("sudo"), default)?;
    let runner = PathRunner::for_root(root.uid());
    let claude_md = !opts.flag("no-claude-md");
    let mut facts = SystemFacts::gather(&root, task, sudo, &runner, claude_md, update_key)?;
    if let Some(refused) = system::refusal(&facts, task, opts.flag("force")) {
        return Err(refused);
    }
    let ctx = Ctx::for_root(&root, &runner);
    if verify {
        refresh(&facts.places.details(), 0o644);
        let mut drift = install::verify(&system::plan(&facts, Goal::Install), &ctx)?;
        drift.extend(system::verify_extra(&facts, &root, &runner)?);
        for note in install::updater_notes(&facts) {
            crew::outln!("note: {note}");
        }
        if let Some(todo) = install::migration::trust_todo(&facts) {
            crew::outln!("note: {todo}");
        }
        return report_drift(&drift, "system", "sudo crew install --system");
    }
    let goal = match task {
        Task::Uninstall { purge } => Goal::Uninstall { purge },
        Task::Install | Task::Verify => Goal::Install,
    };
    // The policy validates only with the paths it held before the old directories move: the
    // migration runs first, then the machine is read again and the settings, the sudoers drop-in
    // and the rest are made from the policy as rewritten, in this same run.
    let mut skip = 0;
    if goal == Goal::Install && facts.old.policy_pending && !dry {
        install::execute(&system::migration_plan(&facts), &mut Real(&ctx))?;
        let was = facts.old.clone();
        facts = SystemFacts::gather(&root, task, sudo, &runner, claude_md, update_key)?;
        // What the migration found still decides the restart and the notes.
        facts.old.found = was.found;
        facts.old.sudo = was.sudo;
        if let Some(refused) = system::refusal(&facts, task, opts.flag("force")) {
            return Err(refused);
        }
        skip = system::migration_plan(&facts).len();
    }
    let steps = system::plan(&facts, goal);
    let steps = steps.get(skip..).unwrap_or_default();
    install::precheck(steps, &ctx)?;
    if dry {
        if facts.old.policy_pending {
            crew::outln!(
                "note: the policy holds paths from before the rename that the moves make valid: the worker's \
                 settings and sudoers file below are made from it as it is, and made again with the rewritten \
                 paths when the install runs"
            );
        }
        install::execute(steps, &mut DryRun(&ctx))?;
        show_block(steps);
        if goal == Goal::Install {
            crew::outln!("the sudoers file it would install:");
            for line in facts.sudoers_text().lines() {
                crew::outln!("  | {line}");
            }
            if let Some(Ok(key)) = &facts.new_key {
                crew::outln!("the update key it would install:");
                for line in key.lines() {
                    crew::outln!("  | {line}");
                }
            }
        }
        Ok(())
    } else {
        install::execute(steps, &mut Real(&ctx))
    }
}

/// root's group: 0, or on a staged root the `root` group of its `/etc/group` (a test's own gid).
#[cfg(test)]
mod tests {
    use super::refuses;

    #[test]
    fn root_is_refused() {
        assert!(refuses(Some(0), None));
        assert!(!refuses(Some(1000), None));
        assert!(!refuses(None, None));
        if cfg!(debug_assertions) {
            assert!(refuses(Some(1000), Some("1000")));
            assert!(!refuses(Some(0), Some("1000")));
        }
    }
}
