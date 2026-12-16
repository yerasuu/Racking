//! `crew link`, `join`, `links` and `unlink`: pairing agents (the glue over `pairing`).

use std::path::Path;

use serde_json::Value;

use crew::client::{Client, CrewError, Result};
use crew::layout::Layout;

use super::agents::admin_name;
use crate::pairing;
use crate::{Opts, connect};

/// `crew link`: one command for the inviter's side of a pairing.
pub(crate) fn link(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(
        args,
        &["role", "ttl", "resume", "cancel", "yes-if-fingerprint"],
        &["list", "no-wait", "pair"],
    )?;
    let positive = |name: &str| -> Result<i64> {
        opts.number(name)?
            .filter(|n| *n > 0)
            .ok_or_else(|| CrewError::Usage(format!("--{name} needs an invite id, as `crew link --list` shows it")))
    };
    let creating = opts.value("role").is_some() || opts.value("ttl").is_some() || opts.flag("no-wait");
    let modes = [
        opts.flag("list"),
        opts.value("cancel").is_some(),
        opts.value("resume").is_some(),
        opts.flag("pair"),
    ];
    let words: Vec<&str> = opts.positional.iter().map(String::as_str).collect();
    match (modes, words.as_slice()) {
        ([false, false, false, false], [] | [_]) => {
            let name = words.first().map(|n| admin_name(n)).transpose()?;
            let role = opts.value("role").unwrap_or("worker");
            if !matches!(role, "worker" | "main") {
                return Err(CrewError::Usage("--role is worker or main".to_owned()));
            }
            pairing::invite(
                c,
                name,
                role,
                opts.number("ttl")?,
                opts.flag("no-wait"),
                opts.value("yes-if-fingerprint"),
            )
        }
        _ if creating => Err(CrewError::Usage(
            "--role, --ttl and --no-wait go with a new invite only".to_owned(),
        )),
        ([true, false, false, false], []) => pairing::list_invites(c),
        ([false, true, false, false], []) => pairing::cancel(c, positive("cancel")?),
        ([false, false, true, false], []) => {
            pairing::wait_and_decide(c, positive("resume")?, opts.value("yes-if-fingerprint"))
        }
        ([false, false, false, true], [a, b]) => pairing::pair(c, admin_name(a)?, admin_name(b)?),
        _ => Err(CrewError::Usage(
            "expected [NAME] [--role R], or one of --resume ID, --list, --cancel ID, --pair A B".to_owned(),
        )),
    }
}

/// `crew join`: the joiner's side. It needs no credentials: it is how a machine gets them.
pub(crate) fn join(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["server", "name", "config-dir"], &["force", "resume"])?;
    if opts.flag("resume") {
        if !opts.positional.is_empty() || !opts.values.is_empty() || opts.flag("force") {
            return Err(CrewError::Usage(
                "--resume takes nothing else; with another config dir, set CREW_CONFIG=DIR/crew.conf".to_owned(),
            ));
        }
        let conf = layout.crew_config_as_set();
        return pairing::resume_join(&connect(layout)?, layout, conf, conf.is_none());
    }
    let [code] = opts.positionals(1, "CODE (from `crew link` on the inviter's machine)")? else {
        return Err(CrewError::Usage("expected CODE".to_owned()));
    };
    let server = opts
        .value("server")
        .ok_or_else(|| CrewError::Usage("--server URL is required, e.g. http://192.168.1.20:7878".to_owned()))?;
    let name = opts.value("name").map(admin_name).transpose()?;
    let (conf, default_dir) = match opts.value("config-dir") {
        Some(d) => (Layout::user_in(Path::new(d)).crew_conf()?, false),
        None => {
            let conf = layout.crew_conf()?;
            if let Some(dir) = conf.parent() {
                layout.dirs().check(dir)?;
            }
            (conf, true)
        }
    };
    pairing::join(&pairing::JoinArgs {
        layout,
        code,
        server,
        name,
        conf,
        default_dir,
        force: opts.flag("force"),
    })
}

pub(crate) fn links(c: &Client, args: &[String]) -> Result<()> {
    Opts::parse(args, &[], &[])?.positionals(0, "no arguments")?;
    pairing::links(c)
}

pub(crate) fn unlink(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &[], &[])?;
    match opts.positional.as_slice() {
        [other] => {
            let me: Value = c.get("/whoami")?;
            pairing::unlink(
                c,
                admin_name(me["agent"].as_str().unwrap_or_default())?,
                admin_name(other)?,
            )
        }
        [a, b] => pairing::unlink(c, admin_name(a)?, admin_name(b)?),
        _ => Err(CrewError::Usage("expected NAME, or two names A B".to_owned())),
    }
}
