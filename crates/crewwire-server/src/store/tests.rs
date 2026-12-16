use super::*;
use std::sync::atomic::AtomicUsize;

static DIRS: AtomicUsize = AtomicUsize::new(0);

/// A fresh data directory under the system temp dir, removed on drop.
pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new() -> Self {
        let n = DIRS.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("crewwire-store-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn agent(name: &str) -> AgentName {
    name.parse().unwrap_or_else(|e: String| panic!("{e}"))
}

pub(super) fn task(to: &str) -> NewJob {
    NewJob {
        to: agent(to),
        kind: Kind::Task,
        title: "Run the probe".to_owned(),
        body: "Run it.".to_owned(),
        tags: vec!["decanter".to_owned()],
        origin: Some(Origin {
            repo: "decanter".to_owned(),
            id: "873".to_owned(),
            url: None,
        }),
        reply_to: None,
        outcome: None,
        priority: Priority::Normal,
        expects_reply: true,
        model: None,
        from_role: Role::Worker,
        hops: 0,
        parent: None,
        profile: None,
        limits: None,
        due_secs: None,
    }
}

pub(super) fn delivery(kind: Kind, to: &str, body: &str) -> NewJob {
    NewJob {
        kind,
        title: "Hello".to_owned(),
        body: body.to_owned(),
        origin: None,
        expects_reply: false,
        ..task(to)
    }
}

fn state_in_outbox(s: &Store, me: &AgentName, id: JobId) -> Option<State> {
    let out = s.outbox(me, Seq::new(0), 50).expect("outbox");
    out.jobs.iter().find(|j| j.id == id).map(|j| j.state)
}

#[test]
fn peek_lists_without_delivering() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let m = s
        .create_job(&linux, delivery(Kind::Message, "windows", "hi"))
        .expect("message");
    let before = s.outbox(&linux, Seq::new(0), 50).expect("outbox").next;
    let peeked = s
        .inbox_with(&windows, Seq::new(0), None, 50, Delivery::Peek)
        .expect("peek");
    assert_eq!(
        peeked.jobs.iter().map(|j| (j.id, j.state)).collect::<Vec<_>>(),
        [(m.id, State::Sent)]
    );
    assert_eq!(peeked.next, m.seq);
    assert!(
        s.outbox(&linux, Seq::new(before), 50).expect("outbox").jobs.is_empty(),
        "a peek changes nothing the sender sees"
    );
    let read = s.inbox(&windows, Seq::new(0), None, 50).expect("inbox");
    assert_eq!(read.jobs[0].state, State::Received, "a normal read still delivers it");
}

#[test]
fn delivery_kinds_end_received_on_inbox_read() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let m = s
        .create_job(&linux, delivery(Kind::Message, "windows", "hi\nthere"))
        .expect("message");
    let n = s
        .create_job(&linux, delivery(Kind::Notice, "windows", "build is red"))
        .expect("notice");
    let r = s
        .create_job(&linux, delivery(Kind::Report, "windows", &"r".repeat(300)))
        .expect("report");
    assert_eq!((m.state, n.state, r.state), (State::Sent, State::Sent, State::Sent));
    let before = s.outbox(&linux, Seq::new(0), 50).expect("outbox").next;

    let inbox = s.inbox(&windows, Seq::new(0), None, 50).expect("inbox");
    assert!(inbox.jobs.iter().all(|j| j.state == State::Received));
    let json = inbox.to_json();
    assert_eq!(json["jobs"][0]["body"], "hi\nthere", "a short message comes whole");
    assert_eq!(json["jobs"][0]["body_truncated"], false);
    assert_eq!(json["jobs"][1]["body"], "build is red");
    assert!(
        json["jobs"][2].get("body").is_none(),
        "a report comes as a summary only"
    );
    assert_eq!(json["jobs"][2]["body_truncated"], true);
    assert_eq!(json["jobs"][2]["body_preview"].as_str().map(str::len), Some(200));
    assert_eq!(json["jobs"][2]["priority"], "normal");

    let after = s.outbox(&linux, Seq::new(before), 50).expect("outbox");
    assert_eq!(after.jobs.len(), 3, "the sender's outbox cursor moves on delivery");
    let again = s.inbox(&windows, Seq::new(0), None, 50).expect("inbox");
    assert_eq!(
        again.jobs.iter().map(|j| j.updated_seq).collect::<Vec<_>>(),
        inbox.jobs.iter().map(|j| j.updated_seq).collect::<Vec<_>>(),
        "a repeated read changes nothing"
    );
    assert!(
        s.outbox(&linux, Seq::new(after.next), 50)
            .expect("outbox")
            .jobs
            .is_empty()
    );

    for id in [m.id, n.id, r.id] {
        for mv in [Move::Receive, Move::Accept, Move::Reject, Move::Finish(Outcome::Done)] {
            let err = s.move_job(&windows, id, mv, Some("no")).err().map(|e| e.code);
            assert_eq!(err, Some(Code::BadTransition), "{id} {mv:?}");
        }
    }
    let err = s.cancel_job(&linux, m.id).err().map(|e| e.code);
    assert_eq!(err, Some(Code::BadTransition), "delivered, too late to cancel");
    let fresh = s
        .create_job(&linux, delivery(Kind::Message, "windows", "oops"))
        .expect("message");
    s.cancel_job(&linux, fresh.id).expect("cancel while sent");

    s.db()
        .execute(
            "UPDATE jobs SET updated_at = updated_at - ?1",
            [limits::CLOSED_JOB_TTL_SECS + 1],
        )
        .expect("age jobs");
    let purged = s.purge(clock::now()).expect("purge");
    assert_eq!(
        purged.jobs.len(),
        3,
        "delivered jobs without a reply expected are closed"
    );
}

#[test]
fn replies_to_delivery_kinds() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let ask = NewJob {
        expects_reply: true,
        ..delivery(Kind::Message, "windows", "which branch?")
    };
    let ask = s.create_job(&linux, ask).expect("message");
    let plain = s
        .create_job(&linux, delivery(Kind::Message, "windows", "fyi"))
        .expect("message");
    let notice = s
        .create_job(&linux, delivery(Kind::Notice, "windows", "deploying"))
        .expect("notice");
    s.inbox(&windows, Seq::new(0), None, 50).expect("deliver");

    for kind in [Kind::Comment, Kind::Result] {
        let reply = NewJob {
            reply_to: Some(ask.id),
            ..delivery(kind, "linux", "x")
        };
        let err = s.create_job(&windows, reply).err().map(|e| e.code);
        assert_eq!(err, Some(Code::BadTransition), "{kind:?} to a message");
    }
    let reply = NewJob {
        reply_to: Some(notice.id),
        ..delivery(Kind::Message, "linux", "ok")
    };
    let err = s.create_job(&windows, reply).err().map(|e| e.code);
    assert_eq!(err, Some(Code::BadTransition), "a notice takes no reply");

    let follow_up = NewJob {
        reply_to: Some(ask.id),
        ..delivery(Kind::Message, "windows", "also: main")
    };
    s.create_job(&linux, follow_up)
        .expect("the sender may add to its own message");
    assert_eq!(state_in_outbox(&s, &linux, ask.id), Some(State::Received));

    let before = s.outbox(&linux, Seq::new(0), 50).expect("outbox").next;
    let answer = NewJob {
        reply_to: Some(ask.id),
        ..delivery(Kind::Message, "linux", "main")
    };
    s.create_job(&windows, answer).expect("answer");
    let woke = s.outbox(&linux, Seq::new(before), 50).expect("outbox");
    assert_eq!(
        woke.jobs.first().map(|j| (j.id, j.state)),
        Some((ask.id, State::Answered))
    );

    let answer = NewJob {
        reply_to: Some(plain.id),
        ..delivery(Kind::Message, "linux", "thanks")
    };
    s.create_job(&windows, answer).expect("answer");
    assert_eq!(
        state_in_outbox(&s, &linux, plain.id),
        Some(State::Received),
        "no reply was expected, so it stays received"
    );
}

#[test]
fn attachments_by_kind() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let name: AttachmentName = "a.txt".parse().expect("name");
    let sha = Sha256Hex::of_digest(&Sha256::digest(b"hi"));
    let upload = |id| {
        s.put_attachment(&linux, id, &name, &mut &b"hi"[..], &sha, None)
            .err()
            .map(|e| e.code)
    };
    let notice = s
        .create_job(&linux, delivery(Kind::Notice, "windows", "n"))
        .expect("notice");
    assert_eq!(upload(notice.id), Some(Code::AttachmentsLocked));
    let message = s
        .create_job(&linux, delivery(Kind::Message, "windows", "m"))
        .expect("message");
    let report = s
        .create_job(&linux, delivery(Kind::Report, "windows", "r"))
        .expect("report");
    assert_eq!((upload(message.id), upload(report.id)), (None, None));

    let inbox = s.inbox(&windows, Seq::new(0), None, 50).expect("inbox");
    let files = inbox.jobs.iter().map(|j| j.attachments.len()).collect::<Vec<_>>();
    assert_eq!(files, [0, 1, 1], "the inbox lists attachment summaries");
    assert_eq!(
        upload(message.id),
        Some(Code::AttachmentsLocked),
        "fixed once delivered"
    );
}

#[test]
fn inline_bodies_up_to_four_kib() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    for body in [
        "é".repeat(limits::INLINE_BYTES / 2),
        format!("{}x", "é".repeat(limits::INLINE_BYTES / 2)),
    ] {
        s.create_job(&linux, delivery(Kind::Message, "windows", &body))
            .expect("message");
    }
    s.create_job(
        &linux,
        delivery(Kind::Message, "windows", "x\u{1F600}".repeat(1500).as_str()),
    )
    .expect("message");
    let json = s.inbox(&windows, Seq::new(0), None, 50).expect("inbox").to_json();
    assert_eq!(
        json["jobs"][0]["body"].as_str().map(str::len),
        Some(limits::INLINE_BYTES)
    );
    assert!(json["jobs"][1].get("body").is_none(), "4 KiB + 1 comes as a preview");
    assert_eq!(json["jobs"][1]["body_truncated"], true);
    assert!(json["jobs"][2].get("body").is_none());
    let preview = json["jobs"][2]["body_preview"].as_str().unwrap_or_default();
    assert_eq!(preview.chars().count(), 200, "the preview counts chars, not bytes");
}

#[test]
fn old_databases_gain_the_reply_columns() {
    let dir = TempDir::new();
    fs::create_dir_all(&dir.0).expect("dir");
    let conn = Connection::open(dir.0.join("racking.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, from_agent TEXT NOT NULL, \
         to_agent TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, \
         tags TEXT NOT NULL, origin TEXT, reply_to INTEGER, outcome TEXT, reason TEXT, state TEXT NOT NULL, \
         created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, seq INTEGER NOT NULL, \
         updated_seq INTEGER NOT NULL) STRICT;
         INSERT INTO jobs VALUES (1, 'linux', 'windows', 'task', 't', 'b', '[]', NULL, NULL, NULL, NULL, \
         'sent', 0, 0, 1, 1);",
    )
    .expect("old schema");
    drop(conn);
    let s = Store::open(&dir.0).expect("open");
    let job = s.get_job(&agent("linux"), JobId::new(1)).expect("job");
    assert_eq!((job.priority, job.expects_reply), (Priority::Normal, true));
    assert_eq!(job.model, None);
    drop(s);
    Store::open(&dir.0).expect("opening twice is fine");
}

#[test]
fn old_databases_gain_the_model_and_capabilities_columns() {
    let dir = TempDir::new();
    fs::create_dir_all(&dir.0).expect("dir");
    let conn = Connection::open(dir.0.join("racking.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, from_agent TEXT NOT NULL, \
         to_agent TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, \
         tags TEXT NOT NULL, origin TEXT, reply_to INTEGER, outcome TEXT, reason TEXT, state TEXT NOT NULL, \
         created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, seq INTEGER NOT NULL, \
         updated_seq INTEGER NOT NULL, priority TEXT NOT NULL DEFAULT 'normal', \
         expects_reply INTEGER NOT NULL DEFAULT 0) STRICT;
         INSERT INTO jobs VALUES (1, 'linux', 'windows', 'task', 't', 'b', '[]', NULL, NULL, NULL, NULL, \
         'sent', 0, 0, 1, 1, 'high', 1);
         CREATE TABLE agents (name TEXT PRIMARY KEY, last_seen INTEGER, about TEXT, rack_version TEXT, \
         os TEXT) STRICT;
         INSERT INTO agents VALUES ('windows', 100, 'desk PC', '0.1.0', 'windows');",
    )
    .expect("schema before the model hint");
    drop(conn);
    let s = Store::open(&dir.0).expect("open");
    let (linux, windows) = (agent("linux"), agent("windows"));
    let old = s.get_job(&linux, JobId::new(1)).expect("old job");
    assert_eq!((old.priority, old.model.as_deref()), (Priority::High, None));
    assert_eq!(old.to_json(View::Full)["model"], Value::Null);
    let rows = s.load_agents().expect("agents");
    let row = rows.iter().find(|r| r.name == "windows").expect("row");
    assert_eq!(
        (row.info.about.as_deref(), row.info.capabilities.len()),
        (Some("desk PC"), 0)
    );
    let new = NewJob {
        model: Some("opus".to_owned()),
        ..task("windows")
    };
    let job = s.create_job(&linux, new).expect("job with a model");
    assert_eq!(job.to_json(View::Full)["model"], "opus");
    assert_eq!(
        old.to_json(View::Full)["from_role"],
        Value::Null,
        "old jobs have no role"
    );
    assert_eq!(job.to_json(View::Summary)["from_role"], "worker");
    assert_eq!((old.hops, old.parent), (0, None), "old jobs are roots");
    assert_eq!(s.paused(), Ok(false), "the settings table is new and empty");
    assert_eq!(s.managed_agents().map(|m| m.len()), Ok(0));
    let reply = NewJob {
        reply_to: Some(old.id),
        ..task("linux")
    };
    assert_eq!(s.create_job(&windows, reply).map(|j| j.hops).ok(), Some(1));

    let inbox = s.inbox(&windows, Seq::new(0), None, 10).expect("inbox").to_json();
    assert_eq!(inbox["jobs"][1]["model"], "opus", "summaries carry it too");
    drop(s);
    Store::open(&dir.0).expect("opening twice is fine");
}

#[test]
fn old_databases_gain_the_profile_column() {
    let dir = TempDir::new();
    fs::create_dir_all(&dir.0).expect("dir");
    let conn = Connection::open(dir.0.join("racking.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, from_agent TEXT NOT NULL, \
         to_agent TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, \
         tags TEXT NOT NULL, origin TEXT, reply_to INTEGER, outcome TEXT, reason TEXT, state TEXT NOT NULL, \
         created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, seq INTEGER NOT NULL, \
         updated_seq INTEGER NOT NULL, priority TEXT NOT NULL DEFAULT 'normal', \
         expects_reply INTEGER NOT NULL DEFAULT 0, model TEXT, from_role TEXT, \
         hops INTEGER NOT NULL DEFAULT 0, parent INTEGER) STRICT;
         INSERT INTO jobs VALUES (1, 'linux', 'windows', 'task', 't', 'Crewwire-Profile: workdir', '[]', NULL, \
         NULL, NULL, NULL, 'sent', 0, 0, 1, 1, 'normal', 1, NULL, 'main', 0, NULL);",
    )
    .expect("schema before the profile field");
    drop(conn);
    let s = Store::open(&dir.0).expect("open");
    let (linux, windows) = (agent("linux"), agent("windows"));
    let old = s.get_job(&windows, JobId::new(1)).expect("old job");
    assert_eq!(old.profile, None);
    assert_eq!(old.to_json(View::Full)["profile"], Value::Null, "null, never missing");
    let new = NewJob {
        profile: Some("app-test".to_owned()),
        from_role: Role::Main,
        ..task("windows")
    };
    let job = s.create_job(&linux, new).expect("job with a profile");
    assert_eq!(job.to_json(View::Full)["profile"], "app-test");
    let inbox = s.inbox(&windows, Seq::new(0), None, 10).expect("inbox").to_json();
    assert_eq!(inbox["jobs"][1]["profile"], "app-test", "summaries carry it");
    assert_eq!(inbox["jobs"][0]["profile"], Value::Null);
    drop(s);
    Store::open(&dir.0).expect("opening twice is fine");
}

#[test]
fn old_databases_gain_the_limits_column() {
    let dir = TempDir::new();
    fs::create_dir_all(&dir.0).expect("dir");
    let conn = Connection::open(dir.0.join("racking.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, from_agent TEXT NOT NULL, \
         to_agent TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, \
         tags TEXT NOT NULL, origin TEXT, reply_to INTEGER, outcome TEXT, reason TEXT, state TEXT NOT NULL, \
         created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, seq INTEGER NOT NULL, \
         updated_seq INTEGER NOT NULL, priority TEXT NOT NULL DEFAULT 'normal', \
         expects_reply INTEGER NOT NULL DEFAULT 0, model TEXT, from_role TEXT, \
         hops INTEGER NOT NULL DEFAULT 0, parent INTEGER, profile TEXT, group_id INTEGER) STRICT;
         INSERT INTO jobs VALUES (1, 'linux', 'windows', 'task', 't', 'limits: net=none', '[]', NULL, \
         NULL, NULL, NULL, 'sent', 0, 0, 1, 1, 'normal', 1, NULL, 'main', 0, NULL, NULL, NULL);",
    )
    .expect("schema before the limits field");
    drop(conn);
    let s = Store::open(&dir.0).expect("open");
    let (linux, windows) = (agent("linux"), agent("windows"));
    let old = s.get_job(&windows, JobId::new(1)).expect("old job");
    assert_eq!(old.limits, None, "a body line is no field");
    assert_eq!(old.to_json(View::Full)["limits"], Value::Null, "null, never missing");
    let new = NewJob {
        limits: Some(vec!["net=none".to_owned(), "fs-write=/srv/p".to_owned()]),
        from_role: Role::Main,
        ..task("windows")
    };
    let job = s.create_job(&linux, new).expect("job with limits");
    assert_eq!(
        job.to_json(View::Full)["limits"],
        serde_json::json!(["net=none", "fs-write=/srv/p"])
    );
    let again = s.get_job(&windows, job.id).expect("read back");
    assert_eq!(
        again.limits.as_deref(),
        Some(&["net=none".to_owned(), "fs-write=/srv/p".to_owned()][..])
    );
    let inbox = s.inbox(&windows, Seq::new(0), None, 10).expect("inbox").to_json();
    assert_eq!(inbox["jobs"][1]["limits"][0], "net=none", "summaries carry it");
    assert_eq!(inbox["jobs"][0]["limits"], Value::Null);
    drop(s);
    Store::open(&dir.0).expect("opening twice is fine");
}

#[test]
fn a_group_is_one_job_per_recipient() {
    let (_dir, s) = store();
    let (linux, windows, mac) = (agent("linux"), agent("windows"), agent("mac"));
    s.create_job(&linux, delivery(Kind::Message, "windows", "before"))
        .expect("single");
    let jobs = s
        .create_group(
            &linux,
            &[windows.clone(), mac.clone()],
            &delivery(Kind::Notice, "unused", "deploying"),
        )
        .expect("group");
    assert_eq!(jobs.len(), 2);
    assert_ne!(jobs[0].id, jobs[1].id, "own ids");
    assert_eq!((jobs[0].to.as_str(), jobs[1].to.as_str()), ("windows", "mac"));
    assert_eq!((jobs[0].seq, jobs[1].seq), (2, 1), "each recipient's own inbox seq");
    assert!(jobs[0].group.is_some() && jobs[0].group == jobs[1].group);
    let again = s
        .create_group(
            &linux,
            std::slice::from_ref(&windows),
            &delivery(Kind::Notice, "x", "done"),
        )
        .expect("group");
    assert_ne!(again[0].group, jobs[0].group, "a new group per broadcast");

    let out = s.outbox(&linux, Seq::new(0), 50).expect("outbox").to_json();
    let groups: Vec<&Value> = out["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .map(|j| &j["group"])
        .collect();
    let g = format!("g{}", jobs[0].group.unwrap_or_default());
    assert_eq!(
        groups,
        [
            &Value::Null,
            &json!(g),
            &json!(g),
            &json!(format!("g{}", again[0].group.unwrap_or_default()))
        ]
    );
    let inbox = s.inbox(&mac, Seq::new(0), None, 50).expect("inbox");
    assert_eq!(inbox.jobs.len(), 1);
    assert_eq!(inbox.jobs[0].state, State::Received, "delivered as any notice");
    assert_eq!(
        state_in_outbox(&s, &linux, jobs[0].id),
        Some(State::Sent),
        "windows has not read its copy"
    );
}

#[test]
fn old_databases_gain_the_group_column_and_index() {
    let dir = TempDir::new();
    fs::create_dir_all(&dir.0).expect("dir");
    let conn = Connection::open(dir.0.join("racking.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, from_agent TEXT NOT NULL, \
         to_agent TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, \
         tags TEXT NOT NULL, origin TEXT, reply_to INTEGER, outcome TEXT, reason TEXT, state TEXT NOT NULL, \
         created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, seq INTEGER NOT NULL, \
         updated_seq INTEGER NOT NULL, priority TEXT NOT NULL DEFAULT 'normal', \
         expects_reply INTEGER NOT NULL DEFAULT 0, model TEXT, from_role TEXT, \
         hops INTEGER NOT NULL DEFAULT 0, parent INTEGER, profile TEXT) STRICT;
         INSERT INTO jobs VALUES (1, 'linux', 'windows', 'message', 't', 'b', '[]', NULL, NULL, NULL, NULL, \
         'sent', 0, 0, 1, 1, 'normal', 0, NULL, 'worker', 0, NULL, NULL);",
    )
    .expect("schema before broadcasts");
    drop(conn);
    let s = Store::open(&dir.0).expect("open");
    let old = s.get_job(&agent("linux"), JobId::new(1)).expect("old job");
    assert_eq!(old.to_json(View::Summary)["group"], Value::Null);
    let indexed: i64 = s
        .db()
        .query_row(
            "SELECT count(*) FROM pragma_index_list('jobs') WHERE name = 'jobs_group'",
            [],
            |row| row.get(0),
        )
        .expect("index list");
    assert_eq!(indexed, 1);
    let made = s
        .create_group(&agent("linux"), &[agent("windows")], &delivery(Kind::Report, "x", "r"))
        .expect("group");
    assert!(made[0].to_json(View::Summary)["group"].is_string());
    drop(s);
    Store::open(&dir.0).expect("opening twice is fine");
}

#[test]
fn chain_depth_comes_from_the_stored_parent() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let root = s.create_job(&linux, task("windows")).expect("root");
    assert_eq!(root.hops, 0);
    // Each side answers the other's task with a new task: one hop deeper each time.
    let mut last = root;
    for (n, (me, to)) in [(&windows, "linux"), (&linux, "windows"), (&windows, "linux")]
        .into_iter()
        .enumerate()
    {
        let next = NewJob {
            reply_to: Some(last.id),
            hops: 0,
            ..task(to)
        };
        last = s.create_job(me, next).expect("deeper task");
        assert_eq!(usize::from(last.hops), n + 1, "the client's 0 is ignored");
    }
    let too_deep = NewJob {
        reply_to: Some(last.id),
        ..task("windows")
    };
    let err = s.create_job(&linux, too_deep).err().map(|e| e.code);
    assert_eq!(err, Some(Code::TooDeep));
    let comment = NewJob {
        reply_to: Some(last.id),
        ..delivery(Kind::Comment, "windows", "stopping here")
    };
    let comment = s.create_job(&linux, comment).expect("a comment keeps the depth");
    assert_eq!(comment.hops, 3);

    let fresh = s.create_job(&windows, task("linux")).expect("root");
    let follow = NewJob {
        parent: Some(fresh.id),
        ..task("linux")
    };
    let follow = s.create_job(&windows, follow).expect("parent");
    assert_eq!((follow.hops, follow.parent), (1, Some(fresh.id)));
    assert_eq!(follow.to_json(View::Summary)["parent"], fresh.id.to_string());
    let outsider = NewJob {
        parent: Some(fresh.id),
        ..task("windows")
    };
    let err = s.create_job(&agent("mac"), outsider).err().map(|e| e.code);
    assert_eq!(err, Some(Code::NotYours), "a parent must be the sender's own job");
}

#[test]
fn open_tasks_per_pair_are_capped() {
    let dir = TempDir::new();
    let s = Store::open(&dir.0).expect("open").with_open_task_limit(2);
    let (linux, windows) = (agent("linux"), agent("windows"));
    let first = s.create_job(&linux, task("windows")).expect("1");
    s.create_job(&linux, task("windows")).expect("2");
    let err = s.create_job(&linux, task("windows")).err();
    assert_eq!(
        err.as_ref().map(|e| (e.code, e.retry_after)),
        Some((Code::RateLimited, Some(60)))
    );
    s.create_job(&linux, delivery(Kind::Message, "windows", "hi"))
        .expect("messages are not tasks");
    s.create_job(&windows, task("linux"))
        .expect("the other direction is another pair");
    s.move_job(&windows, first.id, Move::Reject, Some("no"))
        .expect("reject");
    s.create_job(&linux, task("windows"))
        .expect("a closed task frees a slot");
}

pub(super) fn store() -> (TempDir, Store) {
    let dir = TempDir::new();
    let store = Store::open(&dir.0).expect("open store");
    (dir, store)
}

#[test]
fn graph_moves() {
    assert_eq!(step(State::Sent, Move::Receive), Step::To(State::Received));
    assert_eq!(step(State::Received, Move::Receive), Step::Repeat);
    assert_eq!(step(State::Sent, Move::Accept), Step::Refused);
    assert_eq!(step(State::Received, Move::Accept), Step::To(State::Accepted));
    assert_eq!(step(State::Accepted, Move::Accept), Step::Repeat);
    assert_eq!(step(State::Sent, Move::Reject), Step::To(State::Rejected));
    assert_eq!(step(State::Received, Move::Reject), Step::To(State::Rejected));
    assert_eq!(step(State::Accepted, Move::Reject), Step::Refused);
    assert_eq!(
        step(State::Accepted, Move::Finish(Outcome::Done)),
        Step::To(State::Done)
    );
    assert_eq!(
        step(State::Accepted, Move::Finish(Outcome::Failed)),
        Step::To(State::Failed)
    );
    assert_eq!(step(State::Done, Move::Finish(Outcome::Done)), Step::Repeat);
    assert_eq!(step(State::Done, Move::Finish(Outcome::Failed)), Step::Refused);
    assert_eq!(step(State::Done, Move::Accept), Step::Refused);
    assert_eq!(step(State::Rejected, Move::Accept), Step::Refused);
}

#[test]
fn job_lifecycle_and_parties() {
    let (_dir, s) = store();
    let (linux, windows, other) = (agent("linux"), agent("windows"), agent("mac"));
    let j = s.create_job(&linux, task("windows")).expect("create");
    assert_eq!((j.id.get(), j.seq, j.state), (1, 1, State::Sent));

    let err = s.move_job(&linux, j.id, Move::Accept, None).err().map(|e| e.code);
    assert_eq!(err, Some(Code::NotYours), "sender cannot accept");
    let err = s.get_job(&other, j.id).err().map(|e| e.code);
    assert_eq!(err, Some(Code::NotYours), "third agent cannot read");
    let err = s.move_job(&windows, j.id, Move::Accept, None).err().map(|e| e.code);
    assert_eq!(err, Some(Code::BadTransition), "accept needs receive first");

    assert_eq!(
        s.get_job(&linux, j.id).map(|j| j.state).ok(),
        Some(State::Sent),
        "sender read keeps sent"
    );
    assert_eq!(s.get_job(&windows, j.id).map(|j| j.state).ok(), Some(State::Received));
    assert_eq!(
        s.move_job(&windows, j.id, Move::Receive, None).map(|j| j.state).ok(),
        Some(State::Received)
    );
    assert_eq!(
        s.move_job(&windows, j.id, Move::Accept, None).map(|j| j.state).ok(),
        Some(State::Accepted)
    );
    let err = s.cancel_job(&linux, j.id).err().map(|e| e.code);
    assert_eq!(err, Some(Code::BadTransition), "cannot cancel once received");

    let mut result = task("linux");
    result.kind = Kind::Result;
    result.reply_to = Some(j.id);
    result.outcome = Some(Outcome::Failed);
    let r = s.create_job(&windows, result).expect("result");
    assert_eq!((r.seq, r.outcome.as_deref()), (1, Some("failed")), "seq is per inbox");
    assert_eq!(s.get_job(&linux, j.id).map(|j| j.state).ok(), Some(State::Failed));

    let out = s.outbox(&linux, Seq::new(0), 10).expect("outbox");
    assert_eq!(out.jobs.first().map(|j| j.state), Some(State::Failed));
    assert_eq!(out.next, out.jobs.first().map_or(0, |j| j.updated_seq));
    let again = s.outbox(&linux, Seq::new(out.next), 10).expect("outbox");
    assert!(again.jobs.is_empty());
    assert_eq!(again.next, out.next);
}

#[test]
fn reply_rules() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let j = s.create_job(&linux, task("windows")).expect("create");
    let mut result = task("linux");
    result.kind = Kind::Result;
    result.reply_to = Some(j.id);
    let err = s.create_job(&linux, result).err().map(|e| e.code);
    assert_eq!(err, Some(Code::BadRequest), "a reply goes to the other party");
    let mut result = task("windows");
    result.kind = Kind::Result;
    result.reply_to = Some(j.id);
    let err = s.create_job(&linux, result).err().map(|e| e.code);
    assert_eq!(err, Some(Code::NotYours), "the sender cannot report a result");
    let mut result = task("linux");
    result.kind = Kind::Result;
    result.reply_to = Some(j.id);
    let err = s.create_job(&windows, result).err().map(|e| e.code);
    assert_eq!(err, Some(Code::BadTransition), "result needs an accepted job");
    assert_eq!(
        s.inbox(&linux, Seq::new(0), None, 10).map(|l| l.jobs.len()).ok(),
        Some(0),
        "nothing stored"
    );
}

#[test]
fn cancel_deletes() {
    let (_dir, s) = store();
    let linux = agent("linux");
    let j = s.create_job(&linux, task("windows")).expect("create");
    let name: AttachmentName = "a.txt".parse().expect("name");
    let sha = Sha256Hex::of_digest(&Sha256::digest(b"hi"));
    s.put_attachment(&linux, j.id, &name, &mut &b"hi"[..], &sha, None)
        .expect("upload");
    assert!(s.job_dir(j.id).join("a.txt").exists());
    s.cancel_job(&linux, j.id).expect("cancel");
    assert!(!s.job_dir(j.id).exists());
    assert_eq!(s.get_job(&linux, j.id).err().map(|e| e.code), Some(Code::NotFound));
    let j2 = s.create_job(&linux, task("windows")).expect("create");
    assert_eq!(j2.id.get(), 2, "ids are never reused");
}

#[test]
fn checksum_and_limits() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let j = s.create_job(&linux, task("windows")).expect("create");
    let name: AttachmentName = "probe.bat".parse().expect("name");
    let good = Sha256Hex::of_digest(&Sha256::digest(b"echo hi"));
    let bad = Sha256Hex::of_digest(&Sha256::digest(b"other"));

    let err = s
        .put_attachment(&linux, j.id, &name, &mut &b"echo hi"[..], &bad, None)
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(Code::ChecksumMismatch));
    assert!(
        !s.job_dir(j.id).join("probe.bat").exists(),
        "a bad upload leaves nothing"
    );
    assert_eq!(
        fs::read_dir(&s.tmp).map(Iterator::count).ok(),
        Some(0),
        "temp file removed"
    );

    let att = s
        .put_attachment(&linux, j.id, &name, &mut &b"echo hi"[..], &good, None)
        .expect("upload");
    assert_eq!((att.size, att.sha256.as_str()), (7, good.as_str()));
    let err = s
        .put_attachment(&windows, j.id, &name, &mut &b"echo hi"[..], &good, None)
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(Code::NotYours), "recipient cannot upload");

    let mut dl = s.get_attachment(&windows, j.id, &name).expect("download");
    let mut bytes = Vec::new();
    dl.file.read_to_end(&mut bytes).expect("read");
    assert_eq!((bytes.as_slice(), dl.sha256.as_str()), (&b"echo hi"[..], good.as_str()));

    s.get_job(&windows, j.id).expect("receive");
    let err = s
        .put_attachment(&linux, j.id, &name, &mut &b"echo hi"[..], &good, None)
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(Code::AttachmentsLocked));
}

#[test]
fn upload_size_limit() {
    let (_dir, s) = store();
    let linux = agent("linux");
    let j = s.create_job(&linux, task("windows")).expect("create");
    let name: AttachmentName = "big.bin".parse().expect("name");
    let sha = Sha256Hex::of_digest(&Sha256::digest(b""));
    let mut big = io::repeat(0).take(limits::FILE_BYTES + 1);
    let err = s
        .put_attachment(&linux, j.id, &name, &mut big, &sha, None)
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(Code::TooLarge));
}

#[test]
fn idempotency_keys() {
    let (_dir, s) = store();
    let linux = agent("linux");
    let windows = agent("windows");
    assert_eq!(
        s.claim_key(&linux, "k1", "POST", "/jobs", "h1").ok(),
        Some(Claim::Fresh)
    );
    assert_eq!(
        s.claim_key(&linux, "k1", "POST", "/jobs", "h1").ok(),
        Some(Claim::InFlight)
    );
    s.finish_key(&linux, "k1", 201, "{\"id\":\"j1\"}").expect("finish");
    assert_eq!(
        s.claim_key(&linux, "k1", "POST", "/jobs", "h1").ok(),
        Some(Claim::Replay {
            status: 201,
            body: "{\"id\":\"j1\"}".to_owned()
        })
    );
    assert_eq!(
        s.claim_key(&linux, "k1", "POST", "/jobs", "h2").ok(),
        Some(Claim::Conflict)
    );
    assert_eq!(
        s.claim_key(&linux, "k1", "PUT", "/jobs", "h1").ok(),
        Some(Claim::Conflict)
    );
    assert_eq!(
        s.claim_key(&windows, "k1", "POST", "/jobs", "h2").ok(),
        Some(Claim::Fresh),
        "keys are per agent"
    );
    s.release_key(&windows, "k1").expect("release");
    assert_eq!(
        s.claim_key(&windows, "k1", "POST", "/jobs", "h3").ok(),
        Some(Claim::Fresh)
    );

    s.db()
        .execute(
            "UPDATE idempotency SET created_at = created_at - ?1",
            [limits::IDEMPOTENCY_TTL_SECS + 1],
        )
        .expect("age keys");
    assert_eq!(
        s.claim_key(&linux, "k1", "POST", "/jobs", "h2").ok(),
        Some(Claim::Fresh),
        "expired after 24 h"
    );
}

#[test]
fn wait_wakes_on_change() {
    let (_dir, s) = store();
    let s = std::sync::Arc::new(s);
    let (linux, windows) = (agent("linux"), agent("windows"));
    let started = Instant::now();
    let waiter = {
        let s = std::sync::Arc::clone(&s);
        std::thread::spawn(move || {
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            s.wait(deadline, |st| st.inbox(&windows, Seq::new(0), None, 10))
                .map(|l| l.jobs.len())
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(100));
    s.create_job(&linux, task("windows")).expect("create");
    let got = waiter.join().expect("join").expect("wait");
    assert_eq!(got, 1);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "woken, not timed out"
    );
}

#[test]
fn closing_ends_every_wait_and_the_checkpoint_empties_the_wal() {
    let (dir, s) = store();
    let s = std::sync::Arc::new(s);
    let (linux, windows) = (agent("linux"), agent("windows"));
    s.create_job(&linux, task("linux")).expect("create");
    let started = Instant::now();
    let waiter = {
        let s = std::sync::Arc::clone(&s);
        std::thread::spawn(move || {
            let deadline = Instant::now() + std::time::Duration::from_secs(30);
            s.wait(deadline, |st| st.inbox(&windows, Seq::new(0), None, 10))
                .map(|l| l.jobs.len())
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(100));
    s.close_waits();
    assert_eq!(waiter.join().expect("join").expect("wait"), 0);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "woken by closing"
    );
    let later = Instant::now() + std::time::Duration::from_secs(30);
    assert!(
        s.wait(later, |st| st.inbox(&agent("windows"), Seq::new(0), None, 10))
            .is_ok()
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "a new wait returns at once too"
    );
    let (busy, _moved) = s.checkpoint().expect("checkpoint");
    assert!(!busy);
    let wal = dir.0.join("racking.db-wal");
    assert_eq!(std::fs::metadata(wal).map(|m| m.len()).unwrap_or(0), 0);
}

#[test]
fn presence_rows_round_trip() {
    let (_dir, s) = store();
    let windows = agent("windows");
    let seen = |at, os: Option<&str>| presence::Flush {
        at,
        rack_version: Some("0.1.0".to_owned()),
        os: os.map(str::to_owned),
    };
    s.save_seen(&windows, &seen(100, Some("windows"))).expect("seen");
    s.save_seen(&windows, &seen(50, None)).expect("older write");
    let info = presence::Info {
        about: Some("desk PC".to_owned()),
        rack_version: Some("0.1.0".to_owned()),
        os: None,
        capabilities: vec!["kb".to_owned(), "nvidia".to_owned()],
    };
    s.save_agent_info(&windows, &info).expect("info");
    let rows = s.load_agents().expect("load");
    let row = rows.iter().find(|r| r.name == "windows").expect("row");
    assert_eq!(row.last_seen, Some(100), "last_seen never goes back");
    assert_eq!(
        (
            row.info.about.as_deref(),
            row.info.rack_version.as_deref(),
            row.info.os.as_deref()
        ),
        (Some("desk PC"), Some("0.1.0"), None)
    );
    assert_eq!(row.info.capabilities, ["kb", "nvidia"]);
    let cleared = presence::Info {
        capabilities: Vec::new(),
        ..info
    };
    s.save_agent_info(&windows, &cleared).expect("clear");
    let rows = s.load_agents().expect("load");
    let row = rows.iter().find(|r| r.name == "windows").expect("row");
    assert!(row.info.capabilities.is_empty());
}

/// Receives and accepts `id` as `me`, so `me` is working on it.
fn accept(s: &Store, me: &AgentName, id: JobId) {
    s.get_job(me, id).expect("read");
    s.move_job(me, id, Move::Accept, None).expect("accept");
}

#[test]
fn workers_cannot_restart_the_hop_count_while_working_on_a_task() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    // Two workers' children hand each other fresh tasks, each declaring hops 0 and no parent.
    let mut last = s.create_job(&linux, task("windows")).expect("root");
    assert_eq!(last.hops, 0);
    let mut turn = [(&windows, "linux"), (&linux, "windows")].into_iter().cycle();
    let mut sent = 1;
    let err = loop {
        let (me, to) = turn.next().expect("cycle");
        accept(&s, me, last.id);
        match s.create_job(me, task(to)) {
            Ok(job) => {
                sent += 1;
                assert_eq!(
                    usize::from(job.hops),
                    sent - 1,
                    "one below the task its sender works on"
                );
                last = job;
            }
            Err(e) => break e,
        }
        assert!(sent <= 10, "the loop must stop");
    };
    assert_eq!((err.code, sent), (Code::TooDeep, 4), "stopped at the hop limit");

    // The worker on the deepest task can still report it.
    let deepest = last.id;
    let result = NewJob {
        reply_to: Some(deepest),
        ..delivery(Kind::Result, "windows", "done")
    };
    let result = s
        .create_job(&linux, result)
        .expect("a result answers at its task's depth");
    assert_eq!(result.hops, 3);
    let note = s
        .create_job(&agent("mac"), delivery(Kind::Notice, "linux", "free"))
        .expect("a worker with no accepted task");
    assert_eq!(note.hops, 0, "a worker working on nothing keeps the declared depth");
}

#[test]
fn the_main_agent_and_declared_deeper_jobs_keep_their_depth() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let deep = NewJob {
        hops: 2,
        ..task("windows")
    };
    let t = s.create_job(&linux, deep).expect("task");
    accept(&s, &windows, t.id);
    let main = NewJob {
        from_role: Role::Main,
        ..task("linux")
    };
    assert_eq!(
        s.create_job(&windows, main).expect("main").hops,
        0,
        "main is driven by the owner"
    );
    let declared = NewJob {
        hops: 3,
        ..delivery(Kind::Message, "linux", "deep")
    };
    assert_eq!(s.create_job(&windows, declared).expect("declared").hops, 3);
    let fresh = s
        .create_job(&windows, delivery(Kind::Message, "linux", "hi"))
        .expect("message");
    assert_eq!(fresh.hops, 3, "one below the accepted task, not the declared 0");
    let group = s
        .create_group(&windows, &[agent("linux")], &delivery(Kind::Notice, "x", "all"))
        .expect("broadcast");
    assert_eq!(group[0].hops, 3, "a broadcast too");
}

#[test]
fn workers_trading_replies_get_deeper_until_they_stop() {
    let (_dir, s) = store();
    let (linux, windows) = (agent("linux"), agent("windows"));
    let mut last = s
        .create_job(&linux, delivery(Kind::Message, "windows", "ping"))
        .expect("root");
    let mut depths = Vec::new();
    let err = loop {
        let (me, to) = if last.to == "windows" {
            (&windows, "linux")
        } else {
            (&linux, "windows")
        };
        let next = NewJob {
            reply_to: Some(last.id),
            ..delivery(Kind::Message, to, "pong")
        };
        match s.create_job(me, next) {
            Ok(job) => {
                depths.push(job.hops);
                last = job;
            }
            Err(e) => break e,
        }
        assert!(depths.len() <= 10, "the ping-pong must stop");
    };
    assert_eq!((err.code, depths), (Code::TooDeep, vec![1, 2, 3]));

    // A worker answering main, and main answering it, keep the old rule: same depth.
    let ask = NewJob {
        from_role: Role::Main,
        ..delivery(Kind::Message, "windows", "question")
    };
    let ask = s.create_job(&linux, ask).expect("main asks");
    let answer = NewJob {
        reply_to: Some(ask.id),
        ..delivery(Kind::Message, "linux", "answer")
    };
    assert_eq!(s.create_job(&windows, answer).expect("worker answers").hops, 0);
}

#[test]
fn open_jobs_per_sender_are_capped() {
    let dir = TempDir::new();
    let s = Store::open(&dir.0).expect("open").with_open_job_limit(3);
    let (linux, windows, mac) = (agent("linux"), agent("windows"), agent("mac"));
    let t = s.create_job(&linux, task("windows")).expect("1");
    let ask = NewJob {
        expects_reply: true,
        ..delivery(Kind::Message, "mac", "question")
    };
    let ask = s.create_job(&linux, ask).expect("2");
    s.create_job(&linux, delivery(Kind::Notice, "windows", "n")).expect("3");
    let err = s.create_job(&linux, delivery(Kind::Report, "mac", "r")).err();
    assert_eq!(
        err.as_ref().map(|e| (e.code, e.retry_after)),
        Some((Code::RateLimited, Some(60))),
        "every kind counts"
    );
    let hint = err.map(|e| e.hint).unwrap_or_default();
    assert!(hint.contains("At most 3 open jobs per sender"), "{hint}");
    s.create_job(&windows, delivery(Kind::Notice, "linux", "n"))
        .expect("the limit is per sender");

    // Reading a notice closes it; a message that expects a reply stays open until answered.
    s.inbox(&windows, Seq::new(0), None, 50).expect("windows reads");
    s.inbox(&mac, Seq::new(0), None, 50).expect("mac reads");
    let group = s.create_group(
        &linux,
        &[windows.clone(), mac.clone()],
        &delivery(Kind::Notice, "x", "all"),
    );
    assert_eq!(
        group.err().map(|e| e.code),
        Some(Code::RateLimited),
        "a broadcast counts every copy"
    );
    s.create_job(&linux, delivery(Kind::Notice, "windows", "one"))
        .expect("one slot free");
    let answer = NewJob {
        reply_to: Some(ask.id),
        ..delivery(Kind::Message, "linux", "answer")
    };
    s.create_job(&mac, answer).expect("answered");
    accept(&s, &windows, t.id);
    let result = NewJob {
        reply_to: Some(t.id),
        ..delivery(Kind::Result, "linux", "done")
    };
    let full = s.create_job(&linux, delivery(Kind::Notice, "mac", "x"));
    assert!(full.is_ok(), "the answer freed a slot");
    assert_eq!(
        s.create_job(&linux, delivery(Kind::Notice, "mac", "y"))
            .err()
            .map(|e| e.code),
        Some(Code::RateLimited)
    );
    for n in ["a", "b"] {
        s.create_job(&windows, delivery(Kind::Notice, "linux", n))
            .expect("windows fills its slots");
    }
    assert_eq!(
        s.create_job(&windows, delivery(Kind::Notice, "linux", "c"))
            .err()
            .map(|e| e.code),
        Some(Code::RateLimited)
    );
    s.create_job(&windows, result)
        .expect("a result is never refused by the cap");

    let dir = TempDir::new();
    let off = Store::open(&dir.0).expect("open").with_open_job_limit(0);
    for _ in 0..5 {
        off.create_job(&linux, delivery(Kind::Notice, "windows", "n"))
            .expect("0 turns it off");
    }
}
