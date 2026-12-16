//! `rack update` and `publish`: the `rack` binary itself.

use std::path::Path;

use rack::client::{RackError, Result};
use rack::layout::{Install, Layout};

use crate::update;
use crate::{Opts, connect};

pub(crate) fn self_update(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &[], &["check", "pre"])?;
    opts.positionals(0, "no arguments besides --check and --pre")?;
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
        update::check(&c, channel)
    } else {
        update::update(&c, channel)
    }
}

/// Why `rack update` must not replace this machine's `rack`: in a system install it would run as
/// root (or as the worker) a binary checked by sha256 only, fetched over a LAN without TLS, into
/// root's bin directory. The owner reinstalls instead (`sudo rack install --system` with the new
/// `rack`). `--check` changes nothing and stays allowed.
fn update_refused(install: Install, check: bool) -> Option<&'static str> {
    (install != Install::User && !check).then_some(
        "rack update is refused in a system install: install the new rack yourself with `sudo ./rack install \
         --system` from the new binary (rack update --check still tells whether one exists)",
    )
}

pub(crate) fn publish(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["target", "version", "sig"], &[])?;
    let [file] = opts.positionals(1, "FILE, the rack binary to publish")? else {
        return Err(RackError::Usage("expected FILE".to_owned()));
    };
    let target = opts
        .value("target")
        .ok_or_else(|| RackError::Usage("--target TRIPLE is required, e.g. x86_64-pc-windows-gnu".to_owned()))?;
    let sig = opts.value("sig").map(Path::new);
    update::publish(&connect(layout)?, target, opts.value("version"), sig, Path::new(file))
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
}
