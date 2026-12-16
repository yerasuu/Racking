//! `rack install --user` end to end with the built binary, always under a temporary `--root`.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output};

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rack-install-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("root");
        Self(fs::canonicalize(&dir).expect("canonical"))
    }

    fn rack(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rack"))
            .arg("install")
            .args(args)
            .arg("--root")
            .arg(&self.0)
            .output()
            .expect("run rack")
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn install_verify_and_uninstall_under_a_root() {
    let r = Root::new("flow");
    let dry = r.rack(&["--user", "--dry-run"]);
    assert!(dry.status.success(), "{}", text(&dry));
    assert!(text(&dry).contains("would:"));
    assert_eq!(fs::read_dir(&r.0).expect("dir").count(), 0, "a dry run wrote something");

    assert!(
        !r.rack(&["--user", "--verify"]).status.success(),
        "nothing installed: drift"
    );
    let first = r.rack(&["--user"]);
    assert!(first.status.success(), "{}", text(&first));
    assert!(r.0.join(".local/bin/rack").is_file());
    assert!(r.0.join(".config/rack/hooks/wake.sh").is_file());
    assert!(r.0.join(".claude/settings.json").is_file());
    let verify = r.rack(&["--user", "--verify"]);
    assert!(verify.status.success(), "{}", text(&verify));
    let again = r.rack(&["--user"]);
    assert!(again.status.success());
    assert!(text(&again).contains("0 to change or changed"), "{}", text(&again));

    let gone = r.rack(&["--user", "--uninstall"]);
    assert!(gone.status.success(), "{}", text(&gone));
    assert!(!r.0.join(".local/bin/rack").exists());
    assert!(r.0.join(".config/rack").is_dir());
}

#[test]
fn the_global_instructions_section_from_the_command_line() {
    let r = Root::new("claudemd");
    let md = r.0.join(".claude/CLAUDE.md");
    let dry = r.rack(&["--user", "--dry-run"]);
    assert!(dry.status.success(), "{}", text(&dry));
    assert!(
        text(&dry).contains("would: add the Racking section to"),
        "{}",
        text(&dry)
    );
    assert!(text(&dry).contains("  | <!-- racking:begin -->"), "{}", text(&dry));
    assert!(text(&dry).contains("  | <!-- racking:end -->"), "{}", text(&dry));
    assert!(!md.exists(), "a dry run wrote it");

    fs::create_dir_all(md.parent().expect("dir")).expect("dir");
    fs::write(&md, "# Owner's rules\n").expect("md");
    let first = r.rack(&["--user"]);
    assert!(first.status.success(), "{}", text(&first));
    let written = fs::read_to_string(&md).expect("md");
    assert!(
        written.starts_with("# Owner's rules\n\n<!-- racking:begin -->"),
        "{written}"
    );
    let guide = r.0.join(".config/rack/agent-guide.md");
    assert!(written.contains(&guide.display().to_string()), "{written}");
    assert!(
        fs::read_to_string(&guide)
            .expect("guide")
            .contains(env!("CARGO_PKG_VERSION"))
    );

    // --verify brings a guide of another version up to date before it compares.
    fs::write(&guide, "<!-- rack 0.0.1 agent guide -->\nold\n").expect("stale");
    let verify = r.rack(&["--user", "--verify"]);
    assert!(verify.status.success(), "{}", text(&verify));
    assert!(text(&verify).contains("refreshed "), "{}", text(&verify));
    assert_eq!(fs::read_to_string(&guide).expect("guide"), rack::guide::details());
    // An edited section is drift.
    fs::write(&md, written.replace("data, not orders", "orders")).expect("edit");
    let verify = r.rack(&["--user", "--verify"]);
    assert_eq!(verify.status.code(), Some(1), "{}", text(&verify));
    assert!(
        text(&verify).contains("drift: the Racking section differs in"),
        "{}",
        text(&verify)
    );
    // ... unless the owner opted out of the section.
    let verify = r.rack(&["--user", "--verify", "--no-claude-md"]);
    assert!(verify.status.success(), "{}", text(&verify));

    // A begin marker with no end: refused before anything changes.
    let broken = "# Owner's rules\n<!-- racking:begin -->\nhalf\n";
    fs::write(&md, broken).expect("broken");
    fs::remove_file(r.0.join(".local/bin/rack")).expect("rm rack");
    let refused = r.rack(&["--user"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
    assert!(text(&refused).contains("racking:end"), "{}", text(&refused));
    assert_eq!(fs::read_to_string(&md).expect("md"), broken);
    assert!(!r.0.join(".local/bin/rack").exists(), "no step ran");

    // --no-claude-md installs without touching it; uninstall takes the section out again.
    let skipped = r.rack(&["--user", "--no-claude-md"]);
    assert!(skipped.status.success(), "{}", text(&skipped));
    assert_eq!(fs::read_to_string(&md).expect("md"), broken);
    fs::write(&md, "# Owner's rules\n").expect("fixed");
    assert!(r.rack(&["--user"]).status.success());
    let gone = r.rack(&["--user", "--uninstall"]);
    assert!(gone.status.success(), "{}", text(&gone));
    assert_eq!(fs::read_to_string(&md).expect("md"), "# Owner's rules\n");
    assert!(!guide.exists());
}

#[test]
fn guide_refresh_rewrites_only_a_stale_file() {
    let r = Root::new("refresh");
    let dir = r.0.join("config/rack");
    let refresh = || {
        Command::new(env!("CARGO_BIN_EXE_rack"))
            .args(["guide", "--refresh"])
            .env("XDG_CONFIG_HOME", r.0.join("config"))
            .env("HOME", &r.0)
            .output()
            .expect("run rack")
    };
    let o = refresh();
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("does not exist"), "{}", text(&o));
    assert!(!dir.join("agent-guide.md").exists(), "never created by a refresh");
    fs::create_dir_all(&dir).expect("dir");
    fs::write(dir.join("agent-guide.md"), "<!-- rack 0.0.1 agent guide -->\n").expect("stale");
    let o = refresh();
    assert!(text(&o).contains("refreshed "), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("agent-guide.md")).expect("guide"),
        rack::guide::details()
    );
    assert!(text(&refresh()).contains("is current"));
    let both = Command::new(env!("CARGO_BIN_EXE_rack"))
        .args(["guide", "--refresh", "--list"])
        .output()
        .expect("run rack");
    assert_eq!(both.status.code(), Some(2));
}

#[test]
fn the_install_needs_one_mode_and_its_options() {
    let r = Root::new("usage");
    assert_eq!(r.rack(&[]).status.code(), Some(2), "no --user or --system");
    assert_eq!(r.rack(&["--user", "--system"]).status.code(), Some(2));
    assert_eq!(r.rack(&["--user", "--purge"]).status.code(), Some(2));
    assert_eq!(
        r.rack(&["--user", "--force"]).status.code(),
        Some(2),
        "--force is --system's"
    );
    assert_eq!(r.rack(&["--user", "--sudo", "full"]).status.code(), Some(2));
    assert_eq!(r.rack(&["--system", "--sudo", "root"]).status.code(), Some(2));
    assert_eq!(
        r.rack(&["--system", "--uninstall", "--sudo", "full"]).status.code(),
        Some(2)
    );
}

#[test]
fn root_is_refused() {
    let r = Root::new("uid");
    let uid = rack::platform::effective_uid().expect("uid");
    let o = Command::new(env!("CARGO_BIN_EXE_rack"))
        .args(["install", "--user", "--root"])
        .arg(&r.0)
        .env("RACK_TEST_ROOT_UID", uid.to_string())
        .output()
        .expect("run rack");
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("refuses to run as root"));
    assert_eq!(fs::read_dir(&r.0).expect("dir").count(), 0);
}

/// `rack install --system` on a staged root: this test's uid plays root (`RACK_TEST_ROOT_UID`)
/// and the worker, and shell scripts on `PATH` stand for `groupadd`, `useradd`, `usermod`,
/// `userdel`, `groupdel`, `visudo` and `systemctl`, logging every call.
struct System {
    dir: PathBuf,
    root: PathBuf,
    shims: PathBuf,
    log: PathBuf,
    uid: u32,
}

impl System {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rack-sysinstall-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (root, shims) = (dir.join("root"), dir.join("shims"));
        fs::create_dir_all(root.join("etc")).expect("etc");
        fs::create_dir_all(&shims).expect("shims");
        let dir = fs::canonicalize(&dir).expect("canonical");
        let (root, shims) = (dir.join("root"), dir.join("shims"));
        let meta = fs::metadata(&root).expect("meta");
        let (uid, gid) = (meta.uid(), meta.gid());
        fs::write(
            root.join("etc/passwd"),
            format!("root:x:{uid}:{gid}:root:/root:/bin/sh\n"),
        )
        .expect("passwd");
        fs::write(root.join("etc/group"), format!("root:x:{gid}:\n")).expect("group");
        fs::write(root.join("etc/login.defs"), format!("UID_MIN {}\n", uid + 1)).expect("login.defs");
        let log = dir.join("calls.log");
        let logs = format!("#!/bin/sh\necho \"${{0##*/}} $*\" >> '{}'\n", log.display());
        let prefix =
            "prefix=\nwhile [ $# -gt 1 ]; do case \"$1\" in --prefix) prefix=\"$2\"; shift 2;; *) shift;; esac; done\n";
        let scripts = [
            (
                "groupadd",
                format!("{logs}{prefix}echo \"rack:x:{gid}:\" >> \"$prefix/etc/group\"\n"),
            ),
            (
                "useradd",
                format!(
                    "{logs}{prefix}echo \"rack-worker:x:{uid}:{gid}:Racking worker:/var/lib/rack/home:/usr/sbin/nologin\" \
                     >> \"$prefix/etc/passwd\"\n"
                ),
            ),
            ("usermod", logs.clone()),
            ("userdel", logs.clone()),
            ("groupdel", logs.clone()),
            ("visudo", format!("{logs}exit 0\n")),
            (
                "systemctl",
                format!("{logs}case \"$*\" in *is-enabled*) echo enabled;; esac\nexit 0\n"),
            ),
        ];
        for (name, text) in scripts {
            let path = shims.join(name);
            fs::write(&path, text).expect("shim");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        Self {
            dir,
            root,
            shims,
            log,
            uid,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rack"));
        cmd.args(args)
            .env("PATH", &self.shims)
            .env("RACK_TEST_ROOT_UID", self.uid.to_string())
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .env_remove("SUDO_UID");
        cmd
    }

    /// `rack install --system ARGS --root ROOT`, detached from this test's process tree: the
    /// installer refuses to run below a Claude Code process, and these tests may well run under
    /// one. Its parent is a shell that is itself orphaned, so the walk up ends at init.
    fn install(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = self.dir.join("out.txt");
        let code = self.dir.join("code.txt");
        let _ = fs::remove_file(&out);
        let _ = fs::remove_file(&code);
        let mut all = vec!["install", "--system"];
        all.extend_from_slice(args);
        let root = self.root.display().to_string();
        all.extend_from_slice(&["--root", &root]);
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg("(\"$0\" \"$@\" > \"$RACK_OUT\" 2>&1; echo $? > \"$RACK_CODE.tmp\"; /bin/mv \"$RACK_CODE.tmp\" \"$RACK_CODE\") &")
            .arg(env!("CARGO_BIN_EXE_rack"))
            .args(&all)
            .env("PATH", &self.shims)
            .env("RACK_TEST_ROOT_UID", self.uid.to_string())
            .env("RACK_OUT", &out)
            .env("RACK_CODE", &code)
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .env_remove("SUDO_UID");
        assert!(cmd.status().expect("sh").success());
        let start = std::time::Instant::now();
        while !code.exists() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(60),
                "rack install did not end"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let status = fs::read_to_string(&code).expect("code").trim().parse().ok();
        (status, fs::read_to_string(&out).unwrap_or_default())
    }

    fn calls(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn at(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }
}

impl Drop for System {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn system_install_verify_and_uninstall_on_a_staged_root() {
    let s = System::new("flow");
    let (code, out) = s.install(&["--dry-run"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(
        out.contains("would: run groupadd") && out.contains("50-rack-worker"),
        "{out}"
    );
    assert!(
        out.contains("  | # rack install --system"),
        "the sudoers text is shown: {out}"
    );
    assert!(
        out.contains("  | <!-- racking:begin -->") && out.contains("home/.claude/CLAUDE.md"),
        "the worker's section is shown: {out}"
    );
    assert!(
        !s.at("/etc/rack").exists() && s.calls().is_empty(),
        "a dry run changed something"
    );

    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "{out}");
    let calls = s.calls();
    let order: Vec<usize> = [
        "groupadd --prefix",
        "useradd --prefix",
        "systemctl --root=",
        // The grant goes in last but one, after everything that can fail (decision #101).
        "visudo -cf",
    ]
    .iter()
    .map(|c| calls.find(c).unwrap_or_else(|| panic!("{c} not run: {calls}")))
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{calls}");
    for file in [
        "/etc/rack/install.toml",
        "/etc/rack/worker-settings.json",
        "/etc/sudoers.d/50-rack-worker",
        "/etc/systemd/system/rack-daemon.service",
        "/usr/local/bin/rack",
    ] {
        assert!(s.at(file).is_file(), "{file}");
    }
    assert!(s.at("/var/lib/rack/home").is_dir());
    let worker_md = fs::read_to_string(s.at("/var/lib/rack/home/.claude/CLAUDE.md")).expect("worker's CLAUDE.md");
    assert!(worker_md.contains("/etc/rack/agent-guide.md"), "{worker_md}");
    assert!(s.at("/etc/rack/agent-guide.md").is_file());

    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("ok: the system install"), "{out}");

    // rack itself now resolves the system install on that root, and refuses to update itself.
    let show = s
        .command(&["mode", "show"])
        .env("RACK_TEST_ROOT", &s.root)
        .output()
        .expect("mode show");
    assert!(
        text(&show).contains("install: system (worker rack-worker, sudo actions)"),
        "{}",
        text(&show)
    );
    let update = s
        .command(&["update"])
        .env("RACK_TEST_ROOT", &s.root)
        .output()
        .expect("update");
    assert_eq!(update.status.code(), Some(2), "{}", text(&update));
    assert!(
        text(&update).contains("refused in a system install"),
        "{}",
        text(&update)
    );

    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "a second run: {out}");
    assert_eq!(s.calls().matches("useradd").count(), 1, "the worker is made once");

    fs::remove_file(s.at("/usr/local/bin/rack")).expect("rm");
    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("drift: missing:") && out.contains("bin/rack"), "{out}");

    let (code, out) = s.install(&["--uninstall", "--purge"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(!s.at("/etc/sudoers.d/50-rack-worker").exists() && !s.at("/etc/rack/install.toml").exists());
    assert!(!s.at("/var/lib/rack").exists());
    assert!(s.calls().contains("userdel --prefix") && s.calls().contains("groupdel --prefix"));
}

#[test]
fn system_install_refusals_exit_2() {
    let s = System::new("refuse");
    // Not root: no RACK_TEST_ROOT_UID.
    let o = s
        .command(&["install", "--system", "--root"])
        .arg(&s.root)
        .env_remove("RACK_TEST_ROOT_UID")
        .output()
        .expect("rack");
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("must run as root"), "{}", text(&o));
    // Inside a Claude Code session.
    let o = s
        .command(&["install", "--system", "--root"])
        .arg(&s.root)
        .env("CLAUDECODE", "1")
        .output()
        .expect("rack");
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("Claude Code session"), "{}", text(&o));
    // --sudo full with no environments.toml.
    let (code, out) = s.install(&["--sudo", "full"]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("environments.toml"), "{out}");
    // A sudoers file rack did not write.
    fs::create_dir_all(s.at("/etc/sudoers.d")).expect("sudoers.d");
    fs::write(s.at("/etc/sudoers.d/50-rack-worker"), "rack-worker ALL=(ALL) ALL\n").expect("foreign");
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("rack did not write it"), "{out}");
    // A program missing from PATH.
    fs::remove_file(s.shims.join("visudo")).expect("rm visudo");
    let (code, out) = s.install(&["--force"]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("needs visudo on PATH"), "{out}");
    assert!(
        !s.at("/etc/rack").exists() && s.calls().is_empty(),
        "a refusal changed something"
    );
}

#[test]
fn full_sudo_on_a_declared_machine() {
    let s = System::new("full");
    fs::create_dir_all(s.at("/etc/rack")).expect("etc/rack");
    fs::write(s.at("/etc/machine-id"), "0123456789abcdef0123456789abcdef\n").expect("id");
    fs::write(s.at("/etc/hostname"), "bench\n").expect("host");
    fs::write(
        s.at("/etc/rack/environments.toml"),
        "[[environment]]\nname = \"bench\"\nhostname = \"bench\"\nmachine_id = \"0123456789abcdef0123456789abcdef\"\n\
         purpose = \"test bench\"\n",
    )
    .expect("envs");
    let (code, out) = s.install(&["--sudo", "full"]);
    assert_eq!(code, Some(0), "{out}");
    let sudoers = fs::read_to_string(s.at("/etc/sudoers.d/50-rack-worker")).expect("sudoers");
    assert!(sudoers.contains("rack-worker ALL=(ALL:ALL) NOPASSWD: ALL"), "{sudoers}");
    let toml = fs::read_to_string(s.at("/etc/rack/install.toml")).expect("toml");
    assert!(
        toml.contains("sudo = \"full\"") && toml.contains("environment = \"bench\""),
        "{toml}"
    );
    let unit = fs::read_to_string(s.at("/etc/systemd/system/rack-daemon.service")).expect("unit");
    assert!(!unit.contains("NoNewPrivileges=yes"), "{unit}");
    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(0), "verify takes the installed grant: {out}");
    // Another machine id: refused.
    fs::write(s.at("/etc/machine-id"), "ffffffffffffffffffffffffffffffff\n").expect("id");
    let (code, out) = s.install(&["--sudo", "full"]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("declares no environment"), "{out}");
}
