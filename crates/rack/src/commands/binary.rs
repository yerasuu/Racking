//! `rack update` and `publish`: the `rack` binary itself.

use std::path::Path;

use rack::client::{RackError, Result};
use rack::layout::Layout;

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
    let c = connect(layout)?;
    if opts.flag("check") {
        update::check(&c, channel)
    } else {
        update::update(&c, channel)
    }
}

pub(crate) fn publish(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["target", "version"], &[])?;
    let [file] = opts.positionals(1, "FILE, the rack binary to publish")? else {
        return Err(RackError::Usage("expected FILE".to_owned()));
    };
    let target = opts
        .value("target")
        .ok_or_else(|| RackError::Usage("--target TRIPLE is required, e.g. x86_64-pc-windows-gnu".to_owned()))?;
    update::publish(&connect(layout)?, target, opts.value("version"), Path::new(file))
}
