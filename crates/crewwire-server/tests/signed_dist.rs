//! Signed `crew` and `crewwire-mcp` binaries and the update notice (decision #128, tasks
//! #129 and #138), against a real server on a random loopback port.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const ADMIN: &str = "admin-token-0123456789abcdef";
const PEER: &str = "peer-token-0123456789abcdef0";
const AGENTS: &str = "[agents.admin]\ntoken = \"admin-token-0123456789abcdef\"\nadmin = true\n\
                      [agents.peer]\ntoken = \"peer-token-0123456789abcdef0\"\n";
const MINISIG: &str = include_str!("../../../testdata/test.minisig");
const LINUX: &str = "/dist/x86_64-unknown-linux-gnu/crew";
const WINDOWS: &str = "/dist/x86_64-pc-windows-gnu/crew.exe";
const LINUX_MCP: &str = "/dist/x86_64-unknown-linux-gnu/crewwire-mcp";
const WINDOWS_MCP: &str = "/dist/x86_64-pc-windows-gnu/crewwire-mcp.exe";
/// The old name's slot (decision #135), which clients from before the rename update from.
const OLD_LINUX: &str = "/dist/x86_64-unknown-linux-gnu/rack";

struct Server {
    running: Option<crewwire_server::Running>,
    base: String,
    dir: PathBuf,
    http: ureq::Agent,
}

impl Server {
    /// `extra` is appended to the config after the agents.
    fn start(extra: &str) -> Self {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("crewwire-signed-{}-{run}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = crewwire_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n{AGENTS}{extra}",
            dir.display().to_string()
        ))
        .expect("config");
        let running = crewwire_server::start(&config).expect("start");
        let base = format!("http://{}", running.addr());
        let http = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent();
        Self {
            running: Some(running),
            base,
            dir,
            http,
        }
    }

    fn get(&self, path: &str, token: &str, headers: &[(&str, &str)]) -> (u16, Value) {
        let mut req = self
            .http
            .get(format!("{}{path}", self.base))
            .header("Authorization", format!("Bearer {token}"));
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let mut resp = req.call().expect("http");
        let status = resp.status().as_u16();
        (status, resp.body_mut().read_json().unwrap_or(Value::Null))
    }

    fn publish(&self, path: &str, token: &str, bytes: &[u8], version: &str, sig_hex: Option<&str>) -> (u16, Value) {
        let mut req = self
            .http
            .put(format!("{}{path}", self.base))
            .header("Authorization", format!("Bearer {token}"))
            .header("X-Sha256", sha(bytes))
            .header("X-Version", version);
        if let Some(sig) = sig_hex {
            req = req.header("X-Minisig", sig);
        }
        let mut resp = req.send(bytes).expect("publish");
        let status = resp.status().as_u16();
        (status, resp.body_mut().read_json().unwrap_or(Value::Null))
    }

    fn audit(&self) -> Vec<(String, String, Option<String>, String)> {
        let (status, audit) = self.get("/admin/audit", ADMIN, &[]);
        assert_eq!(status, 200, "{audit}");
        audit["entries"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter(|e| e["action"].as_str().is_some_and(|a| a.starts_with("dist.")))
                    .map(|e| {
                        let s = |k: &str| e[k].as_str().unwrap_or_default().to_owned();
                        (
                            s("actor"),
                            s("action"),
                            e["target"].as_str().map(str::to_owned),
                            s("result"),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(r) = self.running.take() {
            r.stop();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

/// What `rack update` 0.2.2 deserializes from the manifest, copied from
/// `crates/rack/src/update/origin.rs` before signatures (unknown keys are ignored there): the top
/// level, which is the old name's slot.
#[derive(serde::Deserialize)]
struct OldManifest {
    #[serde(default)]
    targets: std::collections::HashMap<String, OldEntry>,
    #[serde(default)]
    prerelease: Option<Value>,
}

#[derive(serde::Deserialize)]
struct OldEntry {
    version: String,
    file: String,
    size: u64,
    sha256: String,
}

#[test]
fn publish_with_and_without_signature() {
    let s = Server::start("");
    let (status, published) = s.publish(LINUX, ADMIN, b"signed 0.2.0", "0.2.0", Some(&hex(MINISIG.as_bytes())));
    assert_eq!(
        (status, published["signature"].as_str()),
        (200, Some(MINISIG)),
        "{published}"
    );
    let (status, published) = s.publish(WINDOWS, ADMIN, b"MZ unsigned", "0.2.0", None);
    assert_eq!((status, published["signature"].clone()), (200, Value::Null));

    // The same signed bytes under the old name, for clients from before the rename.
    let (status, _) = s.publish(
        OLD_LINUX,
        ADMIN,
        b"signed 0.2.0",
        "0.2.0",
        Some(&hex(MINISIG.as_bytes())),
    );
    assert_eq!(status, 200);

    let (status, m) = s.get("/dist/manifest", PEER, &[]);
    assert_eq!(status, 200);
    assert_eq!(m["signed_only"], false);
    let crew = &m["programs"]["crew"];
    assert_eq!(
        crew["targets"]["x86_64-unknown-linux-gnu"],
        json!({"version": "0.2.0", "file": "crew", "size": 12, "sha256": sha(b"signed 0.2.0"), "signature": MINISIG})
    );
    assert_eq!(crew["targets"]["x86_64-pc-windows-gnu"]["signature"], Value::Null);

    // A client from before signatures reads the same entries.
    let old: OldManifest = serde_json::from_value(m).expect("the old client parses the manifest");
    let e = &old.targets["x86_64-unknown-linux-gnu"];
    assert_eq!(
        (e.version.as_str(), e.file.as_str(), e.size, e.sha256.as_str()),
        ("0.2.0", "rack", 12, sha(b"signed 0.2.0").as_str())
    );
    assert!(old.prerelease.is_some_and(|p| p.is_object()));

    let (status, who) = s.get("/whoami", PEER, &[]);
    assert_eq!(status, 200);
    let features = who["features"].as_array().cloned().unwrap_or_default();
    assert!(features.contains(&json!("signatures")) && features.contains(&json!("update_notice")));
}

#[test]
fn bad_signatures_are_refused_before_anything_is_stored() {
    let s = Server::start("");
    let body = b"crew 0.3.0";
    let cases = [
        ("not hex", "zz".to_owned()),
        ("odd length", "abc".to_owned()),
        ("over 1 KiB", hex(&[b'a'; 1025])),
        ("not text", hex(&[0xff, 0xfe, 0x00])),
        ("wrong shape", hex(b"untrusted comment: x\nnot base64!\n")),
        ("CRLF", hex(MINISIG.replace('\n', "\r\n").as_bytes())),
        ("five lines", hex(format!("{MINISIG}more\n").as_bytes())),
    ];
    for (what, sig) in cases {
        let (status, err) = s.publish(LINUX, ADMIN, body, "0.3.0", Some(&sig));
        assert_eq!((status, code(&err)), (400, "bad_request"), "{what}: {err}");
        assert!(
            err["error"]["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("X-Minisig")),
            "{what}: {err}"
        );
    }
    let (status, m) = s.get("/dist/manifest", PEER, &[]);
    assert_eq!(
        (status, m["programs"]["crew"]["targets"].clone()),
        (200, json!({})),
        "nothing was published"
    );

    // Only admins publish, signed or not, and the refusal is audited.
    let (status, err) = s.publish(LINUX, PEER, body, "0.3.0", Some(&hex(MINISIG.as_bytes())));
    assert_eq!((status, code(&err)), (403, "not_admin"));
    let audit = s.audit();
    assert!(
        audit.contains(&(
            "peer".to_owned(),
            "dist.publish".to_owned(),
            None,
            "not_admin".to_owned()
        )),
        "{audit:?}"
    );
    assert!(
        audit.contains(&(
            "admin".to_owned(),
            "dist.publish".to_owned(),
            Some("crew x86_64-unknown-linux-gnu 0.3.0 unsigned".to_owned()),
            "bad_request".to_owned()
        )),
        "{audit:?}"
    );
}

#[test]
fn signed_only_refuses_unsigned_publishes() {
    let s = Server::start("[updates]\nsigned_only = true\n");
    let (status, err) = s.publish(LINUX, ADMIN, b"unsigned", "0.2.0", None);
    assert_eq!((status, code(&err)), (400, "bad_request"));
    assert!(
        err["error"]["hint"].as_str().is_some_and(|h| h.contains("--sig")),
        "{err}"
    );
    let (status, m) = s.get("/dist/manifest", PEER, &[]);
    assert_eq!(
        (
            status,
            m["signed_only"].clone(),
            m["programs"]["crew"]["targets"].clone()
        ),
        (200, json!(true), json!({}))
    );

    let (status, _) = s.publish(LINUX, ADMIN, b"signed", "0.2.0", Some(&hex(MINISIG.as_bytes())));
    assert_eq!(status, 200);
    let (status, m) = s.get("/dist/manifest", PEER, &[]);
    let crew = &m["programs"]["crew"];
    assert_eq!(
        (
            status,
            crew["targets"]["x86_64-unknown-linux-gnu"]["signature"].as_str()
        ),
        (200, Some(MINISIG))
    );
    assert_eq!(crew["version"], "0.2.0");
}

#[test]
fn update_notice_only_when_newer() {
    let s = Server::start("");
    let linux_hdr = |v: &'static str| [("X-Crew-Version", v), ("X-Crew-Os", "linux")];
    let (status, who) = s.get("/whoami", PEER, &linux_hdr("0.1.0"));
    assert_eq!((status, who.get("update")), (200, None), "nothing published");

    assert_eq!(s.publish(LINUX, ADMIN, b"linux", "0.2.0", None).0, 200);
    assert_eq!(s.publish(WINDOWS, ADMIN, b"MZ win", "0.3.0", None).0, 200);

    // Linux has two targets, so `X-Crew-Os: linux` alone cannot tell which.
    let (_, who) = s.get("/whoami", PEER, &linux_hdr("0.1.0"));
    assert_eq!(
        who["update"],
        json!({"version": "0.3.0", "target_known": false, "targets": ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-gnu"]})
    );
    let with_target = [
        ("X-Crew-Version", "0.1.0"),
        ("X-Crew-Os", "linux"),
        ("X-Crew-Target", "x86_64-unknown-linux-gnu"),
    ];
    let (_, who) = s.get("/whoami", PEER, &with_target);
    assert_eq!(who["update"], json!({"version": "0.2.0", "target_known": true}));
    let (_, who) = s.get(
        "/whoami",
        PEER,
        &[("X-Crew-Version", "0.2.0"), ("X-Crew-Os", "windows")],
    );
    assert_eq!(
        who["update"],
        json!({"version": "0.3.0", "target_known": true}),
        "windows has one target"
    );

    // Equal or newer: no notice. No version, or an invalid one: no notice and no error.
    for headers in [
        &[
            ("X-Crew-Version", "0.2.0"),
            ("X-Crew-Target", "x86_64-unknown-linux-gnu"),
        ][..],
        &[("X-Crew-Version", "0.3.0"), ("X-Crew-Os", "windows")][..],
        &[("X-Crew-Version", "0.9.0")][..],
        &[][..],
        &[("X-Crew-Version", "latest")][..],
    ] {
        let (status, who) = s.get("/whoami", PEER, headers);
        assert_eq!((status, who.get("update")), (200, None), "{headers:?}");
    }
    // An unknown target counts as no target.
    let (_, who) = s.get(
        "/whoami",
        PEER,
        &[("X-Crew-Version", "0.2.5"), ("X-Crew-Target", "x86_64-apple-darwin")],
    );
    assert_eq!(
        who["update"],
        json!({"version": "0.3.0", "target_known": false, "targets": ["x86_64-pc-windows-gnu"]})
    );

    // The long polls carry it too.
    let (status, inbox) = s.get("/inbox/wait?since=0&timeout=0", PEER, &with_target);
    assert_eq!(
        (status, inbox["update"]["version"].as_str()),
        (200, Some("0.2.0")),
        "{inbox}"
    );
    let mut daemon = with_target.to_vec();
    daemon.push(("X-Crew-Client", "daemon"));
    let (status, deliveries) = s.get("/deliveries/wait?timeout=0", PEER, &daemon);
    assert_eq!(
        (status, deliveries["update"]["version"].as_str()),
        (200, Some("0.2.0")),
        "{deliveries}"
    );
    let (_, deliveries) = s.get(
        "/deliveries/wait?timeout=0",
        PEER,
        &[
            ("X-Crew-Version", "0.3.0"),
            ("X-Crew-Os", "windows"),
            ("X-Crew-Client", "daemon"),
        ],
    );
    assert_eq!(deliveries.get("update"), None);
    // A notice, never a way to fetch: no path, hash or signature in it.
    assert!(
        ["sha256", "path", "signature", "file", "size"]
            .iter()
            .all(|k| inbox["update"].get(k).is_none())
    );
}

#[test]
fn downloads_are_audited() {
    let s = Server::start("");
    assert_eq!(
        s.publish(LINUX, ADMIN, b"linux", "0.2.0", Some(&hex(MINISIG.as_bytes())))
            .0,
        200
    );
    assert_eq!(s.publish(LINUX, ADMIN, b"test", "0.2.1-1", None).0, 200);
    let mut resp = s
        .http
        .get(format!("{}{LINUX}", s.base))
        .header("Authorization", format!("Bearer {PEER}"))
        .call()
        .expect("download");
    assert_eq!(resp.body_mut().read_to_vec().expect("bytes"), b"linux");
    let (status, _) = s.get("/dist/pre/x86_64-unknown-linux-gnu/crew", PEER, &[]);
    assert_eq!(status, 200);
    let (status, _) = s.get(WINDOWS, PEER, &[]);
    assert_eq!(status, 404, "nothing published, nothing audited");

    let entry = |actor: &str, action: &str, target: &str| {
        (
            actor.to_owned(),
            action.to_owned(),
            Some(target.to_owned()),
            "ok".to_owned(),
        )
    };
    assert_eq!(
        s.audit(),
        vec![
            entry("peer", "dist.download", "crew x86_64-unknown-linux-gnu 0.2.1-1"),
            entry("peer", "dist.download", "crew x86_64-unknown-linux-gnu 0.2.0"),
            entry(
                "admin",
                "dist.publish",
                "crew x86_64-unknown-linux-gnu 0.2.1-1 unsigned"
            ),
            entry("admin", "dist.publish", "crew x86_64-unknown-linux-gnu 0.2.0 signed"),
        ],
        "newest first, never a token or a body"
    );
}

impl Server {
    /// The bytes of a download, or the status of a refusal.
    fn fetch(&self, path: &str) -> Result<Vec<u8>, (u16, Value)> {
        let mut resp = self
            .http
            .get(format!("{}{path}", self.base))
            .header("Authorization", format!("Bearer {PEER}"))
            .call()
            .expect("download");
        let status = resp.status().as_u16();
        if status == 200 {
            Ok(resp.body_mut().read_to_vec().expect("bytes"))
        } else {
            Err((status, resp.body_mut().read_json().unwrap_or(Value::Null)))
        }
    }
}

#[test]
fn crewwire_mcp_is_published_and_fetched_apart_from_crew() {
    let s = Server::start("");
    let sig = hex(MINISIG.as_bytes());
    assert_eq!(s.publish(LINUX, ADMIN, b"crew 0.3.0", "0.3.0", None).0, 200);
    let (status, published) = s.publish(LINUX_MCP, ADMIN, b"mcp 0.3.0", "0.3.0", Some(&sig));
    assert_eq!(status, 200, "{published}");
    assert_eq!(
        (
            published["program"].as_str(),
            published["path"].as_str(),
            published["signature"].as_str()
        ),
        (Some("crewwire-mcp"), Some(LINUX_MCP), Some(MINISIG))
    );
    let (status, published) = s.publish(WINDOWS_MCP, ADMIN, b"MZ mcp 0.3.1-1", "0.3.1-1", None);
    assert_eq!((status, published["slot"].as_str()), (200, Some("pre")), "{published}");
    // The query parameter may name the program too, when it agrees with the file.
    let (status, _) = s.publish(
        "/dist/x86_64-unknown-linux-gnu/crewwire-mcp?program=crewwire-mcp",
        ADMIN,
        b"mcp 0.3.0",
        "0.3.0",
        Some(&sig),
    );
    assert_eq!(status, 200);

    let (status, m) = s.get("/dist/manifest", PEER, &[]);
    assert_eq!(status, 200);
    assert_eq!(
        m["programs"]["crew"]["targets"],
        json!({"x86_64-unknown-linux-gnu": {"version": "0.3.0", "file": "crew", "size": 10,
               "sha256": sha(b"crew 0.3.0"), "signature": null}}),
        "crew alone in its entry"
    );
    assert_eq!(
        m["targets"],
        json!({}),
        "the top level is the old name's, which nothing was published to"
    );
    assert_eq!(m["prerelease"]["targets"], json!({}));
    assert_eq!(m["programs"]["rack"]["targets"], m["targets"]);
    let mcp = &m["programs"]["crewwire-mcp"];
    assert_eq!(
        mcp["targets"]["x86_64-unknown-linux-gnu"],
        json!({"version": "0.3.0", "file": "crewwire-mcp", "size": 9, "sha256": sha(b"mcp 0.3.0"), "signature": MINISIG})
    );
    assert_eq!(
        mcp["prerelease"]["targets"]["x86_64-pc-windows-gnu"]["file"],
        "crewwire-mcp.exe"
    );

    // A client from before programs reads the old name's entries only, and in its shape.
    assert_eq!(s.publish(OLD_LINUX, ADMIN, b"crew 0.3.0", "0.3.0", None).0, 200);
    let (_, m) = s.get("/dist/manifest", PEER, &[]);
    let old: OldManifest = serde_json::from_value(m).expect("the old client parses the manifest");
    assert_eq!(old.targets.len(), 1);
    assert_eq!(old.targets["x86_64-unknown-linux-gnu"].file, "rack");
    assert!(old.prerelease.is_some_and(|p| p["targets"] == json!({})));

    assert_eq!(s.fetch(LINUX).ok(), Some(b"crew 0.3.0".to_vec()));
    assert_eq!(s.fetch(LINUX_MCP).ok(), Some(b"mcp 0.3.0".to_vec()));
    assert_eq!(
        s.fetch("/dist/pre/x86_64-pc-windows-gnu/crewwire-mcp.exe").ok(),
        Some(b"MZ mcp 0.3.1-1".to_vec())
    );
    assert_eq!(
        s.fetch("/dist/pre/x86_64-pc-windows-gnu/crewwire-mcp").ok(),
        Some(b"MZ mcp 0.3.1-1".to_vec()),
        "the bare name works on Windows, as `crew` does"
    );
    assert_eq!(s.fetch(WINDOWS_MCP).err().map(|(status, _)| status), Some(404));
    assert_eq!(
        s.fetch(WINDOWS).err().map(|(status, _)| status),
        Some(404),
        "no crew for Windows"
    );

    // The notice stays about crew, whatever crewwire-mcp has.
    let (_, who) = s.get(
        "/whoami",
        PEER,
        &[
            ("X-Crew-Version", "0.3.0"),
            ("X-Crew-Target", "x86_64-unknown-linux-gnu"),
        ],
    );
    assert_eq!(who.get("update"), None);

    let audit = s.audit();
    for (action, what) in [
        ("dist.publish", "crewwire-mcp x86_64-unknown-linux-gnu 0.3.0 signed"),
        ("dist.publish", "crewwire-mcp x86_64-pc-windows-gnu 0.3.1-1 unsigned"),
        ("dist.publish", "crew x86_64-unknown-linux-gnu 0.3.0 unsigned"),
        ("dist.download", "crewwire-mcp x86_64-unknown-linux-gnu 0.3.0"),
        ("dist.download", "crewwire-mcp x86_64-pc-windows-gnu 0.3.1-1"),
        ("dist.download", "crew x86_64-unknown-linux-gnu 0.3.0"),
    ] {
        let entry = ("".to_owned(), action.to_owned(), Some(what.to_owned()), "ok".to_owned());
        assert!(
            audit
                .iter()
                .any(|a| (&a.1, &a.2, &a.3) == (&entry.1, &entry.2, &entry.3)),
            "{what}: {audit:?}"
        );
    }
}

#[test]
fn invalid_programs_are_refused() {
    let s = Server::start("");
    let body = b"mcp";
    for path in [
        "/dist/x86_64-unknown-linux-gnu/crewwire-mcp?program=crewwire-server",
        "/dist/x86_64-unknown-linux-gnu/crew?program=../crew",
        "/dist/x86_64-unknown-linux-gnu/crew?program=",
        "/dist/x86_64-unknown-linux-gnu/crew?program=crewwire-mcp",
    ] {
        let (status, err) = s.publish(path, ADMIN, body, "0.3.0", None);
        assert_eq!((status, code(&err)), (400, "bad_request"), "{path}: {err}");
    }
    let (status, err) = s.get("/dist/x86_64-unknown-linux-gnu/crewwire-mcp?program=nope", PEER, &[]);
    assert_eq!((status, code(&err)), (400, "bad_request"), "{err}");
    assert!(
        err["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("crew, crewwire-mcp")),
        "{err}"
    );
    // A file that names no program is not found, as before programs.
    for path in [
        "/dist/x86_64-unknown-linux-gnu/crewwire-server",
        "/dist/x86_64-unknown-linux-gnu/crewwire-mcp.exe",
    ] {
        let (status, err) = s.publish(path, ADMIN, body, "0.3.0", None);
        assert_eq!((status, code(&err)), (404, "not_found"), "{path}: {err}");
    }
    let (status, m) = s.get("/dist/manifest", PEER, &[]);
    assert_eq!(
        (
            status,
            m["programs"]["crewwire-mcp"]["targets"].clone(),
            m["targets"].clone()
        ),
        (200, json!({}), json!({})),
        "nothing was stored"
    );
}

#[test]
fn signed_only_holds_for_crewwire_mcp() {
    let s = Server::start("[updates]\nsigned_only = true\n");
    let (status, err) = s.publish(LINUX_MCP, ADMIN, b"unsigned", "0.2.0", None);
    assert_eq!((status, code(&err)), (400, "bad_request"));
    assert!(
        err["error"]["hint"].as_str().is_some_and(|h| h.contains("--sig")),
        "{err}"
    );
    let (status, _) = s.publish(LINUX_MCP, ADMIN, b"signed", "0.2.0", Some(&hex(MINISIG.as_bytes())));
    assert_eq!(status, 200);
    let (_, m) = s.get("/dist/manifest", PEER, &[]);
    assert_eq!(
        m["programs"]["crewwire-mcp"]["targets"]["x86_64-unknown-linux-gnu"]["signature"].as_str(),
        Some(MINISIG)
    );
    assert_eq!((m["targets"].clone(), m["version"].clone()), (json!({}), Value::Null));
    assert_eq!(s.fetch(LINUX_MCP).ok(), Some(b"signed".to_vec()));
}

#[test]
fn a_data_dir_from_before_programs_serves_its_binaries_as_rack() {
    // The layout a 0.2.2 service writes: `dist/<target>/rack` and `dist/pre/<target>/rack`.
    let dir = std::env::temp_dir().join(format!("crewwire-signed-old-layout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (sub, bytes, version) in [
        ("dist/x86_64-unknown-linux-gnu", &b"old stable"[..], "0.2.2"),
        ("dist/pre/x86_64-unknown-linux-gnu", &b"old pre"[..], "0.2.3-1"),
    ] {
        let at = dir.join(sub);
        std::fs::create_dir_all(&at).expect("old dir");
        std::fs::write(at.join("rack"), bytes).expect("old binary");
        let meta = json!({"version": version, "size": bytes.len(), "sha256": sha(bytes), "published_at": 1});
        std::fs::write(at.join("meta.json"), meta.to_string()).expect("old meta");
    }
    let config = crewwire_server::Config::parse(&format!(
        "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n{AGENTS}",
        dir.display().to_string()
    ))
    .expect("config");
    let running = crewwire_server::start(&config).expect("start");
    let s = Server {
        base: format!("http://{}", running.addr()),
        running: Some(running),
        dir,
        http: ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent(),
    };
    let (_, m) = s.get("/dist/manifest", PEER, &[]);
    assert_eq!(m["targets"]["x86_64-unknown-linux-gnu"]["version"], "0.2.2");
    assert_eq!(m["programs"]["rack"]["prerelease"]["version"], "0.2.3-1");
    assert_eq!(m["programs"]["crew"]["targets"], json!({}));
    assert_eq!(m["programs"]["crewwire-mcp"]["targets"], json!({}));
    assert_eq!(s.fetch(OLD_LINUX).ok(), Some(b"old stable".to_vec()));
    assert_eq!(
        s.fetch("/dist/pre/x86_64-unknown-linux-gnu/rack?program=rack").ok(),
        Some(b"old pre".to_vec())
    );
    assert_eq!(s.fetch(LINUX_MCP).err().map(|(status, _)| status), Some(404));
    assert_eq!(s.fetch(LINUX).err().map(|(status, _)| status), Some(404), "no crew yet");
    // Publishing crewwire-mcp, or crew, leaves the old files where they were.
    assert_eq!(s.publish(LINUX, ADMIN, b"new crew", "0.2.3", None).0, 200);
    assert_eq!(s.publish(LINUX_MCP, ADMIN, b"mcp", "0.2.3", None).0, 200);
    assert_eq!(s.fetch(OLD_LINUX).ok(), Some(b"old stable".to_vec()));
    assert!(s.dir.join("dist/x86_64-unknown-linux-gnu/rack").exists());
    assert_eq!(s.fetch(LINUX).ok(), Some(b"new crew".to_vec()));
}

#[test]
fn clients_from_before_the_rename_keep_their_headers_and_their_slot() {
    let s = Server::start("");
    assert_eq!(s.publish(LINUX, ADMIN, b"crew", "0.3.0", None).0, 200);
    assert_eq!(s.publish(OLD_LINUX, ADMIN, b"crew", "0.3.0", None).0, 200);
    assert_eq!(
        s.publish(
            "/dist/x86_64-unknown-linux-gnu/racking-mcp",
            ADMIN,
            b"mcp",
            "0.3.0",
            None
        )
        .0,
        200
    );
    let target = ("X-Rack-Target", "x86_64-unknown-linux-gnu");
    // Old headers only: an old `rack`, told about the old name's slot.
    let (_, who) = s.get("/whoami", PEER, &[("X-Rack-Version", "0.2.2"), target]);
    assert_eq!(
        who["update"],
        json!({"version": "0.3.0", "target_known": true}),
        "{who}"
    );
    // Its version and OS reach `GET /agents` as the new headers' would.
    let (_, agents) = s.get("/agents", PEER, &[]);
    let peer = agents["agents"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == "peer").cloned())
        .unwrap_or_default();
    assert_eq!(peer["rack_version"], "0.2.2", "{agents}");
    // Both: the new name wins.
    let (_, who) = s.get(
        "/whoami",
        PEER,
        &[("X-Crew-Version", "0.3.0"), ("X-Rack-Version", "0.2.2"), target],
    );
    assert_eq!(who.get("update"), None, "{who}");
    // A new client hears of crew's slot only.
    assert_eq!(s.publish(OLD_LINUX, ADMIN, b"crew", "0.4.0", None).0, 200);
    let (_, who) = s.get(
        "/whoami",
        PEER,
        &[
            ("X-Crew-Version", "0.3.0"),
            ("X-Crew-Target", "x86_64-unknown-linux-gnu"),
        ],
    );
    assert_eq!(who.get("update"), None, "{who}");
    // The old daemon's label still marks its delivery polls.
    let (status, deliveries) = s.get(
        "/deliveries/wait?timeout=0",
        PEER,
        &[("X-Rack-Version", "0.2.2"), ("X-Rack-Client", "daemon"), target],
    );
    assert_eq!(
        (status, deliveries["update"]["version"].as_str()),
        (200, Some("0.4.0")),
        "{deliveries}"
    );
    let (_, m) = s.get("/dist/manifest", PEER, &[]);
    assert_eq!(m["targets"]["x86_64-unknown-linux-gnu"]["file"], "rack");
    assert_eq!(
        m["programs"]["racking-mcp"]["targets"]["x86_64-unknown-linux-gnu"]["file"],
        "racking-mcp"
    );
    assert_eq!(
        s.fetch("/dist/x86_64-unknown-linux-gnu/racking-mcp").ok(),
        Some(b"mcp".to_vec())
    );
}

#[test]
fn a_stable_caller_hears_of_test_builds_only_with_x_crew_pre() {
    let s = Server::start("");
    assert_eq!(s.publish(LINUX, ADMIN, b"stable", "0.3.0", None).0, 200);
    assert_eq!(s.publish(LINUX, ADMIN, b"pre", "0.3.1-1", None).0, 200);
    let version = ("X-Crew-Version", "0.3.0");
    let target = ("X-Crew-Target", "x86_64-unknown-linux-gnu");
    // Without the header, or with any value but `1`, a stable caller hears of the stable slot only.
    for extra in [None, Some("0"), Some("true"), Some("yes"), Some("")] {
        let mut headers = vec![version, target];
        if let Some(v) = extra {
            headers.push(("X-Crew-Pre", v));
        }
        let (status, who) = s.get("/whoami", PEER, &headers);
        assert_eq!((status, who.get("update")), (200, None), "{extra:?}: {who}");
    }
    // `X-Crew-Pre: 1` counts the pre slot, on every route that carries the notice.
    let pre = ("X-Crew-Pre", "1");
    let (_, who) = s.get("/whoami", PEER, &[version, target, pre]);
    assert_eq!(
        who["update"],
        json!({"version": "0.3.1-1", "target_known": true}),
        "{who}"
    );
    let (_, inbox) = s.get("/inbox/wait?timeout=0", PEER, &[version, target, pre]);
    assert_eq!(inbox["update"]["version"], "0.3.1-1", "{inbox}");
    let (_, deliveries) = s.get(
        "/deliveries/wait?timeout=0",
        PEER,
        &[version, target, pre, ("X-Crew-Client", "daemon")],
    );
    assert_eq!(deliveries["update"]["version"], "0.3.1-1", "{deliveries}");
    // A newer stable release still wins over an older test build.
    assert_eq!(s.publish(LINUX, ADMIN, b"stable", "0.3.1", None).0, 200);
    let (_, who) = s.get("/whoami", PEER, &[version, target, pre]);
    assert_eq!(
        who["update"],
        json!({"version": "0.3.1", "target_known": true}),
        "{who}"
    );
}
