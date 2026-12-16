//! `rack watch`, `listen`, `daemon` and `session`: waiting for jobs and handing them to a session.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rack::client::{Client, RackError, Result};
use rack::config;
use rack::layout::Layout;

use crate::{Opts, connect};

pub(crate) fn watch(layout: &Layout, args: &[String], state_path: &Path) -> Result<()> {
    let opts = Opts::parse(args, &["since", "timeout", "commit"], &["once", "no-save"])?;
    opts.positionals(0, "no arguments besides options")?;
    if let Some(next) = opts.number("commit")? {
        let others = opts.value("since").is_some() || opts.value("timeout").is_some();
        if others || opts.flag("once") || opts.flag("no-save") {
            return Err(RackError::Usage("--commit N takes no other option".to_owned()));
        }
        return crate::watch::commit_cursor(state_path, next);
    }
    let cursor = if opts.flag("no-save") {
        if !opts.flag("once") {
            return Err(RackError::Usage(
                "--no-save needs --once: the caller commits each batch with --commit N".to_owned(),
            ));
        }
        crate::watch::Cursor::Print
    } else {
        crate::watch::Cursor::Save
    };
    watch_with(
        &connect(layout)?,
        layout,
        &opts,
        state_path,
        opts.number("since")?,
        crate::watch::Sink::Stdout,
        cursor,
    )
}

pub(crate) fn listen(c: &Client, layout: &Layout, args: &[String], state_path: &Path) -> Result<()> {
    let opts = Opts::parse(args, &["socket", "timeout"], &["once"])?;
    opts.positionals(0, "no arguments besides options")?;
    let inbox = crate::listen::Inbox::from_env(opts.value("socket"))?;
    watch_with(
        c,
        layout,
        &opts,
        state_path,
        None,
        crate::watch::Sink::Session(inbox),
        crate::watch::Cursor::Save,
    )
}

fn watch_with(
    c: &Client,
    layout: &Layout,
    opts: &Opts,
    state_path: &Path,
    since: Option<i64>,
    sink: crate::watch::Sink,
    cursor: crate::watch::Cursor,
) -> Result<()> {
    crate::watch::Watch {
        client: c,
        layout,
        state_path,
        since,
        mode: if opts.flag("once") {
            crate::watch::Mode::Once
        } else {
            crate::watch::Mode::Forever
        },
        deadline: opts
            .number("timeout")?
            .map(|s| Instant::now() + Duration::from_secs(s.unsigned_abs())),
        sink,
        cursor,
        poll: crate::watch::poll_interval(),
    }
    .run()
}

/// A start of the daemon brings a details file left by an older `rack` up to this one (no
/// network, one line read). The worker of a system install cannot write root's file: it only
/// logs the drift, which the owner's `sudo rack install --system` repairs.
fn refresh_details(layout: &Layout) {
    match rack::guide::refresh_details(layout) {
        Ok((path, r @ (rack::guide::Refresh::Rewritten { .. } | rack::guide::Refresh::Stale { .. }))) => {
            eprintln!("rack: daemon: {}", r.line(&path));
        }
        Ok(_) => {}
        Err(why) => eprintln!("rack: daemon: the agent guide: {why}"),
    }
}

pub(crate) fn daemon(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(
        args,
        &["spool", "timeout"],
        &["once", "notify", "child", "trust-instructions"],
    )?;
    opts.positionals(0, "no arguments besides options")?;
    if opts.flag("trust-instructions") {
        let others = ["once", "notify", "child"].into_iter().any(|f| opts.flag(f));
        if others || opts.value("spool").is_some() || opts.value("timeout").is_some() {
            return Err(RackError::Usage(
                "--trust-instructions takes no other option".to_owned(),
            ));
        }
        return crate::daemon::trust_instructions(layout);
    }
    refresh_details(layout);
    // Needed even with --spool: the lock and the mode live there.
    let config_dir = layout.state_dir()?;
    let mode_store = layout.mode_store()?;
    let settings = config::daemon_settings(layout)?;
    let spool = match opts.value("spool") {
        Some(dir) => PathBuf::from(dir),
        None => layout.spool_dir()?,
    };
    let client = connect(layout)?
        .labelled("daemon")
        .with_timeout(crate::daemon::HTTP_TIMEOUT);
    let ran = crate::daemon::Daemon {
        client: &client,
        layout,
        config_dir,
        mode_store: &mode_store,
        spool_root: &spool,
        mode: if opts.flag("once") {
            crate::daemon::Mode::Once
        } else {
            crate::daemon::Mode::Forever
        },
        deadline: opts
            .number("timeout")?
            .map(|s| Instant::now() + Duration::from_secs(s.unsigned_abs())),
        inject_main: settings.inject_main,
        notify: opts.flag("notify") || settings.notify,
        child: if opts.flag("child") {
            config::ChildUse::Always
        } else {
            settings.child
        },
        child_caps: settings.child_caps,
        update: config::update_settings(layout)?,
    }
    .run();
    match ran {
        Ok(crate::daemon::Ended::Stopped) => Ok(()),
        Ok(crate::daemon::Ended::Updated { exe, version }) => restart(&exe, &version),
        // Every resource of the run (its child, the lock) is released by now.
        Err(f) if f.code == crate::daemon::EXIT_TEMPFAIL => {
            eprintln!("rack: {}", f.error);
            std::process::exit(i32::from(f.code))
        }
        // 1 and 2 are what `main` gives these errors anyway.
        Err(f) => Err(f.error),
    }
}

/// After the daemon updated `rack` and drained: under a service manager it exits
/// `EXIT_UPDATED`, which `Restart=on-failure` restarts with the new binary; otherwise it starts
/// the new binary in its own place with the same arguments (`platform::reexec`, Unix), and where
/// that cannot be done it exits with the same code and says so.
fn restart(exe: &Path, version: &str) -> Result<()> {
    let code = crate::daemon::EXIT_UPDATED;
    if crate::daemon::supervised() {
        eprintln!("rack: daemon: exits {code} so the service manager starts rack {version}");
        std::process::exit(i32::from(code));
    }
    eprintln!("rack: daemon: starts rack {version} in its place ({})", exe.display());
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let err = rack::platform::reexec(exe, &args);
    eprintln!("rack: daemon: cannot start rack {version} in its place ({err}); exits {code}: start rack daemon again");
    std::process::exit(i32::from(code))
}

pub(crate) fn session(layout: &Layout, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["pid"], &[])?;
    let pid = opts
        .value("pid")
        .map(|p| {
            p.parse::<u32>()
                .ok()
                .filter(|n| *n > 1)
                .ok_or_else(|| RackError::Usage("--pid must be a process id above 1".to_owned()))
        })
        .transpose()?;
    let config_dir = layout.state_dir()?;
    match opts.positional.as_slice() {
        [what] if what == "register" => {
            layout.dirs().check(config_dir)?;
            crate::session::register(config_dir, pid)
        }
        [what] if what == "unregister" => crate::session::unregister(config_dir, pid),
        _ => Err(RackError::Usage("expected register or unregister".to_owned())),
    }
}
