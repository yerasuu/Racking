//! `crew mode`, `policy` and `root`: this machine's own controls, which never need the server.

use crew::client::{CrewError, Result};
use crew::layout::Layout;

use crate::{Opts, connect};
use crate::{mode_cmd, policy_cmd, root_cmd};

/// `crew mode SUBCOMMAND`: the worker's mode (`crew::policy::mode`, `docs/commands/mode.md`).
pub(crate) fn mode(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["for", "limit"], &[])?;
    let words: Vec<&str> = opts.positional.iter().map(String::as_str).collect();
    let for_ = opts.value("for");
    let limits: Vec<&str> = opts.all("limit").collect();
    let sets = matches!(words.as_slice(), ["set", _] | ["off"]);
    if for_.is_some() && !sets {
        return Err(CrewError::Usage(
            "--for goes with `crew mode set NAME` or `crew mode off` only".to_owned(),
        ));
    }
    if !limits.is_empty() && !matches!(words.as_slice(), ["set", _]) {
        return Err(CrewError::Usage(
            "--limit goes with `crew mode set NAME` only; see also crew mode limit add".to_owned(),
        ));
    }
    match words.as_slice() {
        ["show"] | [] => mode_cmd::show(layout),
        ["list"] => mode_cmd::list(layout),
        ["set", name] => mode_cmd::set(layout, name, for_, &limits),
        ["off"] => mode_cmd::set(layout, "off", for_, &[]),
        ["narrow", name] => mode_cmd::narrow(layout, name),
        ["limit", "add", specs @ ..] => mode_cmd::limit(layout, &mode_cmd::LimitAction::Add(specs)),
        ["limit", "remove", spec] => mode_cmd::limit(layout, &mode_cmd::LimitAction::Remove(spec)),
        ["limit", "apply", job] => mode_cmd::limit_apply(layout, job, || connect(layout)),
        ["limit", "list"] => mode_cmd::limit(layout, &mode_cmd::LimitAction::List),
        ["limit", "clear"] => mode_cmd::limit(layout, &mode_cmd::LimitAction::Clear),
        _ => Err(CrewError::Usage(
            "expected one of: show, list, set NAME [--for DURATION] [--limit KIND=VALUE]..., off, narrow MODE, \
             limit add KIND=VALUE..., limit apply JOB, limit remove KIND[=VALUE], limit list, limit clear"
                .to_owned(),
        )),
    }
}

/// `crew policy SUBCOMMAND`: the worker's local policy (`crew::policy`, `docs/commands/policy.md`).
pub(crate) fn policy(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["workdir"], &["accept"])?;
    let words: Vec<&str> = opts.positional.iter().map(String::as_str).collect();
    if opts.value("workdir").is_some() && words.first() != Some(&"init") {
        return Err(CrewError::Usage(
            "--workdir goes with `crew policy init` only".to_owned(),
        ));
    }
    if opts.flag("accept") && words.first() != Some(&"decide") {
        return Err(CrewError::Usage(
            "--accept goes with `crew policy decide JOB` only".to_owned(),
        ));
    }
    match words.as_slice() {
        ["init"] => policy_cmd::init(layout, opts.value("workdir")),
        ["check"] => policy_cmd::check(layout),
        ["show"] => policy_cmd::show(layout),
        ["decide", job] => policy_cmd::decide(layout, job, opts.flag("accept"), || connect(layout)),
        ["release"] => policy_cmd::release(layout),
        ["hook"] => policy_cmd::hook(layout),
        ["settings"] => policy_cmd::settings(layout),
        _ => Err(CrewError::Usage(
            "expected one of: init [--workdir DIR], check, show, decide JOB [--accept], release, hook, settings"
                .to_owned(),
        )),
    }
}

/// `crew root SUBCOMMAND`: named root actions (`docs/commands/root.md`, decision #100).
pub(crate) fn root(layout: &Layout, args: &[String]) -> Result<()> {
    if !crew::platform::ROOT_ACTIONS {
        root_cmd::unavailable();
    }
    let opts = Opts::parse(args, &["arg"], &[])?;
    let words: Vec<&str> = opts.positional.iter().map(String::as_str).collect();
    let run_args: Vec<&str> = opts.all("arg").collect();
    if !run_args.is_empty() && words.first() != Some(&"run") {
        return Err(CrewError::Usage("--arg goes with `crew root run NAME` only".to_owned()));
    }
    match words.as_slice() {
        ["list"] => root_cmd::list(layout),
        ["show", name] => root_cmd::show(layout, name),
        ["setup", names @ ..] => root_cmd::setup(layout, &opts.positional[1..names.len() + 1]),
        ["run", name] => root_cmd::run(layout, name, &run_args),
        _ => Err(CrewError::Usage(
            "expected one of: list, show NAME, setup [NAME...], run NAME [--arg KEY=VALUE]...".to_owned(),
        )),
    }
}
