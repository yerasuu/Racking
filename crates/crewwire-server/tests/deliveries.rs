//! The delivery daemon's routes over HTTP (phase 2a of guaranteed delivery): `GET
//! /deliveries/wait`, `POST /jobs/{id}/delivered` and `POST /jobs/{id}/handoff`, the daemon's
//! presence, and the `deliver` and `handoff` deadlines on a manual clock.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BOSS: &str = "boss-token-0123456789abcdef";
const W1: &str = "w1-token-0123456789abcdef0";
const W2: &str = "w2-token-0123456789abcdef0";
const OPS: &str = "ops-token-0123456789abcdef";

const AGENTS: &str = "[agents.boss]\ntoken = \"boss-token-0123456789abcdef\"\nrole = \"main\"\n\
                      [agents.w1]\ntoken = \"w1-token-0123456789abcdef0\"\n\
                      [agents.w2]\ntoken = \"w2-token-0123456789abcdef0\"\n\
                      [agents.ops]\ntoken = \"ops-token-0123456789abcdef\"\nadmin = true\n";

const T0: i64 = 1_900_000_000;
const DAEMON: &[(&str, &str)] = &[("X-Crew-Client", "daemon")];

struct Server {
    running: Option<crewwire_server::Running>,
    base: String,
    dir: PathBuf,
    http: ureq::Agent,
    clock: crewwire_server::Clock,
}

impl Server {
    fn start() -> Self {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("crewwire-deliveries-{}-{run}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = crewwire_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n{AGENTS}",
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

    fn call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (u16, Value) {
        let url = format!("{}{path}", self.base);
        let auth = format!("Bearer {token}");
        let resp = if method == "GET" {
            let mut req = self.http.get(&url).header("Authorization", &auth);
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            req.call()
        } else {
            let mut req = if method == "PUT" {
                self.http.put(&url)
            } else {
                self.http.post(&url)
            }
            .header("Authorization", &auth);
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            match body {
                Some(b) => req.send_json(b),
                None => req.send_empty(),
            }
        };
        let mut resp = resp.expect("http");
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().expect("body");
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    fn ok(&self, method: &str, path: &str, token: &str, headers: &[(&str, &str)], body: Option<Value>) -> Value {
        let (status, v) = self.call(method, path, token, headers, body);
        assert!((200..300).contains(&status), "{method} {path}: {status} {v}");
        v
    }

    fn send(&self, token: &str, job: Value) -> String {
        self.ok("POST", "/jobs", token, &[], Some(job))["id"]
            .as_str()
            .expect("id")
            .to_owned()
    }

    fn deliveries(&self, token: &str) -> Value {
        self.ok("GET", "/deliveries/wait?timeout=0", token, DAEMON, None)
    }

    fn server_id(&self) -> String {
        self.ok("GET", "/whoami", W1, &[], None)["server_id"]
            .as_str()
            .expect("server_id")
            .to_owned()
    }

    fn peek(&self, id: &str) -> Value {
        self.ok("GET", &format!("/jobs/{id}?peek=1"), BOSS, &[], None)
    }

    fn agent(&self, name: &str) -> Value {
        let all = self.ok("GET", "/agents", OPS, &[], None);
        all["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|a| a["name"] == name)
            .cloned()
            .expect("agent")
    }

    /// Moves the manual clock past the sweep interval and makes a request, so the lazy sweep runs.
    fn sweep_after(&self, secs: i64) {
        self.clock.advance(secs);
        self.ok("GET", "/whoami", OPS, &[], None);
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

fn ids(v: &Value) -> Vec<&str> {
    v["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .map(|j| j["id"].as_str().unwrap_or_default())
        .collect()
}

fn task(to: &str, body: &str) -> Value {
    json!({"to": to, "title": "Run the probe", "body": body})
}

#[test]
fn deliveries_need_the_daemon_label_and_are_acknowledged_not_read() {
    let s = Server::start();
    let t = s.send(BOSS, task("w1", "Whole body of the task."));
    let m = s.send(BOSS, json!({"to": "w1", "kind": "message", "body": "hi"}));
    s.send(BOSS, task("w2", "not for w1"));
    let outbox = s.ok("GET", "/outbox", BOSS, &[], None)["next"].as_i64().expect("next");

    let (status, err) = s.call("GET", "/deliveries/wait?timeout=0", W1, &[], None);
    assert_eq!(
        (status, code(&err)),
        (400, "bad_request"),
        "an agent's call without the label"
    );
    let (status, _) = s.call(
        "GET",
        "/deliveries/wait?timeout=0",
        W1,
        &[("X-Crew-Client", "agent")],
        None,
    );
    assert_eq!(status, 400);

    let first = s.deliveries(W1);
    assert_eq!(ids(&first), [t.as_str(), m.as_str()]);
    assert_eq!(
        first["jobs"][0]["body"], "Whole body of the task.",
        "a task comes whole"
    );
    assert_eq!(first["paused"], false);
    assert_eq!(
        ids(&s.deliveries(W1)),
        [t.as_str(), m.as_str()],
        "listed again until confirmed"
    );
    for id in [&t, &m] {
        let job = s.peek(id);
        assert_eq!(
            (job["state"].as_str(), &job["delivery"]["read_at"]),
            (Some("sent"), &Value::Null),
            "{id}"
        );
    }
    let moved = s.ok("GET", &format!("/outbox?since={outbox}"), BOSS, &[], None);
    assert!(
        moved["jobs"].as_array().expect("jobs").is_empty(),
        "nothing moved: {moved}"
    );

    let server_id = s.server_id();
    let (status, err) = s.call(
        "POST",
        &format!("/jobs/{t}/delivered"),
        W1,
        &[],
        Some(json!({"server_id": "0123456789abcdef0123456789abcdef"})),
    );
    assert_eq!((status, code(&err)), (409, "conflict"), "a spool of another server");
    let (status, err) = s.call(
        "POST",
        &format!("/jobs/{t}/delivered"),
        BOSS,
        &[],
        Some(json!({"server_id": server_id})),
    );
    assert_eq!((status, code(&err)), (403, "not_yours"), "the sender");
    let (status, err) = s.call(
        "POST",
        &format!("/jobs/{t}/delivered"),
        W2,
        &[],
        Some(json!({"server_id": server_id})),
    );
    assert_eq!((status, code(&err)), (403, "not_yours"), "a stranger");
    let (status, _) = s.call(
        "POST",
        &format!("/jobs/{t}/delivered"),
        W1,
        &[],
        Some(json!({"server_id": server_id, "delivered_at": "2030-01-01T00:00:00Z"})),
    );
    assert_eq!(status, 400, "the daemon sends no timestamps");

    let done = s.ok(
        "POST",
        &format!("/jobs/{t}/delivered"),
        W1,
        DAEMON,
        Some(json!({"server_id": server_id})),
    );
    assert_eq!(
        done["delivery"]["delivered_at"], "2030-03-17T17:46:40Z",
        "the server's clock"
    );
    assert_eq!(
        (done["state"].as_str(), &done["delivery"]["read_at"]),
        (Some("sent"), &Value::Null)
    );
    s.clock.advance(5);
    let again = s.ok(
        "POST",
        &format!("/jobs/{t}/delivered"),
        W1,
        DAEMON,
        Some(json!({"server_id": server_id})),
    );
    assert_eq!(
        (&again["delivery"]["delivered_at"], &again["updated_seq"]),
        (&done["delivery"]["delivered_at"], &done["updated_seq"]),
        "a repeat answers 200 unchanged"
    );
    assert_eq!(ids(&s.deliveries(W1)), [m.as_str()]);
    let woke = s.ok("GET", &format!("/outbox?since={outbox}"), BOSS, &[], None);
    assert_eq!(ids(&woke), [t.as_str()], "the sender sees the receipt");

    // The agent's own reads are unchanged by all this.
    let inbox = s.ok("GET", "/inbox", W1, &[], None);
    assert_eq!(ids(&inbox), [t.as_str(), m.as_str()]);
    assert_eq!(s.peek(&m)["state"], "received");
}

#[test]
fn handoffs_move_forward_and_their_errors_are_cut() {
    let s = Server::start();
    let server_id = s.server_id();
    let t = s.send(BOSS, task("w1", "x"));
    let handoff = |body: Value| s.call("POST", &format!("/jobs/{t}/handoff"), W1, DAEMON, Some(body));
    let (status, err) = handoff(json!({"via": "held", "attempt": 1, "outcome": "ok"}));
    assert_eq!((status, code(&err)), (409, "bad_transition"), "delivered first");
    s.ok(
        "POST",
        &format!("/jobs/{t}/delivered"),
        W1,
        DAEMON,
        Some(json!({"server_id": server_id})),
    );
    for bad in [
        json!({"via": "tty", "attempt": 1, "outcome": "ok"}),
        json!({"via": "held", "attempt": 0, "outcome": "ok"}),
        json!({"via": "held", "attempt": 1, "outcome": "fine"}),
        json!({"via": "held", "attempt": 1, "outcome": "ok", "handoff_at": "now"}),
    ] {
        assert_eq!(handoff(bad.clone()).0, 400, "{bad}");
    }
    let (status, err) = s.call(
        "POST",
        &format!("/jobs/{t}/handoff"),
        BOSS,
        &[],
        Some(json!({"via": "held", "attempt": 1, "outcome": "ok"})),
    );
    assert_eq!((status, code(&err)), (403, "not_yours"));

    let long = format!("no session\n{}", "x".repeat(400));
    let (status, two) = handoff(json!({"via": "session", "attempt": 2, "outcome": "failed", "error": long}));
    assert_eq!(status, 200, "{two}");
    let error = two["delivery"]["handoff_error"].as_str().expect("error");
    assert_eq!(error.chars().count(), 200);
    assert!(error.starts_with("no session x"), "one line: {error}");
    assert_eq!(
        two["delivery"]["handoff_at"],
        Value::Null,
        "a failed attempt hands nothing over"
    );
    let (_, old) = handoff(json!({"via": "held", "attempt": 1, "outcome": "ok", "error": "mode_off"}));
    assert_eq!(
        (
            &old["delivery"]["handoff_attempts"],
            &old["delivery"]["handoff_via"],
            &old["updated_seq"]
        ),
        (&json!(2), &json!("session"), &two["updated_seq"]),
        "an older attempt answers 200 and changes nothing"
    );
    let (_, held) = handoff(json!({"via": "held", "attempt": 3, "outcome": "ok", "error": "mode_off"}));
    assert_eq!(held["delivery"]["handoff_via"], "held");
    assert_eq!(held["delivery"]["handoff_error"], "mode_off");
    assert_eq!(held["delivery"]["handoff_at"], "2030-03-17T17:46:40Z");
    assert_eq!(s.peek(&t)["delivery"]["handoff_attempts"], 3, "the sender sees it");
    let (status, err) = handoff(json!({"via": "session", "attempt": 1_000_000, "outcome": "ok"}));
    assert_eq!(
        (status, code(&err)),
        (400, "bad_request"),
        "a forged jump would freeze later receipts"
    );
    assert!(
        err["error"]["hint"]
            .as_str()
            .unwrap_or_default()
            .contains("at most 103"),
        "{err}"
    );
    let (status, _) = handoff(json!({"via": "session", "attempt": 4, "outcome": "ok"}));
    assert_eq!(status, 200, "the next attempt still counts");
}

#[test]
fn the_daemon_publishes_its_child_and_it_goes_with_the_daemon() {
    let s = Server::start();
    let put = |body: Value| s.call("PUT", "/agents/me", W1, DAEMON, Some(body));
    let child = json!({"state": "paused", "paused_until": "2030-03-17T18:00:00Z", "launches_hour": 3,
                       "last_turn_at": "2030-03-17T17:40:00Z", "last_stop_reason": "turn_limit"});
    let (status, entry) = put(json!({"child": child}));
    assert_eq!(status, 200, "{entry}");
    assert_eq!(entry["child"], child, "the answer is the entry");
    let w1 = s.agent("w1");
    assert_eq!(w1["child"], child);
    assert_eq!(s.agent("w2")["child"], Value::Null, "none published");
    let (_, entry) = put(json!({"about": "desk"}));
    assert_eq!(
        (&entry["about"], &entry["child"]),
        (&json!("desk"), &child),
        "left out keeps it"
    );

    for bad in [
        json!({"state": "sleeping"}),
        json!({"state": "idle", "note": "free text"}),
        json!({"state": "idle", "last_stop_reason": "Crashed badly"}),
        json!({"state": "idle", "last_stop_reason": "x".repeat(33)}),
        json!({"state": "idle", "last_stop_reason": "9lives"}),
        json!({"state": "idle", "paused_until": "tomorrow"}),
        json!({"state": "idle", "launches_hour": 3601}),
        json!({"state": "idle", "launches_hour": -1}),
        json!({"paused_until": "2030-03-17T18:00:00Z"}),
    ] {
        let (status, err) = put(json!({"child": bad}));
        assert_eq!((status, code(&err)), (400, "bad_request"), "{bad}");
    }
    assert_eq!(s.agent("w1")["child"], child, "a refused update changes nothing");

    let (_, entry) = put(json!({"child": {"state": "running"}}));
    let running = json!({"state": "running", "paused_until": null, "launches_hour": null,
                         "last_turn_at": null, "last_stop_reason": null});
    assert_eq!(entry["child"], running, "replaced whole");

    // Shown while the daemon was seen in the last 5 minutes, then gone.
    s.clock.advance(300);
    assert_eq!(s.agent("w1")["child"], running);
    s.clock.advance(1);
    assert_eq!(s.agent("w1")["child"], Value::Null, "the daemon is gone");
    s.deliveries(W1);
    assert_eq!(
        s.agent("w1")["child"],
        Value::Null,
        "a daemon back after the gap left it behind"
    );
}

#[test]
fn the_child_summary_survives_a_restart_while_its_daemon_is_fresh() {
    let dir = std::env::temp_dir().join(format!("crewwire-child-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = crewwire_server::Config::parse(&format!(
        "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n{AGENTS}",
        dir.display().to_string()
    ))
    .expect("config");
    let clock = crewwire_server::Clock::manual(T0);
    let http = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .new_agent();
    let child_of_w1 = |base: &str| -> Value {
        let text = http
            .get(format!("{base}/agents"))
            .header("Authorization", format!("Bearer {OPS}"))
            .call()
            .expect("agents")
            .into_body()
            .read_to_string()
            .expect("text");
        let all: Value = serde_json::from_str(&text).expect("json");
        all["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|a| a["name"] == "w1")
            .map(|a| a["child"].clone())
            .expect("w1")
    };
    let running = crewwire_server::start_with_clock(&config, clock.clone()).expect("start");
    let base = format!("http://{}", running.addr());
    let status = http
        .put(format!("{base}/agents/me"))
        .header("Authorization", format!("Bearer {W1}"))
        .header("X-Crew-Client", "daemon")
        .send_json(json!({"child": {"state": "failing", "last_stop_reason": "crashed"}}))
        .expect("put")
        .status()
        .as_u16();
    assert_eq!(status, 200);
    running.stop();

    let running = crewwire_server::start_with_clock(&config, clock.clone()).expect("restart");
    let base = format!("http://{}", running.addr());
    assert_eq!(
        child_of_w1(&base)["last_stop_reason"],
        "crashed",
        "written at the first post"
    );
    running.stop();

    clock.advance(301);
    let running = crewwire_server::start_with_clock(&config, clock.clone()).expect("restart");
    let base = format!("http://{}", running.addr());
    assert_eq!(child_of_w1(&base), Value::Null, "too old to show after a restart");
    running.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_daemon_shows_apart_from_the_agent_and_its_long_poll_wakes() {
    let s = Server::start();
    let before = s.agent("w1");
    assert_eq!(
        (&before["daemon"], &before["daemon_idle_secs"]),
        (&json!(false), &Value::Null)
    );
    s.deliveries(W1);
    let w1 = s.agent("w1");
    assert_eq!((&w1["daemon"], &w1["daemon_idle_secs"]), (&json!(true), &json!(0)));
    assert_eq!(
        (&w1["online"], &w1["last_seen"]),
        (&json!(false), &Value::Null),
        "not the agent's activity"
    );

    let base = s.base.clone();
    let waiter = std::thread::spawn(move || {
        let http = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent();
        let started = Instant::now();
        let text = http
            .get(format!("{base}/deliveries/wait?timeout=10"))
            .header("Authorization", format!("Bearer {W2}"))
            .header("X-Crew-Client", "daemon")
            .call()
            .expect("wait")
            .into_body()
            .read_to_string()
            .expect("text");
        (started.elapsed(), serde_json::from_str::<Value>(&text).expect("json"))
    });
    // The wait shows the daemon present before the job comes.
    let deadline = Instant::now() + Duration::from_secs(5);
    while s.agent("w2")["daemon"] != true {
        assert!(Instant::now() < deadline, "the wait never began");
        std::thread::sleep(Duration::from_millis(20));
    }
    let id = s.send(BOSS, task("w2", "wake"));
    let (took, got) = waiter.join().expect("join");
    assert!(
        took < Duration::from_secs(9),
        "woke on the new job, not the timeout: {took:?}"
    );
    assert_eq!(ids(&got), [id.as_str()]);
}

#[test]
fn confirmations_pass_the_brake() {
    let s = Server::start();
    let server_id = s.server_id();
    let t = s.send(BOSS, task("w1", "x"));
    s.ok("POST", "/admin/pause", OPS, &[], None);
    let listed = s.deliveries(W1);
    assert_eq!((ids(&listed), &listed["paused"]), (vec![t.as_str()], &json!(true)));
    s.ok(
        "POST",
        &format!("/jobs/{t}/delivered"),
        W1,
        DAEMON,
        Some(json!({"server_id": server_id})),
    );
    s.ok(
        "POST",
        &format!("/jobs/{t}/handoff"),
        W1,
        DAEMON,
        Some(json!({"via": "held", "attempt": 1, "outcome": "ok", "error": "mode_off"})),
    );
    let (status, err) = s.call("POST", "/jobs", W1, &[], Some(task("boss", "no")));
    assert_eq!(
        (status, code(&err)),
        (503, "paused"),
        "the brake still stops a worker's sends"
    );
}

#[test]
fn deliver_and_handoff_deadlines_apply_once_the_daemon_was_seen() {
    let s = Server::start();
    let server_id = s.server_id();
    s.deliveries(W1);
    let a = s.send(BOSS, task("w1", "a"));
    let b = s.send(BOSS, task("w1", "b"));
    let plain = s.send(BOSS, task("w2", "w2 never ran a daemon"));
    s.sweep_after(120);
    let stage = |id: &str| s.peek(id)["delivery"]["overdue_stage"].clone();
    assert_eq!(
        (stage(&a), stage(&b), stage(&plain)),
        (json!("deliver"), json!("deliver"), Value::Null)
    );
    let overdue = s.ok("GET", "/overdue", BOSS, &[], None);
    assert_eq!(ids(&overdue), [a.as_str(), b.as_str()]);

    s.ok(
        "POST",
        &format!("/jobs/{a}/delivered"),
        W1,
        DAEMON,
        Some(json!({"server_id": server_id})),
    );
    assert_eq!(stage(&a), Value::Null, "the receipt ends the deliver mark");
    s.sweep_after(180);
    assert_eq!((stage(&a), stage(&b)), (json!("handoff"), json!("deliver")));
    s.ok(
        "POST",
        &format!("/jobs/{a}/handoff"),
        W1,
        DAEMON,
        Some(json!({"via": "held", "attempt": 1, "outcome": "ok", "error": "mode_off"})),
    );
    assert_eq!(stage(&a), Value::Null);
    s.sweep_after(600);
    assert_eq!(
        (stage(&a), stage(&plain)),
        (json!("read"), json!("read")),
        "held on the machine, so the read deadline shows it"
    );
    s.ok("GET", &format!("/jobs/{b}"), W1, &[], None);
    assert_eq!(stage(&b), Value::Null, "reading ends a deliver mark");
}
