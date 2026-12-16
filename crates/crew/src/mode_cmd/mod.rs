//! `crew mode`: the owner's switch for how much this worker does on its own (`crew::policy::mode`,
//! `docs/commands/mode.md`). Only this command writes `mode.json`; the hook denies it to the agent.

use std::time::Duration;

use serde_json::Value;

use crew::client::{Client, CrewError, Job, Result, job_id};
use crew::policy::journal::{self, Entry};
use crew::policy::limits::{Kind, Limit};
use crew::policy::mode::{self, Mode, Stored};
use crew::policy::mode_store::{StoreLock, Writer};

mod narrow;

pub use narrow::narrow;

use crate::pairing;
use crate::policy_cmd::Files;
use crew::layout::Layout;
use crew::platform;

/// Prints one line with every control character escaped, so a stored value or a reason quoting
/// a damaged file can never forge a line or a terminal escape.
fn out(line: &str) {
    crew::outln!("{}", printable(line));
}

fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_debug().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// How long `set open` waits for the owner's answer on the terminal.
const CONFIRM_WAIT: Duration = Duration::from_secs(120);

pub fn show(layout: &Layout) -> Result<()> {
    let now = journal::now();
    // Not through `Files`: a broken install has no files, and still shows its mode (off) and why.
    let reading = layout.mode_reading(now)?;
    let m = reading.effective;
    crew::outln!("mode: {}", m.mode);
    if let Some(r) = &m.recipe {
        out(&format!("recipe: {r}"));
    }
    match m.set_at {
        Some(at) => crew::outln!("since: {}", mode::utc(at)),
        None if m.fallback.is_none() => crew::outln!("since: never set (auto is the default)"),
        None => crew::outln!("since: -"),
    }
    match m.expires_at {
        Some(at) => crew::outln!(
            "expires: {} (in {}), then {}",
            mode::utc(at),
            mode::duration(at.saturating_sub(now)),
            m.then.unwrap_or(Mode::Auto)
        ),
        None => crew::outln!("expires: never"),
    }
    if let Some(why) = &m.fallback {
        out(&format!("reason: {why}"));
    }
    crew::outln!("layers (a call goes through only if every layer lets it):");
    crew::outln!("  mode {}: {}", m.mode, m.mode.summary());
    for l in &m.limits {
        let note = if m.mode == Mode::Off {
            " (kept; off denies more)"
        } else {
            ""
        };
        out(&format!("  limit {l}: {}{note}", l.describe()));
    }
    out(&layout.install_line());
    if let Some(why) = layout.sudo_refused() {
        out(&format!("sudo: full refused ({why}), so actions only"));
    }
    if let Some(warning) = layout.sudoers_overgrant() {
        out(&warning);
    }
    if let Some(overlay) = &reading.overlay {
        out(&overlay.line());
    }
    Ok(())
}

pub fn list(layout: &Layout) -> Result<()> {
    let files = Files::locate(layout)?;
    let current = files.mode();
    for m in Mode::ALL {
        let mark = if m == current.mode && current.recipe.is_none() {
            "*"
        } else {
            " "
        };
        crew::outln!("{mark} {:<10} {}", m.as_str(), m.summary());
    }
    match files.load_optional() {
        Ok(Some(p)) => {
            for (name, r) in &p.recipes {
                let mark = if current.recipe.as_deref() == Some(name.as_str()) {
                    "*"
                } else {
                    " "
                };
                let limits: Vec<String> = r.limits.iter().map(ToString::to_string).collect();
                let limits = if limits.is_empty() {
                    "no limits".to_owned()
                } else {
                    limits.join(" ")
                };
                out(&format!("{mark} {name:<10} recipe: {} with {limits}", r.base));
            }
        }
        Ok(None) => {}
        Err(problems) => out(&format!("  (recipes unknown: {problems}; see crew policy check)")),
    }
    for l in &current.limits {
        out(&format!("limit {l}: {}", l.describe()));
    }
    Ok(())
}

pub fn set(layout: &Layout, name: &str, for_: Option<&str>, limits: &[&str]) -> Result<()> {
    let files = Files::locate(layout)?;
    set_with(
        &files,
        name,
        for_,
        limits,
        journal::now(),
        claude_session(),
        |question| {
            pairing::ask_on_terminal(
                question,
                CONFIRM_WAIT,
                "no terminal to confirm mode open on, so the mode is unchanged; run crew mode from a terminal",
            )
        },
    )
}

/// `crew mode limit ...`.
pub enum LimitAction<'a> {
    Add(&'a [&'a str]),
    Remove(&'a str),
    List,
    Clear,
}

/// `crew mode limit apply JOB`: the limits the main agent put in a job's `limits` field.
pub fn limit_apply(layout: &Layout, job: &str, connect: impl FnOnce() -> Result<Client>) -> Result<()> {
    let id = job_id(job)?;
    let files = Files::locate(layout)?;
    let c = connect()?;
    let me: Value = c.get("/whoami")?;
    let job: Job = c.get(&format!("/jobs/{id}"))?;
    let asker = Asker {
        me: me["agent"].as_str().unwrap_or_default(),
        paused: me["paused"] == true,
    };
    apply_job(&files, &asker, &job, journal::now()).map(|done| out(&done))
}

/// Who reads the job: this agent's name and whether the server holds it paused.
pub(crate) struct Asker<'a> {
    pub(crate) me: &'a str,
    pub(crate) paused: bool,
}

/// Applies the job's limits, all or none, only from the main agent and only to tighten. Only the
/// `limits` field counts: nothing in the body is read. `crew daemon` calls it too, before it hands
/// a job from main to a session. Returns the line that says what changed.
pub(crate) fn apply_job(files: &Files, asker: &Asker, job: &Job, now: u64) -> Result<String> {
    let refuse = |why: String| {
        Err(CrewError::Local(format!(
            "limit apply {}: refused, {why}; nothing changed",
            job.id
        )))
    };
    if job.to != asker.me {
        return refuse(format!("the job is addressed to {}, not to {}", job.to, asker.me));
    }
    if job.from_role.as_deref() != Some("main") {
        return refuse(format!(
            "the sender {} has role {}, and only the main agent may tighten a worker",
            job.from,
            job.from_role.as_deref().unwrap_or("unset (a server before roles)")
        ));
    }
    if !matches!(job.kind.as_str(), "task" | "notice") {
        return refuse(format!("a {} carries no limits", job.kind));
    }
    if !matches!(job.state.as_str(), "sent" | "received" | "accepted") {
        return refuse(format!("the job is already {}", job.state));
    }
    if asker.paused {
        return refuse("this agent is paused on the server".to_owned());
    }
    let Some(items) = job.limits.as_deref().filter(|l| !l.is_empty()) else {
        return refuse("the job has no limits field (limits written in a body are never applied)".to_owned());
    };
    let mut off = false;
    let mut added = Vec::with_capacity(items.len());
    for item in items {
        if let Some(value) = item.strip_prefix("mode=") {
            if value != "off" {
                return refuse(format!("`{item}`: the only mode a job may set is mode=off"));
            }
            off = true;
            continue;
        }
        match item.parse::<Limit>() {
            Ok(l) => added.push(l),
            Err(e) => return refuse(format!("`{item}`: {e}")),
        }
    }
    if files.store.writer() == Writer::Worker {
        let n = narrow::Narrowing {
            mode: off.then_some(Mode::Off),
            limits: added,
            decision: "limit-apply",
            what: format!("limit apply {} from {} (main)", job.id, job.from),
            job: Some((&job.id, &job.from)),
        };
        return Ok(match narrow::overlay(files, n, now)? {
            None => format!("limits: already in force, nothing changed ({})", job.id),
            Some(done) => format!(
                "limits: {}{}, applied from {} by {} (the worker's overlay)",
                done.limits(),
                if done.to_mode.is_some() { ", mode off" } else { "" },
                job.id,
                job.from
            ),
        });
    }
    let held = lock(files)?;
    let mut stored = files
        .store
        .load(now)
        .map_err(|why| CrewError::Local(format!("limit apply {}: refused, {why}; nothing changed", job.id)))?;
    let before: Vec<String> = stored.limits.iter().map(ToString::to_string).collect();
    let was_off = files.mode_at(now).mode == Mode::Off;
    stored.limits = merged(std::mem::take(&mut stored.limits), added);
    let after: Vec<String> = stored.limits.iter().map(ToString::to_string).collect();
    let to_off = off && !was_off;
    if to_off {
        stored.mode = Mode::Off;
        stored.set_at = now;
        stored.expires_at = None;
        stored.then = None;
    }
    if after == before && !to_off {
        return Ok(format!("limits: already in force, nothing changed ({})", job.id));
    }
    let show = |v: &[String]| if v.is_empty() { "none".to_owned() } else { v.join(" ") };
    let off_note = if to_off { ", mode off" } else { "" };
    let change = Change {
        reason: format!(
            "limit apply {} from {} (main): limits {} (were {}){off_note}",
            job.id,
            job.from,
            show(&after),
            show(&before)
        ),
        done: format!(
            "limits: {} (were {}){off_note}, applied from {} by {}",
            show(&after),
            show(&before),
            job.id,
            job.from
        ),
        decision: "limit-apply",
        raises: false,
        stored,
        job: Some((job.id.clone(), job.from.clone())),
    };
    apply(files, &held, change, None, "limit apply")
}

pub fn limit(layout: &Layout, action: &LimitAction) -> Result<()> {
    let files = Files::locate(layout)?;
    limit_with(&files, action, journal::now(), claude_session())
}

/// Why this process runs inside a Claude Code session, if it does: the variables Claude Code sets
/// for its tools, or (Linux) a `claude` process among its ancestors. Best effort: a process the
/// agent detaches with a clean environment passes, which is why SECURITY.md asks for the mode to
/// live where the worker's user cannot write for a real guarantee.
pub(crate) fn claude_session() -> Option<String> {
    for var in ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"] {
        if std::env::var_os(var).is_some_and(|v| !v.is_empty()) {
            return Some(format!("{var} is set"));
        }
    }
    claude_ancestor()
}

/// A `claude` process among this one's ancestors. Only Linux can read the process tree; elsewhere
/// `platform::parent_pid` ends the walk at once.
fn claude_ancestor() -> Option<String> {
    let mut pid = std::process::id();
    for _ in 0..64 {
        let ppid = platform::parent_pid(pid)?;
        if ppid <= 1 {
            return None;
        }
        let args = platform::process_args(ppid);
        if is_claude_code(&args) {
            return Some(format!("process {ppid} ({}) is Claude Code", args.join(" ")));
        }
        pid = ppid;
    }
    None
}

/// Claude Code's own command line: the `claude` executable (also as the native installer's
/// `claude/versions/X.Y.Z`), or node running the package's `cli.js`. A comm name alone, or `claude`
/// as some other program's argument, is not enough, so an unrelated program does not lock the owner
/// out of `crew mode`.
pub(crate) fn is_claude_code(args: &[String]) -> bool {
    let base = |s: &str| s.rsplit(['/', '\\']).next().unwrap_or(s).to_owned();
    let Some(argv0) = args.first().map(|a| base(a)) else {
        return false;
    };
    let versioned = args
        .first()
        .is_some_and(|a| a.replace('\\', "/").contains("/claude/versions/"));
    if argv0 == "claude" || argv0 == "claude.exe" || versioned {
        return true;
    }
    argv0.starts_with("node")
        && args.iter().skip(1).any(|a| {
            let a = a.replace('\\', "/");
            a.contains("@anthropic-ai/claude-code/") && a.ends_with("cli.js")
        })
}

fn parse_limits(specs: &[&str]) -> Result<Vec<Limit>> {
    specs.iter().map(|s| s.parse().map_err(CrewError::Usage)).collect()
}

/// `list` plus `more`, without repeating a limit already there.
fn merged(list: Vec<Limit>, more: Vec<Limit>) -> Vec<Limit> {
    mode::merge(list, more)
}

/// What a change writes, and whether it loosens anything (which the agent may not do).
struct Change {
    stored: Stored,
    raises: bool,
    decision: &'static str,
    reason: String,
    done: String,
    /// The job and sender a change came from (`limit apply`), for the audit line.
    job: Option<(String, String)>,
}

/// Audits and writes a change. One that loosens is refused inside Claude Code and when it cannot
/// be audited; one that only tightens goes ahead in both cases, since it only narrows the worker.
fn apply(files: &Files, lock: &StoreLock, change: Change, under_claude: Option<String>, what: &str) -> Result<String> {
    if change.raises
        && let Some(why) = under_claude
    {
        return Err(CrewError::Local(format!(
            "crew mode {what} runs inside a Claude Code session ({why}); the owner loosens the mode or removes \
             limits from a terminal outside Claude Code (from inside only `crew mode off` and changes that only \
             add limits work)"
        )));
    }
    let entry = Entry {
        source: "mode",
        decision: change.decision,
        job: change.job.as_ref().map(|(job, _)| job.as_str()),
        profile: None,
        from: change.job.as_ref().map(|(_, from)| from.as_str()),
        from_role: change.job.as_ref().map(|_| "main"),
        tool: None,
        mode: Some(change.stored.mode.as_str()),
        reason: &change.reason,
        child: None,
    };
    if let Err(e) = files.audit(&entry) {
        if change.raises {
            return Err(CrewError::Local(format!("the mode is unchanged: {e}")));
        }
        eprintln!("crew: {e}");
    }
    #[cfg(test)]
    tests::widen_race();
    files.store.save(&change.stored, lock).map_err(CrewError::Local)?;
    Ok(change.done)
}

/// `set`, with the Claude Code check and the owner's confirmation of `open` passed in so tests
/// can answer them. NAME is a mode, or a `[modes.NAME]` recipe of `policy.toml` whose limits replace
/// the ones in force; a plain mode keeps them. `--limit` adds to either.
fn set_with(
    files: &Files,
    name: &str,
    for_: Option<&str>,
    limit_specs: &[&str],
    now: u64,
    under_claude: Option<String>,
    confirm: impl FnOnce(&str) -> Result<bool>,
) -> Result<()> {
    files.store.require_owner(&format!("set {name}"))?;
    let extra = parse_limits(limit_specs)?;
    let secs = for_.map(mode::parse_duration).transpose().map_err(CrewError::Usage)?;
    let refuse_inside = |p: &Planned| -> Result<()> {
        match &under_claude {
            Some(why) if p.change.raises => Err(CrewError::Local(format!(
                "crew mode set {name} runs inside a Claude Code session ({why}); the owner switches modes from a \
                 terminal outside Claude Code (from inside only `crew mode off` and changes that only add limits work)"
            ))),
            _ => Ok(()),
        }
    };
    // A first look without the lock, so other writers do not wait while the owner is asked.
    let first = plan_set(files, name, secs, &extra, now)?;
    refuse_inside(&first)?;
    if first.new == Mode::Open {
        let question = format!(
            "Mode open {}: Crewwire will allow every tool call of this worker's Claude Code sessions, \
             the protected set included (still audited), except what the owner's limits deny. Switch to open? \
             [y/N] ",
            first.span
        );
        if !confirm(&question)? {
            return Err(CrewError::Local(format!(
                "mode open was not confirmed; the mode stays {}",
                first.before
            )));
        }
    }
    let held = lock(files)?;
    // Decided again under the lock, from what is stored now.
    let planned = plan_set(files, name, secs, &extra, now)?;
    refuse_inside(&planned)?;
    apply(files, &held, planned.change, None, &format!("set {name}")).map(|done| out(&done))
}

/// What `set` would write, read from the mode stored now.
struct Planned {
    new: Mode,
    before: Mode,
    span: String,
    change: Change,
}

fn plan_set(files: &Files, name: &str, secs: Option<u64>, extra: &[Limit], now: u64) -> Result<Planned> {
    let before = files.mode();
    let (new, recipe, limits) = match name.parse::<Mode>() {
        Ok(m) => (m, None, merged(before.limits.clone(), extra.to_vec())),
        Err(e) => {
            let unknown = || CrewError::Usage(format!("{e}, and no [modes.{name}] recipe in the policy"));
            if crew::policy::recipe_name(name).is_err() {
                return Err(unknown());
            }
            let policy = files.load_optional().map_err(|problems| {
                CrewError::Local(format!(
                    "recipe {name}: {} has problems ({problems}); see crew policy check",
                    files.policy.display()
                ))
            })?;
            let r = policy.as_ref().and_then(|p| p.recipes.get(name)).ok_or_else(unknown)?;
            (r.base, Some(name.to_owned()), merged(r.limits.clone(), extra.to_vec()))
        }
    };
    let mut stored = mode::plan(new, secs, now, before.mode).map_err(CrewError::Usage)?;
    stored.limits = limits;
    stored.recipe.clone_from(&recipe);
    // Only `off`, or the mode in force with no new end, keeps the mode as tight; and every limit
    // in force must still be there.
    let same_mode = new != Mode::Open && new == before.mode && before.expires_at.is_none() && secs.is_none();
    let keeps_limits = before.limits.iter().all(|l| stored.limits.iter().any(|n| n.same(l)));
    let raises = !((new == Mode::Off || same_mode) && keeps_limits);
    let then = stored.then.unwrap_or(Mode::Auto);
    let span = secs.map_or_else(
        || "with no end".to_owned(),
        |s| format!("for {}, then {then}", mode::duration(s)),
    );
    let shown = recipe.map_or_else(|| new.to_string(), |r| format!("{r} ({new})"));
    let limits = if stored.limits.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = stored.limits.iter().map(ToString::to_string).collect();
        format!(", limits {}", list.join(" "))
    };
    Ok(Planned {
        new,
        before: before.mode,
        change: Change {
            reason: format!("set by crew mode {span} (was {}){limits}", before.mode),
            done: format!("mode: {shown} {span} (was {}){limits}", before.mode),
            decision: "set",
            raises,
            stored,
            job: None,
        },
        span,
    })
}

/// The mode's locks (`ModeStore::lock`), held by every writer from its read to its write.
fn lock(files: &Files) -> Result<StoreLock> {
    files.store.lock(files.dirs)
}

/// `limit add|remove|list|clear` on the stored mode: adding only tightens, so the agent may do it;
/// removing loosens, so only the owner does, outside Claude Code.
fn limit_with(files: &Files, action: &LimitAction, now: u64, under_claude: Option<String>) -> Result<()> {
    if files.store.writer() == Writer::Worker {
        return narrow::limit_as_worker(files, action, now);
    }
    let held = match action {
        LimitAction::List => None,
        _ => Some(lock(files)?),
    };
    let mut stored = files.store.load(now).map_err(|why| {
        CrewError::Local(format!(
            "{why}; the mode is off until the owner sets it (crew mode set NAME)"
        ))
    })?;
    let before: Vec<String> = stored.limits.iter().map(ToString::to_string).collect();
    let (decision, raises, what) = match action {
        LimitAction::List => {
            if stored.limits.is_empty() {
                crew::outln!("no limits");
            }
            for l in &stored.limits {
                out(&format!("{l}: {}", l.describe()));
            }
            return Ok(());
        }
        LimitAction::Add(specs) => {
            if specs.is_empty() {
                return Err(CrewError::Usage("crew mode limit add needs KIND=VALUE".to_owned()));
            }
            stored.limits = merged(std::mem::take(&mut stored.limits), parse_limits(specs)?);
            if stored.limits.len() == before.len() {
                crew::outln!("limits: already in force, nothing changed");
                return Ok(());
            }
            ("limit-add", false, format!("limit add {}", specs.join(" ")))
        }
        LimitAction::Remove(spec) => {
            let count = stored.limits.len();
            if spec.contains('=') {
                let gone: Limit = spec.parse().map_err(CrewError::Usage)?;
                stored.limits.retain(|l| !l.same(&gone));
            } else {
                let kind: Kind = spec.parse().map_err(CrewError::Usage)?;
                stored.limits.retain(|l| l.kind != kind);
            }
            if stored.limits.len() == count {
                return Err(CrewError::Usage(format!(
                    "no limit {spec} is in force (crew mode limit list)"
                )));
            }
            ("limit-remove", true, format!("limit remove {spec}"))
        }
        LimitAction::Clear => {
            if stored.limits.is_empty() {
                crew::outln!("no limits");
                return Ok(());
            }
            stored.limits.clear();
            ("limit-clear", true, "limit clear".to_owned())
        }
    };
    let after: Vec<String> = stored.limits.iter().map(ToString::to_string).collect();
    let show = |v: &[String]| if v.is_empty() { "none".to_owned() } else { v.join(" ") };
    let change = Change {
        reason: format!("{what}: limits {} (were {})", show(&after), show(&before)),
        done: format!("limits: {} (were {})", show(&after), show(&before)),
        decision,
        raises,
        stored,
        job: None,
    };
    let Some(held) = &held else {
        return Err(CrewError::Local(
            "internal: a limit change without the mode's lock".to_owned(),
        ));
    };
    apply(files, held, change, under_claude, &what).map(|done| out(&done))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    static WIDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Test seam: while the stress test runs, every writer sleeps between its decision and its
    /// write, so an unlocked read-modify-write would lose the owner's `off` almost every time.
    pub(super) fn widen_race() {
        if WIDEN.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
    }

    #[test]
    fn the_owners_off_is_never_lost_to_concurrent_writers() {
        WIDEN.store(true, std::sync::atomic::Ordering::Relaxed);
        for round in 0..25 {
            let d = Dir::new(&format!("race-{round}"));
            let files = d.files();
            let workers: Vec<_> = (0..4)
                .map(|t| {
                    let files = d.files();
                    std::thread::spawn(move || {
                        let spec = format!("run-deny=p{t}");
                        limit_with(&files, &LimitAction::Add(&[spec.as_str()]), journal::now(), None)
                            .expect("limit add");
                    })
                })
                .collect();
            set_with(&files, "off", None, &[], journal::now(), None, |_| panic!("asked")).expect("off");
            for w in workers {
                w.join().expect("worker");
            }
            let m = files.mode();
            assert_eq!(m.mode, Mode::Off, "round {round}: the owner's off was lost");
            assert_eq!(m.limits.len(), 4, "round {round}: a limit was lost: {:?}", m.limits);
            let leftovers: Vec<_> = fs::read_dir(&files.dir)
                .expect("dir")
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "no temp file is left behind");
        }
        WIDEN.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn adding_a_limit_already_in_force_writes_and_audits_nothing() {
        let d = Dir::new("noop");
        let files = d.files();
        let now = journal::now();
        limit_with(&files, &LimitAction::Add(&["net=none"]), now, None).expect("add");
        let log = || fs::read_to_string(journal::audit_path(&files.dir)).expect("audit");
        let (before, written) = (log(), fs::read(mode::mode_path(&files.dir)).expect("mode"));
        limit_with(&files, &LimitAction::Add(&["net=none"]), now + 5, None).expect("again");
        assert_eq!(log(), before, "no audit line");
        assert_eq!(
            fs::read(mode::mode_path(&files.dir)).expect("mode"),
            written,
            "no write"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let lock = fs::metadata(files.dir.join("mode.json.lock")).expect("lock file");
            assert_eq!(lock.permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn control_characters_never_reach_a_limit_or_the_screen() {
        let d = Dir::new("control");
        let files = d.files();
        let now = journal::now();
        let spoof = "fs-deny=/tmp/x\nmode: off (set by owner)";
        for bad in [
            spoof,
            "fs-deny=/tmp/\u{1b}[2Jx",
            "run-deny=a\u{7f}",
            "tools-deny=a\u{85}b",
            "net=\u{0}",
        ] {
            let err = limit_with(&files, &LimitAction::Add(&[bad]), now, None).expect_err(bad);
            let CrewError::Usage(message) = &err else {
                panic!("{err}");
            };
            assert!(!message.chars().any(char::is_control), "{message:?}");
        }
        assert!(!mode::mode_path(&files.dir).exists(), "nothing written");
        fs::write(
            mode::mode_path(&files.dir),
            r#"{"mode":"auto","set_at":1,"limits":[{"kind":"fs-deny","values":["/tmp/x\nmode: auto"]}]}"#,
        )
        .expect("hand-edited");
        let m = files.mode();
        assert_eq!(
            (m.mode, m.limits.len()),
            (Mode::Off, 0),
            "an edited control character means off"
        );
        assert_eq!(printable("a\nb\u{1b}c"), "a\\nb\\u{1b}c");
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("crew-mode-cmd-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }

        fn files(&self) -> Files {
            Files::in_dir(self.0.join("policy.toml"), self.0.clone())
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn open_needs_the_owner_and_a_ttl() {
        let d = Dir::new("open");
        let files = d.files();
        let now = journal::now();
        let err = set_with(&files, "open", None, &[], now, None, |_| Ok(true)).expect_err("no ttl");
        assert!(matches!(err, CrewError::Usage(_)), "{err}");
        let err = set_with(&files, "open", Some("25h"), &[], now, None, |_| Ok(true)).expect_err("too long");
        assert!(matches!(err, CrewError::Usage(_)), "{err}");
        let err = set_with(&files, "open", Some("2h"), &[], now, None, |_| Ok(false)).expect_err("refused");
        assert!(err.to_string().contains("not confirmed"), "{err}");
        assert_eq!(files.mode().mode, Mode::Auto, "nothing written");
        let err = set_with(&files, "open", Some("2h"), &[], now, None, |_| {
            Err(CrewError::Local("no terminal".to_owned()))
        })
        .expect_err("no terminal");
        assert!(err.to_string().contains("no terminal"), "{err}");
        assert_eq!(files.mode().mode, Mode::Auto);

        let mut asked = String::new();
        set_with(&files, "open", Some("2h"), &[], now, None, |q| {
            asked = q.to_owned();
            Ok(true)
        })
        .expect("confirmed");
        assert!(asked.contains("for 2h, then auto"), "{asked}");
        let m = files.mode();
        assert_eq!((m.mode, m.expires_at), (Mode::Open, Some(now + 7200)));
        let log = fs::read_to_string(journal::audit_path(&files.dir)).expect("audit");
        assert!(
            log.contains(r#""source":"mode""#) && log.contains(r#""mode":"open""#),
            "{log}"
        );
    }

    #[test]
    fn claude_code_is_known_by_its_command_line() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(is_claude_code(&args(&["claude", "--resume"])));
        assert!(is_claude_code(&args(&["/home/me/.local/bin/claude"])));
        assert!(is_claude_code(&args(&[
            "/home/me/.local/share/claude/versions/2.1.266"
        ])));
        assert!(is_claude_code(&args(&[
            "node",
            "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            "-p"
        ])));
        assert!(is_claude_code(&args(&[
            "/usr/bin/node-22",
            r"C:\npm\node_modules\@anthropic-ai\claude-code\cli.js"
        ])));
        for other in [
            &["claude-monitor"][..],
            &["python3", "claude"],
            &["vim", "/tmp/claude"],
            &["node", "/srv/app/claude/cli.js"],
            &["node", "/x/@anthropic-ai/claude-code/other.js"],
            &[],
        ] {
            assert!(!is_claude_code(&args(other)), "{other:?}");
        }
    }

    #[test]
    fn inside_claude_code_only_tightening_changes_may_be_made() {
        let d = Dir::new("claude");
        let files = d.files();
        let inside = || Some("CLAUDECODE is set".to_owned());
        for name in ["profile", "supervised"] {
            let err = set_with(&files, name, None, &[], journal::now(), inside(), |_| Ok(true)).expect_err(name);
            assert!(err.to_string().contains("Claude Code session"), "{err}");
        }
        let err = set_with(&files, "open", Some("1h"), &[], journal::now(), inside(), |_| Ok(true)).expect_err("open");
        assert!(err.to_string().contains("Claude Code session"), "{err}");
        let err = set_with(&files, "auto", Some("1h"), &[], journal::now(), inside(), |_| Ok(true)).expect_err("end");
        assert!(err.to_string().contains("Claude Code session"), "{err}");
        assert!(!mode::mode_path(&files.dir).exists(), "nothing written");
        // The mode in force, with a limit more, only tightens.
        set_with(&files, "auto", None, &["net=none"], journal::now(), inside(), |_| {
            panic!("asked")
        })
        .expect("same mode with a limit");
        assert_eq!(files.mode().limits.len(), 1);
        set_with(&files, "off", None, &[], journal::now(), inside(), |_| panic!("asked")).expect("off narrows");
        assert_eq!(files.mode().mode, Mode::Off);
        assert_eq!(files.mode().limits.len(), 1, "off keeps the limits");
        let err = set_with(&files, "auto", None, &[], journal::now(), inside(), |_| Ok(true)).expect_err("back");
        assert!(err.to_string().contains("Claude Code session"), "{err}");
    }

    fn limits(files: &Files) -> Vec<String> {
        files.mode().limits.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn limits_survive_mode_changes_until_the_owner_removes_them() {
        let d = Dir::new("limits");
        let files = d.files();
        let now = journal::now();
        let inside = || Some("CLAUDECODE is set".to_owned());
        set_with(&files, "auto", None, &[], now, None, |_| panic!("asked")).expect("auto");
        limit_with(
            &files,
            &LimitAction::Add(&["fs-write=/srv/a,/tmp", "net=none"]),
            now,
            inside(),
        )
        .expect("add");
        limit_with(&files, &LimitAction::Add(&["net=none"]), now, inside()).expect("again");
        assert_eq!(limits(&files), ["fs-write=/srv/a,/tmp", "net=none"], "no duplicate");
        set_with(&files, "open", Some("1h"), &[], now, None, |_| Ok(true)).expect("open");
        let m = files.mode();
        assert_eq!(m.mode, Mode::Open);
        assert_eq!(limits(&files), ["fs-write=/srv/a,/tmp", "net=none"], "open keeps them");
        let after = mode::read(&mode::mode_path(&files.dir), now + 7200);
        assert_eq!((after.mode, after.limits.len()), (Mode::Auto, 2), "expiry keeps them");
        set_with(&files, "supervised", None, &["run-deny=sudo"], now, None, |_| {
            panic!("asked")
        })
        .expect("more");
        assert_eq!(limits(&files).len(), 3);

        for action in [LimitAction::Remove("net"), LimitAction::Clear] {
            let err = limit_with(&files, &action, now, inside()).expect_err("inside");
            assert!(err.to_string().contains("Claude Code session"), "{err}");
        }
        assert_eq!(limits(&files).len(), 3);
        let err = limit_with(&files, &LimitAction::Remove("fs-read"), now, None).expect_err("absent");
        assert!(matches!(err, CrewError::Usage(_)), "{err}");
        limit_with(&files, &LimitAction::Remove("fs-write=/tmp,/srv/a"), now, None).expect("by value");
        assert_eq!(limits(&files), ["net=none", "run-deny=sudo"]);
        limit_with(&files, &LimitAction::Remove("net"), now, None).expect("by kind");
        limit_with(&files, &LimitAction::Clear, now, None).expect("clear");
        assert!(limits(&files).is_empty());
        assert_eq!(files.mode().mode, Mode::Supervised, "the mode is untouched");
        assert!(matches!(
            limit_with(&files, &LimitAction::Add(&["fs-write=rel"]), now, None),
            Err(CrewError::Usage(_))
        ));
        let log = fs::read_to_string(journal::audit_path(&files.dir)).expect("audit");
        for decision in ["limit-add", "limit-remove", "limit-clear"] {
            assert!(
                log.contains(&format!(r#""decision":"{decision}""#)),
                "{decision}: {log}"
            );
        }
    }

    #[test]
    fn a_limit_on_a_damaged_mode_file_is_refused() {
        let d = Dir::new("damaged");
        let files = d.files();
        fs::write(mode::mode_path(&files.dir), "{").expect("damage");
        let err = limit_with(&files, &LimitAction::Add(&["net=none"]), journal::now(), None).expect_err("damaged");
        assert!(err.to_string().contains("damaged"), "{err}");
        assert_eq!(files.mode().mode, Mode::Off);
    }

    #[test]
    fn a_recipe_sets_its_base_and_replaces_the_limits() {
        let d = Dir::new("recipe");
        let files = d.files();
        let work = d.0.join("work");
        fs::create_dir_all(&work).expect("work");
        let policy = format!(
            "version = 1\n[worker]\nworkdir = '{}'\n\n[modes.review]\nbase = \"supervised\"\n\
             limits = {{ fs-write = [], net = \"none\" }}\n",
            work.display()
        );
        fs::write(&files.policy, policy).expect("policy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&files.policy, fs::Permissions::from_mode(0o600)).expect("chmod");
        }
        let now = journal::now();
        limit_with(&files, &LimitAction::Add(&["run-deny=sudo"]), now, None).expect("add");
        set_with(&files, "review", None, &["tools-deny=WebSearch"], now, None, |_| {
            panic!("asked")
        })
        .expect("set");
        let m = files.mode();
        assert_eq!((m.mode, m.recipe.as_deref()), (Mode::Supervised, Some("review")));
        assert_eq!(limits(&files), ["fs-write=", "net=none", "tools-deny=WebSearch"]);
        // Replacing drops run-deny, so it loosens: not from inside Claude Code.
        limit_with(&files, &LimitAction::Add(&["run-deny=sudo"]), now, None).expect("add");
        let err = set_with(&files, "review", None, &[], now, Some("x".to_owned()), |_| Ok(true)).expect_err("drop");
        assert!(err.to_string().contains("Claude Code session"), "{err}");
        let err = set_with(&files, "nope", None, &[], now, None, |_| Ok(true)).expect_err("unknown");
        assert!(matches!(err, CrewError::Usage(_)), "{err}");
    }

    /// A system install on a fabricated `/` owned by this test's uid, which stands for root; the
    /// worker is another uid, so the same files are seen by root's and by the worker's writer.
    #[cfg(unix)]
    #[test]
    fn in_a_system_install_only_root_sets_and_the_worker_only_narrows() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        use crew::layout::{Dirs, SystemRoot, Trust};
        use crew::policy::mode_store::ModeStore;

        if !cfg!(debug_assertions) {
            return; // SystemRoot::from_env honours a test root only in a debug build.
        }
        let d = Dir::new("system");
        let top = fs::canonicalize(&d.0).expect("canonical");
        let (etc, state) = (top.join("etc/crew"), top.join("var/lib/crew"));
        fs::create_dir_all(&etc).expect("etc");
        fs::create_dir_all(&state).expect("state");
        for dir in [&top, &top.join("etc"), &etc] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let me = fs::metadata(&top).expect("top").uid();
        let root = SystemRoot::from_env(&|name| match name {
            "CREW_TEST_ROOT" => Some(top.clone().into()),
            "CREW_TEST_ROOT_UID" => Some(me.to_string().into()),
            _ => None,
        });
        let files = |euid: u32| Files {
            policy: etc.join("policy.toml"),
            dir: state.clone(),
            store: ModeStore::system(
                etc.join("mode.json"),
                state.join("limits.json"),
                root.clone(),
                me,
                Some(euid),
            ),
            trust: Trust::Root(root.clone()),
            dirs: Dirs::Installed,
            sources: crew::layout::Layout::user_in(&state)
                .protected_sources()
                .expect("sources"),
        };
        let (owner, worker) = (files(me), files(me + 1));
        let now = journal::now();
        let inside = || Some("CLAUDECODE is set".to_owned());
        assert_eq!(worker.mode().mode, Mode::Off, "no mode.json yet");

        set_with(&owner, "auto", None, &[], now, None, |_| panic!("asked")).expect("root sets");
        assert_eq!(fs::metadata(etc.join("mode.json")).expect("mode").mode() & 0o777, 0o644);
        assert_eq!(worker.mode().mode, Mode::Auto);
        let err = set_with(&worker, "off", None, &[], now, None, |_| panic!("asked")).expect_err("worker");
        assert!(
            err.to_string().contains("run it with sudo from your own terminal"),
            "{err}"
        );
        let written = fs::read(etc.join("mode.json")).expect("mode");

        let err = narrow::narrow_with(&worker, "supervised", now).expect_err("not narrower than auto");
        assert!(err.to_string().contains("does not narrow"), "{err}");
        assert!(matches!(
            narrow::narrow_with(&worker, "open", now),
            Err(CrewError::Usage(_))
        ));
        limit_with(&worker, &LimitAction::Add(&["net=none"]), now, inside()).expect("add");
        for action in [LimitAction::Remove("net"), LimitAction::Clear] {
            let err = limit_with(&worker, &action, now, None).expect_err("the owner's");
            assert!(err.to_string().contains("sudo crew mode limit"), "{err}");
        }
        narrow::narrow_with(&worker, "off", now).expect("off narrows");
        narrow::narrow_with(&worker, "off", now).expect("already");
        assert_eq!(
            fs::read(etc.join("mode.json")).expect("mode"),
            written,
            "the owner's file is untouched"
        );
        assert_eq!(
            fs::metadata(state.join("limits.json")).expect("overlay").mode() & 0o777,
            0o600
        );
        let m = worker.mode();
        assert_eq!((m.mode, m.limits.len()), (Mode::Off, 1));
        assert_eq!(owner.mode().mode, Mode::Off, "root sees the narrowing too");
        let log = fs::read_to_string(journal::audit_path(&state)).expect("audit");
        for decision in ["set", "limit-add", "narrow"] {
            assert!(
                log.contains(&format!(r#""decision":"{decision}""#)),
                "{decision}: {log}"
            );
        }

        // The main agent's limits go to the overlay too.
        let job: Job = serde_json::from_value(serde_json::json!({
            "id": "j9", "from": "linux", "to": "windows", "kind": "task", "title": "t", "state": "sent",
            "seq": 9, "from_role": "main", "limits": ["run-deny=curl"],
        }))
        .expect("job");
        let done = apply_job(
            &worker,
            &Asker {
                me: "windows",
                paused: false,
            },
            &job,
            now,
        )
        .expect("apply");
        assert!(done.contains("the worker's overlay"), "{done}");
        assert_eq!(worker.mode().limits.len(), 2);

        // Root's next change folds the overlay into mode.json and removes it.
        set_with(&owner, "auto", None, &[], now, None, |_| panic!("asked")).expect("root sets again");
        assert!(!state.join("limits.json").exists());
        let m = worker.mode();
        assert_eq!(
            (m.mode, limits(&worker)),
            (Mode::Auto, vec!["net=none".to_owned(), "run-deny=curl".to_owned()])
        );
    }

    #[test]
    fn narrow_in_the_user_install_only_tightens() {
        let d = Dir::new("narrow");
        let files = d.files();
        let now = journal::now();
        set_with(&files, "supervised", None, &["net=none"], now, None, |_| {
            panic!("asked")
        })
        .expect("set");
        let err = narrow::narrow_with(&files, "auto", now).expect_err("wider");
        assert!(err.to_string().contains("does not narrow"), "{err}");
        narrow::narrow_with(&files, "profile", now).expect("narrower");
        let m = files.mode();
        assert_eq!((m.mode, m.limits.len()), (Mode::Profile, 1), "limits kept");
        narrow::narrow_with(&files, "profile", now).expect("already");
        assert!(matches!(
            narrow::narrow_with(&files, "sideways", now),
            Err(CrewError::Usage(_))
        ));
        let log = fs::read_to_string(journal::audit_path(&files.dir)).expect("audit");
        assert_eq!(log.matches(r#""decision":"narrow""#).count(), 1, "{log}");
    }

    #[test]
    fn other_modes_need_no_confirmation() {
        let d = Dir::new("plain");
        let files = d.files();
        for (name, mode) in [("off", Mode::Off), ("profile", Mode::Profile), ("auto", Mode::Auto)] {
            set_with(&files, name, None, &[], journal::now(), None, |_| {
                panic!("asked for {name}")
            })
            .expect(name);
            assert_eq!(files.mode().mode, mode);
        }
        set_with(&files, "supervised", Some("30m"), &[], journal::now(), None, |_| {
            panic!("asked")
        })
        .expect("supervised");
        assert_eq!(files.mode().mode, Mode::Supervised);
        assert!(matches!(
            set_with(&files, "sideways", None, &[], 0, None, |_| Ok(true)),
            Err(CrewError::Usage(_))
        ));
        let lines = fs::read_to_string(journal::audit_path(&files.dir)).expect("audit");
        assert_eq!(lines.lines().count(), 4, "every set is audited");
    }
}
