//! `crew mode narrow MODE`, and the worker's side of a system install: every change the worker
//! makes there goes into its overlay (`crew::policy::mode_store`), which may only narrow the
//! owner's mode.

use crew::client::{CrewError, Result};
use crew::layout::Layout;
use crew::policy::journal::{self, Entry};
use crew::policy::limits::Limit;
use crew::policy::mode::{self, Mode};
use crew::policy::mode_store::Writer;

use super::{Change, LimitAction, apply, lock, out, parse_limits};
use crate::policy_cmd::Files;

/// `crew mode narrow MODE`: a mode that allows at most what the one in force allows
/// (`Mode::narrows`), so it works from anywhere, inside Claude Code included.
pub fn narrow(layout: &Layout, name: &str) -> Result<()> {
    let files = Files::locate(layout)?;
    narrow_with(&files, name, journal::now())
}

pub(super) fn narrow_with(files: &Files, name: &str, now: u64) -> Result<()> {
    let m: Mode = name.parse().map_err(CrewError::Usage)?;
    if m == Mode::Open {
        return Err(CrewError::Usage(
            "open never narrows a mode; the owner sets it with crew mode set open --for DURATION".to_owned(),
        ));
    }
    if files.store.writer() == Writer::Worker {
        let n = Narrowing {
            mode: Some(m),
            limits: Vec::new(),
            decision: "narrow",
            what: format!("narrow {m}"),
            job: None,
        };
        match overlay(files, n, now)? {
            None => out(&format!("mode: already {m}, nothing changed")),
            Some(done) => out(&format!(
                "mode: {m} (was {}), in the worker's overlay until the owner sets the mode",
                done.was
            )),
        }
        return Ok(());
    }
    let held = lock(files)?;
    let before = files.mode_at(now);
    refuse_wider(m, before.mode)?;
    if m == before.mode {
        out(&format!("mode: already {m}, nothing changed"));
        return Ok(());
    }
    let mut stored = mode::plan(m, None, now, before.mode).map_err(CrewError::Usage)?;
    stored.limits = before.limits;
    let change = Change {
        reason: format!("narrow by crew mode narrow {m} (was {})", before.mode),
        done: format!("mode: {m} with no end (was {})", before.mode),
        decision: "narrow",
        raises: false,
        stored,
        job: None,
    };
    apply(files, &held, change, None, &format!("narrow {m}")).map(|done| out(&done))
}

fn refuse_wider(m: Mode, in_force: Mode) -> Result<()> {
    if m.narrows(in_force) {
        return Ok(());
    }
    Err(CrewError::Local(format!(
        "mode {m} does not narrow the mode in force ({in_force}), so narrow refuses it; the owner switches \
         modes with crew mode set {m} (sudo crew mode set {m} in a system install)"
    )))
}

/// `crew mode limit ...` by the worker of a system install: `add` narrows its overlay, `list`
/// prints the limits in force, `remove` and `clear` are the owner's.
pub(super) fn limit_as_worker(files: &Files, action: &LimitAction, now: u64) -> Result<()> {
    match action {
        LimitAction::List => {
            let limits = files.mode_at(now).limits;
            if limits.is_empty() {
                crew::outln!("no limits");
            }
            for l in &limits {
                out(&format!("{l}: {}", l.describe()));
            }
            Ok(())
        }
        LimitAction::Add(specs) => {
            if specs.is_empty() {
                return Err(CrewError::Usage("crew mode limit add needs KIND=VALUE".to_owned()));
            }
            let n = Narrowing {
                mode: None,
                limits: parse_limits(specs)?,
                decision: "limit-add",
                what: format!("limit add {}", specs.join(" ")),
                job: None,
            };
            match overlay(files, n, now)? {
                None => crew::outln!("limits: already in force, nothing changed"),
                Some(done) => out(&format!("limits: {} (the worker's overlay)", done.limits())),
            }
            Ok(())
        }
        LimitAction::Remove(spec) => files.store.require_owner(&format!("limit remove {spec}")),
        LimitAction::Clear => files.store.require_owner("limit clear"),
    }
}

/// A narrowing the worker asks for: a stricter mode, more limits.
pub(super) struct Narrowing<'a> {
    pub(super) mode: Option<Mode>,
    pub(super) limits: Vec<Limit>,
    /// The audit line's `decision`.
    pub(super) decision: &'static str,
    /// What was run, for the audit line.
    pub(super) what: String,
    /// The job and sender a narrowing came from (`limit apply`).
    pub(super) job: Option<(&'a str, &'a str)>,
}

/// What a narrowing changed.
pub(super) struct Narrowed {
    /// The mode in force before.
    pub(super) was: Mode,
    /// The mode it set, when it set one.
    pub(super) to_mode: Option<Mode>,
    before: Vec<String>,
    after: Vec<String>,
}

impl Narrowed {
    /// `A B (were C)`.
    pub(super) fn limits(&self) -> String {
        let show = |v: &[String]| if v.is_empty() { "none".to_owned() } else { v.join(" ") };
        format!("{} (were {})", show(&self.after), show(&self.before))
    }
}

/// Adds `n` to the worker's overlay, audited, under the lock; `None` when all of it is in force
/// already. A mode that does not narrow the one in force is refused, writing nothing.
pub(super) fn overlay(files: &Files, n: Narrowing, now: u64) -> Result<Option<Narrowed>> {
    let _lock = lock(files)?;
    let in_force = files.mode_at(now);
    if let Some(m) = n.mode {
        refuse_wider(m, in_force.mode)?;
    }
    let to_mode = n.mode.filter(|m| *m != in_force.mode);
    let before: Vec<String> = in_force.limits.iter().map(ToString::to_string).collect();
    let after: Vec<String> = mode::merge(in_force.limits, n.limits.clone())
        .iter()
        .map(ToString::to_string)
        .collect();
    if to_mode.is_none() && after.len() == before.len() {
        return Ok(None);
    }
    let mut o = files.store.overlay(now);
    if to_mode.is_some() {
        o.mode = to_mode;
    }
    o.limits = mode::merge(std::mem::take(&mut o.limits), n.limits);
    o.set_at = now;
    let done = Narrowed {
        was: in_force.mode,
        to_mode,
        before,
        after,
    };
    let mode_note = to_mode.map_or_else(String::new, |m| format!(", mode {m} (was {})", done.was));
    let reason = format!(
        "{}: limits {}{mode_note}, in the worker's overlay",
        n.what,
        done.limits()
    );
    let entry = Entry {
        source: "mode",
        decision: n.decision,
        job: n.job.map(|(job, _)| job),
        profile: None,
        from: n.job.map(|(_, from)| from),
        from_role: n.job.map(|_| "main"),
        tool: None,
        mode: Some(to_mode.unwrap_or(done.was).as_str()),
        reason: &reason,
        child: None,
    };
    // A narrowing goes ahead without its audit line, as the user install's does.
    if let Err(e) = files.audit(&entry) {
        eprintln!("crew: {e}");
    }
    files.store.save_overlay(&o).map_err(CrewError::Local)?;
    Ok(Some(done))
}
