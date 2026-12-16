//! `crew root-update` (decision #128, task #131) end to end on a staged system install: a
//! fabricated `/` under `CREW_TEST_ROOT` owned by this test's uid, which plays root
//! (`CREW_TEST_ROOT_UID`) and the worker at once, since a test cannot make root's or another
//! user's files. The server runs in-process; the signed artifact is `testdata/minisign/crew-99.0.0`
//! with its signatures, as in `auto_update.rs`. `systemctl` is a fake script on the only `PATH`
//! directory, which records its arguments: no real unit is ever touched (and on a staged root the
//! restart is `systemctl --root=DIR restart ...`, which a real systemctl refuses anyway).
//! One test function on purpose: it writes executables that `crew` then runs, and a parallel test
//! forking meanwhile could hold one open for writing (ETXTBSY). Debug builds only: a release build
//! ignores `CREW_TEST_ROOT`.
#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const ADMIN: &str = "linux-token-0123456789abcdef";
const WORKER: &str = "worker-token-0123456789abcdef";
const TARGET: &str = env!("CREW_TARGET");

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/minisign")
        .join(name)
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

fn text(out: &Output) -> String {
    format!(
        "status {}\nstdout: {}stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

struct Stage {
    top: PathBuf,
    root: PathBuf,
    uid: u32,
    url: String,
    server: Option<crewwire_server::Running>,
}

impl Stage {
    fn new() -> Self {
        let top = std::env::temp_dir().join(format!("crew-root-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let root = top.join("root");
        for d in [
            "etc/crew",
            "etc/systemd/system",
            "usr/local/bin",
            "var/lib/crew/home",
            "var/lib/crew-update",
            "fakebin",
        ] {
            fs::create_dir_all(root.join(d)).expect("dir");
        }
        fs::create_dir_all(top.join("data")).expect("data");
        let top = fs::canonicalize(&top).expect("canonical");
        let root = top.join("root");
        for d in [
            "",
            "etc",
            "etc/crew",
            "etc/systemd",
            "etc/systemd/system",
            "usr",
            "usr/local",
            "usr/local/bin",
            "var",
            "var/lib",
            "var/lib/crew-update",
            "fakebin",
        ] {
            chmod(&root.join(d), 0o755);
        }
        chmod(&top, 0o755);
        chmod(&root.join("var/lib/crew"), 0o750);
        chmod(&root.join("var/lib/crew/home"), 0o700);
        let meta = fs::metadata(&root).expect("root");
        let (uid, gid) = (meta.uid(), meta.gid());
        fs::write(
            root.join("etc/passwd"),
            format!("root:x:{uid}:{gid}:root:/root:/bin/bash\ncrew-worker:x:{uid}:{gid}::/var/lib/crew/home:/usr/sbin/nologin\n"),
        )
        .expect("passwd");
        fs::write(root.join("etc/group"), format!("root:x:{gid}:\ncrew:x:{gid}:\n")).expect("group");
        let install = format!(
            "version = 1\nmode = \"system\"\nworker_user = \"crew-worker\"\nworker_uid = {uid}\nsudo = \"actions\"\n\
             installed_at = 2026-12-15T18:00:00Z\ninstaller_version = \"0.3.0\"\n"
        );
        let file = |rel: &str, text: &str, mode: u32| {
            let path = root.join(rel);
            fs::write(&path, text).expect("write");
            chmod(&path, mode);
        };
        file("etc/crew/install.toml", &install, 0o644);
        let config = crewwire_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n[agents.linux]\ntoken = \"{ADMIN}\"\nadmin = true\n\
             [agents.rtx]\ntoken = \"{WORKER}\"\n",
            top.join("data").display().to_string()
        ))
        .expect("config");
        let server = crewwire_server::start(&config).expect("start");
        let url = format!("http://{}", server.addr());
        file("etc/crew/crew.conf", &Self::conf(&url, true), 0o640);
        file(
            "etc/crew/update.pub",
            &fs::read_to_string(testdata("test.pub")).expect("pub"),
            0o644,
        );
        fs::copy(env!("CARGO_BIN_EXE_crew"), root.join("usr/local/bin/crew")).expect("installed crew");
        chmod(&root.join("usr/local/bin/crew"), 0o755);
        file(
            "fakebin/systemctl",
            &format!("#!/bin/sh\necho \"$@\" >> {}\n", top.join("systemctl.log").display()),
            0o755,
        );
        Self {
            top,
            root,
            uid,
            url,
            server: Some(server),
        }
    }

    fn conf(url: &str, auto: bool) -> String {
        format!("url = \"{url}\"\ntoken = \"{WORKER}\"\n[update]\nauto = {auto}\n")
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn request_path(&self) -> PathBuf {
        self.at("var/lib/crew/update-request.json")
    }

    fn request(&self, version: &str) {
        fs::write(
            self.request_path(),
            format!("{{\"version\":\"{version}\",\"requested_at\":1797336000}}"),
        )
        .expect("request");
        chmod(&self.request_path(), 0o600);
    }

    fn reset_backoff(&self) {
        let _ = fs::remove_file(self.at("var/lib/crew-update/state.json"));
    }

    fn record(&self) -> String {
        fs::read_to_string(self.at("var/lib/crew-update/state.json")).unwrap_or_default()
    }

    /// `crew root-update` as the staged root.
    fn root_update(&self) -> Output {
        Command::new(env!("CARGO_BIN_EXE_crew"))
            .arg("root-update")
            .env_clear()
            .env("PATH", self.at("fakebin"))
            .env("CREW_TEST_ROOT", &self.root)
            .env("CREW_TEST_ROOT_UID", self.uid.to_string())
            .stdin(Stdio::null())
            .output()
            .expect("run crew")
    }

    /// `crew publish` as the admin agent, from the user install.
    fn publish(&self, file: &Path, version: &str, sig: Option<&Path>) {
        let (file, sig) = (file.display().to_string(), sig.map(|s| s.display().to_string()));
        let mut args = vec!["publish", "--target", TARGET, "--version", version];
        if let Some(sig) = &sig {
            args.extend(["--sig", sig.as_str()]);
        }
        args.push(&file);
        let out = Command::new(env!("CARGO_BIN_EXE_crew"))
            .args(&args)
            .env("CREW_URL", &self.url)
            .env("CREW_TOKEN", ADMIN)
            .env("HOME", self.top.join("home"))
            .env("XDG_CONFIG_HOME", self.top.join("home/.config"))
            .env_remove("CREW_CONFIG")
            .output()
            .expect("publish");
        assert!(out.status.success(), "publish: {}", text(&out));
    }

    fn installed(&self) -> Vec<u8> {
        fs::read(self.at("usr/local/bin/crew")).expect("installed")
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(s) = self.server.take() {
            s.stop();
        }
        let _ = fs::remove_dir_all(&self.top);
    }
}

fn refused(s: &Stage, why: &str, original: &[u8]) -> String {
    let out = s.root_update();
    let said = text(&out);
    assert_eq!(out.status.code(), Some(1), "{why}: {said}");
    assert!(said.contains(why), "{why}: {said}");
    assert_eq!(s.installed(), original, "the old binary stays: {why}");
    assert!(!s.at("usr/local/bin/crew.old").exists(), "{why}");
    assert!(!s.top.join("systemctl.log").exists(), "no restart: {why}");
    said
}

#[test]
fn root_applies_only_a_signed_newer_release_and_restarts_the_daemon() {
    if !cfg!(debug_assertions) {
        return;
    }
    let s = Stage::new();
    let original = s.installed();
    let artifact = fs::read(testdata("crew-99.0.0")).expect("artifact");
    let sig = testdata("crew-99.0.0.minisig");

    // Outside a system install (the cargo config's empty test root): refused, exit 2.
    let out = Command::new(env!("CARGO_BIN_EXE_crew"))
        .arg("root-update")
        .env("HOME", s.top.join("home"))
        .env("XDG_CONFIG_HOME", s.top.join("home/.config"))
        .output()
        .expect("crew");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(text(&out).contains("only in a system install"), "{}", text(&out));
    let out = Command::new(env!("CARGO_BIN_EXE_crew"))
        .args(["root-update", "now"])
        .env("CREW_TEST_ROOT", &s.root)
        .env("CREW_TEST_ROOT_UID", s.uid.to_string())
        .output()
        .expect("crew");
    assert_eq!(out.status.code(), Some(2), "no arguments: {}", text(&out));

    // No request: nothing to do.
    let out = s.root_update();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("no update request; nothing to do"),
        "{}",
        text(&out)
    );

    // Unsigned: refused before the download, the old binary kept, an hour's backoff recorded.
    s.publish(&testdata("crew-99.0.0"), "99.0.0", None);
    s.request("99.0.0");
    refused(&s, "is not signed, and this machine pins update key", &original);
    assert!(s.record().contains("\"ok\":false"), "{}", s.record());
    assert!(!s.request_path().exists(), "a request dealt with is removed");
    // The backoff: the next request waits, and stays.
    s.request("99.0.0");
    let out = s.root_update();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("a failed attempt less than an hour ago"),
        "{}",
        text(&out)
    );
    assert!(s.request_path().exists(), "a request waiting for the backoff stays");
    s.reset_backoff();

    // Tampered bytes with the real signature.
    let mut tampered = artifact.clone();
    tampered[20] ^= 1;
    let tampered_path = s.top.join("crew-tampered");
    fs::write(&tampered_path, &tampered).expect("tampered");
    s.publish(&tampered_path, "99.0.0", Some(&sig));
    s.request("99.0.0");
    refused(&s, "does not match the downloaded bytes", &original);
    s.reset_backoff();

    // A signed binary served as another version: the trusted comment says 99.0.0.
    s.publish(&testdata("crew-99.0.0"), "99.0.1", Some(&sig));
    s.request("99.0.0");
    refused(&s, "the signature is for version 99.0.0", &original);
    s.reset_backoff();

    // The manifest offers less than the request.
    s.publish(&testdata("crew-99.0.0"), "99.0.0", Some(&sig));
    s.request("100.0.0");
    refused(
        &s,
        "the manifest offers 99.0.0, older than the requested 100.0.0",
        &original,
    );
    s.reset_backoff();

    // No pinned key: nothing is downloaded.
    let key = s.at("etc/crew/update.pub");
    let aside = s.top.join("update.pub");
    fs::rename(&key, &aside).expect("key aside");
    s.request("99.0.0");
    refused(&s, "no update key at /etc/crew/update.pub", &original);
    fs::rename(&aside, &key).expect("key back");
    s.reset_backoff();

    // Requests root refuses to read: a link, then one that is no request; both stay for the owner.
    let secret = s.top.join("secret.json");
    fs::write(&secret, "{\"version\":\"99.0.0\",\"requested_at\":1}").expect("secret");
    std::os::unix::fs::symlink(&secret, s.request_path()).expect("link");
    refused(&s, "not a regular file (a link?)", &original);
    fs::remove_file(s.request_path()).expect("rm link");
    fs::write(
        s.request_path(),
        "{\"version\":\"99.0.0\",\"requested_at\":1,\"url\":\"http://x\"}",
    )
    .expect("bad");
    refused(&s, "unknown field", &original);
    fs::write(s.request_path(), "x".repeat(2000)).expect("big");
    refused(&s, "larger than 1 KiB", &original);
    assert_eq!(s.record(), "", "a refused read is no attempt");

    // Not newer than the installed crew, and auto off: nothing to do, the request removed.
    s.request("0.0.1");
    let out = s.root_update();
    assert!(
        out.status.success() && text(&out).contains("nothing to do"),
        "{}",
        text(&out)
    );
    assert!(!s.request_path().exists());
    fs::write(s.at("etc/crew/crew.conf"), Stage::conf(&s.url, false)).expect("auto off");
    s.request("99.0.0");
    let out = s.root_update();
    assert!(
        out.status.success() && text(&out).contains("auto is off"),
        "{}",
        text(&out)
    );
    assert_eq!(s.installed(), original);
    fs::write(s.at("etc/crew/crew.conf"), Stage::conf(&s.url, true)).expect("auto on");

    // The happy path: signed, newer, as requested.
    s.request("99.0.0");
    let out = s.root_update();
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    for line in [
        "the worker asks for crew 99.0.0",
        "checking against the pinned update key 95546C2D8A39262F",
        "-> 99.0.0",
        "restarting crew-daemon.service",
        "crew: root-update: done",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    assert_eq!(s.installed(), artifact, "the signed binary is in place");
    assert_eq!(
        fs::read(s.at("usr/local/bin/crew.old")).expect("old"),
        original,
        "the previous binary kept"
    );
    let meta = fs::metadata(s.at("usr/local/bin/crew")).expect("meta");
    assert_eq!(meta.permissions().mode() & 0o7777, 0o755);
    assert_eq!(meta.uid(), s.uid, "root's (the stage's root)");
    let leftovers: Vec<String> = fs::read_dir(s.at("usr/local/bin"))
        .expect("bin")
        .map(|e| e.expect("e").file_name().to_string_lossy().into_owned())
        .collect();
    let mut leftovers = leftovers;
    leftovers.sort();
    assert_eq!(leftovers, ["crew", "crew.old"], "no download left behind");
    assert_eq!(
        fs::read_to_string(s.top.join("systemctl.log")).expect("restart"),
        format!("--root={} restart crew-daemon.service\n", s.root.display())
    );
    assert!(!s.request_path().exists(), "the request is removed");
    assert!(s.record().contains("\"ok\":true") && s.record().contains("updated to 99.0.0"));
    assert_eq!(
        fs::metadata(s.at("var/lib/crew-update/state.json"))
            .expect("record")
            .permissions()
            .mode()
            & 0o777,
        0o644
    );

    // Within ten minutes of an update, the next request waits.
    s.request("99.0.1");
    let out = s.root_update();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("an update less than 10 minutes ago"),
        "{}",
        text(&out)
    );
}
