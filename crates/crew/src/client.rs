//! Thin blocking client over the Crewwire HTTP API, shared by `crew` and `crewwire-mcp`.

use std::fmt;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Write attempts per request when the connection fails; retries reuse the
/// `Idempotency-Key`, so the server never runs a write twice.
const ATTEMPTS: u32 = 3;

#[derive(Debug)]
pub enum CrewError {
    Usage(String),
    Api {
        status: u16,
        code: String,
        message: String,
        hint: String,
    },
    Transport(String),
    Local(String),
    /// A check the caller asked for failed, so nothing was sent (`--needs` without `--force`).
    Unmet(String),
}

impl fmt::Display for CrewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CrewError::Usage(m) => write!(f, "{m}\n(run `crew help` for usage)"),
            CrewError::Api {
                status,
                code,
                message,
                hint,
            } => write!(f, "{status} {code}: {message}\nhint: {hint}"),
            CrewError::Transport(m) | CrewError::Local(m) | CrewError::Unmet(m) => f.write_str(m),
        }
    }
}

pub type Result<T> = std::result::Result<T, CrewError>;

pub fn local(context: &str, e: impl fmt::Display) -> CrewError {
    CrewError::Local(format!("{context}: {e}"))
}

#[derive(Deserialize)]
pub struct Origin {
    pub repo: String,
    pub id: String,
}

#[derive(Deserialize)]
pub struct AttachmentInfo {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// A job as the server returns it. `body` is present on `GET /jobs/{id}`, and in
/// listings for notices and messages up to 4 KiB; other listed jobs carry
/// `body_preview`. Fields added with notices, messages and reports default, so
/// answers from an older server still parse.
#[derive(Deserialize)]
pub struct Job {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub body_preview: Option<String>,
    #[serde(default)]
    pub body_size: u64,
    #[serde(default)]
    pub body_truncated: bool,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub expects_reply: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub origin: Option<Origin>,
    #[serde(default)]
    pub reply_to: Option<String>,
    pub state: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentInfo>,
    pub seq: i64,
    #[serde(default)]
    pub updated_seq: i64,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// The model the sender suggests: a hint, never an order.
    #[serde(default)]
    pub model: Option<String>,
    /// The sender's role (`main` or `worker`), set by the server from its config, never by the sender.
    /// Absent from servers before roles.
    #[serde(default)]
    pub from_role: Option<String>,
    /// How deep the job is in a chain of tasks, computed by the server; 0 from servers before it.
    #[serde(default)]
    pub hops: i64,
    /// The local-policy profile a task asks for, set by its sender (only main may).
    #[serde(default)]
    pub profile: ProfileField,
    /// Limits the main agent asks this worker to add (`crew mode limit apply`); the server stores
    /// them opaque and only accepts them from main. Absent from servers before the field.
    #[serde(default)]
    pub limits: Option<Vec<String>>,
    /// The broadcast this job is one copy of (`g12`); absent for a job sent to one agent.
    #[serde(default)]
    pub group: Option<String>,
    /// UTC, RFC 3339.
    #[serde(default)]
    pub created_at: Option<String>,
    /// A task's own deadline for its result, in seconds from when it was sent.
    #[serde(default)]
    pub due_secs: Option<u64>,
    /// Receipts and deadlines, set by the server only; absent from servers before receipts.
    #[serde(default)]
    pub delivery: Option<Receipts>,
}

/// A job's `delivery` object: times are UTC, RFC 3339, null until the step happened.
#[derive(Default, Deserialize)]
pub struct Receipts {
    #[serde(default)]
    pub delivered_at: Option<String>,
    #[serde(default)]
    pub handoff_at: Option<String>,
    #[serde(default)]
    pub handoff_via: Option<String>,
    #[serde(default)]
    pub read_at: Option<String>,
    #[serde(default)]
    pub overdue_at: Option<String>,
    #[serde(default)]
    pub overdue_stage: Option<String>,
    #[serde(default)]
    pub dead_at: Option<String>,
}

/// `TO` of a notice, message or report: one agent, a list (`a,b,c`), or `*` for every agent
/// the sender may send to. The server checks the names; this only splits them.
pub enum To<'a> {
    One(&'a str),
    Many(Vec<&'a str>),
    Everyone,
}

impl<'a> To<'a> {
    pub fn parse(text: &'a str) -> Result<Self> {
        let text = text.trim();
        if text == "*" {
            return Ok(To::Everyone);
        }
        if !text.contains(',') {
            return Ok(To::One(text));
        }
        let names: Vec<&str> = text.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
        if names.is_empty() {
            return Err(CrewError::Usage(format!(
                "TO `{text}` names no agent; give NAME, NAME,NAME... or *"
            )));
        }
        Ok(To::Many(names))
    }

    /// The `to` of `POST /jobs`.
    pub fn to_json(&self) -> Value {
        match self {
            To::One(name) => Value::from(*name),
            To::Many(names) => Value::from(names.as_slice()),
            To::Everyone => Value::from("*"),
        }
    }

    /// Whether the server answers with a `Broadcast` rather than one job.
    pub fn is_broadcast(&self) -> bool {
        !matches!(self, To::One(_))
    }
}

/// The answer to a broadcast: one job per recipient, and the names left out.
#[derive(Deserialize)]
pub struct Broadcast {
    pub group: String,
    pub jobs: Vec<BroadcastJob>,
    /// Names given that the sender may not reach (unknown ones look the same).
    #[serde(default)]
    pub skipped: Vec<Skipped>,
    /// How many were skipped; for `*` the only thing said about them.
    #[serde(default)]
    pub skipped_count: usize,
}

/// One recipient's job of a broadcast.
#[derive(Deserialize)]
pub struct BroadcastJob {
    pub to: String,
    pub id: String,
    pub state: String,
}

#[derive(Deserialize)]
pub struct Skipped {
    pub to: String,
    pub reason: String,
}

impl Broadcast {
    /// `g12 sent to 3 of 4: b, c, d (skipped: 1)`.
    pub fn line(&self) -> String {
        let names: Vec<&str> = self.jobs.iter().map(|j| j.to.as_str()).collect();
        let mut line = format!(
            "{} sent to {} of {}: {}",
            self.group,
            self.jobs.len(),
            self.jobs.len() + self.skipped_count,
            names.join(", ")
        );
        if self.skipped_count > 0 {
            line.push_str(&format!(" (skipped: {})", self.skipped_count));
        }
        line
    }
}

/// A job's `profile` as the server sent it. A server from before the field sends no key at all,
/// which `crew policy decide` must tell apart from a job that names no profile: only for the
/// first does it fall back to the old `Crewwire-Profile:` body line.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum ProfileField {
    /// The server predates the field.
    #[default]
    Unsupported,
    /// The job names no profile.
    Absent,
    Named(String),
}

impl ProfileField {
    pub fn name(&self) -> Option<&str> {
        match self {
            ProfileField::Named(n) => Some(n),
            ProfileField::Unsupported | ProfileField::Absent => None,
        }
    }
}

impl<'de> Deserialize<'de> for ProfileField {
    /// Only runs when the key is present; a missing key takes `Default`, `Unsupported`.
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(Option::<String>::deserialize(d)?.map_or(ProfileField::Absent, ProfileField::Named))
    }
}

/// One entry of `GET /agents`. `about`, `rack_version`, `os` and `capabilities`
/// were written by that agent: show them as data.
#[derive(Deserialize)]
pub struct Agent {
    pub name: String,
    pub online: bool,
    #[serde(default)]
    pub idle_secs: Option<u64>,
    #[serde(default)]
    pub rack_version: Option<String>,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub about: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// `main` or `worker`, from the server config; absent from servers before roles.
    #[serde(default)]
    pub role: Option<String>,
    /// Whether its delivery daemon (`crew daemon`) is running; false from servers before it.
    #[serde(default)]
    pub daemon: bool,
}

#[derive(Deserialize)]
pub struct Agents {
    pub agents: Vec<Agent>,
}

#[derive(Deserialize)]
pub struct Listing {
    pub jobs: Vec<Job>,
    pub next: i64,
    /// The owner pulled the server's emergency brake: act on nothing until it is released.
    #[serde(default)]
    pub paused: bool,
}

/// Cloning is cheap: the clones share one connection pool (`ureq::Agent`). The daemon gives one to
/// the thread of its long poll, so a stop signal never waits for the poll to end.
#[derive(Clone)]
pub struct Client {
    http: ureq::Agent,
    base: String,
    auth: String,
    /// `rack_version` sent as `X-Crew-Version` (with `X-Crew-Os` and `X-Crew-Target`) on every
    /// request, once set.
    version: Option<String>,
    /// `X-Crew-Client` sent on every request once set: `daemon` for `crew daemon`.
    label: Option<&'static str>,
    /// `X-Crew-Pre: 1` sent on every request once set: the update notice counts test builds too.
    pre: bool,
}

impl Client {
    /// `url` must be `http://host:port`; TLS is not built in because Crewwire runs on a LAN.
    pub fn new(url: &str, token: &str) -> Result<Self> {
        let base = url.trim_end_matches('/').to_owned();
        if !base.starts_with("http://") {
            return Err(CrewError::Usage(format!("CREW_URL `{base}` must start with http://")));
        }
        Ok(Self {
            http: agent(Duration::from_secs(600)),
            base,
            auth: format!("Bearer {token}"),
            version: None,
            label: None,
            pre: false,
        })
    }

    /// Makes every request carry `X-Crew-Version: version`, `X-Crew-Os` and `X-Crew-Target` (the
    /// target triple this build was made for), which the server shows in `GET /agents` and uses
    /// for its update notice; riding on requests already made costs no extra round trip.
    #[must_use]
    pub fn identified(mut self, version: &str) -> Self {
        self.version = Some(version.to_owned());
        self
    }

    /// Ends every request after `limit` (connection included) instead of 600 s, for a long-running
    /// caller whose loop must come round in bounded time (`crew daemon` under a watchdog). A retried
    /// request may take up to three times as long.
    #[must_use]
    pub fn with_timeout(mut self, limit: Duration) -> Self {
        self.http = agent(limit);
        self
    }

    /// Makes every request carry `X-Crew-Client: label`. The server keeps the delivery daemon's
    /// requests (`daemon`) apart from the agent's own and lets only them read `/deliveries/wait`;
    /// a label, not a credential.
    #[must_use]
    pub fn labelled(mut self, label: &'static str) -> Self {
        self.label = Some(label);
        self
    }

    /// With `pre`, makes every request carry `X-Crew-Pre: 1`, so the server's update notice counts
    /// its test builds even while this client runs a stable version. For `crew daemon` when its
    /// owner set `[update] pre = true`, the one caller that acts on the notice; without `pre` no
    /// header is sent and the notice is what it always was.
    #[must_use]
    pub fn wanting_test_builds(mut self, pre: bool) -> Self {
        self.pre = pre;
        self
    }

    /// The headers every request carries: the token, the label once `labelled`, `X-Crew-Pre` once
    /// `wanting_test_builds(true)`, and once `identified` version, OS and target.
    fn headers<B>(&self, req: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        let req = req.header("Authorization", &self.auth);
        let req = match self.label {
            Some(label) => req.header("X-Crew-Client", label),
            None => req,
        };
        let req = if self.pre { req.header("X-Crew-Pre", "1") } else { req };
        match &self.version {
            Some(v) => req
                .header("X-Crew-Version", v)
                .header("X-Crew-Os", std::env::consts::OS)
                .header("X-Crew-Target", env!("CREW_TARGET")),
            None => req,
        }
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = self.retry(|| self.headers(self.http.get(self.url(path))).call())?;
        read_json(resp)
    }

    /// POST with a JSON body (or none) and a fresh `Idempotency-Key`.
    pub fn post<T: DeserializeOwned>(&self, path: &str, body: Option<&Value>) -> Result<T> {
        let key = new_key();
        let resp = self.retry(|| {
            let req = self
                .headers(self.http.post(self.url(path)))
                .header("Idempotency-Key", &key);
            match body {
                Some(b) => req.send_json(b),
                None => req.send_empty(),
            }
        })?;
        read_json(resp)
    }

    pub fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = self.retry(|| self.headers(self.http.delete(self.url(path))).call())?;
        read_json(resp)
    }

    pub fn put_json<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        let key = new_key();
        let resp = self.retry(|| {
            self.headers(self.http.put(self.url(path)))
                .header("Idempotency-Key", &key)
                .send_json(body)
        })?;
        read_json(resp)
    }

    /// Uploads `file` as attachment `name` of `job`, with its SHA-256.
    pub fn upload(&self, job: &str, file: &Path) -> Result<AttachmentInfo> {
        let name = attachment_name(file)?;
        self.put_file(&format!("/jobs/{job}/attachments/{name}"), file, &[])
    }

    /// PUTs `file` as a raw body with its `X-Sha256` and any `headers`.
    pub fn put_file<T: DeserializeOwned>(&self, path: &str, file: &Path, headers: &[(&str, &str)]) -> Result<T> {
        let sha = sha256_file(file)?;
        let key = new_key();
        let resp = self.retry(|| {
            let f = File::open(file).map_err(ureq::Error::Io)?;
            let mut req = self
                .headers(self.http.put(self.url(path)))
                .header("Idempotency-Key", &key)
                .header("X-Sha256", &sha)
                .header("Content-Type", "application/octet-stream");
            for (name, value) in headers {
                req = req.header(*name, *value);
            }
            req.send(&f)
        })?;
        read_json(resp)
    }

    /// One PUT of `body` with `headers`, sent once and never retried here: a
    /// resumable upload asks the server where it stands before trying again.
    pub fn put_once<T: DeserializeOwned>(&self, path: &str, body: &[u8], headers: &[(&str, &str)]) -> Result<T> {
        let mut req = self.headers(self.http.put(self.url(path)));
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let resp = req
            .send(body)
            .map_err(|e| CrewError::Transport(format!("{}: {e}", self.base)))?;
        read_json(resp)
    }

    /// Downloads an attachment to `dest` through a `.part` file and returns
    /// the server's `X-Sha256` and the hash of the bytes received; the caller
    /// decides what a mismatch means.
    pub fn download(&self, job: &str, name: &str, dest: &Path) -> Result<Downloaded> {
        self.download_path(&format!("/jobs/{job}/attachments/{name}"), dest, None)
    }

    /// Like `download` for any path that answers a file with `X-Sha256`. With
    /// `max_bytes`, a longer answer is cut off as an error instead of filling the disk.
    pub fn download_path(&self, path: &str, dest: &Path, max_bytes: Option<u64>) -> Result<Downloaded> {
        let mut resp = self.retry(|| self.headers(self.http.get(self.url(path))).call())?;
        if !resp.status().is_success() {
            return Err(api_error(resp));
        }
        let expected = resp
            .headers()
            .get("x-sha256")
            .and_then(|v| v.to_str().ok())
            .map(str::to_ascii_lowercase)
            .ok_or_else(|| CrewError::Transport(format!("{path}: answer has no X-Sha256 header")))?;
        let part = with_suffix(dest, ".part");
        let mut out = File::create(&part).map_err(|e| local(&format!("create {}", part.display()), e))?;
        let mut hasher = Sha256::new();
        let mut reader = resp.body_mut().as_reader();
        let mut buf = vec![0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(CrewError::Transport(format!("{path}: download cut: {e}"))),
            };
            size += n as u64;
            if max_bytes.is_some_and(|max| size > max) {
                return Err(CrewError::Transport(format!(
                    "{path}: answer is longer than the expected size"
                )));
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])
                .map_err(|e| local(&format!("write {}", part.display()), e))?;
        }
        out.sync_all()
            .map_err(|e| local(&format!("flush {}", part.display()), e))?;
        drop(out);
        fs::rename(&part, dest).map_err(|e| local(&format!("move into {}", dest.display()), e))?;
        Ok(Downloaded {
            expected,
            actual: hex(&hasher.finalize()),
            size,
        })
    }

    /// `POST /jobs`. A server from before notices, messages and reports refuses
    /// those kinds with a 400 on `kind`, and one from before the model hint
    /// refuses `model` as an unknown field; those answers get a hint saying so.
    pub fn create_job(&self, job: &Value) -> Result<Job> {
        match self.post("/jobs", Some(job)) {
            Err(CrewError::Api {
                status: 400,
                code,
                message,
                ..
            }) if message.starts_with("kind:") => Err(CrewError::Api {
                status: 400,
                code,
                message,
                hint: "This Crewwire server predates notices, messages and reports; update crewwire-server, \
                       or send a task instead."
                    .to_owned(),
            }),
            Err(e) => Err(older_server(
                older_server(
                    older_server(
                        e,
                        "unknown field `model`",
                        "This Crewwire server predates the model hint; update crewwire-server, or send without a model.",
                    ),
                    "unknown field `profile`",
                    "This Crewwire server predates the profile field; update crewwire-server, or name the profile on \
                     the first body line `Crewwire-Profile: NAME` (read only from main).",
                ),
                "unknown field `limits`",
                "This Crewwire server predates the limits field; update crewwire-server. Limits written in a body \
                 are never applied.",
            )),
            ok => ok,
        }
    }

    /// `POST /jobs` with `to` a list or `*`. A server from before broadcasts refuses both with a
    /// 400 on `to`; that answer gets a hint saying so.
    pub fn create_broadcast(&self, job: &Value) -> Result<Broadcast> {
        self.post("/jobs", Some(job)).map_err(|e| {
            let hint =
                "This Crewwire server predates broadcasts; update crewwire-server, or send to one agent at a time.";
            older_server(older_server(e, "invalid type: sequence", hint), "agent name `*`", hint)
        })
    }

    /// `PUT /agents/me` with the whole `capabilities` list; empty clears it.
    pub fn set_capabilities(&self, capabilities: &[String]) -> Result<Agent> {
        self.put_json("/agents/me", &serde_json::json!({ "capabilities": capabilities }))
            .map_err(|e| {
                older_server(
                    e,
                    "unknown field `capabilities`",
                    "This Crewwire server predates capabilities; update crewwire-server.",
                )
            })
    }

    /// Accept needs `received`; receiving first makes accept work on a job never read.
    pub fn accept(&self, id: &str) -> Result<Job> {
        match self.post::<Job>(&format!("/jobs/{id}/receive"), None) {
            Ok(_) | Err(CrewError::Api { status: 409, .. }) => {}
            Err(e) => return Err(e),
        }
        self.post(&format!("/jobs/{id}/accept"), None)
    }

    /// Downloads to `dest` and returns the verified SHA-256. On a mismatch the
    /// file is kept as `<dest>.bad`, never under `dest`, so nobody uses it by mistake.
    pub fn download_verified(&self, job: &str, name: &str, dest: &Path) -> Result<String> {
        let got = self.download(job, name, dest)?;
        if got.verified() {
            return Ok(got.actual);
        }
        let bad = with_suffix(dest, ".bad");
        fs::rename(dest, &bad).map_err(|e| local(&format!("move to {}", bad.display()), e))?;
        Err(CrewError::Local(format!(
            "sha256 mismatch: server says {}, got {}; kept as {}",
            got.expected,
            got.actual,
            bad.display()
        )))
    }

    /// The server URL, without a trailing slash.
    pub fn base(&self) -> &str {
        &self.base
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn retry<F>(&self, mut send: F) -> Result<ureq::http::Response<ureq::Body>>
    where
        F: FnMut() -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    {
        let mut attempt = 1;
        loop {
            match send() {
                Ok(resp) => return Ok(resp),
                Err(e) if attempt < ATTEMPTS && is_transient(&e) => {
                    std::thread::sleep(Duration::from_secs(u64::from(attempt)));
                    attempt += 1;
                }
                Err(e) => return Err(CrewError::Transport(format!("{}: {e}", self.base))),
            }
        }
    }
}

/// How a `result` job ends the job it answers.
#[derive(Clone, Copy)]
pub enum Outcome {
    Done,
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Done => "done",
            Outcome::Failed => "failed",
        }
    }
}

/// The `result` job answering `original`: it goes back to the sender, and the
/// default title comes from the original one, cut to the server's 200 chars.
pub fn result_job(original: &Job, outcome: Outcome, title: Option<&str>, body: &str) -> Value {
    let title: String = match title {
        Some(t) => t.to_owned(),
        None => format!("Result: {}", original.title).chars().take(200).collect(),
    };
    serde_json::json!({
        "to": original.from,
        "kind": "result",
        "reply_to": original.id,
        "outcome": outcome.as_str(),
        "title": title,
        "body": body,
    })
}

/// Job ids go into URL paths, so they are checked before use.
pub fn job_id(id: &str) -> Result<&str> {
    let digits = id.strip_prefix('j').unwrap_or_default();
    if !digits.is_empty() && digits.len() <= 18 && digits.bytes().all(|b| b.is_ascii_digit()) {
        Ok(id)
    } else {
        Err(CrewError::Usage(format!("job id `{id}` must look like j42")))
    }
}

/// An attachment name to download: it goes into the URL and becomes a local
/// file name, so a leading dot (`..`, hidden files) is refused too.
pub fn download_name(name: &str) -> Result<&str> {
    if (1..=100).contains(&name.len())
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        Ok(name)
    } else {
        Err(CrewError::Usage(format!(
            "attachment name `{name}` must match [A-Za-z0-9._-]{{1,100}} and not start with a dot"
        )))
    }
}

pub struct Downloaded {
    pub expected: String,
    pub actual: String,
    pub size: u64,
}

impl Downloaded {
    pub fn verified(&self) -> bool {
        self.expected == self.actual
    }
}

/// Replaces the hint of a 400 whose message names `needle`: an older server
/// refuses a field it does not know, and its own hint cannot say why.
fn older_server(e: CrewError, needle: &str, hint: &str) -> CrewError {
    match e {
        CrewError::Api {
            status: 400,
            code,
            message,
            ..
        } if message.contains(needle) => CrewError::Api {
            status: 400,
            code,
            message,
            hint: hint.to_owned(),
        },
        other => other,
    }
}

fn agent(global: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10).min(global)))
        .timeout_global(Some(global))
        .build()
        .new_agent()
}

fn is_transient(e: &ureq::Error) -> bool {
    match e {
        ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed => true,
        // `ureq::Error` is non-exhaustive; anything else (bad URL, protocol) will not heal by retrying.
        _ => false,
    }
}

fn read_json<T: DeserializeOwned>(mut resp: ureq::http::Response<ureq::Body>) -> Result<T> {
    if !resp.status().is_success() {
        return Err(api_error(resp));
    }
    resp.body_mut()
        .read_json()
        .map_err(|e| CrewError::Transport(format!("unexpected answer from the server: {e}")))
}

fn api_error(mut resp: ureq::http::Response<ureq::Body>) -> CrewError {
    #[derive(Deserialize)]
    struct Envelope {
        error: Inner,
    }
    #[derive(Deserialize)]
    struct Inner {
        code: String,
        message: String,
        hint: String,
    }
    let status = resp.status().as_u16();
    match resp.body_mut().read_json::<Envelope>() {
        Ok(Envelope { error }) => CrewError::Api {
            status,
            code: error.code,
            message: error.message,
            hint: error.hint,
        },
        Err(e) => CrewError::Transport(format!("HTTP {status} without a Crewwire error body: {e}")),
    }
}

/// The attachment name is the file name, which must already fit the server's
/// `[A-Za-z0-9._-]{1,100}` so no URL encoding is needed.
pub(crate) fn attachment_name(file: &Path) -> Result<String> {
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let ok = (1..=100).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(name.to_owned())
    } else {
        Err(CrewError::Usage(format!(
            "attachment `{}`: file names must match [A-Za-z0-9._-]{{1,100}}; copy or rename it first",
            file.display()
        )))
    }
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path).map_err(|e| local(&format!("open {}", path.display()), e))?;
    let mut hasher = Sha256::new();
    io::copy(&mut f, &mut hasher).map_err(|e| local(&format!("read {}", path.display()), e))?;
    Ok(hex(&hasher.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// A key unique per request: a per-process random hasher seeded with time,
/// process id and a counter. Not a secret, only a retry identity.
pub fn new_key() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let state = std::hash::RandomState::new();
    let half = |salt: u8| {
        let mut h = state.build_hasher();
        h.write_u8(salt);
        h.write_u128(nanos);
        h.write_u32(std::process::id());
        h.write_u32(n);
        h.finish()
    };
    format!("crew-{:016x}{:016x}", half(1), half(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_differ() {
        let a = new_key();
        assert_ne!(a, new_key());
        assert!(a.len() <= 80);
    }

    #[test]
    fn attachment_names() {
        assert_eq!(
            attachment_name(Path::new("dir/probe.log")).ok().as_deref(),
            Some("probe.log")
        );
        assert!(attachment_name(Path::new("my file.txt")).is_err());
        assert!(attachment_name(Path::new("ñ.txt")).is_err());
    }

    #[test]
    fn job_ids() {
        assert!(job_id("j12").is_ok());
        assert!(job_id("12").is_err());
        assert!(job_id("j1/../x").is_err());
    }

    #[test]
    fn older_servers_get_a_hint() {
        // What a server from before the model hint answers, from serde's deny_unknown_fields.
        let refused = |message: &str| CrewError::Api {
            status: 400,
            code: "bad_request".to_owned(),
            message: message.to_owned(),
            hint: "See GET /help.".to_owned(),
        };
        let hint = |e: CrewError| match e {
            CrewError::Api { hint, .. } => hint,
            other => other.to_string(),
        };
        let old = refused("JSON body: unknown field `model`, expected one of `to`, `kind` at line 1 column 40");
        assert_eq!(hint(older_server(old, "unknown field `model`", "update")), "update");
        let other = refused("title: required for kind task");
        assert_eq!(
            hint(older_server(other, "unknown field `model`", "update")),
            "See GET /help."
        );
    }

    #[test]
    fn a_missing_profile_key_is_an_older_server() {
        let job = |extra: serde_json::Value| {
            let mut v = serde_json::json!({"id": "j1", "from": "a", "to": "b", "kind": "task", "title": "t",
                "state": "sent", "seq": 1});
            if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            serde_json::from_value::<Job>(v).map(|j| j.profile).expect("job")
        };
        assert_eq!(job(serde_json::json!({})), ProfileField::Unsupported);
        assert_eq!(job(serde_json::json!({"profile": null})), ProfileField::Absent);
        assert_eq!(
            job(serde_json::json!({"profile": "app-test"})),
            ProfileField::Named("app-test".to_owned())
        );
    }

    #[test]
    fn recipients_and_the_broadcast_line() {
        assert!(matches!(To::parse("windows"), Ok(To::One("windows"))));
        assert!(matches!(To::parse(" * "), Ok(To::Everyone)));
        let many = To::parse("a, b,,c").expect("list");
        assert_eq!(many.to_json(), serde_json::json!(["a", "b", "c"]));
        assert!(many.is_broadcast() && !To::One("a").is_broadcast());
        assert_eq!(To::Everyone.to_json(), "*");
        assert!(matches!(To::parse(",,"), Err(CrewError::Usage(_))));

        let answer: Broadcast = serde_json::from_value(serde_json::json!({
            "group": "g12",
            "jobs": [{"to": "b", "id": "j40", "state": "sent"}, {"to": "c", "id": "j41", "state": "sent"},
                     {"to": "d", "id": "j42", "state": "sent"}],
            "skipped": [{"to": "e", "reason": "not_allowed"}], "skipped_count": 1
        }))
        .expect("answer");
        assert_eq!(answer.line(), "g12 sent to 3 of 4: b, c, d (skipped: 1)");
        let all: Broadcast = serde_json::from_value(
            serde_json::json!({"group": "g1", "jobs": [{"to": "b", "id": "j1", "state": "sent"}]}),
        )
        .expect("answer");
        assert_eq!(all.line(), "g1 sent to 1 of 1: b");
    }

    /// The headers of one GET `client` makes, as a one-shot HTTP server on loopback sees them.
    fn sent_headers(client: impl FnOnce(&str) -> Client) -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).expect("read") == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut stream = stream;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .expect("answer");
            head
        });
        let _: Value = client(&url).get("/whoami").expect("get");
        server.join().expect("server").to_ascii_lowercase()
    }

    #[test]
    fn x_crew_pre_only_when_test_builds_are_wanted() {
        let plain = |url: &str| Client::new(url, "t").expect("client").identified("0.3.2");
        let head = sent_headers(plain);
        assert!(head.contains("x-crew-version: 0.3.2"), "{head}");
        assert!(!head.contains("x-crew-pre"), "{head}");
        let off = sent_headers(|url| plain(url).labelled("daemon").wanting_test_builds(false));
        assert!(!off.contains("x-crew-pre"), "{off}");
        let on = sent_headers(|url| plain(url).labelled("daemon").wanting_test_builds(true));
        assert!(on.contains("x-crew-pre: 1\r\n"), "{on}");
    }

    #[test]
    fn download_names() {
        assert!(download_name("probe.log").is_ok());
        assert!(download_name("..").is_err());
        assert!(download_name(".env").is_err());
        assert!(download_name("a/b").is_err());
        assert!(download_name("").is_err());
    }
}
