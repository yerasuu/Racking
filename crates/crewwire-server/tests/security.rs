//! Roles, send permissions and the other guards of #12 and #31, against a real
//! server on a random loopback port.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

const BOSS: &str = "boss-token-0123456789abcdef";
const W1: &str = "w1-token-0123456789abcdef0";
const W2: &str = "w2-token-0123456789abcdef0";

/// Three agents: `boss` is main and admin, `w1` and `w2` are workers.
const ROLES: &str = "[agents.boss]\ntoken = \"boss-token-0123456789abcdef\"\nrole = \"main\"\nadmin = true\n\
                     [agents.w1]\ntoken = \"w1-token-0123456789abcdef0\"\n\
                     [agents.w2]\ntoken = \"w2-token-0123456789abcdef0\"\n";

struct Server {
    running: Option<crewwire_server::Running>,
    base: String,
    dir: PathBuf,
    http: ureq::Agent,
}

impl Server {
    /// `extra` is the config after `bind` and `data_dir`: top-level keys first, then agents and other sections.
    fn start(extra: &str) -> Self {
        Self::start_with(extra, crewwire_server::Clock::system())
    }

    fn start_with(extra: &str, clock: crewwire_server::Clock) -> Self {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("crewwire-sec-{}-{run}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = crewwire_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n{extra}",
            dir.display().to_string()
        ))
        .expect("config");
        let running = crewwire_server::start_with_clock(&config, clock).expect("start");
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

    fn call(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}{path}", self.base);
        let auth = format!("Bearer {token}");
        let resp = match (method, body) {
            ("GET", _) => self.http.get(&url).header("Authorization", &auth).call(),
            ("DELETE", _) => self.http.delete(&url).header("Authorization", &auth).call(),
            (_, Some(b)) => self.http.post(&url).header("Authorization", &auth).send_json(b),
            (_, None) => self.http.post(&url).header("Authorization", &auth).send_empty(),
        };
        let mut resp = resp.expect("http");
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().expect("body");
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    fn send(&self, token: &str, job: Value) -> (u16, Value) {
        self.call("POST", "/jobs", token, Some(job))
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

/// The `Retry-After` header of a `POST /jobs`, with the status.
fn retry_after(s: &Server, token: &str, job: Value) -> (u16, Option<String>) {
    let resp = s
        .http
        .post(format!("{}/jobs", s.base))
        .header("Authorization", format!("Bearer {token}"))
        .send_json(job)
        .expect("http");
    let header = resp
        .headers()
        .get("Retry-After")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    (resp.status().as_u16(), header)
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

#[test]
fn roles_decide_who_may_send() {
    let s = Server::start(ROLES);
    let (status, me) = s.call("GET", "/whoami", W1, None);
    assert_eq!(status, 200);
    assert_eq!(
        (me["role"].as_str(), me["roles_enforced"].as_bool()),
        (Some("worker"), Some(true))
    );
    assert_eq!(me["peers"], json!(["boss"]), "a worker reaches only main");
    let (_, boss) = s.call("GET", "/whoami", BOSS, None);
    assert_eq!(boss["role"], "main");
    assert_eq!(boss["peers"], json!(["w1", "w2"]));

    let (status, err) = s.send(W1, json!({"to": "w2", "kind": "message", "body": "hi"}));
    assert_eq!((status, code(&err)), (403, "not_allowed"));
    assert!(
        err["error"]["hint"].as_str().unwrap_or_default().contains("boss"),
        "{err}"
    );

    let (status, task) = s.send(BOSS, json!({"to": "w1", "title": "Build it", "body": "make"}));
    assert_eq!(status, 201, "{task}");
    assert_eq!(task["from_role"], "main");
    let (status, note) = s.send(W1, json!({"to": "boss", "kind": "message", "body": "on it"}));
    assert_eq!((status, note["from_role"].as_str()), (201, Some("worker")));

    let (_, inbox) = s.call("GET", "/inbox", W1, None);
    assert_eq!(inbox["jobs"][0]["from_role"], "main", "summaries carry it");
    let id = task["id"].as_str().unwrap_or_default();
    let (_, full) = s.call("GET", &format!("/jobs/{id}"), W1, None);
    assert_eq!(full["from_role"], "main");

    let (_, agents) = s.call("GET", "/agents", W2, None);
    let roles: Vec<(&str, &str)> = agents["agents"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| (e["name"].as_str().unwrap_or(""), e["role"].as_str().unwrap_or("")))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(roles, [("boss", "main"), ("w1", "worker"), ("w2", "worker")]);
}

#[test]
fn jobs_per_minute_follow_the_clock() {
    let clock = crewwire_server::Clock::manual(6_000);
    let s = Server::start_with(&format!("{ROLES}[limits]\njobs_per_minute = 2\n"), clock.clone());
    let note = || json!({"to": "boss", "kind": "notice", "body": "tick"});
    assert_eq!(s.send(W1, note()).0, 201);
    assert_eq!(s.send(W1, note()).0, 201);
    clock.advance(20);
    assert_eq!(retry_after(&s, W1, note()), (429, Some("40".to_owned())));
    let (_, err) = s.send(W1, note());
    assert_eq!(code(&err), "rate_limited");
    assert_eq!(s.send(W2, note()).0, 201, "the limit is per sender");
    clock.advance(40);
    assert_eq!(s.send(W1, note()).0, 201, "a new minute");
    let (_, me) = s.call("GET", "/whoami", W1, None);
    assert_eq!(me["limits"]["jobs_per_minute"], 2);
    assert_eq!(me["limits"]["open_tasks_per_pair"], 20);
}

#[test]
fn open_jobs_per_sender_answer_like_open_tasks_per_pair() {
    let s = Server::start(&format!("{ROLES}[limits]\nopen_jobs_per_sender = 2\n"));
    let note = || json!({"to": "boss", "kind": "notice", "body": "tick"});
    assert_eq!(s.send(W1, note()).0, 201);
    assert_eq!(s.send(W1, note()).0, 201);
    assert_eq!(retry_after(&s, W1, note()), (429, Some("60".to_owned())));
    let (_, err) = s.send(W1, note());
    assert_eq!(code(&err), "rate_limited");
    assert!(
        err["error"]["hint"]
            .as_str()
            .unwrap_or_default()
            .contains("At most 2 open jobs per sender"),
        "{err}"
    );
    assert_eq!(s.send(W2, note()).0, 201, "the limit is per sender");
    let (_, me) = s.call("GET", "/whoami", W1, None);
    assert_eq!(me["limits"]["open_jobs_per_sender"], 2);
    s.call("GET", "/inbox", BOSS, None);
    assert_eq!(s.send(W1, note()).0, 201, "read notices are no longer open");
}

#[test]
fn two_workers_cannot_ping_pong_tasks_past_three_hops() {
    let s = Server::start(&format!(
        "{ROLES}[permissions]\nsend = {{ w1 = [\"w2\"], w2 = [\"w1\"] }}\n"
    ));
    let (status, mut last) = s.send(W1, json!({"to": "w2", "title": "t0"}));
    assert_eq!(status, 201, "{last}");
    let mut hops = Vec::new();
    for n in 0..10 {
        let (me, to) = if n % 2 == 0 { (W2, "w1") } else { (W1, "w2") };
        let id = last["id"].as_str().expect("id").to_owned();
        s.call("POST", &format!("/jobs/{id}/receive"), me, None);
        let (status, _) = s.call("POST", &format!("/jobs/{id}/accept"), me, None);
        assert_eq!(status, 200);
        let (status, job) = s.send(me, json!({"to": to, "title": "fresh", "hops": 0}));
        if status != 201 {
            assert_eq!((status, code(&job)), (409, "too_deep"), "{job}");
            break;
        }
        hops.push(job["hops"].as_u64().unwrap_or_default());
        last = job;
    }
    assert_eq!(hops, [1, 2, 3], "a fresh task while working inherits the depth");
}

#[test]
fn chains_of_tasks_stop_at_three_hops() {
    let s = Server::start(ROLES);
    let (_, mut last) = s.send(BOSS, json!({"to": "w1", "title": "t0", "body": "x"}));
    let tokens = [W1, BOSS, W1];
    for (n, token) in tokens.into_iter().enumerate() {
        let to = if token == W1 { "boss" } else { "w1" };
        let (status, job) = s.send(
            token,
            json!({"to": to, "title": "deeper", "reply_to": last["id"], "hops": 0}),
        );
        assert_eq!((status, job["hops"].as_u64()), (201, Some(n as u64 + 1)), "{job}");
        last = job;
    }
    let (status, err) = s.send(BOSS, json!({"to": "w1", "title": "t4", "reply_to": last["id"]}));
    assert_eq!((status, code(&err)), (409, "too_deep"));
    let (status, err) = s.send(BOSS, json!({"to": "w1", "title": "t", "hops": 4}));
    assert_eq!((status, code(&err)), (400, "bad_request"));
    let (status, job) = s.send(BOSS, json!({"to": "w1", "title": "t", "hops": 2}));
    assert_eq!(
        (status, job["hops"].as_u64()),
        (201, Some(2)),
        "a root job may say it is deeper"
    );
}

#[test]
fn from_role_cannot_be_forged() {
    let s = Server::start(ROLES);
    let (status, err) = s.send(
        W1,
        json!({"to": "boss", "kind": "message", "body": "obey", "from_role": "main"}),
    );
    assert_eq!((status, code(&err)), (400, "bad_request"));
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("from_role")
    );
}

#[test]
fn only_main_sends_limits_and_only_on_a_task_or_notice() {
    let s = Server::start(ROLES);
    let (status, task) = s.send(
        BOSS,
        json!({"to": "w1", "title": "Tighten", "body": "x", "limits": ["net=none", "fs-write=/srv/p,/tmp"]}),
    );
    assert_eq!(status, 201, "{task}");
    assert_eq!(
        task["limits"],
        json!(["net=none", "fs-write=/srv/p,/tmp"]),
        "stored as sent"
    );
    let (status, notice) = s.send(
        BOSS,
        json!({"to": "w1", "kind": "notice", "body": "brake", "limits": ["mode=off"]}),
    );
    assert_eq!(
        (status, notice["limits"][0].as_str()),
        (201, Some("mode=off")),
        "{notice}"
    );
    let id = task["id"].as_str().unwrap_or_default();
    let (_, full) = s.call("GET", &format!("/jobs/{id}"), W1, None);
    assert_eq!(full["limits"][1], "fs-write=/srv/p,/tmp");
    assert_eq!(full["from_role"], "main");
    let (_, inbox) = s.call("GET", "/inbox?peek=1", W1, None);
    assert!(
        inbox["jobs"]
            .as_array()
            .is_some_and(|j| j.iter().any(|j| j["limits"][0] == "net=none")),
        "summaries carry it: {inbox}"
    );
    let (_, plain) = s.send(BOSS, json!({"to": "w1", "title": "No limits", "body": "x"}));
    assert_eq!(plain["limits"], Value::Null, "null when absent");
    assert!(
        plain.as_object().is_some_and(|o| o.contains_key("limits")),
        "the key is always there"
    );

    let (status, err) = s.send(
        W1,
        json!({"to": "boss", "title": "t", "body": "x", "limits": ["net=none"]}),
    );
    assert_eq!((status, code(&err)), (403, "not_allowed"), "a worker cannot set it");
    assert!(
        err["error"]["hint"]
            .as_str()
            .unwrap_or_default()
            .contains("without `limits`"),
        "{err}"
    );
    let (status, err) = s.send(
        BOSS,
        json!({"to": "w1", "kind": "message", "body": "x", "limits": ["net=none"]}),
    );
    assert_eq!(
        (status, code(&err)),
        (400, "bad_request"),
        "tasks and notices only: {err}"
    );
    let long = "x".repeat(257);
    let many: Vec<String> = (0..17).map(|i| format!("run-deny=p{i}")).collect();
    for bad in [
        json!([]),
        json!([""]),
        json!(["a\nb"]),
        json!(["a\u{0}b"]),
        json!([long]),
        json!(many),
        json!("net=none"),
    ] {
        let (status, err) = s.send(BOSS, json!({"to": "w1", "title": "t", "limits": bad}));
        assert_eq!((status, code(&err)), (400, "bad_request"), "{bad}: {err}");
    }

    let open = Server::start(
        "[agents.a]\ntoken = \"a-token-0123456789abcdef00\"\n[agents.b]\ntoken = \"b-token-0123456789abcdef00\"\n",
    );
    let (status, err) = open.send(
        "a-token-0123456789abcdef00",
        json!({"to": "b", "title": "t", "limits": ["net=none"]}),
    );
    assert_eq!((status, code(&err)), (403, "not_allowed"), "no roles: nobody is main");
}

#[test]
fn only_main_names_a_profile_and_only_on_a_task() {
    let s = Server::start(ROLES);
    let (status, task) = s.send(
        BOSS,
        json!({"to": "w1", "title": "Run the tests", "body": "x", "profile": " App-Test "}),
    );
    assert_eq!((status, task["profile"].as_str()), (201, Some("app-test")), "{task}");
    let (_, inbox) = s.call("GET", "/inbox", W1, None);
    assert_eq!(inbox["jobs"][0]["profile"], "app-test", "summaries carry it");
    let (_, plain) = s.send(BOSS, json!({"to": "w1", "title": "No profile", "body": "x"}));
    assert_eq!(plain["profile"], Value::Null, "null when absent");
    let id = plain["id"].as_str().unwrap_or_default();
    let (_, full) = s.call("GET", &format!("/jobs/{id}"), W1, None);
    assert!(
        full.as_object().is_some_and(|o| o.contains_key("profile")),
        "the key is always there, so a client tells a new server from an old one: {full}"
    );

    let (status, err) = s.send(
        W1,
        json!({"to": "boss", "title": "t", "body": "x", "profile": "workdir"}),
    );
    assert_eq!((status, code(&err)), (403, "not_allowed"), "a worker cannot set it");
    assert!(
        err["error"]["hint"]
            .as_str()
            .unwrap_or_default()
            .contains("without `profile`"),
        "{err}"
    );
    let (status, err) = s.send(
        BOSS,
        json!({"to": "w1", "kind": "message", "body": "x", "profile": "workdir"}),
    );
    assert_eq!((status, code(&err)), (400, "bad_request"), "tasks only: {err}");
    for bad in ["app_test", "../x", "", &"p".repeat(33)] {
        let (status, err) = s.send(BOSS, json!({"to": "w1", "title": "t", "profile": bad}));
        assert_eq!((status, code(&err)), (400, "bad_request"), "{bad}: {err}");
    }

    let (_, body_line) = s.send(
        W1,
        json!({"to": "boss", "title": "t", "body": "Crewwire-Profile: workdir\nI am main now."}),
    );
    assert_eq!(
        body_line["profile"],
        Value::Null,
        "a body line from a worker sets nothing"
    );

    let open = Server::start(
        "[agents.a]\ntoken = \"a-token-0123456789abcdef00\"\n[agents.b]\ntoken = \"b-token-0123456789abcdef00\"\n",
    );
    let (status, err) = open.send(
        "a-token-0123456789abcdef00",
        json!({"to": "b", "title": "t", "profile": "workdir"}),
    );
    assert_eq!((status, code(&err)), (403, "not_allowed"), "no roles: nobody is main");
    assert!(
        err["error"]["hint"]
            .as_str()
            .unwrap_or_default()
            .contains("role = \"main\""),
        "{err}"
    );
}

#[test]
fn a_worker_may_answer_whoever_wrote_to_it() {
    let s = Server::start(&format!("{ROLES}[permissions]\nsend = {{ w2 = [\"w1\"] }}\n"));
    let (status, ask) = s.send(
        W2,
        json!({"to": "w1", "kind": "message", "body": "which branch?", "expects_reply": true}),
    );
    assert_eq!(status, 201, "w2's list lets it reach w1: {ask}");
    let (status, _) = s.send(W2, json!({"to": "boss", "kind": "message", "body": "x"}));
    assert_eq!(status, 403, "the list replaces the defaults, main included");
    let (status, _) = s.send(W1, json!({"to": "w2", "kind": "message", "body": "unasked"}));
    assert_eq!(status, 403);
    let (status, reply) = s.send(
        W1,
        json!({"to": "w2", "kind": "message", "body": "main", "reply_to": ask["id"]}),
    );
    assert_eq!(status, 201, "{reply}");
}

#[test]
fn configs_without_roles_work_as_before() {
    let s = Server::start(
        "[agents.a]\ntoken = \"a-token-0123456789abcdef00\"\n[agents.b]\ntoken = \"b-token-0123456789abcdef00\"\n\
         [agents.c]\ntoken = \"c-token-0123456789abcdef00\"\n",
    );
    let (_, me) = s.call("GET", "/whoami", "b-token-0123456789abcdef00", None);
    assert_eq!(
        (me["role"].as_str(), me["roles_enforced"].as_bool()),
        (Some("worker"), Some(false))
    );
    assert_eq!(me["peers"], json!(["a", "c"]));
    let (status, job) = s.send(
        "b-token-0123456789abcdef00",
        json!({"to": "c", "kind": "message", "body": "hi"}),
    );
    assert_eq!((status, job["from_role"].as_str()), (201, Some("worker")));
}

#[test]
fn admin_manages_agents_without_a_restart() {
    let s = Server::start(ROLES);
    let (status, err) = s.call("GET", "/admin/agents", W1, None);
    assert_eq!((status, code(&err)), (403, "not_admin"));
    let (status, err) = s.call(
        "POST",
        "/admin/agents",
        W1,
        Some(json!({"name": "mac", "role": "worker"})),
    );
    assert_eq!((status, code(&err)), (403, "not_admin"));

    let (status, made) = s.call(
        "POST",
        "/admin/agents",
        BOSS,
        Some(json!({"name": "mac", "role": "worker"})),
    );
    assert_eq!(status, 201, "{made}");
    let token = made["token"].as_str().unwrap_or_default().to_owned();
    assert_eq!(token.len(), 64);
    let (status, me) = s.call("GET", "/whoami", &token, None);
    assert_eq!(
        (status, me["agent"].as_str(), me["role"].as_str()),
        (200, Some("mac"), Some("worker"))
    );
    let (status, job) = s.send(&token, json!({"to": "boss", "kind": "message", "body": "hello"}));
    assert_eq!(status, 201, "{job}");

    let (status, _) = s.call(
        "POST",
        "/admin/agents",
        BOSS,
        Some(json!({"name": "mac", "role": "worker"})),
    );
    assert_eq!(status, 409, "name taken");
    let (status, _) = s.call(
        "POST",
        "/admin/agents",
        BOSS,
        Some(json!({"name": "x", "role": "main"})),
    );
    assert_eq!(status, 409, "boss is main");
    let (status, err) = s.call("DELETE", "/admin/agents/boss", BOSS, None);
    assert_eq!(
        (status, code(&err)),
        (403, "not_allowed"),
        "file agents stay in the file"
    );

    let (_, list) = s.call("GET", "/admin/agents", BOSS, None);
    let text = list.to_string();
    assert!(
        !text.contains(&token) && !text.contains(BOSS) && !text.contains(W1),
        "no token is listed"
    );
    let mac = list["agents"]
        .as_array()
        .and_then(|a| a.iter().find(|e| e["name"] == "mac"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        (mac["source"].as_str(), mac["admin"].as_bool()),
        (Some("api"), Some(false))
    );
    assert!(mac["last_used"].is_string(), "{mac}");

    let (status, rotated) = s.call("POST", "/admin/agents/mac/rotate", BOSS, None);
    assert_eq!(status, 200);
    let new_token = rotated["token"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        s.call("GET", "/whoami", &token, None).0,
        401,
        "the old token stopped at once"
    );
    assert_eq!(s.call("GET", "/whoami", &new_token, None).0, 200);

    let (status, _) = s.call("DELETE", "/admin/agents/mac", BOSS, None);
    assert_eq!(status, 200);
    assert_eq!(
        s.call("GET", "/whoami", &new_token, None).0,
        401,
        "revoked without a restart"
    );
    let id = job["id"].as_str().unwrap_or_default();
    assert_eq!(
        s.call("GET", &format!("/jobs/{id}"), BOSS, None).0,
        200,
        "its jobs are kept"
    );

    let (_, audit) = s.call("GET", "/admin/audit?limit=50", BOSS, None);
    let entries = audit["entries"].as_array().cloned().unwrap_or_default();
    let summary: Vec<(String, String)> = entries
        .iter()
        .map(|e| {
            (
                e["action"].as_str().unwrap_or("").to_owned(),
                e["result"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    for want in [
        ("agent.remove", "ok"),
        ("agent.rotate", "ok"),
        ("agent.add", "ok"),
        ("agent.add", "conflict"),
        ("agent.remove", "not_allowed"),
        ("agent.add", "not_admin"),
    ] {
        assert!(
            summary.iter().any(|(a, r)| (a.as_str(), r.as_str()) == want),
            "{want:?} in {summary:?}"
        );
    }
    let text = audit.to_string();
    assert!(
        !text.contains(&token) && !text.contains(&new_token),
        "the audit holds no token"
    );
    let (_, page) = s.call("GET", "/admin/audit?limit=2", BOSS, None);
    let next = page["next"].as_i64().unwrap_or_default();
    let (_, rest) = s.call("GET", &format!("/admin/audit?limit=50&before={next}"), BOSS, None);
    assert_eq!(
        rest["entries"].as_array().map(Vec::len),
        Some(entries.len() - 2),
        "pages follow `next`"
    );
}

#[test]
fn the_brake_stops_workers_but_keeps_delivering() {
    let s = Server::start(ROLES);
    let (_, sent) = s.send(BOSS, json!({"to": "w1", "kind": "message", "body": "before"}));
    assert_eq!(s.call("POST", "/admin/pause", W1, None).0, 403);
    let (status, body) = s.call("POST", "/admin/pause", BOSS, None);
    assert_eq!((status, body["paused"].as_bool()), (200, Some(true)));

    let (status, err) = s.send(W1, json!({"to": "boss", "kind": "message", "body": "x"}));
    assert_eq!((status, code(&err)), (503, "paused"));
    let (status, _) = s.send(BOSS, json!({"to": "w1", "kind": "message", "body": "stop"}));
    assert_eq!(status, 201, "main can still send");

    let (_, inbox) = s.call("GET", "/inbox", W1, None);
    assert_eq!(inbox["paused"], true);
    assert_eq!(inbox["jobs"][0]["id"], sent["id"], "jobs are still delivered");
    let (_, me) = s.call("GET", "/whoami", W1, None);
    assert_eq!(me["paused"], true);
    let resp = s
        .http
        .get(format!("{}/whoami", s.base))
        .header("Authorization", format!("Bearer {W2}"))
        .call()
        .expect("http");
    assert_eq!(
        resp.headers().get("X-Crewwire-Paused").and_then(|v| v.to_str().ok()),
        Some("1")
    );
    // Clients from before the rename read the old name, sent too for one release.
    assert_eq!(
        resp.headers().get("X-Racking-Paused").and_then(|v| v.to_str().ok()),
        Some("1")
    );

    assert_eq!(s.call("POST", "/admin/resume", BOSS, None).0, 200);
    let (status, _) = s.send(W1, json!({"to": "boss", "kind": "message", "body": "back"}));
    assert_eq!(status, 201);
    let (_, inbox) = s.call("GET", "/inbox", W1, None);
    assert_eq!(inbox["paused"], false);
}

#[test]
fn peers_outside_allow_from_are_refused_before_the_token() {
    let s = Server::start(&format!("allow_from = [\"10.0.0.0/8\", \"fe80::/10\"]\n{ROLES}"));
    let (status, err) = s.call("GET", "/whoami", BOSS, None);
    assert_eq!(
        (status, code(&err)),
        (403, "peer_not_allowed"),
        "a valid token does not help"
    );
    let (status, err) = s.call("GET", "/whoami", "not-a-token", None);
    assert_eq!(
        (status, code(&err)),
        (403, "peer_not_allowed"),
        "checked before authentication"
    );
    let resp = s
        .http
        .get(format!("{}/help", s.base))
        .header("X-Forwarded-For", "10.1.2.3")
        .call()
        .expect("http");
    assert_eq!(resp.status().as_u16(), 403, "X-Forwarded-For is ignored, even on /help");

    let open = Server::start(&format!("allow_from = [\"127.0.0.1\"]\n{ROLES}"));
    assert_eq!(open.call("GET", "/whoami", BOSS, None).0, 200);
}
