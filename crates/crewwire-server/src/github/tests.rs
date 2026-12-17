//! The sync against a fake GitHub on loopback: API and assets from one tiny_http server.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use super::*;
use crate::config::Updates;

const SIG: &[u8] = include_bytes!("../../../../testdata/test.minisig");
const LINUX: &str = "x86_64-unknown-linux-gnu";

enum Route {
    Body(Vec<u8>),
    Redirect(String),
}

/// A fake GitHub: answers the paths in `routes`, 404 otherwise, and records every path asked for.
struct Fake {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    hits: Arc<Mutex<Vec<String>>>,
    server: Arc<tiny_http::Server>,
}

impl Fake {
    fn start() -> Self {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind"));
        let addr = server.server_addr().to_ip().expect("ip");
        let routes: Arc<Mutex<HashMap<String, Route>>> = Arc::default();
        let hits: Arc<Mutex<Vec<String>>> = Arc::default();
        let (srv, r, h) = (Arc::clone(&server), Arc::clone(&routes), Arc::clone(&hits));
        std::thread::spawn(move || {
            while let Ok(request) = srv.recv() {
                let url = request.url().to_owned();
                h.lock().unwrap_or_else(PoisonError::into_inner).push(url.clone());
                let response = match r.lock().unwrap_or_else(PoisonError::into_inner).get(&url) {
                    Some(Route::Body(b)) => tiny_http::Response::from_data(b.clone()),
                    Some(Route::Redirect(to)) => tiny_http::Response::from_data(Vec::new())
                        .with_status_code(302)
                        .with_header(tiny_http::Header::from_bytes("Location", to.as_bytes()).expect("header")),
                    None => {
                        tiny_http::Response::from_data(b"{\"message\":\"Not Found\"}".to_vec()).with_status_code(404)
                    }
                };
                let _ = request.respond(response);
            }
        });
        Self {
            addr,
            routes,
            hits,
            server,
        }
    }

    fn route(&self, path: &str, route: Route) {
        self.routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_owned(), route);
    }

    /// Serves `files` as the assets of `tag` and returns the release as the API lists it.
    fn release(&self, tag: &str, prerelease: bool, files: &[(&str, &[u8])]) -> Value {
        let assets: Vec<Value> = files
            .iter()
            .map(|(name, body)| {
                let path = format!("/o/r/releases/download/{tag}/{name}");
                self.route(&path, Route::Body(body.to_vec()));
                json!({"name": name, "size": body.len(), "browser_download_url": format!("http://{}{path}", self.addr)})
            })
            .collect();
        json!({"tag_name": tag, "draft": false, "prerelease": prerelease, "assets": assets})
    }

    fn list(&self, releases: &[Value]) {
        self.route(
            "/repos/o/r/releases?per_page=30",
            Route::Body(Value::from(releases.to_vec()).to_string().into_bytes()),
        );
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("crewwire-github-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha(bytes: &[u8]) -> String {
    Sha256Hex::of_digest(&Sha256::digest(bytes)).as_str().to_owned()
}

fn sums(files: &[(&str, &[u8])]) -> Vec<u8> {
    files
        .iter()
        .map(|(name, body)| format!("{}  {name}\n", sha(body)))
        .collect::<String>()
        .into_bytes()
}

/// A syncer on `fake` and its stop sender, which must outlive the cycles.
fn syncer(fake: &Fake, dist: &Arc<Dist>) -> (Syncer, Sender<()>) {
    let (tx, rx) = mpsc::channel();
    let repo = "o/r".parse().expect("repo");
    (Syncer::new(repo, Source::local(fake.addr), Arc::clone(dist), rx), tx)
}

fn open(dir: &TempDir, signed_only: bool) -> Arc<Dist> {
    Arc::new(Dist::open(&dir.0, Updates { signed_only }).expect("open"))
}

fn version(dist: &Dist, program: Program, slot: Slot, target: Target) -> Option<String> {
    dist.stored_version(program, slot, target)
        .expect("stored")
        .map(|v| v.as_str().to_owned())
}

#[test]
fn a_cycle_stores_signed_binaries_and_skips_the_rest() {
    let fake = Fake::start();
    let dir = TempDir::new("cycle");
    let dist = open(&dir, true);
    let crew = b"crew 0.3.2".as_slice();
    let mcp = b"mcp 0.3.2".as_slice();
    let stable_files: &[(&str, &[u8])] = &[
        ("crew-x86_64-unknown-linux-gnu", crew),
        ("crew-x86_64-unknown-linux-gnu.minisig", SIG),
        ("crew-x86_64-unknown-linux-gnu.legacy.minisig", SIG),
        // Not in SHA256SUMS with this content: refused.
        ("crewwire-mcp-x86_64-unknown-linux-gnu", mcp),
        ("crewwire-mcp-x86_64-unknown-linux-gnu.minisig", SIG),
        // No signature yet: skipped.
        ("crew-x86_64-pc-windows-gnu.exe", b"MZ crew"),
        // Redirects to a host off the list: refused before it is called.
        ("crew-aarch64-unknown-linux-gnu", b"arm crew"),
        ("crew-aarch64-unknown-linux-gnu.minisig", SIG),
        ("crew-x86_64-unknown-linux-gnu.tar.gz", b"archive"),
    ];
    let mut listed = sums(&stable_files[..3]);
    listed.extend(format!("{}  crewwire-mcp-x86_64-unknown-linux-gnu\n", sha(b"other")).bytes());
    listed.extend(sums(&stable_files[5..]));
    let mut stable = fake.release("v0.3.2", false, stable_files);
    let sums_asset = fake.release("v0.3.2", false, &[("SHA256SUMS", &listed)])["assets"][0].clone();
    stable["assets"].as_array_mut().expect("assets").push(sums_asset);
    fake.route(
        "/o/r/releases/download/v0.3.2/crew-aarch64-unknown-linux-gnu",
        Route::Redirect("http://localhost:1/crew-aarch64-unknown-linux-gnu".to_owned()),
    );
    // The linux binary goes through one allowed redirect, as on GitHub.
    fake.route(
        "/o/r/releases/download/v0.3.2/crew-x86_64-unknown-linux-gnu",
        Route::Redirect(format!("http://{}/storage/crew", fake.addr)),
    );
    fake.route("/storage/crew", Route::Body(crew.to_vec()));
    let pre = |tag: &str, body: &'static [u8]| {
        fake.release(
            tag,
            true,
            &[
                ("crew-x86_64-unknown-linux-gnu", body),
                ("crew-x86_64-unknown-linux-gnu.minisig", SIG),
            ],
        )
    };
    let mut draft = fake.release(
        "v0.4.0",
        false,
        &[
            ("crew-x86_64-unknown-linux-gnu", b"draft"),
            ("crew-x86_64-unknown-linux-gnu.minisig", SIG),
        ],
    );
    draft["draft"] = true.into();
    fake.list(&[
        pre("v0.3.3-3", b"pre 3"),
        draft,
        pre("v0.3.3-10", b"pre 10"),
        stable,
        pre("v0.3.3-1", b"pre 1"),
        pre("v0.3.3-2", b"pre 2"),
        fake.release(
            "v0.3.1",
            false,
            &[
                ("crew-x86_64-unknown-linux-gnu", b"old"),
                ("crew-x86_64-unknown-linux-gnu.minisig", SIG),
            ],
        ),
    ]);

    let (sync, _stop) = syncer(&fake, &dist);
    let report = sync.cycle().expect("cycle");
    assert_eq!(
        report,
        Report {
            // crew and rack for 0.3.2, crew for 0.3.3-2, -3 and -10.
            stored: 5,
            // crew.exe and rack.exe on windows, crewwire-mcp's racking-mcp, rack for the 3 test builds,
            // and aarch64's rack.
            skipped: 7,
            // crewwire-mcp against SHA256SUMS, aarch64's redirect.
            failed: 2,
        }
    );
    let linux = Target::LinuxX86_64;
    assert_eq!(
        version(&dist, Program::Crew, Slot::Stable, linux).as_deref(),
        Some("0.3.2")
    );
    assert_eq!(
        version(&dist, Program::Rack, Slot::Stable, linux).as_deref(),
        Some("0.3.2")
    );
    assert_eq!(
        version(&dist, Program::Crew, Slot::Pre, linux).as_deref(),
        Some("0.3.3-10")
    );
    assert_eq!(
        version(&dist, Program::Rack, Slot::Pre, linux),
        None,
        "no legacy signature"
    );
    assert_eq!(version(&dist, Program::CrewwireMcp, Slot::Stable, linux), None);
    assert_eq!(version(&dist, Program::Crew, Slot::Stable, Target::WindowsX86_64), None);
    assert_eq!(version(&dist, Program::Crew, Slot::Stable, Target::LinuxAarch64), None);
    let older = dir.0.join("dist/crew/pre").join(LINUX).join("older");
    assert!(older.join("0.3.3-3/crew").exists() && older.join("0.3.3-2/crew").exists());
    assert!(
        !older.join("0.3.3-1").exists(),
        "only the 3 newest test builds are taken"
    );
    assert!(
        !fake
            .hits()
            .iter()
            .any(|h| h.contains("v0.3.3-1/") || h.contains("v0.4.0") || h.contains("v0.3.1")),
        "neither the 4th test build, the draft nor an older release is downloaded"
    );

    let m = dist.manifest().expect("manifest");
    let target = &m["programs"]["crew"]["targets"][LINUX];
    assert_eq!(target["sha256"], sha(crew).as_str());
    assert_eq!(target["signature"], std::str::from_utf8(SIG).expect("utf-8"));
    assert_eq!(
        m["targets"][LINUX]["version"], "0.3.2",
        "the legacy top level is rack's"
    );
    assert_eq!(m["programs"]["crew"]["prerelease"]["version"], "0.3.3-10");

    // A second cycle downloads none of what is stored already.
    let before = fake.hits().len();
    let report = sync.cycle().expect("again");
    assert_eq!(report.stored, 0);
    let new: Vec<String> = fake.hits().split_off(before);
    assert!(
        !new.iter()
            .any(|h| h.ends_with("crew-x86_64-unknown-linux-gnu") || h.starts_with("/storage/")),
        "{new:?}"
    );
}

#[test]
fn a_signature_uploaded_later_is_picked_up_next_cycle() {
    let fake = Fake::start();
    let dir = TempDir::new("later");
    let dist = open(&dir, true);
    let files: &[(&str, &[u8])] = &[("crewwire-mcp-x86_64-pc-windows-gnu.exe", b"MZ mcp")];
    fake.list(&[fake.release("v1.0.0", false, files)]);
    let (sync, _stop) = syncer(&fake, &dist);
    let report = sync.cycle().expect("cycle");
    assert_eq!((report.stored, report.skipped), (0, 2));
    assert!(
        fake.hits().iter().all(|h| h.starts_with("/repos/")),
        "no download without a signature"
    );

    fake.list(&[fake.release(
        "v1.0.0",
        false,
        &[files[0], ("crewwire-mcp-x86_64-pc-windows-gnu.exe.minisig", SIG)],
    )]);
    let report = sync.cycle().expect("cycle");
    assert_eq!((report.stored, report.skipped), (1, 1));
    let m = dist.manifest().expect("manifest");
    assert_eq!(
        m["programs"]["crewwire-mcp"]["targets"]["x86_64-pc-windows-gnu"]["file"],
        "crewwire-mcp.exe"
    );
    assert_eq!(m["programs"]["racking-mcp"]["targets"], json!({}));
}

#[test]
fn never_replaces_a_newer_or_equal_version() {
    let fake = Fake::start();
    let dir = TempDir::new("downgrade");
    let dist = open(&dir, false);
    let linux = Target::LinuxX86_64;
    let by_hand = |v: &str, body: &[u8]| {
        dist.publish(
            Program::Crew,
            linux,
            &v.parse().expect("version"),
            None,
            &mut &body[..],
            &sha(body).parse().expect("sha"),
        )
        .expect("publish");
    };
    by_hand("0.3.5", b"by hand");
    by_hand("0.3.3-10", b"pre by hand");
    let files: &[(&str, &[u8])] = &[
        ("crew-x86_64-unknown-linux-gnu", b"from github"),
        ("crew-x86_64-unknown-linux-gnu.minisig", SIG),
    ];
    fake.list(&[
        fake.release("v0.3.5", false, files),
        fake.release("v0.3.4", false, files),
        fake.release("v0.3.3-3", true, files),
    ]);
    let (sync, _stop) = syncer(&fake, &dist);
    let report = sync.cycle().expect("cycle");
    assert_eq!(report.stored, 0);
    let m = dist.manifest().expect("manifest");
    assert_eq!(
        m["programs"]["crew"]["targets"][LINUX]["sha256"],
        sha(b"by hand").as_str()
    );
    assert_eq!(m["programs"]["crew"]["prerelease"]["version"], "0.3.3-10");
    assert!(!dir.0.join("dist/crew/pre").join(LINUX).join("older").exists());
    // Only rack's slot, empty, took the release.
    assert_eq!(report.skipped, 2, "rack has no legacy signature");
}

#[test]
fn a_list_that_cannot_be_read_fails_the_cycle() {
    let fake = Fake::start();
    let dir = TempDir::new("fail");
    let dist = open(&dir, false);
    let (sync, _stop) = syncer(&fake, &dist);
    assert!(sync.cycle().is_err_and(|e| e.contains("HTTP 404")));
    fake.route("/repos/o/r/releases?per_page=30", Route::Body(b"<html>".to_vec()));
    assert!(sync.cycle().is_err());
    fake.route(
        "/repos/o/r/releases?per_page=30",
        Route::Redirect("http://127.0.0.2:9/repos/o/r/releases".to_owned()),
    );
    assert!(sync.cycle().is_err_and(|e| e.contains("not an allowed host")));
}

#[test]
fn a_stop_ends_the_thread() {
    let dir = TempDir::new("stop");
    let dist = open(&dir, false);
    let fake = Fake::start();
    let sync = GithubSync {
        repo: "o/r".parse().expect("repo"),
        every: Duration::from_secs(3600),
    };
    let stop = spawn(&sync, Source::local(fake.addr), dist).expect("spawn");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while fake.hits().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fake.hits().len(), 1, "the first cycle runs at once");
    // Once the thread is gone its receiver is too, and a send fails.
    while stop.send(()).is_ok() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(stop.send(()).is_err(), "the thread ended");
}
