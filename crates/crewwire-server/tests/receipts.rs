//! Receipts, overdue marks and closing (phase 1 of guaranteed delivery) over HTTP, against a
//! real server on a random loopback port with a manual clock.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

const BOSS: &str = "boss-token-0123456789abcdef";
const W1: &str = "w1-token-0123456789abcdef0";
const W2: &str = "w2-token-0123456789abcdef0";
const OPS: &str = "ops-token-0123456789abcdef";

/// `boss` is main (not admin), `ops` is an admin worker, `w1` and `w2` are workers.
const AGENTS: &str = "[agents.boss]\ntoken = \"boss-token-0123456789abcdef\"\nrole = \"main\"\n\
                      [agents.w1]\ntoken = \"w1-token-0123456789abcdef0\"\n\
                      [agents.w2]\ntoken = \"w2-token-0123456789abcdef0\"\n\
                      [agents.ops]\ntoken = \"ops-token-0123456789abcdef\"\nadmin = true\n";

const T0: i64 = 1_900_000_000;

struct Server {
    running: Option<crewwire_server::Running>,
    base: String,
    dir: PathBuf,
    http: ureq::Agent,
    clock: crewwire_server::Clock,
}

impl Server {
    fn start(extra: &str) -> Self {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("crewwire-receipts-{}-{run}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = crewwire_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n{AGENTS}{extra}",
            dir.display().to_string()
        ))
        .expect("config");
        let clock = crewwire_server::Clock::manual(T0);
        let running = crewwire_server::start_with_clock(&config, clock.clone()).expect("start");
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
            clock,
        }
    }

    fn call(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}{path}", self.base);
        let auth = format!("Bearer {token}");
        let resp = match (method, body) {
            ("GET", _) => self.http.get(&url).header("Authorization", &auth).call(),
            (_, Some(b)) => self.http.post(&url).header("Authorization", &auth).send_json(b),
            (_, None) => self.http.post(&url).header("Authorization", &auth).send_empty(),
        };
        let mut resp = resp.expect("http");
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().expect("body");
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    fn ok(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> Value {
        let (status, v) = self.call(method, path, token, body);
        assert!((200..300).contains(&status), "{method} {path}: {status} {v}");
        v
    }

    fn id(v: &Value) -> String {
        v["id"].as_str().expect("id").to_owned()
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

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

fn ids(v: &Value) -> Vec<String> {
    v["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .map(|j| j["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn whoami_names_the_server_and_its_features() {
    let s = Server::start("");
    let me = s.ok("GET", "/whoami", W1, None);
    assert_eq!(
        me["features"],
        json!(["receipts", "deliveries", "signatures", "update_notice"])
    );
    let id = me["server_id"].as_str().expect("server_id");
    assert_eq!(id.len(), 32);
    assert_eq!(s.ok("GET", "/whoami", BOSS, None)["server_id"], id, "one id per server");
    let guide = s
        .http
        .get(format!("{}/help", s.base))
        .call()
        .expect("help")
        .into_body()
        .read_to_string()
        .expect("text");
    for needle in ["## Receipts", "`POST /jobs/{id}/close`", "`GET /overdue`"] {
        assert!(guide.contains(needle), "GET /help lacks {needle}");
    }
}

#[test]
fn senders_cannot_forge_receipts_and_due_secs_is_checked() {
    let s = Server::start("");
    let task = |extra: Value| {
        let mut job = json!({"to": "w1", "title": "t", "body": "b"});
        if let (Some(job), Some(extra)) = (job.as_object_mut(), extra.as_object()) {
            job.extend(extra.clone());
        }
        s.call("POST", "/jobs", BOSS, Some(job))
    };
    for forged in [
        json!({"delivery": {"read_at": "2030-01-01T00:00:00Z"}}),
        json!({"read_at": "2030-01-01T00:00:00Z"}),
        json!({"dead_at": 1}),
        json!({"overdue_stage": "read"}),
    ] {
        let (status, v) = task(forged.clone());
        assert_eq!((status, code(&v)), (400, "bad_request"), "{forged}");
    }
    for bad in [json!(0), json!(2_592_001), json!(-5), json!("60")] {
        let (status, _) = task(json!({"due_secs": bad}));
        assert_eq!(status, 400, "due_secs {bad}");
    }
    let (status, v) = s.call(
        "POST",
        "/jobs",
        BOSS,
        Some(json!({"to": "w1", "kind": "message", "body": "hi", "due_secs": 60})),
    );
    assert_eq!((status, code(&v)), (400, "bad_request"), "only a task takes due_secs");
    let (status, made) = task(json!({"due_secs": 2_592_000}));
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["due_secs"], 2_592_000);
    assert_eq!(made["delivery"]["read_at"], Value::Null);
    let shown = s.ok("GET", &format!("/jobs/{}", Server::id(&made)), BOSS, None);
    assert_eq!(shown["due_secs"], 2_592_000, "stored and returned");
    let (status, _) = s.call(
        "POST",
        &format!("/jobs/{}/receive", Server::id(&made)),
        W1,
        Some(json!({"read_at": 1})),
    );
    assert_eq!(status, 200, "a move takes no body, so a stray one sets nothing");
    assert_ne!(
        s.ok("GET", &format!("/jobs/{}?peek=1", Server::id(&made)), W1, None)["delivery"]["read_at"],
        json!(1)
    );
}

#[test]
fn peek_reads_a_job_without_receiving_it() {
    let s = Server::start("");
    let job = s.ok(
        "POST",
        "/jobs",
        BOSS,
        Some(json!({"to": "w1", "title": "t", "body": "the body"})),
    );
    let id = Server::id(&job);
    let peeked = s.ok("GET", &format!("/jobs/{id}?peek=1"), W1, None);
    assert_eq!(
        (peeked["state"].as_str(), peeked["body"].as_str()),
        (Some("sent"), Some("the body"))
    );
    assert_eq!(peeked["delivery"]["read_at"], Value::Null);
    assert!(ids(&s.ok("GET", &format!("/outbox?since={}", job["updated_seq"]), BOSS, None)).is_empty());
    let (status, v) = s.call("GET", &format!("/jobs/{id}?peek=yes"), W1, None);
    assert_eq!((status, code(&v)), (400, "bad_request"));
    let (status, _) = s.call("GET", &format!("/jobs/{id}?peek=1"), W2, None);
    assert_eq!(status, 403, "a peek is for the parties only");
    let read = s.ok("GET", &format!("/jobs/{id}"), W1, None);
    assert_eq!(read["state"], "received");
    assert_eq!(read["delivery"]["read_at"], "2030-03-17T17:46:40Z");
}

#[test]
fn an_unread_job_goes_overdue_and_wakes_its_sender() {
    let s = Server::start("[delivery]\nread_secs = 60\n");
    let job = s.ok(
        "POST",
        "/jobs",
        BOSS,
        Some(json!({"to": "w1", "kind": "notice", "body": "deploy at 5"})),
    );
    let id = Server::id(&job);
    let cursor = s.ok("GET", "/outbox?since=0", BOSS, None)["next"].clone();
    s.clock.advance(59);
    assert!(ids(&s.ok("GET", "/overdue", BOSS, None)).is_empty());
    // The sweep runs at most every 15 s of the clock, so the next one is at 74 s.
    s.clock.advance(14);
    assert!(ids(&s.ok("GET", "/overdue", BOSS, None)).is_empty(), "swept 15 s ago");
    s.clock.advance(1);
    let listed = s.ok("GET", "/overdue", BOSS, None);
    assert_eq!(ids(&listed), [id.as_str()]);
    let entry = &listed["jobs"][0];
    assert_eq!(
        (
            entry["stage"].as_str(),
            entry["kind"].as_str(),
            entry["to"].as_str(),
            entry["age_secs"].as_i64()
        ),
        (Some("read"), Some("notice"), Some("w1"), Some(74))
    );
    assert!(entry.get("body").is_none() && entry.get("body_preview").is_none());
    let woke = s.ok("GET", &format!("/outbox/wait?since={cursor}&timeout=1"), BOSS, None);
    assert_eq!(ids(&woke), [id.as_str()], "the mark wakes the sender's outbox");
    assert_eq!(woke["jobs"][0]["delivery"]["overdue_stage"], "read");
    assert_eq!(
        woke["jobs"][0]["state"], "sent",
        "an old client sees the state it knows"
    );

    s.ok("GET", "/inbox/wait?since=0&timeout=1", W1, None);
    assert!(ids(&s.ok("GET", "/overdue", BOSS, None)).is_empty(), "reading ends it");
    let after = s.ok("GET", &format!("/jobs/{id}"), BOSS, None);
    assert_eq!(after["state"], "received");
    assert_eq!(after["delivery"]["overdue_at"], Value::Null);
}

#[test]
fn overdue_lists_are_the_sender_s_unless_admin_or_main() {
    let s = Server::start("[delivery]\nread_secs = 60\n");
    let from_boss = Server::id(&s.ok(
        "POST",
        "/jobs",
        BOSS,
        Some(json!({"to": "w1", "title": "t", "body": "b"})),
    ));
    let from_w2 = Server::id(&s.ok(
        "POST",
        "/jobs",
        W2,
        Some(json!({"to": "boss", "title": "t", "body": "b"})),
    ));
    s.clock.advance(60);
    assert_eq!(ids(&s.ok("GET", "/overdue", BOSS, None)), [from_boss.as_str()]);
    assert_eq!(ids(&s.ok("GET", "/overdue", W2, None)), [from_w2.as_str()]);
    assert!(
        ids(&s.ok("GET", "/overdue", W1, None)).is_empty(),
        "the recipient's list is its own sends"
    );
    for token in [BOSS, OPS] {
        let mut all = ids(&s.ok("GET", "/overdue?all=1", token, None));
        all.sort();
        let mut want = vec![from_boss.clone(), from_w2.clone()];
        want.sort();
        assert_eq!(all, want, "main and admin see every agent's");
    }
    let (status, v) = s.call("GET", "/overdue?all=1", W1, None);
    assert_eq!((status, code(&v)), (403, "not_allowed"));
    let (status, _) = s.call("GET", "/overdue?limit=0", W1, None);
    assert_eq!(status, 400);
}

#[test]
fn closing_an_overdue_task_frees_the_worker() {
    let s = Server::start("");
    let task = s.ok(
        "POST",
        "/jobs",
        BOSS,
        Some(json!({"to": "w1", "title": "Run the probe", "body": "b", "due_secs": 120})),
    );
    let id = Server::id(&task);
    s.ok("GET", &format!("/jobs/{id}"), W1, None);
    s.ok("POST", &format!("/jobs/{id}/accept"), W1, None);
    let open = |s: &Server| ids(&s.ok("GET", "/inbox?since=0&state=accepted&limit=200", W1, None));
    assert_eq!(
        open(&s),
        [id.as_str()],
        "what `crew policy decide` counts against max_open_jobs"
    );
    let (status, v) = s.call("POST", &format!("/jobs/{id}/close"), BOSS, None);
    assert_eq!((status, code(&v)), (409, "bad_transition"), "not overdue yet");

    s.clock.advance(120);
    assert_eq!(s.ok("GET", "/overdue", BOSS, None)["jobs"][0]["stage"], "result");
    for token in [W1, W2] {
        let (status, v) = s.call("POST", &format!("/jobs/{id}/close"), token, None);
        assert_eq!((status, code(&v)), (403, "not_yours"), "only sender, admin or main");
    }
    let closed = s.ok("POST", &format!("/jobs/{id}/close"), BOSS, None);
    assert_eq!(
        (closed["state"].as_str(), closed["reason"].as_str()),
        (Some("failed"), Some("abandoned"))
    );
    assert_eq!(closed["delivery"]["dead_at"], "2030-03-17T17:48:40Z");
    let again = s.ok("POST", &format!("/jobs/{id}/close"), BOSS, None);
    assert_eq!(
        again["updated_seq"], closed["updated_seq"],
        "a repeat answers 200 and changes nothing"
    );
    assert!(open(&s).is_empty(), "a closed task no longer counts as open");
    assert!(ids(&s.ok("GET", "/overdue?all=1", OPS, None)).is_empty());
    let (status, v) = s.call(
        "POST",
        "/jobs",
        W1,
        Some(json!({"to": "boss", "kind": "result", "reply_to": id, "title": "late", "body": "done"})),
    );
    assert_eq!((status, code(&v)), (409, "bad_transition"), "a late result is refused");

    let audit = s.ok("GET", "/admin/audit", OPS, None);
    let entry = &audit["entries"][0];
    assert_eq!(
        (
            entry["actor"].as_str(),
            entry["action"].as_str(),
            entry["target"].as_str()
        ),
        (Some("boss"), Some("close_job"), Some(id.as_str()))
    );
}

#[test]
fn an_admin_closes_another_agent_s_overdue_message() {
    let s = Server::start("[delivery]\nread_secs = 60\n");
    let id = Server::id(&s.ok(
        "POST",
        "/jobs",
        W2,
        Some(json!({"to": "boss", "kind": "message", "body": "anyone?"})),
    ));
    s.clock.advance(60);
    let key = |k: &str| {
        s.http
            .post(format!("{}/jobs/{id}/close", s.base))
            .header("Authorization", format!("Bearer {OPS}"))
            .header("Idempotency-Key", k)
            .send_empty()
            .expect("http")
            .into_body()
            .read_json::<Value>()
            .expect("json")
    };
    let closed = key("close-1");
    assert_eq!(closed["state"], "sent", "a message keeps its state");
    assert!(closed["delivery"]["dead_at"].is_string());
    assert_eq!(key("close-1"), closed, "an Idempotency-Key replays the answer");
    assert!(ids(&s.ok("GET", "/overdue", W2, None)).is_empty());
}
