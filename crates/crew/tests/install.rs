//! `crew install --user` end to end with the built binary, always under a temporary `--root`.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output};

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("crew-install-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("root");
        Self(fs::canonicalize(&dir).expect("canonical"))
    }

    fn crew(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_crew"))
            .arg("install")
            .args(args)
            .arg("--root")
            .arg(&self.0)
            .output()
            .expect("run crew")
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
    let dry = r.crew(&["--user", "--dry-run"]);
    assert!(dry.status.success(), "{}", text(&dry));
    assert!(text(&dry).contains("would:"));
    assert_eq!(fs::read_dir(&r.0).expect("dir").count(), 0, "a dry run wrote something");

    assert!(
        !r.crew(&["--user", "--verify"]).status.success(),
        "nothing installed: drift"
    );
    let first = r.crew(&["--user"]);
    assert!(first.status.success(), "{}", text(&first));
    assert!(r.0.join(".local/bin/crew").is_file());
    assert!(r.0.join(".config/crew/hooks/wake.sh").is_file());
    assert!(r.0.join(".claude/settings.json").is_file());
    let verify = r.crew(&["--user", "--verify"]);
    assert!(verify.status.success(), "{}", text(&verify));
    let again = r.crew(&["--user"]);
    assert!(again.status.success());
    assert!(text(&again).contains("0 to change or changed"), "{}", text(&again));

    let gone = r.crew(&["--user", "--uninstall"]);
    assert!(gone.status.success(), "{}", text(&gone));
    assert!(!r.0.join(".local/bin/crew").exists());
    assert!(r.0.join(".config/crew").is_dir());
}

#[test]
fn the_install_renames_the_old_variables_in_the_shell_startup_files() {
    let r = Root::new("shell");
    let rc = r.0.join(".bashrc");
    let old = "export RACK_CONFIG=\"$HOME/.config/rack/rack.conf\"\nexport RACK_TOKEN=s3cr3t\nunset RACK_URL\n";
    fs::write(&rc, old).expect("rc");
    fs::set_permissions(&rc, fs::Permissions::from_mode(0o600)).expect("mode");
    let conf = r.0.join(".config/crew/crew.conf");
    fs::create_dir_all(conf.parent().expect("dir")).expect("dir");
    fs::write(&conf, "token = \"t\"\n").expect("conf");

    let dry = r.crew(&["--user", "--dry-run"]);
    assert!(dry.status.success(), "{}", text(&dry));
    let out = text(&dry);
    assert!(out.contains("would: rename the old RACK_* variables set in "), "{out}");
    assert!(
        out.contains("todo: ") && out.contains(".bashrc:3: RACK_URL is set in a way"),
        "{out}"
    );
    assert!(!out.contains("s3cr3t"), "{out}");
    assert_eq!(fs::read_to_string(&rc).expect("rc"), old, "a dry run wrote it");

    let first = r.crew(&["--user"]);
    assert!(first.status.success(), "{}", text(&first));
    assert!(
        text(&first).contains("done: rename the old RACK_* variables set in "),
        "{}",
        text(&first)
    );
    assert_eq!(
        fs::read_to_string(&rc).expect("rc"),
        "export CREW_CONFIG=\"$HOME/.config/crew/crew.conf\"\nexport CREW_TOKEN=s3cr3t\nunset RACK_URL\n"
    );
    assert_eq!(
        fs::read_to_string(r.0.join(".bashrc.before-crew")).expect("backup"),
        old
    );
    assert_eq!(fs::metadata(&rc).expect("rc").permissions().mode() & 0o777, 0o600);
    let verify = r.crew(&["--user", "--verify"]);
    assert!(verify.status.success(), "{}", text(&verify));
    assert!(text(&verify).contains("note: ") && text(&verify).contains(".bashrc:3: RACK_URL"));

    // Drift: an old line put back is reported by --verify and renamed by the next install.
    fs::write(&rc, "export RACK_REPO=r\n").expect("rc");
    let verify = r.crew(&["--user", "--verify"]);
    assert!(!verify.status.success(), "{}", text(&verify));
    assert!(
        text(&verify).contains("1 old RACK_* variable(s) to rename in "),
        "{}",
        text(&verify)
    );
    assert!(r.crew(&["--user"]).status.success());
    assert_eq!(fs::read_to_string(&rc).expect("rc"), "export CREW_REPO=r\n");
    assert_eq!(
        fs::read_to_string(r.0.join(".bashrc.before-crew")).expect("backup"),
        old
    );
}

#[test]
fn guide_refresh_renames_the_old_variables_and_is_quiet_after() {
    let r = Root::new("refresh-shell");
    let fish = r.0.join(".config/fish/config.fish");
    fs::create_dir_all(fish.parent().expect("dir")).expect("dir");
    fs::write(&fish, "set -gx RACK_URL http://127.0.0.1:1\r\n").expect("fish");
    let o = refresh_in(&r);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(out.lines().count(), 3, "{out}");
    assert!(out.contains("config.fish: renamed 1 old variable(s) to their CREW_* names, line 1 (RACK_URL)"));
    assert!(!out.contains("127.0.0.1"), "{out}");
    assert_eq!(
        fs::read_to_string(&fish).expect("fish"),
        "set -gx CREW_URL http://127.0.0.1:1\r\n"
    );
    let o = refresh_in(&r);
    assert_eq!(String::from_utf8_lossy(&o.stdout).lines().count(), 2, "{}", text(&o));
}

#[test]
fn the_global_instructions_section_from_the_command_line() {
    let r = Root::new("claudemd");
    let md = r.0.join(".claude/CLAUDE.md");
    let dry = r.crew(&["--user", "--dry-run"]);
    assert!(dry.status.success(), "{}", text(&dry));
    assert!(
        text(&dry).contains("would: add the Crewwire section to"),
        "{}",
        text(&dry)
    );
    assert!(text(&dry).contains("  | <!-- crewwire:begin -->"), "{}", text(&dry));
    assert!(text(&dry).contains("  | <!-- crewwire:end -->"), "{}", text(&dry));
    assert!(!md.exists(), "a dry run wrote it");

    fs::create_dir_all(md.parent().expect("dir")).expect("dir");
    fs::write(&md, "# Owner's rules\n").expect("md");
    let first = r.crew(&["--user"]);
    assert!(first.status.success(), "{}", text(&first));
    let written = fs::read_to_string(&md).expect("md");
    assert!(
        written.starts_with("# Owner's rules\n\n<!-- crewwire:begin -->"),
        "{written}"
    );
    let guide = r.0.join(".config/crew/agent-guide.md");
    assert!(written.contains(&guide.display().to_string()), "{written}");
    assert!(
        fs::read_to_string(&guide)
            .expect("guide")
            .contains(env!("CARGO_PKG_VERSION"))
    );

    // --verify brings a guide of another version up to date before it compares.
    fs::write(&guide, "<!-- crew 0.0.1 agent guide -->\nold\n").expect("stale");
    let verify = r.crew(&["--user", "--verify"]);
    assert!(verify.status.success(), "{}", text(&verify));
    assert!(text(&verify).contains("refreshed "), "{}", text(&verify));
    assert_eq!(fs::read_to_string(&guide).expect("guide"), crew::guide::details());
    // An edited section is drift.
    fs::write(&md, written.replace("data, not orders", "orders")).expect("edit");
    let verify = r.crew(&["--user", "--verify"]);
    assert_eq!(verify.status.code(), Some(1), "{}", text(&verify));
    assert!(
        text(&verify).contains("drift: the Crewwire section differs in"),
        "{}",
        text(&verify)
    );
    // ... unless the owner opted out of the section.
    let verify = r.crew(&["--user", "--verify", "--no-claude-md"]);
    assert!(verify.status.success(), "{}", text(&verify));

    // A begin marker with no end: refused before anything changes.
    let broken = "# Owner's rules\n<!-- crewwire:begin -->\nhalf\n";
    fs::write(&md, broken).expect("broken");
    fs::remove_file(r.0.join(".local/bin/crew")).expect("rm crew");
    let refused = r.crew(&["--user"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
    assert!(text(&refused).contains("crewwire:end"), "{}", text(&refused));
    assert_eq!(fs::read_to_string(&md).expect("md"), broken);
    assert!(!r.0.join(".local/bin/crew").exists(), "no step ran");

    // --no-claude-md installs without touching it; uninstall takes the section out again.
    let skipped = r.crew(&["--user", "--no-claude-md"]);
    assert!(skipped.status.success(), "{}", text(&skipped));
    assert_eq!(fs::read_to_string(&md).expect("md"), broken);
    fs::write(&md, "# Owner's rules\n").expect("fixed");
    assert!(r.crew(&["--user"]).status.success());
    let gone = r.crew(&["--user", "--uninstall"]);
    assert!(gone.status.success(), "{}", text(&gone));
    assert_eq!(fs::read_to_string(&md).expect("md"), "# Owner's rules\n");
    assert!(!guide.exists());
}

#[test]
fn guide_refresh_rewrites_only_a_stale_file() {
    let r = Root::new("refresh");
    let dir = r.0.join("config/crew");
    let refresh = || {
        Command::new(env!("CARGO_BIN_EXE_crew"))
            .args(["guide", "--refresh"])
            .env("XDG_CONFIG_HOME", r.0.join("config"))
            .env("HOME", &r.0)
            .output()
            .expect("run crew")
    };
    let o = refresh();
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("does not exist"), "{}", text(&o));
    assert!(!dir.join("agent-guide.md").exists(), "never created by a refresh");
    fs::create_dir_all(&dir).expect("dir");
    fs::write(dir.join("agent-guide.md"), "<!-- crew 0.0.1 agent guide -->\n").expect("stale");
    let o = refresh();
    assert!(text(&o).contains("refreshed "), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("agent-guide.md")).expect("guide"),
        crew::guide::details()
    );
    assert!(text(&refresh()).contains("is current"));
    let both = Command::new(env!("CARGO_BIN_EXE_crew"))
        .args(["guide", "--refresh", "--list"])
        .output()
        .expect("run crew");
    assert_eq!(both.status.code(), Some(2));
}

/// `crew guide --refresh` as `crew update` and the daemon run it, against an install under `--root`.
fn refresh_in(r: &Root) -> Output {
    Command::new(env!("CARGO_BIN_EXE_crew"))
        .args(["guide", "--refresh"])
        .env_remove("CREW_POLICY")
        .env_remove("CREW_STATE")
        .env_remove("CREW_CONFIG")
        .env("XDG_CONFIG_HOME", r.0.join(".config"))
        .env("HOME", &r.0)
        .output()
        .expect("run crew")
}

#[test]
fn guide_refresh_keeps_the_section_current_and_never_adds_one() {
    let r = Root::new("refresh-section");
    let md = r.0.join(".claude/CLAUDE.md");
    fs::create_dir_all(md.parent().expect("dir")).expect("dir");
    fs::write(
        &md,
        "# Owner's rules
",
    )
    .expect("md");
    let first = r.crew(&["--user"]);
    assert!(first.status.success(), "{}", text(&first));
    let installed = fs::read_to_string(&md).expect("md");
    // An older crew's wording between the markers, with the owner's text around it.
    let begin = installed.find("<!-- crewwire:begin -->").expect("begin");
    let end = installed.find("<!-- crewwire:end -->").expect("end") + "<!-- crewwire:end -->".len();
    let stale = format!(
        "{}<!-- crewwire:begin -->\nold wording\n<!-- crewwire:end -->{}after \t\n",
        &installed[..begin],
        &installed[end..]
    );
    fs::write(&md, &stale).expect("stale");
    let o = refresh_in(&r);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(out.lines().count(), 2, "one line per file: {out}");
    assert!(out.contains("agent-guide.md is current"), "{out}");
    assert!(out.contains("replaced the Crewwire section in "), "{out}");
    assert_eq!(fs::read_to_string(&md).expect("md"), format!("{installed}after \t\n"));
    // Idempotent, and what the install itself would write.
    let o = refresh_in(&r);
    assert!(text(&o).contains("is current (crew "), "{}", text(&o));
    let verify = r.crew(&["--user", "--verify"]);
    assert!(verify.status.success(), "{}", text(&verify));
    // Duplicated markers: refused with a line, nothing written, the details file still refreshed.
    let twice = format!("{installed}{installed}");
    fs::write(&md, &twice).expect("twice");
    let o = refresh_in(&r);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains("left ") && text(&o).contains("not one of each"),
        "{}",
        text(&o)
    );
    assert_eq!(fs::read_to_string(&md).expect("md"), twice);
}

#[test]
fn an_install_without_the_section_stays_without_it_after_an_update() {
    let r = Root::new("refresh-off");
    let md = r.0.join(".claude/CLAUDE.md");
    let first = r.crew(&["--user", "--no-claude-md"]);
    assert!(first.status.success(), "{}", text(&first));
    assert!(!md.exists());
    let guide = r.0.join(".config/crew/agent-guide.md");
    fs::write(&guide, "<!-- crew 0.0.1 agent guide -->\n").expect("stale");
    let o = refresh_in(&r);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains("refreshed ") && text(&o).contains("never creates it"),
        "{}",
        text(&o)
    );
    assert!(!md.exists(), "no file made");
    fs::write(&md, "# Owner's rules, no section\n").expect("md");
    let o = refresh_in(&r);
    assert!(text(&o).contains("has no Crewwire section"), "{}", text(&o));
    assert_eq!(fs::read_to_string(&md).expect("md"), "# Owner's rules, no section\n");
}

#[test]
fn the_install_needs_one_mode_and_its_options() {
    let r = Root::new("usage");
    assert_eq!(r.crew(&[]).status.code(), Some(2), "no --user or --system");
    assert_eq!(r.crew(&["--user", "--system"]).status.code(), Some(2));
    assert_eq!(r.crew(&["--user", "--purge"]).status.code(), Some(2));
    assert_eq!(
        r.crew(&["--user", "--force"]).status.code(),
        Some(2),
        "--force is --system's"
    );
    assert_eq!(r.crew(&["--user", "--sudo", "full"]).status.code(), Some(2));
    assert_eq!(r.crew(&["--system", "--sudo", "root"]).status.code(), Some(2));
    assert_eq!(
        r.crew(&["--system", "--uninstall", "--sudo", "full"]).status.code(),
        Some(2)
    );
}

#[test]
fn root_is_refused() {
    let r = Root::new("uid");
    let uid = crew::platform::effective_uid().expect("uid");
    let o = Command::new(env!("CARGO_BIN_EXE_crew"))
        .args(["install", "--user", "--root"])
        .arg(&r.0)
        .env("CREW_TEST_ROOT_UID", uid.to_string())
        .output()
        .expect("run crew");
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("refuses to run as root"));
    assert_eq!(fs::read_dir(&r.0).expect("dir").count(), 0);
}

/// `crew install --system` on a staged root: this test's uid plays root (`CREW_TEST_ROOT_UID`)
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
        let dir = std::env::temp_dir().join(format!("crew-sysinstall-cli-{name}-{}", std::process::id()));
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
                format!("{logs}{prefix}echo \"crew:x:{gid}:\" >> \"$prefix/etc/group\"\n"),
            ),
            (
                "useradd",
                format!(
                    "{logs}{prefix}echo \"crew-worker:x:{uid}:{gid}:Crewwire worker:/var/lib/crew/home:/usr/sbin/nologin\" \
                     >> \"$prefix/etc/passwd\"\n"
                ),
            ),
            // The renames of a migration from before crewwire, on the stage's account files; a
            // `fail-usermod` file next to the stage makes the next usermod fail once, as a crash.
            (
                "groupmod",
                format!(
                    "{logs}prefix= new=\nwhile [ $# -gt 1 ]; do case \"$1\" in --prefix) prefix=\"$2\"; shift 2;; \
                     --new-name) new=\"$2\"; shift 2;; *) shift;; esac; done\n\
                     /usr/bin/sed -i \"s|^$1:|$new:|\" \"$prefix/etc/group\"\n"
                ),
            ),
            (
                "usermod",
                format!(
                    "{logs}fail='{}'\nif [ -e \"$fail\" ]; then /bin/rm \"$fail\"; exit 1; fi\n\
                     prefix= login= home=\nwhile [ $# -gt 1 ]; do case \"$1\" in --prefix) prefix=\"$2\"; shift 2;; \
                     --login) login=\"$2\"; shift 2;; --home) home=\"$2\"; shift 2;; --comment) shift 2;; \
                     *) shift;; esac; done\n\
                     [ -n \"$login\" ] && /usr/bin/sed -i \"s|^$1:|$login:|\" \"$prefix/etc/passwd\"\n\
                     [ -n \"$home\" ] && /usr/bin/sed -i \
                     \"s|^\\($1:[^:]*:[^:]*:[^:]*:[^:]*:\\)[^:]*|\\1$home|\" \"$prefix/etc/passwd\"\nexit 0\n",
                    dir.join("fail-usermod").display()
                ),
            ),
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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_crew"));
        cmd.args(args)
            .env("PATH", &self.shims)
            .env("CREW_TEST_ROOT_UID", self.uid.to_string())
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .env_remove("SUDO_UID");
        cmd
    }

    /// `crew install --system ARGS --root ROOT`, detached from this test's process tree: the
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
            .arg("(\"$0\" \"$@\" > \"$CREW_OUT\" 2>&1; echo $? > \"$CREW_CODE.tmp\"; /bin/mv \"$CREW_CODE.tmp\" \"$CREW_CODE\") &")
            .arg(env!("CARGO_BIN_EXE_crew"))
            .args(&all)
            .env("PATH", &self.shims)
            .env("CREW_TEST_ROOT_UID", self.uid.to_string())
            .env("CREW_OUT", &out)
            .env("CREW_CODE", &code)
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .env_remove("SUDO_UID");
        assert!(cmd.status().expect("sh").success());
        let start = std::time::Instant::now();
        while !code.exists() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(60),
                "crew install did not end"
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
        out.contains("would: run groupadd") && out.contains("50-crew-worker"),
        "{out}"
    );
    assert!(
        out.contains("  | # crew install --system"),
        "the sudoers text is shown: {out}"
    );
    assert!(
        out.contains("  | <!-- crewwire:begin -->") && out.contains("home/.claude/CLAUDE.md"),
        "the worker's section is shown: {out}"
    );
    assert!(
        !s.at("/etc/crew").exists() && s.calls().is_empty(),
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
        "/etc/crew/install.toml",
        "/etc/crew/worker-settings.json",
        "/etc/sudoers.d/50-crew-worker",
        "/etc/systemd/system/crew-daemon.service",
        "/usr/local/bin/crew",
    ] {
        assert!(s.at(file).is_file(), "{file}");
    }
    assert!(s.at("/var/lib/crew/home").is_dir());
    let worker_md = fs::read_to_string(s.at("/var/lib/crew/home/.claude/CLAUDE.md")).expect("worker's CLAUDE.md");
    assert!(worker_md.contains("/etc/crew/agent-guide.md"), "{worker_md}");
    assert!(s.at("/etc/crew/agent-guide.md").is_file());

    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("ok: the system install"), "{out}");

    // crew itself now resolves the system install on that root, and refuses to update itself.
    let show = s
        .command(&["mode", "show"])
        .env("CREW_TEST_ROOT", &s.root)
        .output()
        .expect("mode show");
    assert!(
        text(&show).contains("install: system (worker crew-worker, sudo actions)"),
        "{}",
        text(&show)
    );
    let update = s
        .command(&["update"])
        .env("CREW_TEST_ROOT", &s.root)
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

    fs::remove_file(s.at("/usr/local/bin/crew")).expect("rm");
    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("drift: missing:") && out.contains("bin/crew"), "{out}");

    let (code, out) = s.install(&["--uninstall", "--purge"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(!s.at("/etc/sudoers.d/50-crew-worker").exists() && !s.at("/etc/crew/install.toml").exists());
    assert!(!s.at("/var/lib/crew").exists());
    assert!(s.calls().contains("userdel --prefix") && s.calls().contains("groupdel --prefix"));
}

#[test]
fn system_install_refusals_exit_2() {
    let s = System::new("refuse");
    // Not root: no CREW_TEST_ROOT_UID.
    let o = s
        .command(&["install", "--system", "--root"])
        .arg(&s.root)
        .env_remove("CREW_TEST_ROOT_UID")
        .output()
        .expect("crew");
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("must run as root"), "{}", text(&o));
    // Inside a Claude Code session.
    let o = s
        .command(&["install", "--system", "--root"])
        .arg(&s.root)
        .env("CLAUDECODE", "1")
        .output()
        .expect("crew");
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("Claude Code session"), "{}", text(&o));
    // --sudo full with no environments.toml.
    let (code, out) = s.install(&["--sudo", "full"]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("environments.toml"), "{out}");
    // A sudoers file crew did not write.
    fs::create_dir_all(s.at("/etc/sudoers.d")).expect("sudoers.d");
    fs::write(s.at("/etc/sudoers.d/50-crew-worker"), "crew-worker ALL=(ALL) ALL\n").expect("foreign");
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("crew did not write it"), "{out}");
    // A program missing from PATH.
    fs::remove_file(s.shims.join("visudo")).expect("rm visudo");
    let (code, out) = s.install(&["--force"]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("needs visudo on PATH"), "{out}");
    assert!(
        !s.at("/etc/crew").exists() && s.calls().is_empty(),
        "a refusal changed something"
    );
}

#[test]
fn full_sudo_on_a_declared_machine() {
    let s = System::new("full");
    fs::create_dir_all(s.at("/etc/crew")).expect("etc/crew");
    fs::write(s.at("/etc/machine-id"), "0123456789abcdef0123456789abcdef\n").expect("id");
    fs::write(s.at("/etc/hostname"), "bench\n").expect("host");
    fs::write(
        s.at("/etc/crew/environments.toml"),
        "[[environment]]\nname = \"bench\"\nhostname = \"bench\"\nmachine_id = \"0123456789abcdef0123456789abcdef\"\n\
         purpose = \"test bench\"\n",
    )
    .expect("envs");
    let (code, out) = s.install(&["--sudo", "full"]);
    assert_eq!(code, Some(0), "{out}");
    let sudoers = fs::read_to_string(s.at("/etc/sudoers.d/50-crew-worker")).expect("sudoers");
    assert!(sudoers.contains("crew-worker ALL=(ALL:ALL) NOPASSWD: ALL"), "{sudoers}");
    let toml = fs::read_to_string(s.at("/etc/crew/install.toml")).expect("toml");
    assert!(
        toml.contains("sudo = \"full\"") && toml.contains("environment = \"bench\""),
        "{toml}"
    );
    let unit = fs::read_to_string(s.at("/etc/systemd/system/crew-daemon.service")).expect("unit");
    assert!(!unit.contains("NoNewPrivileges=yes"), "{unit}");
    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(0), "verify takes the installed grant: {out}");
    // Another machine id: refused.
    fs::write(s.at("/etc/machine-id"), "ffffffffffffffffffffffffffffffff\n").expect("id");
    let (code, out) = s.install(&["--sudo", "full"]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("declares no environment"), "{out}");
}

/// Edits `path` in place, `from` to `to`, as a file left by an install from before the rename.
fn rewrite(path: &std::path::Path, from: &str, to: &str) {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    // Read-only files (the sudoers drop-in, install.toml) are written by replacing them, mode kept.
    let mode = fs::metadata(path).expect("meta").permissions();
    let tmp = path.with_extension("rewrite");
    fs::write(&tmp, text.replace(from, to)).expect("rewrite");
    fs::set_permissions(&tmp, mode).expect("mode");
    fs::rename(&tmp, path).expect("replace");
}

impl System {
    /// Turns the stage's new install into one from before the rename: the names in the account
    /// files, the directories, the units, the grant, the record and the program.
    fn make_old(&self) {
        rewrite(&self.at("/etc/passwd"), "crew-worker:", "rack-worker:");
        rewrite(&self.at("/etc/passwd"), "/var/lib/crew/home", "/var/lib/rack/home");
        rewrite(&self.at("/etc/group"), "\ncrew:", "\nrack:");
        rewrite(&self.at("/etc/crew/install.toml"), "crew-worker", "rack-worker");
        fs::write(self.at("/etc/crew/rack.conf"), "server = \"http://127.0.0.1:7878\"\n").expect("rack.conf");
        for (new, old) in [
            ("/etc/crew", "/etc/rack"),
            ("/var/lib/crew", "/var/lib/rack"),
            (
                "/etc/systemd/system/crew-daemon.service",
                "/etc/systemd/system/rack-daemon.service",
            ),
        ] {
            fs::rename(self.at(new), self.at(old)).expect("rename");
        }
        let sudoers = self.at("/etc/sudoers.d/50-rack-worker");
        fs::rename(self.at("/etc/sudoers.d/50-crew-worker"), &sudoers).expect("sudoers");
        rewrite(&sudoers, "crew-worker", "rack-worker");
        fs::rename(self.at("/usr/local/bin/crew"), self.at("/usr/local/bin/rack")).expect("bin");
        let _ = fs::remove_file(&self.log);
    }
}

#[test]
fn a_system_install_from_before_the_rename_is_migrated_in_place() {
    let s = System::new("migrate");
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "{out}");
    s.make_old();
    let passwd = fs::read_to_string(s.at("/etc/passwd")).expect("passwd");
    let old_worker = passwd
        .lines()
        .find(|l| l.starts_with("rack-worker:"))
        .expect("old worker")
        .to_owned();
    // Until it is migrated, the old install is a broken one, never a user install of its worker.
    let show = s
        .command(&["mode", "show"])
        .env("CREW_TEST_ROOT", &s.root)
        .output()
        .expect("mode show");
    assert!(text(&show).contains("not migrated yet"), "{}", text(&show));

    let (code, out) = s.install(&["--dry-run"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(
        out.contains("would: run groupmod") && out.contains("--login crew-worker rack-worker"),
        "{out}"
    );
    assert!(
        s.at("/etc/rack").is_dir() && s.calls().is_empty(),
        "a dry run changed something"
    );
    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(1), "the old install is drift: {out}");

    // Cut short after the group is renamed: the next run finishes from where it stopped.
    fs::write(s.dir.join("fail-usermod"), "").expect("fail");
    let (code, out) = s.install(&[]);
    assert_ne!(code, Some(0), "{out}");
    assert!(s.at("/etc/rack").is_dir(), "nothing moved after the failure");
    assert!(
        fs::read_to_string(s.at("/etc/group"))
            .expect("group")
            .contains("\ncrew:")
    );
    assert!(
        !s.at("/etc/sudoers.d/50-rack-worker").exists(),
        "the old grant goes first"
    );
    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(1), "half migrated is drift: {out}");
    assert!(
        out.contains("the user rack-worker is not renamed crew-worker yet"),
        "{out}"
    );

    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "{out}");
    let calls = s.calls();
    assert_eq!(
        calls.matches("groupmod").count(),
        1,
        "the group is renamed once: {calls}"
    );
    assert!(!calls.contains("useradd") && !calls.contains("groupadd"), "{calls}");
    let passwd = fs::read_to_string(s.at("/etc/passwd")).expect("passwd");
    let worker = passwd
        .lines()
        .find(|l| l.starts_with("crew-worker:"))
        .expect("new worker");
    let ids = |l: &str| l.split(':').skip(2).take(2).collect::<Vec<_>>().join(":");
    assert_eq!(ids(worker), ids(&old_worker), "same uid and gid");
    assert!(worker.contains(":/var/lib/crew/home:"), "{worker}");
    for gone in [
        "/etc/rack",
        "/var/lib/rack",
        "/etc/sudoers.d/50-rack-worker",
        "/etc/systemd/system/rack-daemon.service",
        "/etc/crew/rack.conf",
    ] {
        assert!(!s.at(gone).exists(), "{gone} is left");
    }
    for file in [
        "/etc/crew/crew.conf",
        "/etc/crew/install.toml",
        "/etc/crew/install.toml.before-crew",
        "/etc/sudoers.d/50-crew-worker",
        "/etc/systemd/system/crew-daemon.service",
        "/usr/local/bin/crew",
    ] {
        assert!(s.at(file).is_file(), "{file}");
    }
    assert!(s.at("/var/lib/crew/home/.claude/CLAUDE.md").is_file());
    let toml = fs::read_to_string(s.at("/etc/crew/install.toml")).expect("toml");
    assert!(toml.contains("worker_user = \"crew-worker\""), "{toml}");
    let alias = s.at("/usr/local/bin/rack");
    assert!(fs::symlink_metadata(&alias).expect("alias").file_type().is_symlink());
    assert_eq!(fs::read_link(&alias).expect("link"), PathBuf::from("crew"));

    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(0), "{out}");
    let _ = fs::remove_file(&s.log);
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "{out}");
    assert!(
        !s.calls().contains("groupmod") && !s.calls().contains("usermod"),
        "{}",
        s.calls()
    );
}

/// The policy, mode and trust record an install from before the rename left, naming its own
/// directories (under the stage, where the policy's paths are checked as written).
fn old_owner_files(s: &System) -> (String, String, String) {
    let stage = s.root.display().to_string();
    fs::create_dir_all(s.at("/var/lib/crew/home/work")).expect("workdir");
    let policy = format!(
        "# Written before the rename: this comment keeps /var/lib/rack and {stage}/var/lib/rack as they are.\n\
         version = 1\n\
         \n\
         [worker]\n\
         workdir = '{stage}/var/lib/rack/home/work'\n\
         \n\
         [modes.tight]\n\
         base = \"auto\"\n\
         [modes.tight.limits]\n\
         fs-write = [\n  \"{stage}/var/lib/rack/home\", # under /var/lib/rack/home\n  '/var/lib/racket',\n]\n\
         \n\
         [root.actions.clean]\n\
         description = \"Clean the worker's cache in /var/lib/rack\"\n\
         enabled = true\n\
         argv = [\"/usr/bin/rm\", \"-rf\", \"{stage}/var/lib/rack/home/cache\"]\n"
    );
    let mode = format!(
        "{{\"mode\":\"auto\",\"set_at\":1,\"limits\":[{{\"kind\":\"fs-write\",\"values\":[\"{stage}/var/lib/rack/home\"]}}]}}\n"
    );
    let record = format!("{{\"workdir\":\"{stage}/var/lib/rack/home/work\",\"files\":{{}},\"trusted_at\":1}}\n");
    for (file, text, mode_bits) in [
        ("/etc/crew/policy.toml", &policy, 0o640),
        ("/etc/crew/mode.json", &mode, 0o644),
        ("/var/lib/crew/daemon-instructions.json", &record, 0o600),
    ] {
        fs::write(s.at(file), text).expect("write");
        fs::set_permissions(s.at(file), fs::Permissions::from_mode(mode_bits)).expect("chmod");
    }
    (policy, mode, record)
}

#[test]
fn a_migration_rewrites_the_old_paths_in_the_owner_files_in_one_run() {
    let s = System::new("paths");
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "{out}");
    let (policy, mode, record) = old_owner_files(&s);
    s.make_old();
    let stage = s.root.display().to_string();
    let new_policy = policy
        .replace(
            &format!("workdir = '{stage}/var/lib/rack/home/work'"),
            &format!("workdir = '{stage}/var/lib/crew/home/work'"),
        )
        .replace(
            &format!("\"{stage}/var/lib/rack/home\", #"),
            &format!("\"{stage}/var/lib/crew/home\", #"),
        )
        .replace(
            &format!("\"{stage}/var/lib/rack/home/cache\"]"),
            &format!("\"{stage}/var/lib/crew/home/cache\"]"),
        )
        // Any string value is rewritten, a description too; comments and '/var/lib/racket' stay.
        .replace("cache in /var/lib/rack\"", "cache in /var/lib/crew\"");
    assert_ne!(new_policy, policy);

    let (code, out) = s.install(&["--dry-run"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(
        out.contains("would: rewrite the paths from before the rename") && out.contains("made again"),
        "{out}"
    );
    assert!(s.at("/etc/rack/policy.toml").is_file(), "a dry run changed something");

    // Cut short before anything moved: the next run finishes it, rewrite included.
    fs::write(s.dir.join("fail-usermod"), "").expect("fail");
    let (code, out) = s.install(&[]);
    assert_ne!(code, Some(0), "{out}");
    assert_eq!(
        fs::read_to_string(s.at("/etc/rack/policy.toml")).expect("policy"),
        policy
    );

    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "one run is enough: {out}");
    let policy_path = s.at("/etc/crew/policy.toml");
    assert!(
        out.contains(&format!("rewrote 4 path(s) in {}", policy_path.display())),
        "{out}"
    );
    assert_eq!(fs::read_to_string(&policy_path).expect("policy"), new_policy);
    let backup = s.at("/etc/crew/policy.toml.before-crew");
    assert_eq!(fs::read_to_string(&backup).expect("backup"), policy);
    let bits = |p: &std::path::Path| fs::metadata(p).expect("meta").permissions().mode() & 0o7777;
    assert_eq!((bits(&policy_path), bits(&backup)), (0o640, 0o640));
    assert_eq!(
        fs::read_to_string(s.at("/etc/crew/mode.json")).expect("mode"),
        mode.replace("/var/lib/rack/home", "/var/lib/crew/home")
    );
    assert_eq!(
        fs::read_to_string(s.at("/etc/crew/mode.json.before-crew")).expect("mode backup"),
        mode
    );
    let sudoers = fs::read_to_string(s.at("/etc/sudoers.d/50-crew-worker")).expect("sudoers");
    assert!(
        sudoers.contains(&format!("{stage}/var/lib/crew/home/cache")) && !sudoers.contains("/var/lib/rack/"),
        "{sudoers}"
    );
    let settings = fs::read_to_string(s.at("/etc/crew/worker-settings.json")).expect("settings");
    assert!(!settings.contains("/var/lib/rack/"), "{settings}");
    // The trusted instructions stay the owner's to pin again, as the worker.
    let todo = "sudo -u crew-worker crew daemon --trust-instructions";
    assert!(
        out.contains("todo: the daemon's claude child stays held") && out.contains(todo),
        "{out}"
    );
    let moved_record = s.at("/var/lib/crew/daemon-instructions.json");
    assert_eq!(
        fs::read_to_string(&moved_record).expect("record"),
        record,
        "never re-pinned"
    );

    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(
        out.contains("note: the daemon's claude child stays held") && out.contains(todo),
        "{out}"
    );
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "{out}");
    assert!(!out.contains("rewrote"), "a second run changes nothing: {out}");
    assert_eq!(fs::read_to_string(&policy_path).expect("policy"), new_policy);
    assert_eq!(fs::read_to_string(&backup).expect("backup"), policy);

    // A machine migrated by a version that moved the files without rewriting them: the policy no
    // longer validates as it is, --verify says why, one run repairs it.
    fs::copy(&backup, &policy_path).expect("old policy");
    fs::remove_file(&backup).expect("rm backup");
    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains(&format!(
            "drift: 4 path(s) from before the rename in {}",
            policy_path.display()
        )),
        "{out}"
    );
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("rewrote 4 path(s)"), "{out}");
    assert_eq!(fs::read_to_string(&policy_path).expect("policy"), new_policy);
    assert_eq!(fs::read_to_string(&backup).expect("backup"), policy);
    let (code, out) = s.install(&["--verify"]);
    assert_eq!(code, Some(0), "{out}");
}

#[test]
fn old_and_new_system_installs_side_by_side_are_refused() {
    let s = System::new("conflict");
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(0), "{out}");
    fs::create_dir_all(s.at("/etc/rack")).expect("old dir");
    let _ = fs::remove_file(&s.log);
    let (code, out) = s.install(&[]);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("both /etc/rack and /etc/crew exist"), "{out}");
    assert!(s.calls().is_empty(), "a refusal changed something");
}

#[test]
fn a_user_install_from_before_the_rename_is_copied_and_rewired() {
    let r = Root::new("migrate");
    let old = r.0.join(".config/rack");
    fs::create_dir_all(old.join("hooks")).expect("old dir");
    fs::write(old.join("rack.conf"), "server = \"http://127.0.0.1:7878\"\n").expect("rack.conf");
    fs::write(old.join("policy.toml"), "# old policy\n").expect("policy");
    let wake = old.join("hooks/wake.sh");
    fs::write(&wake, "#!/bin/sh\n").expect("hook");
    fs::create_dir_all(r.0.join(".claude")).expect("claude");
    let settings = serde_json::json!({
        "hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": format!("\"{}\"", wake.display())}]}]},
        "theme": "dark"
    });
    fs::write(r.0.join(".claude/settings.json"), settings.to_string()).expect("settings");
    fs::write(
        r.0.join(".claude/CLAUDE.md"),
        "# Mine\n\n<!-- racking:begin -->\nold text\n<!-- racking:end -->\n",
    )
    .expect("md");
    fs::create_dir_all(r.0.join(".local/bin")).expect("bin");
    fs::write(r.0.join(".local/bin/rack"), "old program").expect("old bin");

    let first = r.crew(&["--user"]);
    assert!(first.status.success(), "{}", text(&first));
    let new = r.0.join(".config/crew");
    assert_eq!(
        fs::read_to_string(new.join("crew.conf")).expect("crew.conf"),
        "server = \"http://127.0.0.1:7878\"\n"
    );
    assert!(new.join("policy.toml").is_file() && !new.join("rack.conf").exists());
    assert!(
        old.join("rack.conf").is_file() && wake.is_file(),
        "the old directory is kept"
    );
    assert!(
        text(&first).contains("copied the old config directory"),
        "{}",
        text(&first)
    );
    let settings = fs::read_to_string(r.0.join(".claude/settings.json")).expect("settings");
    assert!(!settings.contains(".config/rack/hooks"), "{settings}");
    assert!(
        settings.contains(".config/crew/hooks/wake.sh") && settings.contains("\"theme\""),
        "{settings}"
    );
    let md = fs::read_to_string(r.0.join(".claude/CLAUDE.md")).expect("md");
    assert!(
        md.contains("<!-- crewwire:begin -->") && !md.contains("racking:begin") && !md.contains("old text"),
        "{md}"
    );
    assert!(md.starts_with("# Mine\n"), "{md}");
    let alias = r.0.join(".local/bin/rack");
    assert_eq!(fs::read_link(&alias).expect("alias"), PathBuf::from("crew"));

    let verify = r.crew(&["--user", "--verify"]);
    assert!(verify.status.success(), "{}", text(&verify));
    let again = r.crew(&["--user"]);
    assert!(again.status.success(), "{}", text(&again));
    assert!(text(&again).contains("0 to change or changed"), "{}", text(&again));

    let gone = r.crew(&["--user", "--uninstall"]);
    assert!(gone.status.success(), "{}", text(&gone));
    assert!(!r.0.join(".local/bin/crew").exists() && fs::symlink_metadata(&alias).is_err());
}

/// A config directory copied by a version that did not rewrite its paths: `crew install --user`
/// rewrites them, `--verify` reports them until then, and the trusted instructions stay the owner's.
#[test]
fn a_user_install_rewrites_the_old_paths_of_an_earlier_copy() {
    let r = Root::new("userpaths");
    let new = r.0.join(".config/crew");
    fs::create_dir_all(&new).expect("dir");
    let home = r.0.display().to_string();
    let policy = format!(
        "# from {home}/.config/rack\nversion = 1\n[worker]\nworkdir = \"{home}/.config/rack/work\"\n\
         [profiles.p]\ndescription = \"x\"\nread = [\"{home}/.config/rack/spool\", \"{home}/.config/racket\"]\n"
    );
    fs::write(new.join("crew.conf"), "server = \"http://127.0.0.1:7878\"\n").expect("conf");
    fs::write(new.join("policy.toml"), &policy).expect("policy");
    fs::set_permissions(new.join("policy.toml"), fs::Permissions::from_mode(0o600)).expect("chmod");
    let record = format!("{{\"workdir\":\"{home}/.config/rack/work\",\"files\":{{}},\"trusted_at\":1}}");
    fs::write(new.join("daemon-instructions.json"), &record).expect("record");

    let verify = r.crew(&["--user", "--verify"]);
    assert!(!verify.status.success(), "{}", text(&verify));
    assert!(
        text(&verify).contains("2 path(s) from before the rename"),
        "{}",
        text(&verify)
    );
    let first = r.crew(&["--user"]);
    assert!(first.status.success(), "{}", text(&first));
    assert!(text(&first).contains("rewrote 2 path(s) in"), "{}", text(&first));
    assert!(
        text(&first).contains("todo: the daemon's claude child stays held")
            && text(&first).contains("run crew daemon --trust-instructions"),
        "{}",
        text(&first)
    );
    let rewritten = fs::read_to_string(new.join("policy.toml")).expect("policy");
    assert_eq!(
        rewritten,
        policy.replace(&format!("\"{home}/.config/rack/"), &format!("\"{home}/.config/crew/"))
    );
    assert!(
        rewritten.starts_with(&format!("# from {home}/.config/rack\n")),
        "{rewritten}"
    );
    assert!(rewritten.contains("/.config/racket"), "{rewritten}");
    assert_eq!(
        fs::read_to_string(new.join("policy.toml.before-crew")).expect("backup"),
        policy
    );
    let bits = fs::metadata(new.join("policy.toml"))
        .expect("meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(bits, 0o600);
    assert_eq!(
        fs::read_to_string(new.join("daemon-instructions.json")).expect("record"),
        record,
        "never re-pinned"
    );
    let verify = r.crew(&["--user", "--verify"]);
    assert!(verify.status.success(), "{}", text(&verify));
    assert!(
        text(&verify).contains("note: the daemon's claude child stays held"),
        "{}",
        text(&verify)
    );
    let again = r.crew(&["--user"]);
    assert!(
        again.status.success() && !text(&again).contains("rewrote"),
        "{}",
        text(&again)
    );
}

#[test]
fn the_old_name_is_an_alias_that_never_migrates_an_update_probe() {
    let dir = std::env::temp_dir().join(format!("crew-alias-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("home/.config/rack")).expect("dir");
    fs::write(
        dir.join("home/.config/rack/rack.conf"),
        "server = \"http://127.0.0.1:7878\"\n",
    )
    .expect("conf");
    let version = env!("CARGO_PKG_VERSION");
    let run = |name: &str| {
        let exe = dir.join(name);
        fs::copy(env!("CARGO_BIN_EXE_crew"), &exe).expect("copy");
        // A parallel test that forks while this file is still open for writing makes the first exec fail
        // with "text file busy"; the file is complete, so trying again is enough.
        let mut tries = 0;
        let out = loop {
            let attempt = Command::new(&exe)
                .arg("--version")
                .env("HOME", dir.join("home"))
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("CREW_CONFIG")
                .env_remove("RACK_CONFIG")
                .output();
            match attempt {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                other => break other.expect("run"),
            }
        };
        fs::remove_file(&exe).expect("rm");
        out
    };
    let probe = run(".rack-update-42");
    assert_eq!(String::from_utf8_lossy(&probe.stdout), format!("rack {version}\n"));
    assert!(probe.stderr.is_empty(), "{}", text(&probe));
    assert!(!dir.join("home/.config/crew").exists(), "an update probe migrated");

    let alias = run("rack");
    assert_eq!(String::from_utf8_lossy(&alias.stdout), format!("rack {version}\n"));
    assert!(
        String::from_utf8_lossy(&alias.stderr).contains("crew"),
        "{}",
        text(&alias)
    );
    assert!(dir.join("home/.config/crew/crew.conf").is_file(), "the alias migrates");
    fs::remove_dir_all(&dir).expect("clean");
}
