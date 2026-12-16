//! `crew policy`: the command-line side of the worker's local policy. The rules live in
//! `crew::policy`; this module reads files, asks the server and prints.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::Value;

use crew::client::{Client, CrewError, Job, Listing, Result, job_id, local};
use crew::layout::{Dirs, Layout, Trust};
use crew::policy::decide::{self, Deny, Grant, JobFacts, Limits};
use crew::policy::hook::{self, Context, Layers, Restriction, Verdict};
use crew::policy::journal::{self, Active, Entry};
use crew::policy::mode::{Effective, Mode};
use crew::policy::mode_store::ModeStore;
use crew::policy::protected::{FLAVOR, Protected, Sources};
use crew::policy::{self, Policy, Problems};

/// The denial `crew policy decide` exits with: 1, after the `deny` line on stdout.
fn denied() -> CrewError {
    CrewError::Local("denied by the local policy".to_owned())
}

/// The owner's and the worker's files of a `Layout`, resolved: what `crew policy`, `crew mode`,
/// `crew root` and the daemon's hand-off read and write. Plain fields, so tests point it anywhere.
pub(crate) struct Files {
    pub(crate) policy: PathBuf,
    /// The state directory: audit log and active profile.
    pub(crate) dir: PathBuf,
    /// The worker's mode: `mode.json` in the user install's config directory, or the system
    /// install's root `mode.json` with the worker's overlay.
    pub(crate) store: ModeStore,
    /// The rule `policy` must pass.
    pub(crate) trust: Trust,
    pub(crate) dirs: Dirs,
    /// The protected set of `auto` without the policy's additions (`Layout::protected_sources`).
    pub(crate) sources: Sources,
}

impl Files {
    /// # Errors
    ///
    /// No config directory, a broken install, or a system install whose state directory is
    /// missing (everything here writes the audit log, and only the installer may create it).
    pub(crate) fn locate(layout: &Layout) -> Result<Self> {
        let dir = layout.state_dir()?.to_path_buf();
        layout.dirs().check(&dir)?;
        Ok(Self {
            policy: layout.policy_file()?,
            dir,
            store: layout.mode_store()?,
            trust: layout.owner_writes().clone(),
            dirs: layout.dirs(),
            sources: layout.protected_sources()?,
        })
    }

    /// The user install's files with everything in `dir`.
    #[cfg(test)]
    pub(crate) fn in_dir(policy: PathBuf, dir: PathBuf) -> Self {
        let mut sources = Layout::user_in(&dir)
            .protected_sources()
            .expect("a user layout has a directory");
        sources.policy_file.clone_from(&policy);
        Self {
            sources,
            store: ModeStore::user_in(&dir),
            policy,
            dir,
            trust: Trust::OwnerPrivate,
            dirs: Dirs::OnDemand,
        }
    }

    fn load(&self) -> std::result::Result<Policy, Problems> {
        policy::load(&self.policy, &self.dir, &self.trust)
    }

    /// The policy when its file exists; since modes, none is needed outside `profile` and `supervised`.
    pub(crate) fn load_optional(&self) -> std::result::Result<Option<Policy>, Problems> {
        policy::load_optional(&self.policy, &self.dir, &self.trust)
    }

    /// Root in a system install writes the log in the worker's directory, so never through a link
    /// and leaving it the worker's (`journal::audit_for`).
    pub(crate) fn audit(&self, entry: &Entry) -> std::result::Result<(), String> {
        let path = journal::audit_path(&self.dir);
        match self.store.audit_owner() {
            Some(worker) => journal::audit_for(&path, entry, worker),
            None => journal::audit(&path, entry),
        }
    }

    pub(crate) fn mode(&self) -> Effective {
        self.mode_at(journal::now())
    }

    pub(crate) fn mode_at(&self, now: u64) -> Effective {
        self.store.read(now)
    }

    /// The protected set of `auto`, with the owner's `[protected]` additions when the policy has any.
    fn protected(&self, policy: Option<&Policy>) -> Protected {
        let mut sources = self.sources.clone();
        sources.extra = policy.map(|p| p.protected.clone()).unwrap_or_default();
        Protected::new(&sources)
    }
}

/// Prints every problem and fails, for the commands that need a valid policy to say anything.
fn require(files: &Files) -> Result<Policy> {
    files.load().map_err(|problems| {
        for p in &problems.0 {
            crew::outln!("problem: {p}");
        }
        CrewError::Local(format!(
            "{} has {} problem(s); nothing is allowed until it validates",
            files.policy.display(),
            problems.0.len()
        ))
    })
}

pub fn init(layout: &Layout, workdir: Option<&str>) -> Result<()> {
    let files = Files::locate(layout)?;
    let workdir = match workdir {
        Some(w) => PathBuf::from(w),
        None => default_workdir()?,
    };
    if !workdir.is_absolute() {
        return Err(CrewError::Usage("--workdir must be an absolute path".to_owned()));
    }
    let shown = workdir.display().to_string();
    // The template holds the workdir as a TOML literal string, which cannot contain a quote.
    if shown.contains('\'') {
        return Err(CrewError::Usage("--workdir may not contain `'`".to_owned()));
    }
    let text = policy::TEMPLATE.replace(policy::TEMPLATE_WORKDIR, &format!("workdir = '{shown}'"));
    if let Some(dir) = files.policy.parent() {
        files.dirs.check(dir)?;
        fs::create_dir_all(dir).map_err(|e| local(&format!("create {}", dir.display()), e))?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    crew::platform::private_mode(&mut opts);
    let mut file = match opts.open(&files.policy) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(CrewError::Local(format!(
                "{} exists; crew never overwrites a policy: edit it, or move it away first",
                files.policy.display()
            )));
        }
        Err(e) => return Err(local(&format!("create {}", files.policy.display()), e)),
    };
    file.write_all(text.as_bytes())
        .map_err(|e| local(&format!("write {}", files.policy.display()), e))?;
    if layout.runs_as_root() {
        // Root makes nothing in the worker's places: a folder root made there would be root's,
        // and a link the worker planted on the way would be followed.
        if !workdir.is_dir() {
            crew::outln!("note: create the worker folder as the worker: sudo -u crew-worker mkdir -p {shown}");
        }
    } else {
        fs::create_dir_all(&workdir).map_err(|e| local(&format!("create {shown}"), e))?;
    }
    crew::outln!(
        "wrote {} (workdir {shown}); only the workdir profile is enabled. Read it, then run crew policy check",
        files.policy.display()
    );
    Ok(())
}

fn default_workdir() -> Result<PathBuf> {
    let home = crew::platform::HOME_VAR;
    std::env::var_os(home)
        .map(|h| PathBuf::from(h).join("crew-work"))
        .ok_or_else(|| CrewError::Usage(format!("{home} is not set; pass --workdir DIR")))
}

pub fn check(layout: &Layout) -> Result<()> {
    let files = Files::locate(layout)?;
    let p = require(&files).inspect_err(|_| {
        if let Some(hint) = renamed_hint(&files.policy, layout) {
            crew::outln!("hint: {hint}");
        }
    })?;
    let enabled = p.profiles.values().filter(|p| p.enabled).count();
    let root_enabled = p.root_actions.values().filter(|a| a.enabled).count();
    crew::outln!(
        "ok: {} is valid, {} profile(s), {enabled} enabled, {} mode recipe(s), {} root action(s), {root_enabled} enabled",
        files.policy.display(),
        p.profiles.len(),
        p.recipes.len(),
        p.root_actions.len()
    );
    Ok(())
}

/// When a policy that does not validate holds paths from before the rename (a workdir under
/// `/var/lib/rack` that is no directory since the move): the command that rewrites them.
fn renamed_hint(policy: &Path, layout: &Layout) -> Option<String> {
    let text = fs::read_to_string(policy).ok()?;
    let system = layout.install() == crew::layout::Install::System;
    let renames = if system {
        crew::renamed::system(None)
    } else {
        crew::renamed::user(
            policy
                .parent()
                .map(|d| d.with_file_name(crew::legacy::CONFIG_DIR))
                .as_deref(),
        )
    };
    let n = crew::renamed::toml(&text, &renames).count;
    let fix = if system {
        "sudo crew install --system"
    } else {
        "crew install --user"
    };
    (n > 0).then(|| {
        format!(
            "{} holds {n} path(s) from before the rename to crew (under /etc/rack, /var/lib/rack or the old config \
             directory rack): run {fix}, which rewrites them in place and keeps the file as it was in {}{}, or \
             change rack to crew in those paths yourself",
            policy.display(),
            policy.display(),
            crew::renamed::BACKUP_SUFFIX
        )
    })
}

pub fn show(layout: &Layout) -> Result<()> {
    let files = Files::locate(layout)?;
    let p = require(&files)?;
    crew::outln!("policy: {}", files.policy.display());
    let m = files.mode();
    crew::outln!(
        "mode: {}{} (crew mode show)",
        m.mode,
        if m.mode.uses_profiles() {
            ""
        } else {
            ": the profiles below apply only in profile and supervised"
        }
    );
    crew::outln!("workdir: {}", p.workdir.as_str());
    crew::outln!(
        "worker: max_open_jobs {}, max_runtime_secs {}, max_output_bytes {}, max_hops {}, accept_from {}, no_profile {}",
        p.max_open_jobs,
        p.max_runtime_secs,
        p.max_output_bytes,
        p.max_hops,
        if p.accept_main { "[main]" } else { "[] (delegation off)" },
        match p.no_profile {
            policy::NoProfile::Deny => "deny",
            policy::NoProfile::Ask => "ask",
        }
    );
    for (name, prof) in &p.profiles {
        let state = if prof.enabled { "enabled" } else { "disabled" };
        crew::outln!("\nprofile {name} ({state}): {}", prof.description);
        for rule in &prof.run {
            crew::outln!("  run: {}", rule.display());
        }
        let list = |items: Vec<&str>| {
            if items.is_empty() {
                "none".to_owned()
            } else {
                items.join(", ")
            }
        };
        crew::outln!("  read: {}", list(prof.read.iter().map(|r| r.as_str()).collect()));
        crew::outln!("  write: {}", list(prof.write.iter().map(|r| r.as_str()).collect()));
        crew::outln!("  network: {}", list(prof.network.iter().map(String::as_str).collect()));
        if !prof.env_allow.is_empty() {
            crew::outln!("  env: {}", prof.env_allow.join(", "));
        }
        if let Some(t) = prof.timeout_secs {
            crew::outln!("  timeout: {t} s");
        }
        crew::outln!("  max output: {} bytes", prof.max_output_bytes);
        crew::outln!("  returns: {}", list(prof.returns.iter().map(String::as_str).collect()));
        if !prof.root_actions.is_empty() {
            crew::outln!("  root actions: {}", prof.root_actions.join(", "));
        }
    }
    for (name, a) in &p.root_actions {
        let state = if a.enabled { "enabled" } else { "disabled" };
        crew::outln!("\nroot action {name} ({state}): {}", a.display());
    }
    for (name, r) in &p.recipes {
        crew::outln!("\nmode recipe {name}: base {}", r.base);
        for l in &r.limits {
            crew::outln!("  {l}: {}", l.describe());
        }
    }
    match journal::read_active(&journal::active_path(&files.dir), journal::now()) {
        Ok(Some(a)) => crew::outln!(
            "\nactive: profile {} for {} from {}, {} s left",
            a.profile,
            a.job,
            a.from,
            a.expires_at.saturating_sub(journal::now())
        ),
        Ok(None) => crew::outln!("\nactive: none"),
        Err(e) => crew::outln!("\nactive: {e}"),
    }
    Ok(())
}

/// What `decide` learned from the server, kept for the audit line.
struct Seen {
    job: Job,
    me: String,
    paused: bool,
    open_tasks: usize,
}

fn gather(c: &Client, id: &str) -> Result<Seen> {
    let me: Value = c.get("/whoami")?;
    let job: Job = c.get(&format!("/jobs/{id}"))?;
    let open: Listing = c.get("/inbox?since=0&state=accepted&limit=200")?;
    let open_tasks = open.jobs.iter().filter(|j| j.kind == "task" && j.id != job.id).count();
    Ok(Seen {
        me: me["agent"].as_str().unwrap_or_default().to_owned(),
        paused: me["paused"] == true || open.paused,
        job,
        open_tasks,
    })
}

pub fn decide(layout: &Layout, job: &str, accept: bool, connect: impl FnOnce() -> Result<Client>) -> Result<()> {
    let id = job_id(job)?;
    let files = Files::locate(layout)?;
    let now = journal::now();
    let effective = files.mode();
    let active_path = journal::active_path(&files.dir);
    let mut entry = Entry {
        source: "decide",
        decision: "deny",
        job: Some(id),
        profile: None,
        from: None,
        from_role: None,
        tool: None,
        mode: Some(effective.mode.as_str()),
        reason: "",
        child: None,
    };
    let deny = |entry: &Entry, reason: &str| -> Result<()> {
        crew::outln!("deny reason={reason}");
        let entry = Entry {
            decision: "deny",
            reason,
            ..*entry
        };
        if let Err(e) = files.audit(&entry) {
            eprintln!("crew: {e}");
        }
        Err(denied())
    };
    if effective.mode == Mode::Off {
        return deny(&entry, &Deny::Off(effective.fallback.clone()).to_string());
    }
    // `profile` and `supervised` read the policy as before, so a missing file says `cannot read`.
    let loaded = if effective.mode.uses_profiles() {
        files.load().map(Some)
    } else {
        files.load_optional()
    };
    let policy = match &loaded {
        Ok(p) => p.as_ref(),
        Err(problems) => return deny(&entry, &Deny::Policy(problems.to_string()).to_string()),
    };
    let active = match journal::read_active(&active_path, now) {
        Ok(a) => a,
        Err(e) => return deny(&entry, &e),
    };
    let c = connect()?;
    let seen = match gather(&c, id) {
        Ok(s) => s,
        Err(e) => {
            deny(&entry, &format!("cannot read the job from the server: {e}")).ok();
            return Err(e);
        }
    };
    let facts = JobFacts {
        addressed_to_me: seen.job.to == seen.me,
        from_role: seen.job.from_role.as_deref(),
        kind: &seen.job.kind,
        state: &seen.job.state,
        hops: seen.job.hops,
        profile: &seen.job.profile,
        body: seen.job.body.as_deref().unwrap_or_default(),
        paused: seen.paused,
        open_tasks: seen.open_tasks,
        busy_with: active.as_ref().map(|a| a.job.as_str()).filter(|j| *j != seen.job.id),
    };
    entry.from = Some(&seen.job.from);
    entry.from_role = seen.job.from_role.as_deref();
    let grant = match decide::decide_in(effective.mode, &facts, Ok(policy)) {
        Ok(g) => g,
        Err(d) => return deny(&entry, &d.to_string()),
    };
    let (profile, reason) = match &grant {
        Grant::Profile(name) => (
            name.as_str(),
            format!(
                "task from {} [main], hops {}, profile {name} is enabled",
                seen.job.from, seen.job.hops
            ),
        ),
        Grant::Mode(m) => (
            "-",
            format!(
                "task from {} [main], hops {}; mode {m} needs no profile (the mode's own limits hold the work)",
                seen.job.from, seen.job.hops
            ),
        ),
    };
    entry.decision = "allow";
    entry.profile = Some(profile);
    entry.reason = &reason;
    if let Err(e) = files.audit(&entry) {
        return deny(&entry, &format!("nothing is allowed without an audit line: {e}"));
    }
    crew::outln!("allow profile={profile} reason={reason}");
    if !accept {
        return Ok(());
    }
    let runtime = Limits::of(policy).max_runtime_secs;
    let mut expires_at = now + runtime;
    if let (Grant::Mode(_), Some(end)) = (&grant, effective.expires_at) {
        expires_at = expires_at.min(end);
    }
    let accepted = c.accept(id)?;
    let active = Active {
        job: accepted.id,
        profile: profile.to_owned(),
        from: seen.job.from.clone(),
        from_role: seen.job.from_role.clone(),
        accepted_at: now,
        expires_at,
    };
    journal::write_active(&active_path, &active).map_err(|e| {
        CrewError::Local(format!(
            "{} is accepted but its profile could not be activated: {e}",
            active.job
        ))
    })?;
    match grant {
        Grant::Profile(name) => crew::outln!(
            "accepted {}: profile {name} is active for {} s, until crew policy release or expiry",
            active.job,
            runtime
        ),
        Grant::Mode(m) => crew::outln!(
            "accepted {}: working in mode {m} for {} s, until crew policy release or expiry",
            active.job,
            expires_at - now
        ),
    }
    Ok(())
}

pub fn release(layout: &Layout) -> Result<()> {
    let files = Files::locate(layout)?;
    let path = journal::active_path(&files.dir);
    // Expired or damaged, the file goes all the same: releasing never widens what is allowed.
    let active = journal::read_active(&path, 0).ok().flatten();
    journal::clear_active(&path).map_err(CrewError::Local)?;
    let Some(a) = active else {
        crew::outln!("no active profile");
        return Ok(());
    };
    let entry = Entry {
        source: "release",
        decision: "release",
        job: Some(&a.job),
        profile: Some(&a.profile),
        from: Some(&a.from),
        from_role: a.from_role.as_deref(),
        tool: None,
        mode: None,
        reason: "released by crew policy release",
        child: None,
    };
    if let Err(e) = files.audit(&entry) {
        eprintln!("crew: {e}");
    }
    crew::outln!("released profile {} of {}", a.profile, a.job);
    Ok(())
}

/// How long the hook may take before it denies on its own: below the 30 s `timeout` of its
/// settings, since a hook Claude Code kills is a non-blocking error, not a deny.
const HOOK_DEADLINE: Duration = Duration::from_secs(20);

/// Exit code 2 is a blocking error for a `PreToolUse` hook: Claude Code refuses the call and shows
/// stderr. Every way the hook can fail ends here, so none of them lets a call through.
fn fail_closed(why: &str) -> ! {
    eprintln!("crew policy hook: {why}; the call is refused");
    std::process::exit(2)
}

/// A panic anywhere in the hook, any thread, ends the process with a blocking error.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| fail_closed(&format!("internal error: {info}"))));
}

/// `judge`'s verdict, or a deny once `deadline` passes without one. Only the caller prints, so
/// exactly one verdict ever reaches stdout; a judge still running is ended by the caller's exit.
fn answer_within(deadline: Duration, judge: impl FnOnce() -> Verdict + Send + 'static) -> Verdict {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // The receiver is gone only after a timeout, when this verdict no longer matters.
        let _ = tx.send(judge());
    });
    rx.recv_timeout(deadline).unwrap_or_else(|_| {
        Verdict::Deny(format!(
            "the hook took longer than {} s; denied",
            deadline.as_secs_f32()
        ))
    })
}

pub fn hook(layout: &Layout) -> Result<()> {
    install_panic_hook();
    let layout = layout.clone();
    let verdict = answer_within(HOOK_DEADLINE, move || {
        let mut stdin = String::new();
        // An unreadable stdin is judged like any unreadable input: denied.
        let _ = std::io::stdin().take(4 << 20).read_to_string(&mut stdin);
        judge_hook(&layout, &stdin)
    });
    if let Some(json) = verdict.render() {
        let mut out = std::io::stdout().lock();
        if let Err(e) = writeln!(out, "{json}").and_then(|()| out.flush()) {
            fail_closed(&format!("cannot print the decision ({e})"));
        }
    }
    // Ends a judge thread that may still hang on the file system.
    std::process::exit(0)
}

/// The hook's verdict for one input, audited: an allow that cannot be logged is a deny.
fn judge_hook(layout: &Layout, stdin: &str) -> Verdict {
    let located = Files::locate(layout);
    let exe = std::env::current_exe().ok();
    let exe = exe.as_deref().and_then(Path::to_str);
    let unattended = hook::unattended(std::env::var_os(hook::UNATTENDED_VAR).as_deref());
    let (verdict, tool, active, files, mode) = match &located {
        Ok(f) => {
            // Read on every call, so `crew mode set` takes effect without restarting Claude Code.
            let effective = f.mode();
            let loaded = f.load_optional();
            let missing = Problems(vec![format!(
                "cannot read {}: there is no policy file, and mode {} works from its profiles",
                f.policy.display(),
                effective.mode
            )]);
            let policy = match &loaded {
                Ok(Some(p)) => Ok(p),
                Ok(None) => Err(&missing),
                Err(problems) => Err(problems),
            };
            let problem = loaded.as_ref().err().map(ToString::to_string);
            let protected = f.protected(loaded.as_ref().ok().and_then(Option::as_ref));
            let active = journal::read_active(&journal::active_path(&f.dir), journal::now());
            let ctx = Context {
                policy,
                active: active.as_ref().map(Option::as_ref).map_err(String::as_str),
                crew_exe: exe,
            };
            let layers = Layers::for_mode(
                effective.mode,
                effective.fallback.as_deref(),
                &ctx,
                &protected,
                problem.as_deref(),
            )
            .with_limits(effective.mode, &effective.limits, FLAVOR);
            // Only ever one more layer: the variable cannot loosen anything.
            let layers = if unattended {
                layers.with(Restriction::Unattended)
            } else {
                layers
            };
            let judged = hook::evaluate_layers(stdin, &layers, exe);
            (
                judged.verdict,
                judged.tool,
                active.ok().flatten(),
                Some(f),
                Some(effective.mode),
            )
        }
        Err(e) => (
            Verdict::Deny(format!("cannot locate the policy: {e}")),
            None,
            None,
            None,
            None,
        ),
    };
    match (files, &verdict) {
        (_, Verdict::Abstain) | (None, _) => verdict,
        (Some(f), _) => {
            // The daemon's child: which of its turns and jobs this call belongs to (task #126).
            let child = unattended.then(|| {
                hook::attribution::attribution(
                    std::env::var_os(hook::attribution::TURN_VAR).as_deref(),
                    std::env::var_os(hook::attribution::JOBS_VAR).as_deref(),
                    &f.dir.join(crew::layout::CHILD_TURN_FILE),
                    stdin,
                )
            });
            let entry = Entry {
                source: "hook",
                decision: verdict.name(),
                job: active.as_ref().map(|a| a.job.as_str()),
                profile: active.as_ref().map(|a| a.profile.as_str()),
                from: active.as_ref().map(|a| a.from.as_str()),
                from_role: active.as_ref().and_then(|a| a.from_role.as_deref()),
                tool: tool.as_deref(),
                mode: mode.map(Mode::as_str),
                reason: verdict.reason(),
                child: child.as_ref(),
            };
            match f.audit(&entry) {
                Ok(()) => verdict,
                Err(e) => Verdict::Deny(format!("nothing is allowed without an audit line: {e}")),
            }
        }
    }
}

pub fn settings(layout: &Layout) -> Result<()> {
    let files = Files::locate(layout)?;
    // No policy is fine: the hook works in auto, open and off without one. A broken one is not.
    let p = match files.load_optional() {
        Ok(p) => p,
        Err(_) => Some(require(&files)?),
    };
    // A system install's hook is its installed binary, whichever `crew` printed the file (the
    // owner may run another one as root); the user install's is the one running.
    let exe = match layout.bin_dir() {
        Some(dir) => dir.join("crew"),
        None => std::env::current_exe().map_err(|e| local("find the crew binary", e))?,
    };
    let exe = exe
        .to_str()
        .ok_or_else(|| CrewError::Local("the path of the crew binary is not UTF-8".to_owned()))?;
    let json = serde_json::to_string_pretty(&hook::settings_in(p.as_ref(), exe, layout.sudo()))
        .map_err(|e| local("print settings", e))?;
    crew::outln!("{json}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_policy_with_paths_from_before_the_rename_gets_a_hint() {
        let dir = std::env::temp_dir().join(format!("crew-policy-hint-{}", std::process::id()));
        let config = dir.join("crew");
        fs::create_dir_all(&config).expect("dir");
        let policy = config.join("policy.toml");
        let layout = Layout::user_in(&config);
        fs::write(
            &policy,
            "# /home/me/.config/rack\nversion = 1\n[worker]\nworkdir = '/home/me/work'\n",
        )
        .expect("w");
        assert_eq!(renamed_hint(&policy, &layout), None, "a comment is no path");
        fs::write(
            &policy,
            "version = 1\n[worker]\nworkdir = '/home/me/.config/rack/work'\n",
        )
        .expect("w");
        let hint = renamed_hint(&policy, &layout).expect("hint");
        assert!(
            hint.contains("1 path(s) from before the rename") && hint.contains("run crew install --user"),
            "{hint}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hanging_judge_is_denied_at_the_deadline() {
        let started = std::time::Instant::now();
        let v = answer_within(Duration::from_millis(50), || {
            std::thread::sleep(Duration::from_secs(30));
            Verdict::Abstain
        });
        assert!(matches!(&v, Verdict::Deny(r) if r.contains("took longer")), "{v:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let quick = answer_within(Duration::from_secs(5), || Verdict::Deny("judged".to_owned()));
        assert_eq!(quick, Verdict::Deny("judged".to_owned()));
    }

    /// Run only as a child of `a_panic_ends_the_hook_with_exit_2`, which sets the variable; on its
    /// own it does nothing, so a plain `cargo test -- --ignored` stays green.
    #[test]
    #[ignore = "a child process of a_panic_ends_the_hook_with_exit_2"]
    fn panic_hook_child() {
        if std::env::var_os("CREW_TEST_PANIC_CHILD").is_none() {
            return;
        }
        install_panic_hook();
        // A judge thread that panics, as a bug in evaluation would.
        let _ = answer_within(Duration::from_secs(5), || panic!("forced by the test"));
        std::process::exit(0)
    }

    #[test]
    fn a_panic_ends_the_hook_with_exit_2() {
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "policy_cmd::tests::panic_hook_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env("CREW_TEST_PANIC_CHILD", "1")
            .output()
            .expect("run the child");
        assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("internal error"));
    }
}
