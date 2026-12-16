//! `crew publish` and `crew update` end to end against an in-process server,
//! on a copy of `crew` in a temp directory. One test function on purpose: the
//! test writes executables and runs them, and a parallel test forking at that
//! moment could hold the file open for writing (ETXTBSY on exec).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LINUX: &str = "linux-token-0123456789abcdef";
const WINDOWS: &str = "windows-token-0123456789abcdef";
const TARGET: &str = env!("CREW_TARGET");

struct Env {
    root: PathBuf,
    url: String,
    server: Option<crewwire_server::Running>,
}

impl Env {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("crew-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).expect("bin dir");
        let config = crewwire_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n[agents.linux]\ntoken = \"{LINUX}\"\nadmin = true\n\
             [agents.windows]\ntoken = \"{WINDOWS}\"\n",
            root.join("data").display().to_string()
        ))
        .expect("config");
        let server = crewwire_server::start(&config).expect("start");
        let url = format!("http://{}", server.addr());
        Self {
            root,
            url,
            server: Some(server),
        }
    }

    fn run(&self, exe: &Path, token: &str, args: &[&str]) -> Output {
        Command::new(exe)
            .args(args)
            .env("CREW_URL", &self.url)
            .env("CREW_TOKEN", token)
            .env_remove("CREW_CONFIG")
            // No update key or crew.conf of the real config directory may count here.
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("HOME", &self.root)
            .output()
            .expect("run crew")
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.root.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(s) = self.server.take() {
            s.stop();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(out: &Output) -> String {
    format!(
        "status {}\nstdout: {}stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("dir")
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect();
    names.sort();
    names
}

#[test]
fn publish_then_update_replaces_and_failures_keep_the_old_binary() {
    let env = Env::new();
    let real = Path::new(env!("CARGO_BIN_EXE_crew"));
    let installed = env.root.join("bin/crew");
    fs::copy(real, &installed).expect("copy crew");
    let original = fs::read(&installed).expect("read crew");

    let out = env.run(&installed, LINUX, &["--version"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("crew {}\n", env!("CARGO_PKG_VERSION"))
    );

    let out = env.run(&installed, LINUX, &["update", "--check"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("none published"),
        "{}",
        text(&out)
    );

    // Only an admin agent publishes; the version comes from the file's own --version.
    let newer = env.script("crew-new", "echo crew 99.0.0");
    let out = env.run(
        real,
        WINDOWS,
        &["publish", "--target", TARGET, &newer.display().to_string()],
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("not_admin"),
        "{}",
        text(&out)
    );
    let out = env.run(
        real,
        LINUX,
        &["publish", "--target", TARGET, &newer.display().to_string()],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with(&format!("published crew 99.0.0 for {TARGET}")));

    let out = env.run(&installed, WINDOWS, &["update", "--check"]);
    assert!(out.status.success(), "{}", text(&out));
    let line = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(line.lines().count(), 1, "{line}");
    assert!(line.contains("available 99.0.0: update available"), "{line}");

    let out = env.run(&installed, WINDOWS, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("crewwire-mcp: none published for"),
        "crew is updated alone, and says so: {}",
        text(&out)
    );
    assert_eq!(fs::read(&installed).expect("read"), fs::read(&newer).expect("read new"));
    let out = Command::new(&installed).arg("--version").output().expect("run new");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "crew 99.0.0\n");
    assert_eq!(files_in(&env.root.join("bin")), ["crew"], "no temp file left");

    // A replacement that does not run is refused and the old binary stays.
    fs::copy(real, &installed).expect("reinstall crew");
    let broken = env.script("crew-broken", "exit 1");
    let out = env.run(
        real,
        LINUX,
        &[
            "publish",
            "--target",
            TARGET,
            "--version",
            "99.0.1",
            &broken.display().to_string(),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = env.run(&installed, WINDOWS, &["update"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains("update failed") && err.contains("hint:"), "{err}");
    assert_eq!(fs::read(&installed).expect("read"), original, "old binary kept");
    assert_eq!(files_in(&env.root.join("bin")), ["crew"], "no temp file left");

    // So is one that reports another version than the manifest.
    let liar = env.script("crew-liar", "echo crew 98.0.0");
    let out = env.run(
        real,
        LINUX,
        &[
            "publish",
            "--target",
            TARGET,
            "--version",
            "99.0.2",
            &liar.display().to_string(),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = env.run(&installed, WINDOWS, &["update"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("reports 98.0.0"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(&installed).expect("read"), original, "old binary kept");

    // An older release than the running one is never installed.
    let out = env.run(
        real,
        LINUX,
        &[
            "publish",
            "--target",
            TARGET,
            "--version",
            "0.0.1",
            &liar.display().to_string(),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = env.run(&installed, WINDOWS, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("up to date"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(&installed).expect("read"), original);

    // A test build goes to its own slot, read from its own --version, and leaves the stable release.
    let test_build = env.script("crew-test", "echo crew 99.1.0-1");
    let out = env.run(
        real,
        LINUX,
        &["publish", "--target", TARGET, &test_build.display().to_string()],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .starts_with(&format!("published crew 99.1.0-1 for {TARGET} in the pre slot")),
        "{}",
        text(&out)
    );

    // The default channel does not see it.
    let out = env.run(&installed, WINDOWS, &["update", "--check"]);
    let line = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(line.lines().count(), 1, "{line}");
    assert!(line.contains("available 0.0.1: up to date"), "{line}");
    let out = env.run(&installed, WINDOWS, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        fs::read(&installed).expect("read"),
        original,
        "stable channel ignores the test build"
    );

    // --pre shows both slots and installs the test build, downloaded from /dist/pre/.
    let out = env.run(&installed, WINDOWS, &["update", "--check", "--pre"]);
    let lines = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(lines.lines().count(), 2, "{lines}");
    assert!(lines.contains("stable 0.0.1: up to date"), "{lines}");
    assert!(
        lines.contains("pre 99.1.0-1: update available, run `crew update --pre`"),
        "{lines}"
    );
    let out = env.run(&installed, WINDOWS, &["update", "--pre"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        fs::read(&installed).expect("read"),
        fs::read(&test_build).expect("read test")
    );

    // Once the stable 99.1.0 is out it outranks 99.1.0-1, still in the pre slot, even on --pre.
    fs::copy(real, &installed).expect("reinstall crew");
    let stable = env.script("crew-stable", "echo crew 99.1.0");
    let out = env.run(
        real,
        LINUX,
        &["publish", "--target", TARGET, &stable.display().to_string()],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("in the stable slot"),
        "{}",
        text(&out)
    );
    let out = env.run(&installed, WINDOWS, &["update", "--check", "--pre"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("pre 99.1.0-1: not newer than stable 99.1.0, ignored"),
        "{}",
        text(&out)
    );
    let out = env.run(&installed, WINDOWS, &["update", "--pre"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        fs::read(&installed).expect("read"),
        fs::read(&stable).expect("read stable")
    );
    assert_eq!(files_in(&env.root.join("bin")), ["crew"], "no temp file left");

    // --sig sends the .minisig file; the server stores it and says so. With no key pinned
    // (`auto_update.rs` pins one), `crew update` does not verify it.
    let sig = env.root.join("crew-stable.minisig");
    fs::write(&sig, include_str!("../../../testdata/test.minisig")).expect("sig");
    let publish_signed = |sig: &Path| {
        env.run(
            real,
            LINUX,
            &[
                "publish",
                "--target",
                TARGET,
                "--version",
                "99.2.0",
                "--sig",
                &sig.display().to_string(),
                &stable.display().to_string(),
            ],
        )
    };
    let out = publish_signed(&sig);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).trim_end().ends_with(", signed"),
        "{}",
        text(&out)
    );
    // A file that is not a signature is refused before anything is sent.
    let out = publish_signed(&stable);
    assert_eq!(
        out.status.code(),
        Some(1),
        "the server refuses the shape: {}",
        text(&out)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("X-Minisig"),
        "{}",
        text(&out)
    );
    let big = env.root.join("big.minisig");
    fs::write(&big, [b'a'; 1025]).expect("big");
    let out = publish_signed(&big);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("over 1024 bytes"),
        "{}",
        text(&out)
    );
    // The installed copy is now a script; ask the real crew.
    let out = env.run(real, WINDOWS, &["update", "--check"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("available 99.2.0: update available"),
        "the signed release is listed like any other: {}",
        text(&out)
    );

    // crewwire-mcp (task #138): published with --program, updated by the same `crew update`.
    fs::copy(real, &installed).expect("reinstall crew");
    let mcp = env.root.join("bin/crewwire-mcp");
    fs::write(&mcp, "#!/bin/sh\necho crewwire-mcp 0.0.1\n").expect("mcp");
    fs::set_permissions(&mcp, fs::Permissions::from_mode(0o755)).expect("chmod");
    fs::create_dir_all(env.root.join("pub")).expect("pub dir");
    let mcp_new = env.root.join("pub/crewwire-mcp");
    fs::write(&mcp_new, "#!/bin/sh\necho crewwire-mcp 99.4.0\n").expect("mcp new");
    fs::set_permissions(&mcp_new, fs::Permissions::from_mode(0o755)).expect("chmod");
    // Without --program the name is only a hint: it goes as crew, and its --version is not crew's.
    let out = env.run(
        real,
        LINUX,
        &["publish", "--target", TARGET, &mcp_new.display().to_string()],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("pass --program crewwire-mcp"),
        "{}",
        text(&out)
    );
    let out = env.run(
        real,
        LINUX,
        &[
            "publish",
            "--target",
            TARGET,
            "--program",
            "crewwire-server",
            &mcp_new.display().to_string(),
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let out = env.run(
        real,
        LINUX,
        &[
            "publish",
            "--target",
            TARGET,
            "--program",
            "crewwire-mcp",
            "--sig",
            &sig.display().to_string(),
            &mcp_new.display().to_string(),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).starts_with(&format!(
            "published crewwire-mcp 99.4.0 for {TARGET} in the stable slot"
        )),
        "{}",
        text(&out)
    );
    assert!(String::from_utf8_lossy(&out.stdout).trim_end().ends_with(", signed"));

    // crew itself is 99.2.0 on the server; --check adds a crewwire-mcp line, since it differs.
    let out = env.run(&installed, WINDOWS, &["update", "--check"]);
    let lines = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(lines.lines().count(), 2, "{lines}");
    assert!(lines.contains("available 99.2.0: update available"), "{lines}");
    assert!(
        lines.contains("crewwire-mcp 0.0.1 (") && lines.contains("available 99.4.0: update available"),
        "{lines}"
    );

    // A good crew and a good crewwire-mcp: both replaced by one update.
    let crew_new = env.script("crew-99.5", "echo crew 99.5.0");
    let out = env.run(
        real,
        LINUX,
        &["publish", "--target", TARGET, &crew_new.display().to_string()],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = env.run(&installed, WINDOWS, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("-> 99.5.0"), "{said}");
    assert!(
        said.contains("crewwire-mcp updated 0.0.1 -> 99.4.0; MCP servers already running keep the old one"),
        "{said}"
    );
    assert_eq!(fs::read(&installed).expect("read"), fs::read(&crew_new).expect("read"));
    assert_eq!(fs::read(&mcp).expect("read"), fs::read(&mcp_new).expect("read"));
    assert_eq!(
        files_in(&env.root.join("bin")),
        ["crew", "crewwire-mcp"],
        "no temp file left"
    );

    // A crewwire-mcp that does not run: crew is updated, crewwire-mcp is kept, exit 1.
    fs::copy(real, &installed).expect("reinstall crew");
    let mcp_before = fs::read(&mcp).expect("read");
    let mcp_broken = env.root.join("pub/crewwire-mcp.exe");
    fs::write(&mcp_broken, "#!/bin/sh\nexit 1\n").expect("broken");
    fs::set_permissions(&mcp_broken, fs::Permissions::from_mode(0o755)).expect("chmod");
    let out = env.run(
        real,
        LINUX,
        &[
            "publish",
            "--target",
            TARGET,
            "--program",
            "crewwire-mcp",
            "--version",
            "99.6.0",
            &mcp_broken.display().to_string(),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = env.run(&installed, WINDOWS, &["update"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("-> 99.5.0"),
        "{}",
        text(&out)
    );
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        err.contains("crewwire-mcp update failed") && err.contains("crewwire-mcp 99.4.0 left in place"),
        "{err}"
    );
    assert_eq!(fs::read(&mcp).expect("read"), mcp_before, "old crewwire-mcp kept");
    assert_eq!(fs::read(&installed).expect("read"), fs::read(&crew_new).expect("read"));
    assert_eq!(
        files_in(&env.root.join("bin")),
        ["crew", "crewwire-mcp"],
        "no temp file left"
    );

    // An installed crewwire-mcp that does not tell its version is never replaced.
    fs::copy(real, &installed).expect("reinstall crew");
    fs::write(&mcp, "#!/bin/sh\necho something else\n").expect("mute mcp");
    let mute = fs::read(&mcp).expect("read");
    let out = env.run(&installed, WINDOWS, &["update"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("does not tell its version"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(&mcp).expect("read"), mute);
}
