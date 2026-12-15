//! `rack daemon` end to end against an in-process server: crashes at each step of storing a job
//! (through the test-only `RACK_TEST_DAEMON_FAULT`), the lock, a recreated server, mode `off`,
//! pruning and an old server. The config directory is a temp dir, never the real one.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

const LINUX: &str = "linux-token-0123456789abcdef";
const WINDOWS: &str = "windows-token-0123456789abcdef";

struct Env {
    root: PathBuf,
    url: String,
    server: Option<racking_server::Running>,
    servers: usize,
    http: ureq::Agent,
}

impl Env {
    fn new() -> Self {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("rack-daemon-{}-{run}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        let http = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent();
        let mut env = Self {
            root,
            url: String::new(),
            server: None,
            servers: 0,
            http,
        };
        env.fresh_server();
        env
    }

    /// Stops the running server and starts one on a new database: a new `server_id`, job ids from j1.
    fn fresh_server(&mut self) {
        if let Some(s) = self.server.take() {
            s.stop();
        }
        self.servers += 1;
        let config = racking_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n[agents.linux]\ntoken = \"{LINUX}\"\n\
             [agents.windows]\ntoken = \"{WINDOWS}\"\n",
            self.root.join(format!("data{}", self.servers)).display().to_string()
        ))
        .expect("config");
        let server = racking_server::start(&config).expect("start");
        self.url = format!("http://{}", server.addr());
        self.server = Some(server);
    }

    fn config_dir(&self) -> PathBuf {
        self.root.join("config/rack")
    }

    fn command(&self, token: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rack"));
        cmd.args(args)
            .env("RACK_URL", &self.url)
            .env("RACK_TOKEN", token)
            .env_remove("RACK_CONFIG")
            .env_remove("RACK_TEST_DAEMON_FAULT")
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("HOME", &self.root)
            .env("RACK_STATE", self.root.join("state.json"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn rack(&self, token: &str, args: &[&str]) -> Output {
        self.command(token, args).output().expect("run rack")
    }

    fn ok(&self, token: &str, args: &[&str]) -> String {
        let out = self.rack(token, args);
        assert!(
            out.status.success(),
            "rack {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Sends a message from linux to windows and returns its id.
    fn say(&self, text: &str) -> String {
        let line = self.ok(LINUX, &["say", "windows", text]);
        line.split_whitespace().next().expect("id").to_owned()
    }

    fn send_task(&self, title: &str) -> String {
        let line = self.ok(LINUX, &["send", "windows", title, "--body", "secret body"]);
        line.split_whitespace().next().expect("id").to_owned()
    }

    /// One round of the windows daemon; `fault` is the test-only crash point.
    fn daemon(&self, fault: Option<&str>) -> Output {
        let mut cmd = self.command(WINDOWS, &["daemon", "--once", "--timeout", "1"]);
        if let Some(point) = fault {
            cmd.env("RACK_TEST_DAEMON_FAULT", point);
        }
        cmd.output().expect("run rack daemon")
    }

    fn daemon_ok(&self) -> String {
        let out = self.daemon(None);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "rack daemon: {err}");
        assert!(out.stdout.is_empty(), "nothing on stdout");
        err
    }

    fn get(&self, path: &str, token: &str) -> Value {
        let text = self
            .http
            .get(format!("{}{path}", self.url))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .expect("http")
            .into_body()
            .read_to_string()
            .expect("body");
        serde_json::from_str(&text).expect("json")
    }

    /// The job as its sender sees it, without reading it.
    fn peek(&self, id: &str) -> Value {
        self.get(&format!("/jobs/{id}?peek=1"), LINUX)
    }

    fn server_id(&self) -> String {
        self.get("/whoami", WINDOWS)["server_id"]
            .as_str()
            .expect("server_id")
            .to_owned()
    }

    fn spool(&self) -> PathBuf {
        self.config_dir().join("spool").join(self.server_id())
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

fn age(path: &Path, secs: u64) {
    let file = fs::OpenOptions::new().write(true).open(path).expect("open");
    file.set_modified(SystemTime::now() - Duration::from_secs(secs))
        .expect("set mtime");
}

#[test]
fn a_crash_after_the_write_is_confirmed_on_restart_without_a_second_file() {
    let env = Env::new();
    let id = env.send_task("Run the probe");
    let out = env.daemon(Some("after-write"));
    assert_eq!(out.status.code(), Some(86), "{}", String::from_utf8_lossy(&out.stderr));
    let spool = env.spool();
    let file = spool.join(format!("{id}.json"));
    let written = fs::read(&file).expect("written before the crash");
    let stored: Value = serde_json::from_slice(&written).expect("whole json");
    assert_eq!(stored["job"]["body"], "secret body", "the whole job");
    assert_eq!(
        env.peek(&id)["delivery"]["delivered_at"],
        Value::Null,
        "not confirmed yet"
    );

    let err = env.daemon_ok();
    assert!(err.contains(&format!("{id} already in the spool, confirmed")), "{err}");
    assert!(
        !err.contains("secret body") && !err.contains("Run the probe"),
        "ids only: {err}"
    );
    assert!(env.peek(&id)["delivery"]["delivered_at"].is_string());
    assert_eq!(names(&spool), [format!("{id}.json")], "one file, no temp file");
    assert_eq!(fs::read(&file).expect("read"), written, "never written twice");

    let job = env.peek(&id);
    assert_eq!(
        (job["state"].as_str(), &job["delivery"]["read_at"]),
        (Some("sent"), &Value::Null)
    );
    assert_eq!(
        env.ok(WINDOWS, &["inbox", "--unread", "--count"]).trim(),
        "1",
        "still new for the agent"
    );
}

#[test]
fn a_crash_before_the_write_leaves_the_job_listed() {
    let env = Env::new();
    let id = env.say("hello");
    let out = env.daemon(Some("before-write"));
    assert_eq!(out.status.code(), Some(86));
    assert!(names(&env.spool()).is_empty(), "nothing written");
    assert_eq!(env.peek(&id)["delivery"]["delivered_at"], Value::Null);
    let err = env.daemon_ok();
    assert!(err.contains(&format!("{id} stored and confirmed")), "{err}");
    assert!(env.peek(&id)["delivery"]["delivered_at"].is_string());
    assert_eq!(
        env.peek(&id)["state"],
        "sent",
        "a message stays undelivered to the agent"
    );
}

#[test]
fn a_second_daemon_refuses_to_start() {
    let env = Env::new();
    let mut first = env
        .command(WINDOWS, &["daemon", "--timeout", "20"])
        .spawn()
        .expect("first daemon");
    let spool = env.config_dir().join("spool");
    let deadline = Instant::now() + Duration::from_secs(10);
    // The spool directory comes after the lock, so once it exists the lock is held.
    while names(&spool).is_empty() {
        assert!(Instant::now() < deadline, "the first daemon never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let second = env.daemon(None);
    let err = String::from_utf8_lossy(&second.stderr);
    assert_eq!(second.status.code(), Some(1), "{err}");
    assert!(err.contains("another rack daemon already runs for"), "{err}");
    let agents = env.ok(LINUX, &["agents"]);
    assert!(
        agents.contains("windows offline, never seen, daemon running"),
        "{agents}"
    );
    first.kill().expect("kill");
    first.wait().expect("reap");
    env.daemon_ok();
}

#[test]
fn a_new_server_gets_its_own_spool_and_the_old_one_is_left_alone() {
    let mut env = Env::new();
    let old_id = env.server_id();
    let first = env.say("from the first database");
    env.daemon_ok();
    let old_spool = env.config_dir().join("spool").join(&old_id);
    let old_file = old_spool.join(format!("{first}.json"));
    let before = fs::read(&old_file).expect("old job");

    env.fresh_server();
    let new_id = env.server_id();
    assert_ne!(new_id, old_id);
    let second = env.say("from the second database");
    assert_eq!(second, first, "a recreated database reuses job ids");
    let err = env.daemon_ok();
    assert!(err.contains(&format!("{second} stored and confirmed")), "{err}");
    let new_file = env.spool().join(format!("{second}.json"));
    let stored: Value = serde_json::from_slice(&fs::read(&new_file).expect("new job")).expect("json");
    assert_eq!(stored["job"]["body"], "from the second database");
    assert_eq!(stored["server_id"], new_id.as_str());
    assert_eq!(fs::read(&old_file).expect("old job"), before, "old spool untouched");
    assert_eq!(names(&old_spool), [format!("{first}.json")]);
    assert!(env.peek(&second)["delivery"]["delivered_at"].is_string());
}

#[test]
fn in_mode_off_it_confirms_and_reports_held_and_nothing_else() {
    let env = Env::new();
    fs::create_dir_all(env.config_dir()).expect("config");
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let mode = env.config_dir().join("mode.json");
    fs::write(&mode, format!(r#"{{"mode":"off","set_at":{now}}}"#)).expect("mode.json");
    fs::set_permissions(&mode, std::os::unix::fs::PermissionsExt::from_mode(0o600)).expect("chmod");
    let id = env.send_task("Held task");
    let err = env.daemon_ok();
    assert!(
        err.contains(&format!("{id} stored and confirmed, held: mode off")),
        "{err}"
    );
    let job = env.peek(&id);
    let d = &job["delivery"];
    assert!(d["delivered_at"].is_string() && d["handoff_at"].is_string(), "{job}");
    assert_eq!(
        (d["handoff_via"].as_str(), d["handoff_error"].as_str()),
        (Some("held"), Some("mode_off"))
    );
    assert_eq!(
        (job["state"].as_str(), &d["read_at"]),
        (Some("sent"), &Value::Null),
        "not read, not accepted"
    );
    let mut config = names(&env.config_dir());
    config.retain(|n| n != "mode.json" && n != "daemon.lock" && n != "spool");
    assert!(config.is_empty(), "it wrote nothing else: {config:?}");
}

#[test]
fn pruning_drops_closed_old_and_stale_files_of_this_server_only() {
    let env = Env::new();
    let read = env.say("read soon");
    let old = env.send_task("Old task");
    let open = env.send_task("Open task");
    env.daemon_ok();
    let spool = env.spool();
    assert_eq!(names(&spool).len(), 3);
    env.ok(WINDOWS, &["wait", "--timeout", "0"]);
    age(&spool.join(format!("{old}.json")), 31 * 24 * 3600);
    let stale = spool.join(".j99.json.tmp-1");
    fs::write(&stale, "{").expect("stale tmp");
    age(&stale, 2 * 3600);
    let other = env.config_dir().join("spool/ffff");
    fs::create_dir_all(&other).expect("other server");
    fs::write(other.join("j1.json"), "{}").expect("other job");
    age(&other.join("j1.json"), 90 * 24 * 3600);

    let err = env.daemon_ok();
    assert!(err.contains("pruned 3 job(s)"), "{err}");
    assert_eq!(names(&spool), [format!("{open}.json")], "{read} read, {old} too old");
    assert_eq!(names(&other), ["j1.json"], "another server's spool is never touched");
}

#[test]
fn an_old_server_without_deliveries_is_refused_naming_the_version() {
    let env = Env::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let fake = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4096];
        let _ = conn.read(&mut buf);
        let body = r#"{"agent":"windows","version":"0.2.1","server_id":"00ff","features":["receipts"]}"#;
        let _ = write!(
            conn,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        String::from_utf8_lossy(&buf).into_owned()
    });
    let out = env
        .command(WINDOWS, &["daemon", "--once", "--timeout", "2"])
        .env("RACK_URL", &url)
        .output()
        .expect("rack daemon");
    let request = fake.join().expect("fake server");
    assert!(request.starts_with("GET /whoami "), "{request}");
    assert!(
        request.to_ascii_lowercase().contains("x-rack-client: daemon"),
        "{request}"
    );
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("racking-server 0.2.1")
            && err.contains("lacks deliveries")
            && err.contains(&format!("needs racking-server {} or newer", env!("CARGO_PKG_VERSION"))),
        "{err}"
    );
    assert!(
        !env.config_dir().join("spool").exists(),
        "no spool for a server it refuses"
    );
}
