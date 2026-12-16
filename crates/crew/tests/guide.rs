//! `crew guide` and the per-command help must work on a machine with no server, token or config.

use std::process::{Command, Output};

fn crew(args: &[&str]) -> Output {
    let home = std::env::temp_dir().join("crew-guide-test-home");
    std::fs::create_dir_all(&home).expect("home");
    Command::new(env!("CARGO_BIN_EXE_crew"))
        .args(args)
        .env_clear()
        // Kept through the clear, so this test never reads the machine's real /etc/crew either.
        .env("CREW_TEST_ROOT", std::env::var_os("CREW_TEST_ROOT").unwrap_or_default())
        .env("HOME", &home)
        .env("APPDATA", &home)
        .output()
        .expect("run crew")
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("utf-8")
}

#[test]
fn guide_needs_no_server_token_or_config() {
    let out = crew(&["guide"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    assert!(text.starts_with(&format!("crew {} guide (", env!("CARGO_PKG_VERSION"))));
    assert!(text.contains("## Commands"));

    let changes = stdout(&crew(&["guide", "--changes"]));
    assert!(changes.starts_with(&format!("crew {}: what changed", env!("CARGO_PKG_VERSION"))));
}

#[test]
fn every_form_of_command_help_prints_the_same_text() {
    let list = stdout(&crew(&["guide", "--list"]));
    assert!(list.lines().count() >= 20);
    for name in list.lines() {
        let guide = crew(&["guide", name]);
        assert!(guide.status.success(), "crew guide {name}");
        let text = stdout(&guide);
        assert!(text.starts_with(&format!("# crew {name}\n")), "{name}");
        assert_eq!(stdout(&crew(&["help", name])), text, "crew help {name}");
        assert_eq!(stdout(&crew(&[name, "--help"])), text, "crew {name} --help");
    }
}

#[test]
fn unknown_command_is_a_usage_error_listing_the_valid_ones() {
    for args in [["guide", "nope"], ["help", "nope"]] {
        let out = crew(&args);
        assert_eq!(out.status.code(), Some(2));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("unknown command `nope`") && err.contains("get-attachment"),
            "{err}"
        );
    }
    assert_eq!(crew(&["guide", "--list", "--changes"]).status.code(), Some(2));
}
