//! The GitHub release sync (decision #167) end to end: a real server on a loopback port whose
//! `[updates] github_repo` points, through `start_with_source`, at a fake GitHub API and asset
//! server on another loopback port. No request leaves the machine.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const AGENTS: &str = "[agents.admin]\ntoken = \"admin-token-0123456789abcdef\"\nadmin = true\n\
                      [agents.peer]\ntoken = \"peer-token-0123456789abcdef0\"\n";
const PEER: &str = "peer-token-0123456789abcdef0";
const MINISIG: &[u8] = include_bytes!("../../../testdata/test.minisig");
const LINUX: &str = "x86_64-unknown-linux-gnu";

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Serves `files` (path, body) and the release list; 404 for anything else.
fn fake_github(files: Vec<(String, Vec<u8>)>, list: impl Fn(&str) -> Value + Send + 'static) -> Arc<tiny_http::Server> {
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind"));
    let addr = server.server_addr().to_ip().expect("ip");
    let base = format!("http://{addr}");
    let list = list(&base).to_string().into_bytes();
    let srv = Arc::clone(&server);
    std::thread::spawn(move || {
        while let Ok(request) = srv.recv() {
            let url = request.url().to_owned();
            let body = if url == "/repos/owner/crewwire/releases?per_page=30" {
                Some(list.clone())
            } else {
                files.iter().find(|(p, _)| *p == url).map(|(_, b)| b.clone())
            };
            let response = match body {
                Some(b) => tiny_http::Response::from_data(b),
                None => tiny_http::Response::from_data(Vec::new()).with_status_code(404),
            };
            let _ = request.respond(response);
        }
    });
    server
}

#[test]
fn the_server_syncs_signed_releases_from_github_into_the_manifest() {
    let crew = b"crew 0.9.0".to_vec();
    let pre = b"crew 0.9.1-12".to_vec();
    let asset = |tag: &str, name: &str| format!("/owner/crewwire/releases/download/{tag}/{name}");
    let bin = format!("crew-{LINUX}");
    let files = vec![
        (asset("v0.9.0", &bin), crew.clone()),
        (asset("v0.9.0", &format!("{bin}.minisig")), MINISIG.to_vec()),
        (asset("v0.9.0", &format!("{bin}.legacy.minisig")), MINISIG.to_vec()),
        (
            asset("v0.9.0", "SHA256SUMS"),
            format!("{}  {bin}\n", sha(&crew)).into_bytes(),
        ),
        (asset("v0.9.1-12", &bin), pre.clone()),
        (asset("v0.9.1-12", &format!("{bin}.minisig")), MINISIG.to_vec()),
        (asset("v0.9.1-3", &bin), b"older".to_vec()),
        (asset("v0.9.1-3", &format!("{bin}.minisig")), MINISIG.to_vec()),
    ];
    let names_of = |tag: &str| -> Vec<String> {
        files
            .iter()
            .filter_map(|(p, _)| p.strip_prefix(&asset(tag, "")).map(str::to_owned))
            .collect()
    };
    let releases: Vec<(String, bool, Vec<String>)> = vec![
        ("v0.9.1-3".to_owned(), true, names_of("v0.9.1-3")),
        ("v0.9.0".to_owned(), false, names_of("v0.9.0")),
        ("v0.9.1-12".to_owned(), true, names_of("v0.9.1-12")),
    ];
    let github = fake_github(files.clone(), move |base| {
        let list: Vec<Value> = releases
            .iter()
            .map(|(tag, prerelease, names)| {
                let assets: Vec<Value> = names
                    .iter()
                    .map(|n| json!({"name": n, "browser_download_url": format!("{base}/owner/crewwire/releases/download/{tag}/{n}")}))
                    .collect();
                json!({"tag_name": tag, "draft": false, "prerelease": prerelease, "assets": assets})
            })
            .collect();
        Value::from(list)
    });
    let github_addr = github.server_addr().to_ip().expect("ip");

    let dir = std::env::temp_dir().join(format!("crewwire-github-sync-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = crewwire_server::Config::parse(&format!(
        "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n{AGENTS}[updates]\nsigned_only = true\n\
         github_repo = \"owner/crewwire\"\nsync_minutes = 5\n",
        dir.display().to_string()
    ))
    .expect("config");
    let running = crewwire_server::start_with_source(
        &config,
        crewwire_server::Clock::system(),
        crewwire_server::GithubSource::local(github_addr),
    )
    .expect("start");
    let http = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .new_agent();
    let url = format!("http://{}/dist/manifest", running.addr());
    let manifest = || -> Value {
        http.get(&url)
            .header("Authorization", format!("Bearer {PEER}"))
            .call()
            .expect("manifest")
            .body_mut()
            .read_json()
            .expect("json")
    };
    // The first cycle runs at start; the pre slot is the last one it fills.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut m = manifest();
    while m["programs"]["crew"]["prerelease"]["version"] != "0.9.1-12" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        m = manifest();
    }
    let signature = std::str::from_utf8(MINISIG).expect("utf-8");
    assert_eq!(
        m["programs"]["crew"]["targets"][LINUX],
        json!({"version": "0.9.0", "file": "crew", "size": crew.len(), "sha256": sha(&crew), "signature": signature})
    );
    assert_eq!(m["programs"]["crew"]["prerelease"]["version"], "0.9.1-12");
    assert_eq!(
        m["programs"]["crew"]["prerelease"]["targets"][LINUX]["sha256"],
        sha(&pre)
    );
    // The old name's slot got the same binary with the legacy signature; the top level is its own.
    assert_eq!(m["version"], "0.9.0");
    assert_eq!(m["targets"][LINUX]["sha256"], sha(&crew));
    assert_eq!(
        m["prerelease"]["targets"],
        json!({}),
        "no legacy signature on the test build"
    );
    assert_eq!(m["signed_only"], true);
    assert!(
        dir.join("dist/crew/pre")
            .join(LINUX)
            .join("older/0.9.1-3/crew")
            .exists(),
        "the older test build is kept behind the newest"
    );

    let mut resp = http
        .get(format!("http://{}/dist/pre/{LINUX}/crew", running.addr()))
        .header("Authorization", format!("Bearer {PEER}"))
        .call()
        .expect("download");
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.body_mut().read_to_vec().expect("body"), pre);

    running.stop();
    github.unblock();
    let _ = std::fs::remove_dir_all(&dir);
}
