//! `rack update` and `publish`: the `rack` binary itself, and `racking-mcp` beside it.

use std::path::Path;

use rack::client::{RackError, Result};
use rack::layout::{Install, Layout};

use crate::update;
use crate::{Opts, connect};

pub(crate) fn self_update(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["set-key"], &["check", "pre", "show-key"])?;
    opts.positionals(0, "no arguments besides options (see `rack help update`)")?;
    let key_options = [opts.value("set-key").is_some(), opts.flag("show-key")];
    if key_options.contains(&true) {
        if key_options == [true, true] || opts.flag("check") || opts.flag("pre") {
            return Err(RackError::Usage(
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
        return Err(RackError::Usage(why.to_owned()));
    }
    let c = connect(layout)?;
    if opts.flag("check") {
        return update::check(&c, channel);
    }
    let signing = update::Signing {
        key: update::pinned_key(layout)?,
        require: rack::config::update_settings(layout)?.require_signature,
    };
    update::update(&c, channel, &signing)
}

/// `rack root-update`: root's updater of a system install (`crate::root_update`).
pub(crate) fn root_update(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &[], &[])?;
    opts.positionals(0, "no arguments (see `rack help root-update`)")?;
    crate::root_update::run(layout)
}

/// Why `rack update` must not replace this machine's `rack`: in a system install it would run as
/// root (or as the worker) a binary checked by sha256 only, fetched over a LAN without TLS, into
/// root's bin directory. The owner reinstalls instead (`sudo rack install --system` with the new
/// `rack`). `--check` changes nothing and stays allowed.
fn update_refused(install: Install, check: bool) -> Option<&'static str> {
    (install != Install::User && !check).then_some(
        "rack update is refused in a system install: install the new rack yourself with `sudo ./rack install \
         --system` from the new binary, or let root's updater apply signed releases (rack install --system \
         --update-key FILE); rack update --check still tells whether one exists",
    )
}

pub(crate) fn publish(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["target", "version", "sig", "program"], &[])?;
    let [file] = opts.positionals(1, "FILE, the binary to publish")? else {
        return Err(RackError::Usage("expected FILE".to_owned()));
    };
    let target = opts
        .value("target")
        .ok_or_else(|| RackError::Usage("--target TRIPLE is required, e.g. x86_64-pc-windows-gnu".to_owned()))?;
    let program = match opts.value("program") {
        Some(p) => p
            .parse()
            .map_err(|e: String| RackError::Usage(format!("--program: {e}")))?,
        None => update::Program::Rack,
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
    fn the_file_name_is_only_a_hint() {
        use update::Program::{Rack, RackingMcp};
        let mcp = Path::new("target/release/racking-mcp.exe");
        assert!(name_hint(Rack, false, mcp).is_some_and(|h| h.contains("pass --program racking-mcp")));
        assert!(name_hint(Rack, true, Path::new("racking-mcp")).is_some_and(|h| h.contains("(--program rack)")));
        assert_eq!(name_hint(RackingMcp, true, mcp), None);
        assert_eq!(name_hint(Rack, false, Path::new("target/release/rack")), None);
        assert_eq!(name_hint(Rack, false, Path::new("rack-new")), None);
        assert!(name_hint(RackingMcp, true, Path::new("rack")).is_some());
    }
}
