//! The system install as the built `crew` resolves it, on a fabricated `/` under `CREW_TEST_ROOT`
//! owned by this test's uid (`CREW_TEST_ROOT_UID`), since a test cannot make root's files. Both
//! variables work only in a debug build; under `--release` the same runs show the user install.
//! Nothing here touches the real `/etc`: `.cargo/config.toml` points every other test's
//! `CREW_TEST_ROOT` at a directory that does not exist.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MACHINE_ID: &str = "0123456789abcdef0123456789abcdef";

struct Tree {
    root: PathBuf,
    uid: u32,
}

impl Tree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("crew-system-layout-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("etc/crew")).expect("etc");
        fs::create_dir_all(root.join("home")).expect("home");
        let root = fs::canonicalize(&root).expect("canonical");
        for d in [&root, &root.join("etc"), &root.join("etc/crew")] {
            chmod(d, 0o755);
        }
        fs::write(root.join("etc/hostname"), "rtx\n").expect("hostname");
        fs::write(root.join("etc/machine-id"), format!("{MACHINE_ID}\n")).expect("machine-id");
        let uid = fs::metadata(&root).expect("root").uid();
        Self { root, uid }
    }

    fn install(&self, worker_uid: u32, extra: &str) {
        let text = format!(
            "version = 1\nmode = \"system\"\nworker_user = \"crew-worker\"\nworker_uid = {worker_uid}\n\
             installed_at = 2026-12-15T18:00:00Z\ninstaller_version = \"0.3.0\"\n{extra}"
        );
        self.root_file("etc/crew/install.toml", &text);
    }

    fn root_file(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::write(&path, text).expect("write");
        chmod(&path, 0o644);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_crew"));
        cmd.args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.join("home"))
            .env("CREW_TEST_ROOT", &self.root)
            .env("CREW_TEST_ROOT_UID", self.uid.to_string())
            // Honoured by the user install, ignored by the system one.
            .env("CREW_URL", "http://127.0.0.1:9")
            .env("CREW_TOKEN", "from-the-environment")
            .stdin(Stdio::null());
        cmd
    }

    fn crew(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run crew")
    }

    fn show(&self) -> String {
        let out = self.crew(&["mode", "show"]);
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

fn line<'a>(text: &'a str, start: &str) -> &'a str {
    text.lines().find(|l| l.starts_with(start)).unwrap_or("")
}

#[test]
fn the_cargo_config_keeps_tests_off_the_real_etc() {
    if !cfg!(debug_assertions) {
        return;
    }
    let root = std::env::var_os("CREW_TEST_ROOT").expect("set by .cargo/config.toml");
    let root = PathBuf::from(root);
    assert!(root.is_absolute() && root != Path::new("/"), "{}", root.display());
    assert!(!root.join("etc/crew/install.toml").exists());
    let out = Command::new(env!("CARGO_BIN_EXE_crew"))
        .args(["mode", "show"])
        .env("HOME", std::env::temp_dir().join("crew-system-layout-no-home"))
        .env(
            "XDG_CONFIG_HOME",
            std::env::temp_dir().join("crew-system-layout-no-home"),
        )
        .output()
        .expect("crew");
    assert_eq!(line(&String::from_utf8_lossy(&out.stdout), "install:"), "install: user");
}

#[test]
fn the_worker_gets_the_system_install_and_ignores_its_environment() {
    let t = Tree::new("worker");
    t.install(t.uid, "sudo = \"actions\"\n");
    let show = t.show();
    if !cfg!(debug_assertions) {
        assert_eq!(
            line(&show, "install:"),
            "install: user",
            "a release build ignores the test root"
        );
        return;
    }
    assert!(
        show.starts_with("mode: off\n"),
        "no mode.json is off in a system install: {show}"
    );
    assert!(line(&show, "reason:").contains("does not exist"), "{show}");
    assert_eq!(line(&show, "overlay:"), "overlay: none", "{show}");
    assert_eq!(
        line(&show, "install:"),
        "install: system (worker crew-worker, sudo actions)",
        "{show}"
    );
    // CREW_URL and CREW_TOKEN are set, but only root's crew.conf counts, and there is none.
    let out = t.crew(&["whoami"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains(&t.root.join("etc/crew/crew.conf").display().to_string()),
        "{err}"
    );
    // The worker's state directory belongs to the installer: crew never creates it.
    let out = t.crew(&["policy", "init", "--workdir", "/tmp/crew-system-layout-work"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("only the installer creates"), "{err}");
    assert!(!t.root.join("var").exists(), "nothing created");
    assert!(!t.root.join("etc/crew/policy.toml").exists());
}

#[test]
fn another_uid_on_the_machine_keeps_the_user_install() {
    if !cfg!(debug_assertions) {
        return;
    }
    let t = Tree::new("other");
    t.install(t.uid + 1, "sudo = \"actions\"\n");
    assert_eq!(line(&t.show(), "install:"), "install: user");
}

#[test]
fn full_sudo_needs_this_machine_declared_and_unexpired() {
    if !cfg!(debug_assertions) {
        return;
    }
    let t = Tree::new("full");
    t.install(t.uid, "sudo = \"full\"\nenvironment = \"rtx\"\n");
    let declared = |expires: &str| {
        t.root_file(
            "etc/crew/environments.toml",
            &format!(
                "[[environment]]\nname = \"rtx\"\nhostname = \"rtx\"\nmachine_id = \"{MACHINE_ID}\"\n\
                 purpose = \"disposable test bench\"\n{expires}"
            ),
        );
    };
    let show = t.show();
    assert_eq!(
        line(&show, "install:"),
        "install: system (worker crew-worker, sudo actions, environment rtx)",
        "no environments.toml: {show}"
    );
    assert!(
        line(&show, "sudo:").starts_with("sudo: full refused (cannot inspect "),
        "{show}"
    );
    declared("");
    let show = t.show();
    assert_eq!(
        line(&show, "install:"),
        "install: system (worker crew-worker, sudo full, environment rtx)",
        "{show}"
    );
    assert_eq!(line(&show, "sudo:"), "", "{show}");
    declared("expires = 2020-01-01\n");
    let show = t.show();
    assert!(line(&show, "install:").contains("sudo actions"), "{show}");
    assert_eq!(
        line(&show, "sudo:"),
        "sudo: full refused (environment `rtx` expired after 2020-01-01), so actions only"
    );
    declared("");
    fs::write(t.root.join("etc/machine-id"), "ffffffffffffffffffffffffffffffff\n").expect("id");
    let show = t.show();
    assert!(line(&show, "sudo:").contains("machine-id does not"), "{show}");
}

#[test]
fn a_broken_install_is_mode_off_everywhere() {
    if !cfg!(debug_assertions) {
        return;
    }
    let t = Tree::new("broken");
    t.install(t.uid, "sudo = \"actions\"\n");
    chmod(&t.root.join("etc/crew/install.toml"), 0o666);
    let show = t.show();
    assert!(show.starts_with("mode: off\n"), "{show}");
    let install = line(&show, "install:");
    assert!(
        install.starts_with("install: BROKEN (")
            && install.ends_with("has mode 666: group and others may not write it (chmod go-w)): mode off"),
        "{show}"
    );
    let out = t.crew(&["whoami"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("install: BROKEN ("));
    assert!(String::from_utf8_lossy(&out.stderr).contains("the system install is broken"));
    // The hook denies even what `off` lets through: with no trusted place, nothing can be audited.
    let mut child = t
        .command(&["policy", "hook"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("hook");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(br#"{"tool_name":"Bash","tool_input":{"command":"crew whoami"}}"#)
        .expect("write");
    let out = child.wait_with_output().expect("hook output");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("\"permissionDecision\":\"deny\"") && text.contains("the system install is broken"),
        "{text}"
    );
    // An unparsable file is broken the same way.
    t.install(t.uid, "sudo = \"actions\"\nsudoers = \"ALL\"\n");
    assert!(line(&t.show(), "install:").contains("unknown field"));
}

#[test]
fn root_sets_the_owners_mode_and_the_worker_only_narrows_it() {
    if !cfg!(debug_assertions) {
        return;
    }
    // This test's uid is both the test root and the worker, so `crew` runs as root here; the
    // worker's refusals are unit tests (`policy::mode_store`, `mode_cmd`).
    let t = Tree::new("mode-store");
    t.install(t.uid, "sudo = \"actions\"\n");
    let state = t.root.join("var/lib/crew");
    fs::create_dir_all(&state).expect("state dir");
    chmod(&state, 0o700);
    let run = |args: &[&str]| {
        let out = t.crew(args);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.code(), Some(0), "{args:?}: {text}");
        text
    };
    // Only changes that tighten run here: this test may itself run inside Claude Code.
    run(&["mode", "off"]);
    let mode_json = t.root.join("etc/crew/mode.json");
    assert_eq!(fs::metadata(&mode_json).expect("mode.json").mode() & 0o777, 0o644);
    assert!(t.show().starts_with("mode: off\n"));
    t.root_file(
        "etc/crew/mode.json",
        r#"{"mode":"supervised","set_at":1,"limits":[{"kind":"net","values":["none"]}]}"#,
    );
    let show = t.show();
    assert!(show.starts_with("mode: supervised\n"), "{show}");
    assert_eq!(line(&show, "overlay:"), "overlay: none", "{show}");
    let audit = fs::read_to_string(state.join("policy-audit.log")).expect("audit");
    assert!(audit.contains(r#""decision":"set""#), "{audit}");
    assert_eq!(
        fs::metadata(state.join("policy-audit.log")).expect("audit").uid(),
        t.uid
    );

    let err = t.crew(&["mode", "narrow", "auto"]);
    assert_eq!(err.status.code(), Some(1), "auto does not narrow supervised");
    run(&["mode", "narrow", "profile"]);
    assert!(t.show().starts_with("mode: profile\n"));
    assert!(!state.join("limits.json").exists(), "root narrows the owner's file");

    // The worker's overlay, written by hand as the worker would: off narrows everything.
    fs::write(
        state.join("limits.json"),
        r#"{"mode":"off","limits":[{"kind":"tools-deny","values":["WebSearch"]}],"set_at":1}"#,
    )
    .expect("overlay");
    chmod(&state.join("limits.json"), 0o600);
    let show = t.show();
    assert!(show.starts_with("mode: off\n"), "{show}");
    assert_eq!(
        line(&show, "overlay:"),
        "overlay: narrowing (mode off; limits tools-deny=WebSearch)",
        "{show}"
    );
    chmod(&state.join("limits.json"), 0o666);
    let show = t.show();
    assert!(
        show.starts_with("mode: profile\n"),
        "an overlay others may write is ignored: {show}"
    );
    assert!(line(&show, "overlay:").starts_with("overlay: ignored ("), "{show}");
    assert!(show.contains("crew: warning: "), "{show}");
    chmod(&state.join("limits.json"), 0o600);

    // Root's next change folds the overlay in and removes it.
    run(&["mode", "limit", "add", "run-deny=curl"]);
    assert!(!state.join("limits.json").exists());
    let show = t.show();
    assert!(show.starts_with("mode: off\n"), "{show}");
    let limits = run(&["mode", "limit", "list"]);
    for l in ["net=none", "tools-deny=WebSearch", "run-deny=curl"] {
        assert!(limits.contains(l), "{limits}");
    }
    // A mode.json that is not root's file is off.
    chmod(&mode_json, 0o664);
    let show = t.show();
    assert!(show.starts_with("mode: off\n"), "{show}");
    assert!(line(&show, "reason:").contains("chmod go-w"), "{show}");
}

/// Root (this test's uid stands for it and the worker) runs only the owner's commands; the rest
/// would write into the worker's state directory, which the worker can fill with links.
#[test]
fn root_runs_only_the_owners_commands() {
    if !cfg!(debug_assertions) {
        return;
    }
    let t = Tree::new("root-guard");
    t.install(t.uid, "sudo = \"actions\"\n");
    for args in [
        &["inbox"][..],
        &["session", "register"],
        &["policy", "decide", "j1", "allow"],
        &["daemon", "--trust-instructions"],
        &["listen"],
    ] {
        let out = t.crew(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(
            err.contains("does not run as root in a system install"),
            "{args:?}: {err}"
        );
        assert!(err.contains("sudo -u crew-worker crew"), "{args:?}: {err}");
    }
    assert!(!t.root.join("var").exists(), "nothing written for the worker");
    // The owner's side still runs.
    assert!(line(&t.show(), "install:").starts_with("install: system ("));
    let out = t.crew(&["root", "list"]);
    assert_ne!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
}

/// A sudoers drop-in that still grants everything while the install is cut to actions: sudo obeys
/// the file, not crew, so `mode show` says so loudly.
#[test]
fn a_full_sudoers_left_under_actions_is_shouted() {
    if !cfg!(debug_assertions) {
        return;
    }
    let t = Tree::new("overgrant");
    t.install(t.uid, "sudo = \"actions\"\n");
    assert!(!t.show().contains("WARNING:"));
    fs::create_dir_all(t.root.join("etc/sudoers.d")).expect("sudoers.d");
    chmod(&t.root.join("etc/sudoers.d"), 0o755);
    t.root_file(
        "etc/sudoers.d/50-crew-worker",
        "# crew install --system\ncrew-worker ALL=(ALL:ALL) NOPASSWD: ALL\n",
    );
    let show = t.show();
    let warning = line(&show, "WARNING:");
    assert!(
        warning.contains("NOPASSWD: ALL") && warning.contains("sudo crew install --system --sudo actions"),
        "{show}"
    );
}

/// `sudo crew guide --refresh` (and root's updater, which runs it): root rewrites the Crewwire
/// section of the worker's own instructions through the checked walk, and refuses a hard link.
/// The worker's own daemon only reporting it is a unit test (`install::claude_md`), since this
/// test's uid is both root and the worker here.
#[test]
fn root_refreshes_the_section_in_the_workers_instructions() {
    if !cfg!(debug_assertions) {
        return;
    }
    let t = Tree::new("refresh-section");
    t.install(t.uid, "sudo = \"actions\"\n");
    let gid = fs::metadata(&t.root).expect("root").gid();
    fs::write(
        t.root.join("etc/passwd"),
        format!(
            "root:x:{0}:{gid}::/root:/bin/sh\ncrew-worker:x:{0}:{gid}::/var/lib/crew/home:/usr/sbin/nologin\n",
            t.uid
        ),
    )
    .expect("passwd");
    fs::write(t.root.join("etc/group"), format!("root:x:{gid}:\ncrew:x:{gid}:\n")).expect("group");
    let state = t.root.join("var/lib/crew");
    let md = state.join("home/.claude/CLAUDE.md");
    fs::create_dir_all(md.parent().expect("dir")).expect("dir");
    chmod(&state, 0o700);
    let stale = "worker notes\n\n<!-- crewwire:begin -->\nold wording\n<!-- crewwire:end -->\ntail\n";
    fs::write(&md, stale).expect("md");
    chmod(&md, 0o600);
    let out = t.crew(&["guide", "--refresh"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("agent-guide.md does not exist"), "{text}");
    assert!(text.contains("replaced the Crewwire section in "), "{text}");
    let new = fs::read_to_string(&md).expect("md");
    assert!(
        new.starts_with("worker notes\n\n<!-- crewwire:begin -->\n## Crewwire\n")
            && new.ends_with("<!-- crewwire:end -->\ntail\n"),
        "{new}"
    );
    assert!(
        new.contains("/etc/crew/agent-guide.md"),
        "the real path, not the staging one: {new}"
    );
    assert_eq!(fs::metadata(&md).expect("md").mode() & 0o777, 0o600);
    let again = t.crew(&["guide", "--refresh"]);
    assert!(String::from_utf8_lossy(&again.stdout).contains("is current"));
    // A hard-linked file: refused with a line, neither name written.
    let other = t.root.join("other");
    fs::write(&other, stale).expect("other");
    fs::remove_file(&md).expect("rm");
    fs::hard_link(&other, &md).expect("hard link");
    let out = t.crew(&["guide", "--refresh"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(
        text.contains("the Crewwire section was not refreshed") && text.contains("other hard links"),
        "{text}"
    );
    assert_eq!(fs::read_to_string(&other).expect("other"), stale);
}
