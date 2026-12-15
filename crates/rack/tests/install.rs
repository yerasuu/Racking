//! `rack install --user` end to end with the built binary, always under a temporary `--root`.
#![cfg(unix)]

use std::fs;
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
fn system_is_not_available_and_needs_exit_2() {
    let r = Root::new("system");
    let o = r.rack(&["--system"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o).contains("not available yet"));
    assert_eq!(r.rack(&[]).status.code(), Some(2), "no --user");
    assert_eq!(r.rack(&["--user", "--purge"]).status.code(), Some(2));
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
