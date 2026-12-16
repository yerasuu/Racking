//! `crew root` end to end, with the built binary and a temporary config directory. These tests
//! never let `run` reach `sudo`: every `run` here is refused before it (mode off, bad arguments),
//! since the binary only uses the system's sudo. Runs through a fake sudo are unit tests of
//! `root_cmd`.
#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Env {
    root: PathBuf,
}

impl Env {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("crew-root-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for d in ["home", "config/crew", "work", "bin"] {
            fs::create_dir_all(root.join(d)).expect("dir");
        }
        let root = fs::canonicalize(&root).expect("canonical");
        // A `sudo` on PATH that leaves a mark: no subcommand here may ever start one.
        let sudo = root.join("bin/sudo");
        fs::write(&sudo, format!("#!/bin/sh\ntouch {}\n", root.join("sudo-ran").display())).expect("sudo");
        fs::set_permissions(&sudo, fs::Permissions::from_mode(0o755)).expect("chmod");
        let env = Self { root };
        env.policy();
        env
    }

    fn conf(&self) -> PathBuf {
        self.root.join("config/crew")
    }

    fn policy(&self) {
        let path = self.conf().join("policy.toml");
        fs::write(
            &path,
            format!(
                r#"version = 1
[worker]
workdir = "{}"
[root.actions.pkg-install]
description = "install a reviewed package"
enabled = true
argv = ["/usr/bin/true", "-S", "--needed", "--noconfirm", "{{pkg}}"]
params.pkg = {{ allow = ["htop", "git"] }}
[root.actions.free]
enabled = true
argv = ["/usr/bin/true", "{{name}}"]
params.name = {{ pattern = "token" }}
"#,
                self.root.join("work").display()
            ),
        )
        .expect("policy");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    }

    fn crew(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_crew"))
            .args(args)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.root.join("bin").display()))
            .env("USER", "tester")
            .env_remove("CREW_POLICY")
            .env_remove("CREW_CONFIG")
            .output()
            .expect("run crew")
    }

    fn files(&self) -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = fs::read_dir(self.conf())
            .expect("dir")
            .flatten()
            .map(|e| e.path())
            .collect();
        all.sort();
        all
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).into_owned()
}

#[test]
fn setup_list_and_show_print_and_change_nothing() {
    let e = Env::new("print");
    let before = e.files();
    let out = e.crew(&["root", "setup", "pkg-install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    for l in &lines {
        assert!(
            l.ends_with(" ALL=(root) NOPASSWD: /usr/bin/true -S --needed --noconfirm htop")
                || l.ends_with(" ALL=(root) NOPASSWD: /usr/bin/true -S --needed --noconfirm git"),
            "{l}"
        );
    }
    assert!(stdout.contains("#   file: /etc/sudoers.d/crew-pkg-install (owner root:root, mode 0440)"));
    assert!(stdout.contains("sudo visudo -cf /etc/sudoers.d/crew-pkg-install"));
    assert!(stdout.contains("#   uninstall: sudo rm /etc/sudoers.d/crew-pkg-install"));

    let out = e.crew(&["root", "setup", "free"]);
    assert_eq!(out.status.code(), Some(1), "a pattern gets no sudoers line");
    assert!(text(&out.stdout).contains("sudoers cannot express a pattern safely"));

    let out = e.crew(&["root", "list"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out.stdout).contains("pkg-install (enabled): install a reviewed package"));
    let out = e.crew(&["root", "show", "pkg-install"]);
    assert_eq!(out.status.code(), Some(0));
    let show = text(&out.stdout);
    assert!(
        show.contains("argv: /usr/bin/true -S --needed --noconfirm {pkg}"),
        "{show}"
    );
    assert!(show.contains("param pkg: one of htop, git"), "{show}");
    assert!(show.contains("may run now: yes (mode auto)"), "{show}");

    assert_eq!(e.files(), before, "nothing written in the config directory");
    assert!(!e.root.join("sudo-ran").exists(), "no sudo started");
}

#[test]
fn run_is_refused_before_sudo() {
    let e = Env::new("refused");
    let out = e.crew(&["root", "run", "pkg-install", "--arg", "pkg=vim"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("not one of htop, git"));
    let out = e.crew(&["root", "run", "pkg-install", "--arg", "pkg=-rf"]);
    assert_eq!(out.status.code(), Some(2));
    let out = e.crew(&["root", "list", "--arg", "pkg=htop"]);
    assert_eq!(out.status.code(), Some(2), "--arg only with run");
    let out = e.crew(&["root", "fly"]);
    assert_eq!(out.status.code(), Some(2));

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_secs();
    fs::write(
        e.conf().join("mode.json"),
        format!(r#"{{"mode":"off","set_at":{now}}}"#),
    )
    .expect("mode");
    let out = e.crew(&["root", "run", "pkg-install", "--arg", "pkg=htop"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("mode off"), "{}", text(&out.stderr));
    let log = fs::read_to_string(e.conf().join("policy-audit.log")).expect("audit");
    let last: serde_json::Value = serde_json::from_str(log.lines().last().expect("line")).expect("json");
    assert_eq!(last["source"], "root");
    assert_eq!(last["decision"], "refuse");
    assert_eq!(last["action"], "pkg-install");
    assert_eq!(last["args"], serde_json::json!(["pkg=htop"]));
    assert_eq!(last["mode"], "off");
    assert!(!e.root.join("sudo-ran").exists(), "no sudo started");
}

#[test]
fn a_broken_policy_fails_closed() {
    let e = Env::new("broken");
    let path = e.conf().join("policy.toml");
    let mut text_now = fs::read_to_string(&path).expect("policy");
    text_now.push_str("[root.actions.shell]\nargv = [\"/bin/bash\", \"-c\", \"id\"]\n");
    fs::write(&path, text_now).expect("write");
    for args in [&["root", "list"][..], &["root", "setup"], &["policy", "check"]] {
        let out = e.crew(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            text(&out.stdout).contains("[root.actions.shell]: argv[0] `/bin/bash` is `bash`"),
            "{args:?}"
        );
    }
}
