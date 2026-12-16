//! Modes and limits where tests/policy.rs only simulates: Windows spellings judged with the
//! Windows flavor, two writers of `mode.json` at once, expiry with the real clock, and the shapes
//! of hook input Claude Code may send. Each test has its own temporary config directory; nothing
//! outside it is read.
//!
//! The Windows cases run on Linux with `Flavor::Windows`, so they cover the text scans (commands,
//! case, separators, `\\?\`): a `C:\` path is not absolute here, so the file tools' resolved-path
//! checks are left to a Windows run.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rack::policy::hook::{Layers, Verdict, evaluate_layers};
use rack::policy::limits::{Limit, Roots};
use rack::policy::mode::Mode;
use rack::policy::protected::{Access, Flavor, Protected, Sources};
use serde_json::{Value, json};

/// One worker's home, config directory and workdir under a fresh temp dir.
struct Worker {
    root: PathBuf,
}

impl Worker {
    fn new(name: &str) -> Self {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("rack-modes-{name}-{}-{run}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for d in ["home", "config/rack", "work"] {
            fs::create_dir_all(root.join(d)).expect("mkdir");
        }
        Self {
            root: fs::canonicalize(&root).expect("canonical"),
        }
    }

    fn conf(&self) -> PathBuf {
        self.root.join("config/rack")
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rack"));
        cmd.args(args)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env_remove("RACK_CONFIG")
            .env_remove("RACK_POLICY")
            .env_remove("APPDATA")
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run rack")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "rack {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// `rack policy hook` fed `stdin` as Claude Code would: its stdout and exit code.
    fn hook_raw(&self, stdin: &[u8]) -> (String, Option<i32>) {
        let mut child = self
            .command(&["policy", "hook"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run rack");
        // The hook reads at most 4 MiB and may exit before taking the rest: a broken pipe is fine.
        let _ = child.stdin.take().expect("stdin").write_all(stdin);
        let out = child.wait_with_output().expect("output");
        (String::from_utf8_lossy(&out.stdout).into_owned(), out.status.code())
    }

    /// The hook's decision and reason for one input; `abstain` when it printed nothing.
    fn hook(&self, input: &Value) -> (String, String) {
        let (out, code) = self.hook_raw(input.to_string().as_bytes());
        assert_eq!(code, Some(0), "{input}");
        if out.trim().is_empty() {
            return ("abstain".to_owned(), String::new());
        }
        let v: Value = serde_json::from_str(&out).expect("hook prints JSON");
        let field = |k: &str| v["hookSpecificOutput"][k].as_str().unwrap_or("?").to_owned();
        (field("permissionDecision"), field("permissionDecisionReason"))
    }

    fn pre_tool_use(&self, tool: &str, tool_input: Value) -> Value {
        json!({"hook_event_name": "PreToolUse", "cwd": self.work(), "tool_name": tool, "tool_input": tool_input})
    }

    fn stored(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.conf().join("mode.json")).expect("mode.json")).expect("json")
    }

    /// Writes `mode.json` as the owner's `rack mode set` would; tests may run inside Claude Code,
    /// where `rack mode set` refuses to raise a mode.
    fn write_mode(&self, text: &str) {
        let path = self.conf().join("mode.json");
        fs::write(&path, text).expect("mode.json");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
}

fn windows_guard() -> Protected {
    Protected::new(&Sources {
        config_dir: PathBuf::from(r"C:\Users\Me\AppData\Roaming\rack"),
        policy_file: PathBuf::from(r"C:\Users\Me\AppData\Roaming\rack\policy.toml"),
        rack_config: None,
        home: Some(PathBuf::from(r"C:\Users\Me")),
        appdata: Some(PathBuf::from(r"C:\Users\Me\AppData\Roaming")),
        claude_dir: None,
        exe: Some(PathBuf::from(r"C:\tools\rack.exe")),
        extra: vec![PathBuf::from(r"D:\Vault")],
        flavor: Flavor::Windows,
        system: None,
    })
}

#[test]
fn windows_drive_paths_trip_the_protected_scan_in_any_spelling() {
    let p = windows_guard();
    let exe = Some(r"C:\tools\rack.exe");
    for cmd in [
        r"type C:\Users\Me\.ssh\id_rsa",
        r"TYPE C:\USERS\ME\.SSH\ID_RSA",
        r"type C:/Users/Me/.ssh/id_rsa",
        r"type 'C:\Users\Me\.ssh\id_rsa'",
        r#"type "C:\Users\Me\.ssh\id_rsa""#,
        r"type \\?\C:\Users\Me\.ssh\id_rsa",
        r"type C:\Users\Me\.ssh.\id_rsa",
        r"dir C:\Users\Me\AppData\Roaming\RACK",
        r"Get-Content C:\Users\Me\.Claude\.credentials.json",
        r"type d:\VAULT\keys.txt",
        r"C:\Windows\System32\sudo.exe dir",
        r"& 'C:\Program Files\x\SUDO.EXE' dir",
        r"copy evil.exe C:\tools\RACK.EXE",
        r"C:\TOOLS\rack.exe mode set open --for 1h",
        r"Get-ChildItem -Recurse C:\Users\Me",
    ] {
        assert!(p.bash(cmd, exe).is_some(), "not caught: {cmd}");
    }
    for cmd in [
        r"type C:\Users\Me\proj\notes.txt",
        r"type C:\Users\Me\.sshkeys-notes.txt",
        r"dir C:\work",
        r"C:\tools\rack.exe inbox",
        r"C:\tools\rack.exe mode limit add net=none",
    ] {
        assert_eq!(p.bash(cmd, exe), None, "{cmd}");
    }
}

#[test]
fn windows_spellings_may_not_write_instruction_files() {
    let p = windows_guard();
    let exe = Some(r"C:\tools\rack.exe");
    for cmd in [
        r"Set-Content CLAUDE.md 'x'",
        r"'x' | Out-File -FilePath .claude\CLAUDE.md",
        r"Add-Content -Path AGENTS.md -Value x",
        r"New-Item -Force CLAUDE.local.md",
        r"echo x > Claude.MD",
        r"type evil.md >> .\AGENTS.md",
        r"copy evil.md C:\Users\Me\proj\CLAUDE.md",
        r"Copy-Item evil.md proj\CLAUDE.md",
        r"Remove-Item agents.md",
        r"del CLAUDE.md",
    ] {
        assert!(p.bash(cmd, exe).is_some(), "not caught: {cmd}");
    }
    for cmd in [
        r"type CLAUDE.md",
        r"Get-Content .claude\CLAUDE.md",
        r"type AGENTS.md > notes.txt",
    ] {
        assert_eq!(p.bash(cmd, exe), None, "{cmd}");
    }
    // A relative path in any case and with either separator; reading stays allowed.
    let cwd = "/work";
    for path in [r"proj\CLAUDE.md", "AGENTS.MD", r".claude\claude.md", "CLAUDE.local.md."] {
        assert!(p.file(path, cwd, Access::Write).is_some(), "{path}");
    }
    assert_eq!(p.file("AGENTS.md", cwd, Access::Read), None);
}

/// The verdict of the limits alone, judged with the Windows flavor.
fn windows_limits(limits: &[&str], tool: &str, input: Value) -> Verdict {
    let limits: Vec<Limit> = limits.iter().map(|l| l.parse().expect("limit")).collect();
    let layers = Layers::allow_all("ok").with_limits(Mode::Auto, &limits, Flavor::Windows);
    let stdin = json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input, "cwd": r"C:\work"});
    evaluate_layers(&stdin.to_string(), &layers, Some(r"C:\tools\rack.exe")).verdict
}

#[test]
fn windows_program_paths_meet_net_and_run_deny_limits() {
    let denied = |v: &Verdict| matches!(v, Verdict::Deny(why) if why.starts_with("limit "));
    for (limit, cmd) in [
        ("net=none", r"curl.exe -s https://example.org"),
        ("net=none", r"C:\Windows\System32\curl.exe -s https://example.org"),
        ("net=none", r"C:\Windows\System32\curl.exe -s example.org"),
        ("net=none", r"& 'C:\Program Files\Git\cmd\git.exe' fetch origin"),
        ("net=none", r"C:\TOOLS\SSH.EXE me@host"),
        ("run-deny=sudo", r"C:\Windows\System32\sudo.exe dir"),
        ("run-deny=sudo", r"& 'C:\Program Files\x\SUDO.EXE' dir"),
        ("run-deny=python", r"C:\Python312\python.exe -c 1"),
    ] {
        let v = windows_limits(&[limit], "PowerShell", json!({"command": cmd}));
        assert!(denied(&v), "{limit} lets through {cmd}: {v:?}");
    }
    for (limit, cmd) in [
        ("net=none", r"C:\tools\rack.exe inbox"),
        ("net=none", r"& 'C:\Program Files\Git\cmd\git.exe' status"),
        ("run-deny=sudo", r"C:\Windows\System32\where.exe sudoku"),
    ] {
        let v = windows_limits(&[limit], "PowerShell", json!({"command": cmd}));
        assert!(matches!(v, Verdict::Allow { .. }), "{limit} denies {cmd}: {v:?}");
    }
}

#[test]
fn windows_limit_roots_compare_without_case_separators_or_prefix() {
    let roots = Roots::new(&[r"C:\Users\Me\Proj".to_owned()], Flavor::Windows);
    assert_eq!(roots.list(), "c:/users/me/proj");
    assert!(roots.covers(&roots.fold(r"C:\USERS\me\PROJ\src\a.rs")));
    assert!(roots.covers(&roots.fold("c:/users/me/proj")));
    assert!(!roots.covers(&roots.fold(r"C:\Users\Me\Projects\a.rs")));
    assert_eq!(roots.inside(&roots.fold(r"C:\Users")), Some("c:/users/me/proj"));
    for cmd in [
        r"Remove-Item 'C:\USERS\me\proj\x'",
        r"type \\?\C:\Users\Me\Proj\a.txt",
        r"type C:/users/ME/proj/a.txt",
        r"type C:\Users\Me\Proj.\a.txt",
    ] {
        assert_eq!(roots.named_in(cmd), Some("c:/users/me/proj"), "{cmd}");
    }
    assert_eq!(roots.named_in(r"type C:\Users\Me\Projects\a.txt"), None);
}

#[test]
fn concurrent_writers_never_lose_a_change() {
    for round in 0..3 {
        let w = Worker::new("race");
        let mut children: Vec<_> = (0..8)
            .map(|i| {
                w.command(&["mode", "limit", "add", &format!("run-deny=prog{i}")])
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn")
            })
            .collect();
        children.push(
            w.command(&["mode", "off"])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn"),
        );
        for child in children {
            let out = child.wait_with_output().expect("wait");
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
        let stored = w.stored();
        assert_eq!(
            stored["mode"], "off",
            "round {round}: a limit add undid the off: {stored}"
        );
        let mut kept: Vec<&str> = stored["limits"]
            .as_array()
            .expect("limits")
            .iter()
            .map(|l| l["values"][0].as_str().expect("value"))
            .collect();
        kept.sort_unstable();
        let want: Vec<String> = (0..8).map(|i| format!("prog{i}")).collect();
        assert_eq!(kept, want, "round {round}: a change was lost: {stored}");
        let audit = fs::read_to_string(w.conf().join("policy-audit.log")).expect("audit");
        assert_eq!(audit.lines().count(), 9, "one audit line per change");
        assert_eq!(
            fs::metadata(w.conf().join("mode.json.lock"))
                .expect("lock file")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[test]
fn a_held_lock_makes_a_writer_wait_then_give_up() {
    let w = Worker::new("lock");
    w.ok(&["mode", "limit", "add", "net=none"]);
    let before = fs::read_to_string(w.conf().join("mode.json")).expect("mode.json");
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(w.conf().join("mode.json.lock"))
        .expect("lock file");
    lock.lock().expect("lock");

    // Released after a second: the writer waited for it, then wrote.
    let start = Instant::now();
    let child = w
        .command(&["mode", "limit", "add", "run-deny=sudo"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        fs::read_to_string(w.conf().join("mode.json")).expect("mode.json"),
        before,
        "nothing written while the lock is held"
    );
    lock.unlock().expect("unlock");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert_eq!(w.stored()["limits"].as_array().map(Vec::len), Some(2));

    // Held for longer than the writer waits: it gives up and writes nothing, `off` included.
    let after = fs::read_to_string(w.conf().join("mode.json")).expect("mode.json");
    lock.lock().expect("lock again");
    let start = Instant::now();
    let out = w.run(&["mode", "off"]);
    let waited = start.elapsed();
    lock.unlock().expect("unlock");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("nothing was written"), "{stderr}");
    assert!(waited >= Duration::from_secs(9), "gave up after {waited:?}");
    assert_eq!(
        fs::read_to_string(w.conf().join("mode.json")).expect("mode.json"),
        after
    );
}

/// Polls `rack mode show` until it starts with `want`, for at most `secs`.
fn wait_for_mode(w: &Worker, want: &str, secs: u64) -> String {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        let show = w.ok(&["mode", "show"]);
        if show.starts_with(want) || Instant::now() > end {
            return show;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn timed_modes_expire_on_the_real_clock_and_keep_their_limits() {
    let w = Worker::new("expiry");
    let read = w.pre_tool_use("Read", json!({"file_path": w.work().join("a.txt")}));

    // auto -> off for 2s -> auto, with a limit added during the pause.
    let out = w.ok(&["mode", "off", "--for", "2s"]);
    assert!(out.contains("then auto"), "{out}");
    let (decision, reason) = w.hook(&read);
    assert_eq!(
        (decision.as_str(), reason.contains("mode off")),
        ("deny", true),
        "{reason}"
    );
    w.ok(&["mode", "limit", "add", "net=none"]);
    let show = wait_for_mode(&w, "mode: auto", 10);
    assert!(
        show.starts_with("mode: auto") && show.contains("reason: mode off expired") && show.contains("limit net=none"),
        "{show}"
    );
    assert_eq!(w.hook(&read).0, "allow");
    let fetch = w.pre_tool_use("WebFetch", json!({"url": "https://example.org/"}));
    assert_eq!(w.hook(&fetch).0, "deny", "the limit outlived the expiry");

    // profile -> off for 2s -> back to profile, not to auto.
    w.write_mode(&format!(r#"{{"mode":"profile","set_at":{}}}"#, now()));
    let out = w.ok(&["mode", "off", "--for", "2s"]);
    assert!(out.contains("then profile"), "{out}");
    assert_eq!(w.stored()["then"], "profile");
    let show = wait_for_mode(&w, "mode: profile", 10);
    assert!(show.starts_with("mode: profile"), "{show}");
    let (decision, reason) = w.hook(&read);
    assert_eq!(decision, "deny", "profile without a policy file fails closed");
    assert!(reason.contains("mode profile"), "{reason}");

    // An open that ends this second already reads as auto; one set beyond the skew reads as off.
    let t = now();
    w.write_mode(&format!(r#"{{"mode":"open","set_at":{},"expires_at":{t}}}"#, t - 10));
    assert!(w.ok(&["mode"]).starts_with("mode: auto"));
    let sudo = w.pre_tool_use("Bash", json!({"command": "sudo true"}));
    assert_eq!(w.hook(&sudo).0, "deny", "expired open protects again");
    w.write_mode(&format!(r#"{{"mode":"auto","set_at":{}}}"#, t + 3600));
    let show = w.ok(&["mode"]);
    assert!(show.starts_with("mode: off") && show.contains("future"), "{show}");
}

#[test]
fn hook_input_shapes() {
    let w = Worker::new("shapes");
    let home = w.root.join("home");
    fs::create_dir_all(home.join(".ssh")).expect("ssh");
    fs::create_dir_all(home.join(".claude")).expect("claude");
    fs::write(w.conf().join("rack.conf"), "token = \"x\"\n").expect("conf");
    let work = w.work();
    let conf = w.conf();

    // The input Claude Code 2.1.337 really sent (captured with a tee in front of the hook),
    // fields the hook does not use included.
    let full = json!({
        "session_id": "1e0a9999-df01-4bec-96ea-464de5305546",
        "transcript_path": "/home/u/.claude/projects/x/1e0a9999.jsonl",
        "cwd": work,
        "prompt_id": "05ce63db-8eef-4cc4-894f-c641a6eaa61b",
        "permission_mode": "bypassPermissions",
        "effort": {"level": "medium"},
        "hook_event_name": "PreToolUse",
        "tool_name": "Read",
        "tool_input": {"file_path": work.join("a.txt")},
        "tool_use_id": "toolu_0139McwvvzRWtYZCzHpXz5FJ"
    });
    assert_eq!(w.hook(&full).0, "allow");

    let cases = [
        // Not a usable PreToolUse input: denied, never allowed.
        (
            json!({"hook_event_name": "PreToolUse", "tool_name": "Read", "tool_input": {"file_path": "/x"}}),
            "deny",
        ),
        (
            json!({"hook_event_name": "PostToolUse", "cwd": work, "tool_name": "Bash", "tool_input": {"command": "ls"}}),
            "deny",
        ),
        (
            json!({"hook_event_name": "PreToolUse", "cwd": work, "tool_name": 7, "tool_input": {}}),
            "deny",
        ),
        (
            json!({"hook_event_name": "PreToolUse", "cwd": work, "tool_name": "Bash", "tool_input": null}),
            "deny",
        ),
        (
            json!({"hook_event_name": "PreToolUse", "cwd": work, "tool_name": "Bash", "tool_input": ["ls"]}),
            "deny",
        ),
        (w.pre_tool_use("Bash", json!({"command": ["rm", "-rf", "/"]})), "deny"),
        (w.pre_tool_use("Bash", json!({"description": "no command"})), "deny"),
        (w.pre_tool_use("Read", json!({"path": work.join("a.txt")})), "deny"),
        (
            json!({"hook_event_name": "PreToolUse", "cwd": "work", "tool_name": "Read", "tool_input": {"file_path": "a.txt"}}),
            "deny",
        ),
        // Shapes of real tools, with the fields Claude Code adds.
        (
            w.pre_tool_use(
                "Bash",
                json!({"command": "ls -la > out.txt", "timeout": 5000, "description": "x", "run_in_background": true}),
            ),
            "allow",
        ),
        (
            w.pre_tool_use("Read", json!({"file_path": "a.txt", "offset": 1, "limit": 20})),
            "allow",
        ),
        (
            w.pre_tool_use(
                "MultiEdit",
                json!({"file_path": work.join("a.txt"), "edits": [{"old_string": "a", "new_string": "b"}]}),
            ),
            "allow",
        ),
        (
            w.pre_tool_use(
                "NotebookEdit",
                json!({"notebook_path": home.join(".claude/n.ipynb"), "new_source": "x"}),
            ),
            "deny",
        ),
        (
            w.pre_tool_use("Grep", json!({"pattern": "token", "path": home})),
            "deny",
        ),
        (
            w.pre_tool_use("Grep", json!({"pattern": "token", "path": work})),
            "allow",
        ),
        (
            w.pre_tool_use("Glob", json!({"pattern": format!("{}/.ssh/*", home.display())})),
            "deny",
        ),
        (
            w.pre_tool_use(
                "PowerShell",
                json!({"command": "Get-Content $env:APPDATA\\rack\\rack.conf"}),
            ),
            "deny",
        ),
        (
            w.pre_tool_use(
                "mcp__fs__read_many",
                json!({"opts": {"files": [work.join("a"), conf.join("rack.conf")]}}),
            ),
            "deny",
        ),
        (
            w.pre_tool_use(
                "mcp__fs__read_many",
                json!({"opts": {"files": [work.join("a")]}, "n": 3}),
            ),
            "allow",
        ),
        // Session tools are left to Claude Code: the hook prints nothing.
        (w.pre_tool_use("TodoWrite", json!({"todos": []})), "abstain"),
        (w.pre_tool_use("AskUserQuestion", json!({"questions": []})), "abstain"),
    ];
    for (input, want) in cases {
        let (decision, reason) = w.hook(&input);
        assert_eq!(decision, want, "{input}: {reason}");
    }

    // Bytes that are not one JSON document.
    for raw in [
        &b""[..],
        b"\xef\xbb\xbf{}",
        b"{\"hook_event_name\":\"PreToolUse\"} {}",
        b"\xff\xfe not utf-8",
    ] {
        let (out, code) = w.hook_raw(raw);
        assert_eq!(code, Some(0));
        assert!(out.contains("\"permissionDecision\":\"deny\""), "{raw:?}: {out}");
    }

    // An input larger than the 4 MiB the hook reads is cut, unreadable, and denied: a huge Write
    // fails closed rather than being judged on part of its input.
    let big = w.pre_tool_use(
        "Write",
        json!({"file_path": work.join("big.txt"), "content": "x".repeat(5 << 20)}),
    );
    let (out, code) = w.hook_raw(big.to_string().as_bytes());
    assert_eq!(code, Some(0));
    assert!(out.contains("\"permissionDecision\":\"deny\""), "{out}");
    let small = w.pre_tool_use(
        "Write",
        json!({"file_path": work.join("big.txt"), "content": "x".repeat(1 << 20)}),
    );
    assert_eq!(w.hook(&small).0, "allow");
    assert!(!Path::new(&work.join("big.txt")).exists(), "the hook only decides");
}

/// `RACK_UNATTENDED=1`, which `rack daemon` sets for its `claude` child, adds the background denies
/// on top of any mode, `open` included; without it (or with another value) `open` allows them.
#[test]
fn the_unattended_child_may_not_start_background_commands_in_any_mode() {
    let w = Worker::new("unattended");
    let judge = |mode: &str, var: Option<&str>, command: &str| {
        // `open` needs an expiry.
        let t = now();
        w.write_mode(&format!(
            r#"{{"mode":"{mode}","set_at":{t},"expires_at":{}}}"#,
            t + 3600
        ));
        let mut cmd = w.command(&["policy", "hook"]);
        match var {
            Some(v) => cmd.env("RACK_UNATTENDED", v),
            None => cmd.env_remove("RACK_UNATTENDED"),
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run rack");
        let input = w.pre_tool_use("Bash", json!({"command": command}));
        let _ = child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input.to_string().as_bytes());
        let out = child.wait_with_output().expect("output");
        let v: Value = serde_json::from_slice(&out.stdout).expect("hook prints JSON");
        v["hookSpecificOutput"]["permissionDecision"]
            .as_str()
            .unwrap_or("?")
            .to_owned()
    };
    assert_eq!(judge("open", None, "sleep 600 &"), "allow");
    assert_eq!(judge("open", Some("0"), "nohup ./serve"), "allow");
    for mode in ["open", "auto"] {
        for command in ["sleep 600 &", "nohup ./serve", "setsid ./serve", "echo x | at now"] {
            assert_eq!(judge(mode, Some("1"), command), "deny", "{mode}: {command}");
        }
        assert_eq!(
            judge(mode, Some("1"), "ls -la"),
            "allow",
            "{mode}: a foreground command"
        );
    }
}
