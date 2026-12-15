//! `rack install`: this machine's client install, user mode (`crate::install` does the work).

use std::path::Path;

use rack::client::{RackError, Result};
use rack::platform;

use crate::Opts;
use crate::install::{self, DryRun, Facts, Goal, Real};

/// The uid `rack install --user` refuses: root's, which is 0, or in a debug build whatever
/// `RACK_TEST_ROOT_UID` says (as for the system install's checks, `docs/layout.md`).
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
        &["root"],
        &["user", "system", "dry-run", "verify", "uninstall", "purge"],
    )?;
    opts.positionals(0, "no arguments, only options (see `rack help install`)")?;
    if opts.flag("system") {
        return Err(RackError::Usage(
            "rack install --system is not available yet; use --user".to_owned(),
        ));
    }
    if !opts.flag("user") {
        return Err(RackError::Usage(
            "choose the install: --user (--system is not available yet)".to_owned(),
        ));
    }
    let (verify, uninstall, dry) = (opts.flag("verify"), opts.flag("uninstall"), opts.flag("dry-run"));
    if opts.flag("purge") && !uninstall {
        return Err(RackError::Usage("--purge goes with --uninstall".to_owned()));
    }
    if verify && (uninstall || dry) {
        return Err(RackError::Usage(
            "--verify cannot be combined with --uninstall or --dry-run".to_owned(),
        ));
    }
    let env_uid = std::env::var("RACK_TEST_ROOT_UID").ok();
    if refuses(platform::effective_uid(), env_uid.as_deref()) {
        return Err(RackError::Local(
            "rack install --user refuses to run as root: run it as the user whose tools these are".to_owned(),
        ));
    }
    let facts = Facts::gather(opts.value("root").map(Path::new))?;
    if verify {
        let drift = install::verify(&install::plan(&facts, Goal::Install))?;
        if drift.is_empty() {
            rack::outln!("ok: the user install is as `rack install --user` makes it");
            return Ok(());
        }
        for line in &drift {
            rack::outln!("drift: {line}");
        }
        return Err(RackError::Local(format!(
            "{} difference(s) from the user install; run `rack install --user` to repair it",
            drift.len()
        )));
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
        rack::outln!("note: no racking-mcp next to this rack, so the MCP server is not installed");
    }
    if dry {
        install::execute(&steps, &mut DryRun)
    } else {
        install::execute(&steps, &mut Real)
    }
}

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
