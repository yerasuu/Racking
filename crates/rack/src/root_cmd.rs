//! `rack root`: named root actions the owner defines in `policy.toml` and installs in
//! `/etc/sudoers.d` by hand (decision #100, `docs/commands/root.md`). `setup`, `list` and `show`
//! only print; `run` checks the mode, the profile, the limits and every argument, then runs the
//! action through `sudo -n` with no shell. Nothing here installs or changes anything in the system.

use std::io::Write;
use std::path::PathBuf;

use rack::client::{RackError, Result, local};
use rack::policy::Policy;
use rack::policy::journal::{self, Active, RootEntry};
use rack::policy::root::{self, ActionName, Param};
use rack::root::{Outcome, SUDO_PATHS, Status};

use crate::policy_cmd::Files;
use rack::layout::Layout;

/// What `rack root` says on Windows, where this phase does not reach.
pub const WINDOWS: &str = "rack root is not available on Windows yet; it is planned as per-action elevated scheduled \
                           tasks the owner creates once (decision #100, phase 3)";

/// The exit code of a `run` whose action ran and failed, timed out or was killed.
pub const ACTION_FAILED: i32 = 4;

/// Prints `WINDOWS` and exits 2.
pub fn unavailable() -> ! {
    eprintln!("rack: {WINDOWS}");
    std::process::exit(2)
}

fn load(files: &Files) -> Result<Policy> {
    match files.load_optional() {
        Ok(Some(p)) => Ok(p),
        Ok(None) => Err(RackError::Local(format!(
            "there is no policy file {}: root actions live in its [root.actions] (rack help root)",
            files.policy.display()
        ))),
        Err(problems) => {
            for p in &problems.0 {
                rack::outln!("problem: {p}");
            }
            Err(RackError::Local(format!(
                "{} has {} problem(s); no root action runs until it validates",
                files.policy.display(),
                problems.0.len()
            )))
        }
    }
}

pub fn list(layout: &Layout) -> Result<()> {
    let files = Files::locate(layout)?;
    let p = load(&files)?;
    let m = files.mode();
    rack::outln!("root actions of {} (mode {}):", files.policy.display(), m.mode);
    if p.root_actions.is_empty() {
        rack::outln!("none ([root.actions.NAME] in policy.toml; rack help root)");
    }
    for (name, a) in &p.root_actions {
        let state = if a.enabled { "enabled" } else { "disabled" };
        rack::outln!("{name} ({state}): {}", printable(&a.description));
    }
    Ok(())
}

pub fn show(layout: &Layout, name: &str) -> Result<()> {
    let name: ActionName = name.parse().map_err(RackError::Usage)?;
    let files = Files::locate(layout)?;
    let p = load(&files)?;
    let Some(a) = p.root_actions.get(&name) else {
        return Err(RackError::Usage(format!(
            "there is no root action {name} (rack root list)"
        )));
    };
    rack::outln!("action: {name} ({})", if a.enabled { "enabled" } else { "disabled" });
    rack::outln!("description: {}", printable(&a.description));
    rack::outln!("argv: {}", a.display());
    for (pname, param) in &a.params {
        match param {
            Param::Allow(list) => rack::outln!("param {pname}: one of {}", list.join(", ")),
            Param::Token => rack::outln!("param {pname}: a token, [a-z0-9][a-z0-9._+-] up to 64 (no sudoers line)"),
        }
    }
    rack::outln!("timeout: {} s", a.timeout_secs);
    rack::outln!("max output: {} bytes", a.max_output_bytes);
    let profiles: Vec<&str> = p
        .profiles
        .iter()
        .filter(|(_, prof)| prof.root_actions.iter().any(|r| r == name.as_str()))
        .map(|(n, _)| n.as_str())
        .collect();
    rack::outln!(
        "profiles listing it: {}",
        if profiles.is_empty() {
            "none".to_owned()
        } else {
            profiles.join(", ")
        }
    );
    let m = files.mode();
    let active = journal::read_active(&journal::active_path(&files.dir), journal::now());
    let now = match &active {
        Ok(a) => root::refusal(&p, &name, m.mode, a.as_ref(), &m.limits),
        Err(e) => Some(e.clone()),
    };
    match now {
        None => rack::outln!(
            "may run now: yes (mode {}), once its sudoers lines are installed",
            m.mode
        ),
        Some(why) => rack::outln!("may run now: no: {}", printable(&why)),
    }
    Ok(())
}

/// What the owner must know before installing any line `setup` prints. Every line is a sudoers
/// comment, so the output of `setup NAME` is itself a valid sudoers file.
const READ_FIRST: &str = "\
# Read first:
#   - rack installs nothing: you review these lines and install them as root, by hand, from a
#     terminal outside any Claude Code session.
#   - Each line lets the user run that exact command as root with no password from ANY program
#     running as that user, not only through rack root run: a worker that calls sudo -n with the
#     same argv is allowed too. Review every argv and every allowed value.
#   - Installing a package runs its install scripts as root: list only packages from
#     repositories you trust, and keep allow lists short.
#   - Never add `*` or any other wildcard, and never widen a line by hand: sudoers matches
#     arguments literally only when they are spelled out.
#   - A syntax error in /etc/sudoers.d can break sudo: always check with visudo -cf first.
";

pub fn setup(layout: &Layout, names: &[String]) -> Result<()> {
    let files = Files::locate(layout)?;
    let p = load(&files)?;
    let user = login_name().ok_or_else(|| {
        RackError::Local("cannot tell this user's login name (no passwd entry, USER unset)".to_owned())
    })?;
    let (text, complete) = setup_text(&p, names, &user)?;
    rack::out!("{text}");
    if complete {
        Ok(())
    } else {
        Err(RackError::Local(
            "some requested actions have no sudoers lines (see the comments above)".to_owned(),
        ))
    }
}

/// The text `setup` prints, and whether every requested action got its lines. With no `names`,
/// every enabled action.
fn setup_text(p: &Policy, names: &[String], user: &str) -> Result<(String, bool)> {
    let mut chosen = Vec::with_capacity(names.len());
    for n in names {
        let name: ActionName = n.parse().map_err(RackError::Usage)?;
        if !p.root_actions.contains_key(&name) {
            return Err(RackError::Usage(format!(
                "there is no root action {name} (rack root list)"
            )));
        }
        chosen.push(name);
    }
    let all = chosen.is_empty();
    if all {
        chosen.extend(p.root_actions.keys().cloned());
    }
    let mut out = format!(
        "# rack root setup: sudoers lines for the root actions of {}\n{READ_FIRST}",
        p.path.display()
    );
    let mut complete = true;
    for name in &chosen {
        let a = &p.root_actions[name];
        let file = format!("/etc/sudoers.d/rack-{name}");
        let Some(lines) = action_block(&mut out, name, a, user) else {
            complete &= all && !a.enabled;
            continue;
        };
        out.push_str(&format!("#   file: {file} (owner root:root, mode 0440)\n"));
        out.push_str(&lines);
        out.push_str(&format!(
            "#   install, as the owner (sudo asks for your password):\n\
             #     f=$(mktemp) && rack root setup {name} > \"$f\" && sudo visudo -cf \"$f\" \\\n\
             #       && sudo install -o root -g root -m 0440 \"$f\" {file}; rm -f \"$f\"\n\
             #   check:     sudo visudo -cf {file}\n\
             #   uninstall: sudo rm {file}\n"
        ));
    }
    Ok((out, complete))
}

/// Appends the comment block of action `name` to `out` and returns its sudoers lines (each ending
/// in a newline), or `None` when it has none: disabled, or a parameter sudoers cannot express
/// (the reason is in the block). Shared by `setup` and `rack install --system`'s sudoers file.
fn action_block(out: &mut String, name: &ActionName, a: &root::Action, user: &str) -> Option<String> {
    out.push_str(&format!("#\n# action {name}: {}\n", printable(&a.description)));
    out.push_str(&format!("#   argv: {}\n", a.display()));
    if !a.enabled {
        out.push_str("#   disabled: set enabled = true in policy.toml first; no lines printed\n");
        return None;
    }
    match a.sudoers_lines(user) {
        Ok(lines) => Some(lines.iter().map(|l| format!("{l}\n")).collect()),
        Err(why) => {
            out.push_str(&format!("#   no sudoers line: {why}\n"));
            None
        }
    }
}

/// The body of the sudoers drop-in `rack install --system` writes for the `actions` grant: every
/// enabled action of `p` for `user`, the same blocks and lines `rack root setup` prints, without
/// its per-file install hints. A policy with no action gives no line: a comment-only file.
pub(crate) fn sudoers_actions(p: &Policy, user: &str) -> String {
    let mut out = String::new();
    for (name, a) in &p.root_actions {
        if let Some(lines) = action_block(&mut out, name, a, user) {
            out.push_str(&lines);
        }
    }
    out
}

/// The name in sudoers for this process's user: the passwd entry of its uid on Linux, else `USER`.
fn login_name() -> Option<String> {
    let name = passwd_name().or_else(|| std::env::var("USER").ok())?;
    let ok = !name.is_empty()
        && !name.starts_with(['-', '#'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    ok.then_some(name)
}

/// Linux only: `platform::own_passwd` is `None` elsewhere.
fn passwd_name() -> Option<String> {
    let (uid, passwd) = rack::platform::own_passwd()?;
    let uid = uid.to_string();
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.len() >= 7 && fields[2] == uid).then(|| fields[0].to_owned())
    })
}

/// `rack root run NAME --arg KEY=VALUE...`: prints the action's output and how it ended; exits
/// with `ACTION_FAILED` when it ran and did not succeed.
pub fn run(layout: &Layout, name: &str, args: &[&str]) -> Result<()> {
    let files = Files::locate(layout)?;
    let outcome = run_with(&files, name, args, rack::root::find_sudo)?;
    let mut stdout = std::io::stdout().lock();
    let printed = stdout
        .write_all(&outcome.stdout)
        .and_then(|()| std::io::stderr().write_all(&outcome.stderr))
        .and_then(|()| writeln!(stdout, "{}", summary(name, &outcome)))
        .and_then(|()| stdout.flush());
    printed.map_err(|e| local("print the action's output", e))?;
    if outcome.status == Status::Exited(0) {
        Ok(())
    } else {
        std::process::exit(ACTION_FAILED)
    }
}

fn summary(name: &str, o: &Outcome) -> String {
    let status = match &o.status {
        Status::Exited(code) => format!("exit={code}"),
        Status::Signalled => "exit=signal".to_owned(),
        Status::TimedOut => "exit=timeout (stopped)".to_owned(),
        Status::NotConfigured(_) => "exit=not-configured".to_owned(),
    };
    format!(
        "root {name}: {status} truncated={} duration={:.1}s",
        if o.truncated { "yes" } else { "no" },
        o.duration.as_secs_f64()
    )
}

/// `run` with the policy files and the way to find `sudo` given, so tests can put a fake `sudo`
/// in place; the binary always passes `rack::root::find_sudo`, which looks in fixed system
/// directories only. Every call that names an action leaves audit lines.
///
/// # Errors
///
/// Usage (exit 2): a bad name or argument. Refused (exit 1): the policy, the mode, the active
/// profile or a limit says no, or no audit line can be written. Not configured (exit 3): no sudo,
/// or `sudo -n` refuses the argv.
pub(crate) fn run_with(
    files: &Files,
    name: &str,
    raw_args: &[&str],
    find_sudo: impl FnOnce() -> Option<PathBuf>,
) -> Result<Outcome> {
    let name: ActionName = name.parse().map_err(RackError::Usage)?;
    let effective = files.mode();
    let active = journal::read_active(&journal::active_path(&files.dir), journal::now());
    let a = active.as_ref().ok().and_then(Option::as_ref);
    let shown: Vec<String> = raw_args.iter().map(|s| (*s).to_owned()).collect();
    let user = login_name();
    let who = Who {
        action: name.as_str(),
        args: &shown,
        user: user.as_deref(),
        active: a,
        mode: effective.mode.as_str(),
    };
    let log = journal::audit_path(&files.dir);
    let refuse = |err: RackError| {
        let reason = err.to_string();
        if let Err(e) = journal::audit_root(&log, &who.entry("refuse", &reason)) {
            eprintln!("rack: {e}");
        }
        Err(err)
    };
    let mut args = Vec::with_capacity(raw_args.len());
    for raw in raw_args {
        match raw.split_once('=') {
            Some((k, v)) if !k.is_empty() => args.push((k.to_owned(), v.to_owned())),
            _ => {
                return refuse(RackError::Usage(format!(
                    "--arg `{}` is not KEY=VALUE",
                    raw.escape_debug()
                )));
            }
        }
    }
    let policy = match load(files) {
        Ok(p) => p,
        Err(e) => return refuse(e),
    };
    let active = match &active {
        Ok(a) => a.as_ref(),
        Err(e) => return refuse(RackError::Local(e.clone())),
    };
    if let Some(why) = root::refusal(&policy, &name, effective.mode, active, &effective.limits) {
        return refuse(RackError::Local(format!("root action {name} refused: {why}")));
    }
    let action = &policy.root_actions[&name];
    let argv = match action.bind(&args) {
        Ok(argv) => argv,
        Err(why) => return refuse(RackError::Usage(format!("root action {name}: {why}"))),
    };
    let not_configured = |detail: &str| {
        RackError::Unmet(format!(
            "not configured: run `rack root setup {name}` and install it as root ({detail})"
        ))
    };
    let Some(sudo) = find_sudo() else {
        return refuse(not_configured(&format!("no sudo in {}", SUDO_PATHS.join(", "))));
    };
    journal::audit_root(
        &log,
        &who.entry("allow", "checked: mode, profile, limits and arguments"),
    )
    .map_err(|e| RackError::Local(format!("nothing runs without an audit line: {e}")))?;
    let timeout = std::time::Duration::from_secs(action.timeout_secs);
    let outcome = rack::root::run(&sudo, &argv, timeout, action.max_output_bytes)
        .map_err(|e| local(&format!("start {}", sudo.display()), e))?;
    let (status, exit) = match &outcome.status {
        Status::Exited(code) => ("exited", Some(*code)),
        Status::Signalled => ("signalled", None),
        Status::TimedOut => ("timed-out", None),
        Status::NotConfigured(_) => ("not-configured", Some(1)),
    };
    let done = RootEntry {
        exit,
        status: Some(status),
        truncated: Some(outcome.truncated),
        duration_ms: Some(u64::try_from(outcome.duration.as_millis()).unwrap_or(u64::MAX)),
        ..who.entry("done", "")
    };
    if let Err(e) = journal::audit_root(&log, &done) {
        eprintln!("rack: {e}");
    }
    match &outcome.status {
        Status::NotConfigured(line) => Err(not_configured(line)),
        _ => Ok(outcome),
    }
}

/// Who asked for a run, for its audit lines.
struct Who<'a> {
    action: &'a str,
    args: &'a [String],
    user: Option<&'a str>,
    active: Option<&'a Active>,
    mode: &'a str,
}

impl Who<'_> {
    fn entry<'b>(&'b self, decision: &'b str, reason: &'b str) -> RootEntry<'b> {
        RootEntry {
            decision,
            action: self.action,
            args: self.args,
            user: self.user,
            job: self.active.map(|a| a.job.as_str()),
            from: self.active.map(|a| a.from.as_str()),
            profile: self.active.map(|a| a.profile.as_str()),
            mode: self.mode,
            exit: None,
            status: None,
            truncated: None,
            duration_ms: None,
            reason,
        }
    }
}

/// A policy string printed on one line, every control character escaped.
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

#[cfg(all(test, unix))]
mod tests {
    use std::fs;

    use serde_json::Value;

    use super::*;
    use rack::policy::mode::{self, Mode};

    /// The policy file a test writes, private like the owner's.
    fn write_policy(files: &Files, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(&files.policy, text).expect("policy");
        fs::set_permissions(&files.policy, fs::Permissions::from_mode(0o600)).expect("chmod");
    }

    struct Sandbox {
        root: PathBuf,
        files: Files,
        sudo: PathBuf,
    }

    impl Sandbox {
        /// A config dir with a policy (actions `echo`, `sleepy`, `chatty`, `bare`), and a fake
        /// `sudo` in its own directory that runs the argv after `-n --`.
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("rack-root-cmd-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            for d in ["work", "conf", "bin"] {
                fs::create_dir_all(root.join(d)).expect("dir");
            }
            let root = fs::canonicalize(&root).expect("canonical");
            let files = Files::in_dir(root.join("conf/policy.toml"), root.join("conf"));
            let sudo = root.join("bin/sudo");
            fs::write(
                &sudo,
                "#!/bin/sh\n[ \"$1\" = -n ] && [ \"$2\" = -- ] || exit 99\nshift 2\nenv > \"$(dirname \"$0\")/env\"\nexec \"$@\"\n",
            )
            .expect("sudo");
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sudo, fs::Permissions::from_mode(0o755)).expect("chmod");
            let b = Self { root, files, sudo };
            b.policy("");
            b
        }

        fn policy(&self, extra: &str) {
            write_policy(
                &self.files,
                &format!(
                    r#"version = 1
[worker]
workdir = "{}"
[profiles.root]
description = "may echo"
enabled = true
root_actions = ["echo"]
[profiles.plain]
description = "no root"
enabled = true
[root.actions.echo]
description = "say a word"
enabled = true
argv = ["/usr/bin/echo", "said", "{{word}}"]
params.word = {{ allow = ["hello", "world"] }}
[root.actions.sleepy]
enabled = true
argv = ["/usr/bin/sleep", "30"]
timeout_secs = 1
[root.actions.chatty]
enabled = true
argv = ["/usr/bin/seq", "1", "50000"]
max_output_bytes = 64
[root.actions.tok]
enabled = true
argv = ["/usr/bin/echo", "{{name}}"]
params.name = {{ pattern = "token" }}
[root.actions.idle]
argv = ["/usr/bin/true"]
{extra}"#,
                    self.root.join("work").display()
                ),
            );
        }

        fn set_mode(&self, m: Mode, limits: &[&str]) {
            let mut stored = mode::plan(m, (m == Mode::Open).then_some(600), journal::now(), Mode::Auto).expect("plan");
            stored.limits = limits.iter().map(|l| l.parse().expect("limit")).collect();
            mode::write(&mode::mode_path(&self.files.dir), &stored).expect("mode");
        }

        fn activate(&self, profile: &str) {
            let a = Active {
                job: "j9".to_owned(),
                profile: profile.to_owned(),
                from: "linux".to_owned(),
                from_role: Some("main".to_owned()),
                accepted_at: 0,
                expires_at: u64::MAX,
            };
            journal::write_active(&journal::active_path(&self.files.dir), &a).expect("active");
        }

        fn run(&self, name: &str, args: &[&str]) -> Result<Outcome> {
            run_with(&self.files, name, args, || Some(self.sudo.clone()))
        }

        fn audit(&self) -> Vec<Value> {
            fs::read_to_string(journal::audit_path(&self.files.dir))
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str(l).expect("json"))
                .collect()
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn code(r: &Result<Outcome>) -> i32 {
        match r {
            Ok(o) if o.status == Status::Exited(0) => 0,
            Ok(_) => ACTION_FAILED,
            Err(RackError::Usage(_)) => 2,
            Err(RackError::Unmet(_)) => 3,
            Err(_) => 1,
        }
    }

    #[test]
    fn runs_an_allowed_action_and_audits_it_without_the_environment() {
        let b = Sandbox::new("happy");
        let out = b.run("echo", &["word=hello"]).expect("ran");
        assert_eq!(out.status, Status::Exited(0));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "said hello\n");
        let env = fs::read_to_string(b.root.join("bin/env")).expect("env");
        assert!(
            !env.contains("HOME=") && env.contains("PATH=/usr/sbin:/usr/bin:/sbin:/bin"),
            "{env}"
        );
        let lines = b.audit();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["source"], "root");
        assert_eq!(lines[0]["decision"], "allow");
        assert_eq!(lines[1]["decision"], "done");
        assert_eq!(lines[1]["action"], "echo");
        assert_eq!(lines[1]["args"], serde_json::json!(["word=hello"]));
        assert_eq!(lines[1]["exit"], 0);
        assert_eq!(lines[1]["truncated"], false);
        assert_eq!(lines[1]["mode"], "auto");
        assert!(lines[1]["duration_ms"].is_u64());
        let text = fs::read_to_string(journal::audit_path(&b.files.dir)).expect("log");
        for leak in ["PATH=", "HOME", "said hello", "env"] {
            assert!(!text.contains(leak), "{leak} in the audit log: {text}");
        }
    }

    #[test]
    fn the_mode_matrix() {
        let b = Sandbox::new("modes");
        // Columns: off, profile, supervised, auto, open. Rows: no profile, a profile that lists echo,
        // a profile that does not.
        let modes = [Mode::Off, Mode::Profile, Mode::Supervised, Mode::Auto, Mode::Open];
        for (profile, expected) in [
            (None, [1, 1, 1, 0, 0]),
            (Some("root"), [1, 0, 0, 0, 0]),
            (Some("plain"), [1, 1, 1, 0, 0]),
        ] {
            let _ = journal::clear_active(&journal::active_path(&b.files.dir));
            if let Some(p) = profile {
                b.activate(p);
            }
            for (m, want) in modes.iter().zip(expected) {
                b.set_mode(*m, &[]);
                let r = b.run("echo", &["word=world"]);
                assert_eq!(
                    code(&r),
                    want,
                    "{m} {profile:?}: {:?}",
                    r.as_ref().err().map(ToString::to_string)
                );
            }
        }
    }

    #[test]
    fn arguments_are_checked_before_anything_runs() {
        let b = Sandbox::new("args");
        for (args, needle) in [
            (vec!["word=-rf"], "may not start with `-`"),
            (vec!["word=hello;id"], "not one of"),
            (vec!["word=$(id)"], "not one of"),
            (vec!["other=x"], "unknown parameter"),
            (vec![], "missing parameter"),
            (vec!["noequals"], "not KEY=VALUE"),
            (vec!["=x"], "not KEY=VALUE"),
        ] {
            let r = b.run("echo", &args);
            assert_eq!(code(&r), 2, "{args:?}");
            assert!(
                r.as_ref().err().is_some_and(|e| e.to_string().contains(needle)),
                "{args:?}: {:?}",
                r.err()
            );
        }
        for bad in ["-x", "a b", "a|b", "UP", "../etc"] {
            assert_eq!(code(&b.run("tok", &[&format!("name={bad}")])), 2, "{bad}");
        }
        assert_eq!(code(&b.run("tok", &["name=ok-1.2"])), 0);
        assert!(b.audit().iter().filter(|l| l["decision"] == "refuse").count() >= 7);
        assert_eq!(code(&b.run("idle", &[])), 1, "disabled");
        assert_eq!(code(&b.run("ghost", &[])), 1, "unknown");
        assert_eq!(code(&b.run("Bad", &[])), 2, "bad name");
    }

    #[test]
    fn timeout_and_output_cap() {
        let b = Sandbox::new("limits");
        let started = std::time::Instant::now();
        let out = b.run("sleepy", &[]).expect("ran");
        assert_eq!(out.status, Status::TimedOut);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let out = b.run("chatty", &[]).expect("ran");
        assert_eq!(out.stdout.len(), 64);
        assert!(out.truncated);
        let done: Vec<Value> = b.audit().into_iter().filter(|l| l["decision"] == "done").collect();
        assert_eq!(done[0]["status"], "timed-out");
        assert_eq!(done[1]["truncated"], true);
        assert_eq!(summary("chatty", &out).split(' ').nth(3), Some("truncated=yes"));
    }

    #[test]
    fn limits_remove_actions_and_never_add_them() {
        let b = Sandbox::new("limits-gate");
        b.set_mode(Mode::Auto, &["run-deny=root:echo"]);
        let r = b.run("echo", &["word=hello"]);
        assert_eq!(code(&r), 1);
        assert!(
            r.err()
                .is_some_and(|e| e.to_string().contains("removes root action echo"))
        );
        b.set_mode(Mode::Auto, &["run=cargo"]);
        assert_eq!(
            code(&b.run("echo", &["word=hello"])),
            1,
            "a run limit that does not list it"
        );
        b.set_mode(Mode::Auto, &["run=cargo,root:echo"]);
        assert_eq!(code(&b.run("echo", &["word=hello"])), 0);
        b.set_mode(Mode::Auto, &["run=root:idle"]);
        assert_eq!(code(&b.run("idle", &[])), 1, "a limit cannot enable a disabled action");
        b.set_mode(Mode::Profile, &["run=root:echo"]);
        b.activate("plain");
        assert_eq!(code(&b.run("echo", &["word=hello"])), 1, "nor add it to a profile");
    }

    #[test]
    fn unconfigured_sudo_exits_3_and_never_retries() {
        let b = Sandbox::new("unconfigured");
        let count = b.root.join("bin/count");
        fs::write(
            &b.sudo,
            format!(
                "#!/bin/sh\necho x >> {}\necho 'sudo: a password is required' >&2\nexit 1\n",
                count.display()
            ),
        )
        .expect("sudo");
        let r = b.run("echo", &["word=hello"]);
        assert_eq!(code(&r), 3);
        let msg = r.expect_err("err").to_string();
        assert!(
            msg.starts_with("not configured: run `rack root setup echo` and install it as root"),
            "{msg}"
        );
        assert_eq!(fs::read_to_string(&count).expect("count"), "x\n", "one call, no retry");
        let r = run_with(&b.files, "echo", &["word=hello"], || None);
        assert_eq!(code(&r), 3, "no sudo at all");
        assert!(b.audit().iter().any(|l| l["status"] == "not-configured"));
    }

    #[test]
    fn a_broken_policy_runs_nothing() {
        let b = Sandbox::new("broken");
        b.policy("[root.actions.bad]\nargv = [\"/bin/sh\", \"-c\", \"id\"]\n");
        let r = b.run("echo", &["word=hello"]);
        assert_eq!(code(&r), 1);
        assert!(!b.root.join("bin/env").exists(), "sudo never ran");
        fs::remove_file(&b.files.policy).expect("rm");
        assert_eq!(code(&b.run("echo", &["word=hello"])), 1, "no policy");
    }

    #[test]
    fn setup_prints_exact_lines_and_refuses_patterns() {
        let b = Sandbox::new("setup");
        let p = load(&b.files).expect("policy");
        let before: Vec<_> = fs::read_dir(b.root.join("conf"))
            .expect("dir")
            .flatten()
            .map(|e| e.path())
            .collect();
        let (text, complete) = setup_text(&p, &["echo".to_owned()], "me").expect("text");
        assert!(complete);
        for line in [
            "me ALL=(root) NOPASSWD: /usr/bin/echo said hello",
            "me ALL=(root) NOPASSWD: /usr/bin/echo said world",
            "#   file: /etc/sudoers.d/rack-echo (owner root:root, mode 0440)",
            "#   check:     sudo visudo -cf /etc/sudoers.d/rack-echo",
            "#   uninstall: sudo rm /etc/sudoers.d/rack-echo",
            "# Read first:",
        ] {
            assert!(text.lines().any(|l| l == line), "missing {line:?} in\n{text}");
        }
        // Every line but the sudoers lines is a comment, so the output is a sudoers file itself.
        for l in text.lines() {
            assert!(l.starts_with('#') || l.starts_with("me ALL=(root) NOPASSWD: "), "{l}");
            assert!(!l.starts_with("#include"), "{l}");
            assert!(l.starts_with('#') || !l.contains('*'), "{l}");
        }
        let (text, complete) = setup_text(&p, &["tok".to_owned()], "me").expect("tok");
        assert!(!complete);
        assert!(
            text.contains("no sudoers line: parameter `name` takes a pattern"),
            "{text}"
        );
        assert!(!text.lines().any(|l| l.starts_with("me ")), "{text}");
        let (all, complete) = setup_text(&p, &[], "me").expect("all");
        assert!(!complete, "tok has no lines");
        assert!(all.contains("# action idle:") && all.contains("disabled"));
        assert!(all.contains("me ALL=(root) NOPASSWD: /usr/bin/sleep 30"));
        assert!(setup_text(&p, &["ghost".to_owned()], "me").is_err());
        let after: Vec<_> = fs::read_dir(b.root.join("conf"))
            .expect("dir")
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(before, after, "setup writes nothing");
        assert!(!b.root.join("bin/env").exists(), "and runs nothing");
    }

    #[test]
    fn windows_says_what_is_planned() {
        assert!(WINDOWS.contains("not available on Windows yet"));
        assert!(WINDOWS.contains("elevated scheduled tasks the owner creates once"));
    }
}
