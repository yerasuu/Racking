//! Signed updates (decision #128, task #130) end to end against in-process servers, on a copy of
//! `crew` in a temp directory: `crew update --set-key`/`--show-key`, `crew update` refusing what
//! the pinned key did not sign, and `crew daemon` applying an update the server announces, then
//! draining and restarting. The signed artifact is `testdata/minisign/crew-99.0.0`, a shell script
//! signed with the key `test.pub` (made with openssl for these tests; the secret key was thrown
//! away). One test function on purpose, as in `update.rs`: it writes executables and runs them, and
//! a parallel test forking at that moment could hold the file open for writing (ETXTBSY on exec).
//! The config directory is a temp dir, never the real one.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const LINUX: &str = "linux-token-0123456789abcdef";
const WINDOWS: &str = "windows-token-0123456789abcdef";
const TARGET: &str = env!("CREW_TARGET");
const KEY_ID: &str = "95546C2D8A39262F";

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/minisign")
        .join(name)
}

struct Server {
    url: String,
    running: Option<crewwire_server::Running>,
}

impl Server {
    fn start(root: &Path, name: &str, extra: &str) -> Self {
        let config = crewwire_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n{extra}[agents.linux]\ntoken = \"{LINUX}\"\nadmin = true\n\
             [agents.windows]\ntoken = \"{WINDOWS}\"\n",
            root.join(name).display().to_string()
        ))
        .expect("config");
        let running = crewwire_server::start(&config).expect("start");
        Self {
            url: format!("http://{}", running.addr()),
            running: Some(running),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(s) = self.running.take() {
            s.stop();
        }
    }
}

struct Env {
    root: PathBuf,
}

impl Env {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("crew-auto-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).expect("bin dir");
        fs::create_dir_all(root.join("config/crew")).expect("config dir");
        Self { root }
    }

    fn config_dir(&self) -> PathBuf {
        self.root.join("config/crew")
    }

    fn installed(&self) -> PathBuf {
        self.root.join("bin/crew")
    }

    fn reinstall(&self) {
        fs::copy(env!("CARGO_BIN_EXE_crew"), self.installed()).expect("copy crew");
    }

    fn command(&self, server: &Server, exe: &Path, token: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .env("CREW_URL", &server.url)
            .env("CREW_TOKEN", token)
            .env_remove("CREW_CONFIG")
            .env_remove("CREW_POLICY")
            .env_remove("CREW_TEST_DAEMON_FAULT")
            .env_remove("CLAUDE_CODE_MESSAGING_SOCKET")
            .env_remove("CLAUDE_CODE_MESSAGING_TOKEN")
            // Whatever runs these tests, the daemon must not think a service manager restarts it.
            .env_remove("INVOCATION_ID")
            .env_remove("NOTIFY_SOCKET")
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("HOME", &self.root)
            .env("CREW_STATE", self.root.join("state.json"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn run(&self, server: &Server, exe: &Path, token: &str, args: &[&str]) -> Output {
        self.command(server, exe, token, args).output().expect("run crew")
    }

    fn publish(&self, server: &Server, file: &Path, version: &str, sig: Option<&Path>) {
        let (file, sig) = (file.display().to_string(), sig.map(|s| s.display().to_string()));
        let mut args = vec!["publish", "--target", TARGET, "--version", version];
        if let Some(sig) = &sig {
            args.extend(["--sig", sig.as_str()]);
        }
        args.push(&file);
        let out = self.run(server, Path::new(env!("CARGO_BIN_EXE_crew")), LINUX, &args);
        assert!(out.status.success(), "publish: {}", text(&out));
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        fs::write(&path, bytes).expect("write");
        path
    }

    fn conf(&self, text: &str) {
        fs::write(self.config_dir().join("crew.conf"), text).expect("crew.conf");
    }
}

impl Drop for Env {
    fn drop(&mut self) {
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

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn signed_updates_are_verified_and_the_daemon_applies_them_when_the_owner_opted_in() {
    let env = Env::new();
    let server = Server::start(&env.root, "data", "");
    env.reinstall();
    let crew = env.installed();
    let original = fs::read(&crew).expect("read crew");
    let signed = testdata("crew-99.0.0");
    let artifact = fs::read(&signed).expect("artifact");

    // --show-key and --set-key.
    let out = env.run(&server, &crew, WINDOWS, &["update", "--show-key"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(stdout(&out).starts_with("no update key pinned ("), "{}", text(&out));
    let sig_as_key = testdata("crew-99.0.0.minisig");
    let out = env.run(
        &server,
        &crew,
        WINDOWS,
        &["update", "--set-key", &sig_as_key.display().to_string()],
    );
    assert_eq!(out.status.code(), Some(2), "a signature is no key: {}", text(&out));
    let set_key = |name: &str| {
        let out = env.run(
            &server,
            &crew,
            WINDOWS,
            &["update", "--set-key", &testdata(name).display().to_string()],
        );
        assert!(out.status.success(), "{}", text(&out));
        stdout(&out)
    };
    let said = set_key("test.pub");
    assert!(said.starts_with(&format!("pinned update key {KEY_ID} in ")), "{said}");
    let pinned = env.config_dir().join("update.pub");
    assert_eq!(
        fs::read_to_string(&pinned).expect("pinned"),
        fs::read_to_string(testdata("test.pub")).expect("test.pub")
    );
    assert_eq!(fs::metadata(&pinned).expect("meta").permissions().mode() & 0o777, 0o600);
    let out = env.run(&server, &crew, WINDOWS, &["update", "--show-key"]);
    assert_eq!(stdout(&out), format!("update key {KEY_ID} ({})\n", pinned.display()));
    let out = env.run(&server, &crew, WINDOWS, &["update", "--show-key", "--check"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    // A pinned key others can read or write is refused, never used.
    fs::set_permissions(&pinned, fs::Permissions::from_mode(0o644)).expect("chmod");
    let out = env.run(&server, &crew, WINDOWS, &["update", "--show-key"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(stderr(&out).contains("cannot be trusted"), "{}", text(&out));
    fs::set_permissions(&pinned, fs::Permissions::from_mode(0o600)).expect("chmod");

    // With a key, an unsigned release is refused before it is downloaded.
    let unsigned = env.write("crew-unsigned", b"#!/bin/sh\necho crew 98.0.0\n");
    env.publish(&server, &unsigned, "98.0.0", None);
    let out = env.run(&server, &crew, WINDOWS, &["update"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let err = stderr(&out);
    assert!(
        err.contains(&format!("is not signed, and this machine pins update key {KEY_ID}")),
        "{err}"
    );
    assert!(err.contains("left in place"), "{err}");
    assert_eq!(fs::read(&crew).expect("read"), original, "old binary kept");

    // A validly signed older release served as a newer one: the trusted comment says 98.0.0.
    env.publish(&server, &signed, "99.0.0", Some(&testdata("crew-99.0.0.old.minisig")));
    let out = env.run(&server, &crew, WINDOWS, &["update"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        stderr(&out).contains("signature refused: the signature is for version 98.0.0, the manifest offers 99.0.0"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(&crew).expect("read"), original);

    // Tampered bytes under a good signature.
    let mut tampered = artifact.clone();
    tampered[25] ^= 1;
    let tampered = env.write("crew-tampered", &tampered);
    env.publish(&server, &tampered, "99.0.0", Some(&testdata("crew-99.0.0.any.minisig")));
    let out = env.run(&server, &crew, WINDOWS, &["update"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        stderr(&out).contains("does not match the downloaded bytes"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(&crew).expect("read"), original);

    // The right bytes, signed, but this machine pins another key.
    env.publish(&server, &signed, "99.0.0", Some(&testdata("crew-99.0.0.any.minisig")));
    let said = set_key("other.pub");
    assert!(said.contains(&format!("(it replaces key {KEY_ID})")), "{said}");
    let out = env.run(&server, &crew, WINDOWS, &["update"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        stderr(&out).contains("another key than the pinned one"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(&crew).expect("read"), original);
    assert_eq!(names(&env.root.join("bin")), ["crew"], "no temp file left");

    // The owner's key: installed, and the trusted comment `crewwire 99.0.0` matches.
    set_key("test.pub");
    let out = env.run(&server, &crew, WINDOWS, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(stdout(&out).contains("crew updated "), "{}", text(&out));
    assert!(!stdout(&out).contains("warning"), "{}", text(&out));
    assert_eq!(fs::read(&crew).expect("read"), artifact);

    // require_signature = false lets an unsigned release through a pinned key, with a warning.
    env.reinstall();
    let unsigned = env.write("crew-unsigned-2", b"#!/bin/sh\necho crew 99.0.1\n");
    env.publish(&server, &unsigned, "99.0.1", None);
    env.conf("[update]\nrequire_signature = false\n");
    let out = env.run(&server, &crew, WINDOWS, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        stdout(&out).contains("warning: crew 99.0.1 is not signed"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(&crew).expect("read"), fs::read(&unsigned).expect("unsigned"));
    env.conf("");

    // No key: as before, with one warning line on stdout. A server that publishes signed binaries
    // only (signed_only) refuses it instead.
    fs::remove_file(&pinned).expect("unpin");
    env.reinstall();
    let out = env.run(&server, &crew, WINDOWS, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    let said = stdout(&out);
    assert_eq!(said.matches("warning: no update key is pinned").count(), 1, "{said}");
    let strict = Server::start(&env.root, "strict", "[updates]\nsigned_only = true\n");
    env.publish(&strict, &signed, "99.0.0", Some(&testdata("crew-99.0.0.any.minisig")));
    env.reinstall();
    let out = env.run(&strict, &crew, WINDOWS, &["update"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        stderr(&out).contains("the server publishes signed binaries only, and no update key is pinned"),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(&crew).expect("read"), original);
    drop(strict);

    daemon_applies_announced_updates(&env, &server, &artifact);
}

/// `crew daemon` with `[update] auto`, against the server of the first part, whose stable slot
/// holds the unsigned 99.0.1.
fn daemon_applies_announced_updates(env: &Env, server: &Server, artifact: &[u8]) {
    let crew = env.installed();
    let signed = testdata("crew-99.0.0");
    env.publish(server, &signed, "99.0.0", Some(&testdata("crew-99.0.0.any.minisig")));
    env.reinstall();
    let original = fs::read(&crew).expect("read");
    let state = env.config_dir().join("daemon-update.json");
    let daemon = |args: &[&str], supervised: bool| {
        let mut cmd = env.command(server, &crew, WINDOWS, args);
        if supervised {
            cmd.env("INVOCATION_ID", "0123456789abcdef");
        }
        cmd.output().expect("run crew daemon")
    };

    // A job is spooled first (no session takes it), by a daemon that does not update.
    let out = env.run(
        server,
        &crew,
        LINUX,
        &["send", "windows", "Probe", "--body", "secret body"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let id = stdout(&out).split_whitespace().next().expect("id").to_owned();
    let out = daemon(&["daemon", "--once", "--timeout", "5"], false);
    assert!(out.status.success(), "{}", text(&out));
    let err = stderr(&out);
    assert!(err.contains(&format!("{id} stored and confirmed")), "{err}");
    assert!(
        err.contains("update 99.0.0 available; [update] auto is off, so the owner runs `crew update`"),
        "{err}"
    );
    let spool = env.config_dir().join("spool");
    let spooled = find(&spool, &format!("{id}.json")).expect("spooled job");
    let job = fs::read(&spooled).expect("job");

    // auto without a pinned key: said once, nothing done.
    env.conf("[update]\nauto = true\n");
    let out = daemon(&["daemon", "--timeout", "3"], false);
    assert!(out.status.success(), "{}", text(&out));
    let err = stderr(&out);
    assert_eq!(
        err.matches("[update] auto needs a pinned update key").count(),
        1,
        "{err}"
    );
    assert_eq!(fs::read(&crew).expect("read"), original);
    assert!(!state.exists(), "no attempt recorded");

    // Opted in with the owner's key, under a service manager: download, verify, replace, drain,
    // exit 10 for the restart. The spool stays as it was.
    let out = env.run(
        server,
        &crew,
        WINDOWS,
        &["update", "--set-key", &testdata("test.pub").display().to_string()],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = daemon(&["daemon", "--timeout", "30"], true);
    assert_eq!(out.status.code(), Some(10), "{}", text(&out));
    let err = stderr(&out);
    for line in [
        "applying update 99.0.0",
        "crew updated ",
        "stopping for the update to crew 99.0.0: no new deliveries",
        "stopped for the update to crew 99.0.0; the spool is kept",
        "exits 10 so the service manager starts crew 99.0.0",
    ] {
        assert!(err.contains(line), "{line}: {err}");
    }
    assert!(
        !err.contains("secret body") && !err.contains("Probe"),
        "ids only: {err}"
    );
    assert!(out.stdout.is_empty(), "nothing on stdout: {}", text(&out));
    assert_eq!(fs::read(&crew).expect("read"), artifact, "replaced by the signed build");
    assert_eq!(fs::read(&spooled).expect("job"), job, "spool untouched");
    let record = fs::read_to_string(&state).expect("attempt recorded");
    assert!(record.contains("\"updated\""), "{record}");

    // Within the hour no second attempt, even after a restart.
    env.reinstall();
    let out = daemon(&["daemon", "--timeout", "3"], true);
    assert!(out.status.success(), "{}", text(&out));
    let err = stderr(&out);
    assert!(err.contains("the last attempt was less than an hour ago"), "{err}");
    assert!(!err.contains("applying update"), "{err}");
    assert_eq!(fs::read(&crew).expect("read"), original);

    // Without a service manager it starts the new binary itself, with the same arguments.
    fs::remove_file(&state).expect("forget the attempt");
    let out = daemon(&["daemon", "--timeout", "30"], false);
    let err = stderr(&out);
    assert!(err.contains("starts crew 99.0.0 in its place"), "{}", text(&out));
    // The signed test script predates the rename and prints its old name; its bytes cannot change.
    assert_eq!(stdout(&out), "rack 99.0.0 ran: daemon --timeout 30\n", "{}", text(&out));
    assert!(out.status.success(), "the new binary's own exit: {}", text(&out));
    assert_eq!(fs::read(&crew).expect("read"), artifact);

    // A failed attempt keeps the running crew, and counts as the hour's attempt.
    env.reinstall();
    fs::remove_file(&state).expect("forget the attempt");
    let mut tampered = artifact.to_vec();
    tampered[25] ^= 1;
    let tampered = env.write("crew-tampered-2", &tampered);
    env.publish(server, &tampered, "99.0.2", Some(&testdata("crew-99.0.0.any.minisig")));
    let out = daemon(&["daemon", "--timeout", "3"], true);
    assert!(out.status.success(), "it keeps running: {}", text(&out));
    let err = stderr(&out);
    assert!(err.contains("applying update 99.0.2"), "{err}");
    assert!(err.contains("signature refused"), "{err}");
    assert!(
        err.contains("the daemon keeps running this crew, next try in an hour"),
        "{err}"
    );
    assert_eq!(fs::read(&crew).expect("read"), original);
    assert!(fs::read_to_string(&state).expect("record").contains("failed: "));
    let out = daemon(&["daemon", "--timeout", "3"], true);
    assert!(out.status.success(), "{}", text(&out));
    let err = stderr(&out);
    assert!(
        err.contains("less than an hour ago") && !err.contains("applying update"),
        "{err}"
    );
    assert_eq!(names(&env.root.join("bin")), ["crew"], "no temp file left");
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// `name` somewhere under `dir` (the spool has one directory per server).
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let path = e.path();
        if path.is_dir() {
            find(&path, name)
        } else {
            (e.file_name().to_string_lossy() == name).then_some(path)
        }
    })
}
