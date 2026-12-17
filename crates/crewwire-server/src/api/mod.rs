//! HTTP edge: the route table, request parsing and validation, auth,
//! idempotency, and the Markdown guide generated from the same table.

mod admin;
mod broadcast;
mod delivery;
mod docs;
mod downloads;
mod history;
mod jobs;
mod mailbox;
mod pairing;
mod roster;
mod routes;
mod uploads;
mod validate;

use std::fmt::Write as _;
use std::io::Read;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tiny_http::{Header, Request, Response, ResponseBox};

pub use self::docs::guide;
use self::docs::help;
use self::downloads::{dist_manifest, get_dist_file, get_dist_pre_file, put_dist_file, with_update_notice};
use self::jobs::{
    CreateJobBody, accept_job, cancel_job, create_job, get_attachment, get_job, put_attachment, receive_job, reject_job,
};
use self::mailbox::{inbox, inbox_wait, links, list_args, outbox, outbox_wait, put_link};
use self::roster::{agents, put_agent_info, whoami};
use self::routes::{BodyKind, Method, ROUTES, find_route, parse_query};
use self::validate::{admit, check_link_fields, check_paused, reach_hint, validate_fields, validate_job};

use crate::accounts::Accounts;
use crate::clock::Clock;
use crate::config::{Config, MAX_DEADLINE_SECS};
use crate::dist::{self, Dist, Slot};
use crate::error::{ApiError, ApiResult, Code};
use crate::invite::{FAILURE_WINDOW_SECS, MAX_FAILURES};
use crate::net::{Cidr, Client};
use crate::policy::{Links, Role, SendRules};
use crate::presence::{self, Child, ChildState, Flush, InfoUpdate, Presence, Software};
use crate::rate::{PerMinute, PerWindow};
use crate::registry::{Caller, Registry};
use crate::store::{self, Claim, Download, Kind, Move, NewJob, Origin, Outcome, Priority, State, Store, View, limits};
use crate::types::{
    About, AgentName, AttachmentName, Capability, JobId, Label, Model, ProfileName, Seq, Sha256Hex, Target, UtcTime,
    Version, truncate,
};
use crate::update_key::UpdateKey;

/// Requests served at once, wait requests included. Two agents need a handful;
/// the cap keeps a misbehaving client from growing threads without bound.
const MAX_IN_FLIGHT: usize = 64;
/// JSON bodies are capped well above the largest body, a report's
/// `REPORT_BYTES`, because escaping can grow the text up to six times (`\u0001`).
const JSON_REQUEST_BYTES: u64 = (limits::REPORT_BYTES * 6 + 64 * 1024) as u64;

/// Shared state of the running service.
pub struct App {
    pub store: Store,
    dist: Arc<Dist>,
    registry: Registry,
    send_rules: SendRules,
    presence: Presence,
    per_minute: PerMinute,
    links: Links,
    /// Wrong pairing codes per peer address.
    join_failures: PerWindow<IpAddr>,
    /// The time of invites and of presence; tests move it instead of sleeping.
    clock: Clock,
    /// `allow_from`: checked on every request before routing and authentication.
    allow_from: Vec<Cidr>,
    /// `trusted_proxies`: peers whose `X-Forwarded-For` names the client.
    trusted_proxies: Vec<Cidr>,
    /// `[updates] public_key`, offered to a joiner once its link is confirmed.
    update_key: Option<UpdateKey>,
    /// The emergency brake, mirrored from the store so a request reads it without a query.
    paused: AtomicBool,
    in_flight: AtomicUsize,
}

impl App {
    pub fn new(config: &Config, store: Store, dist: Arc<Dist>, clock: Clock) -> Result<Self, String> {
        let registry = Registry::new(config, store.managed_agents()?)?;
        let send_rules = SendRules::new(config.send_rules.enforced(), config.send_rules.explicit().clone());
        let names = registry.names();
        if !send_rules.enforced() {
            tracing::warn!(
                target: "crewwire::policy",
                "roles are not configured: every agent may send to every other and no job carries the owner's \
                 authority; set `role = \"main\"` on the agent the owner talks to (see config.example.toml)"
            );
        }
        for unknown in send_rules.unknown_names(&names) {
            tracing::warn!(target: "crewwire::policy", agent = %unknown, "[permissions] names an agent the server does not have");
        }
        let per_minute = PerMinute::new(config.limits.jobs_per_minute, clock.clone());
        let paused = store.paused()?;
        if paused {
            tracing::warn!(target: "crewwire::admin", "the emergency brake is on: workers cannot send until POST /admin/resume");
        }
        let presence = Presence::new(names.iter(), store.load_agents()?, clock.clone());
        let links = Links::new(store.confirmed_links()?);
        let join_failures = PerWindow::with_window(MAX_FAILURES, FAILURE_WINDOW_SECS, clock.clone());
        Ok(Self {
            store,
            dist,
            registry,
            send_rules,
            presence,
            per_minute,
            links,
            join_failures,
            clock,
            allow_from: config.allow_from.clone(),
            trusted_proxies: config.trusted_proxies.clone(),
            update_key: config.update_key.clone(),
            paused: AtomicBool::new(paused),
            in_flight: AtomicUsize::new(0),
        })
    }

    /// Counts a request in before its thread starts, so a shutdown that waits for
    /// `in_flight` to reach zero cannot miss one that is about to run. Returns the
    /// count with this request; `handle` or `leave` counts it out.
    pub fn enter(&self) -> usize {
        self.in_flight.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Counts out a request that `enter` counted and `handle` never got.
    pub fn leave(&self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Starts the shutdown on the request side: every long poll returns now.
    pub fn close(&self) {
        self.store.close_waits();
    }

    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// A list answer with the brake's state at the top, so a client sees it on every read.
    fn listing_json(&self, listing: &store::Listing) -> Value {
        let mut body = listing.to_json();
        body["paused"] = Value::from(self.is_paused());
        body
    }

    /// The account operations, for the admin routes and any later one that issues tokens.
    fn accounts(&self) -> Accounts<'_> {
        Accounts {
            registry: &self.registry,
            store: &self.store,
            presence: &self.presence,
            links: &self.links,
            roles_enforced: self.send_rules.enforced(),
        }
    }

    /// Writes what `Presence` found due to the store, if anything.
    fn seen(&self, me: &AgentName, due: Option<Flush>) {
        if let Some(flush) = due
            && let Err(e) = self.store.save_seen(me, &flush)
        {
            tracing::warn!(target: "crewwire::presence", agent = %me, error = %e.message, "could not save last_seen");
        }
    }

    /// The agents `me` may start a job for, by the send rules and links.
    fn peers_of(&self, me: &Caller) -> Vec<String> {
        self.registry
            .members()
            .into_iter()
            .filter(|m| m.name != me.name && self.send_rules.may_send(&me.party(), &m.party(), &self.links))
            .map(|m| m.name.to_string())
            .collect()
    }
}

/// One request as a handler sees it.
struct Call<'r> {
    caller: Option<Caller>,
    client: Client,
    params: Vec<&'r str>,
    query: Vec<(&'r str, &'r str)>,
    json: Vec<u8>,
    request: &'r mut Request,
}

impl Call<'_> {
    fn me(&self) -> ApiResult<&AgentName> {
        self.caller().map(|c| &c.name)
    }

    fn caller(&self) -> ApiResult<&Caller> {
        self.caller
            .as_ref()
            .ok_or_else(|| ApiError::new(Code::NoToken, "no agent for this call", AUTH_HINT))
    }

    fn param<T: std::str::FromStr<Err = String>>(&self, index: usize) -> ApiResult<T> {
        let raw = self.params.get(index).copied().unwrap_or_default();
        raw.parse()
            .map_err(|e: String| ApiError::new(Code::BadRequest, e, "See GET /help for the path forms."))
    }

    fn query_raw(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
    }

    fn query<T: std::str::FromStr<Err = String>>(&self, name: &str) -> ApiResult<Option<T>> {
        self.query_raw(name)
            .map(|v| {
                v.parse()
                    .map_err(|e: String| ApiError::bad_request(format!("{name}: {e}")))
            })
            .transpose()
    }

    fn body<T: DeserializeOwned>(&self) -> ApiResult<T> {
        serde_json::from_slice(&self.json).map_err(|e| ApiError::bad_request(format!("JSON body: {e}")))
    }

    fn header(&self, name: &str) -> Option<&str> {
        header_in(self.request, name)
    }
}

enum Reply {
    Json { status: u16, body: Value },
    Markdown(String),
    File(Download),
}

const AUTH_HINT: &str = "Send `Authorization: Bearer <token>`; ask the owner of the server for your agent's token.";

/// Serves one request end to end and logs one line for it. `in_flight` is what
/// `App::enter` returned for it; the request is counted out once answered.
pub fn handle(app: &App, mut request: Request, in_flight: usize) {
    let started = Instant::now();
    let method = request.method().to_string();
    let url = request.url().to_owned();
    // The one place the forwarded header is read, so nothing further in can trust it by mistake.
    let client = request.remote_addr().map(|a| {
        let forwarded = request
            .headers()
            .iter()
            .filter(|h| h.field.as_str().as_str().eq_ignore_ascii_case("X-Forwarded-For"))
            .map(|h| h.value.as_str());
        Client::resolve(a.ip(), forwarded, &app.trusted_proxies)
    });
    let (status, agent, response) = match check_peer(app, client) {
        Err(err) => (err.code.status(), None, error_response(&err).boxed()),
        Ok(client) => answer(app, &mut request, client, in_flight),
    };
    if let Err(e) = request.respond(response) {
        tracing::debug!(target: "crewwire::http", error = %e, "client went away before the answer");
    }
    app.leave();
    tracing::info!(
        target: "crewwire::http",
        agent = agent.as_ref().map_or("-", AgentName::as_str),
        peer = %client.map_or_else(|| "unknown".to_owned(), |c| c.peer.to_string()),
        client = %client.map_or_else(|| "unknown".to_owned(), |c| c.addr.to_string()),
        method,
        url = truncate(&url, 200),
        status,
        ms = started.elapsed().as_millis() as u64,
    );
}

/// The answer to a request from an allowed client.
fn answer(app: &App, request: &mut Request, client: Client, in_flight: usize) -> (u16, Option<AgentName>, ResponseBox) {
    if in_flight > MAX_IN_FLIGHT {
        let err = ApiError::new(Code::RateLimited, "too many requests in flight", "Retry-After: 1");
        (
            err.code.status(),
            None,
            with_header(error_response(&err), "Retry-After", "1").boxed(),
        )
    } else {
        app.store.purge_if_due();
        app.store.sweep_if_due();
        app.store.retire_if_due(app.registry.main_agent().as_ref());
        let mut agent = None;
        let (status, response) = match serve(app, request, client, &mut agent) {
            Ok(reply) => into_response(reply),
            Err(err) => {
                let response = error_response(&err);
                let response = match err.retry_after {
                    Some(secs) => with_header(response, "Retry-After", &secs.to_string()),
                    None => response,
                };
                (err.code.status(), response.boxed())
            }
        };
        // Only authenticated answers carry it, so the brake's state is not shown to anyone without a token.
        let response = if agent.is_some() && app.is_paused() {
            // Clients from before the rename read `X-Racking-Paused`: both, for one release.
            with_header(with_header(response, "X-Crewwire-Paused", "1"), "X-Racking-Paused", "1")
        } else {
            response
        };
        (status, agent, response)
    }
}

/// The LAN-only guard, before routing and authentication: a peer outside
/// `allow_from` learns nothing but the refusal. The client is the TCP peer,
/// or the address a trusted proxy forwarded for it; behind a proxy that NATs,
/// that is the NAT's address, so `allow_from` cannot tell its clients apart.
fn check_peer(app: &App, client: Option<Client>) -> ApiResult<Client> {
    if let Some(client) = client
        && app.allow_from.iter().any(|block| block.contains(client.addr))
    {
        return Ok(client);
    }
    tracing::warn!(
        target: "crewwire::http",
        peer = %client.map_or_else(|| "unknown".to_owned(), |c| c.peer.to_string()),
        client = %client.map_or_else(|| "unknown".to_owned(), |c| c.addr.to_string()),
        "refused a client outside allow_from"
    );
    Err(ApiError::new(
        Code::PeerNotAllowed,
        "your address may not use this server",
        "Crewwire is LAN only: the owner lists the allowed networks in `allow_from` of the server config.",
    ))
}

fn serve(app: &App, request: &mut Request, client: Client, agent_out: &mut Option<AgentName>) -> ApiResult<Reply> {
    let url = request.url().to_owned();
    let (path, query_text) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let Some(method) = Method::from_http(request.method()) else {
        return Err(ApiError::new(
            Code::NotFound,
            format!("no route {} {path}", request.method()),
            "See GET /help.",
        ));
    };
    let (route, params) = find_route(method, path)?;

    let query = parse_query(query_text, route)?;
    let caller = if route.auth {
        let caller = authenticate(app, request)?;
        // A joiner's token does nothing until its inviter confirms; the store has the last word.
        Some(if caller.pending {
            app.settle_pending(caller)?
        } else {
            caller
        })
    } else {
        None
    };
    let agent = caller.as_ref().map(|c| &c.name);
    agent_out.clone_from(&agent.cloned());
    if let Some(me) = agent {
        // The daemon's requests say the machine receives, not that the agent works: kept apart.
        if delivery::is_daemon(request) {
            if let Some(flush) = app.presence.touch_daemon(me)
                && let Err(e) = app.store.save_daemon_flush(me, &flush)
            {
                tracing::warn!(target: "crewwire::presence", agent = %me, error = %e.message, "could not save daemon_seen_at");
            }
        } else {
            app.seen(me, app.presence.touch(me, software(request)));
        }
    }

    let json = match route.body {
        BodyKind::Json => read_json_body(request)?,
        BodyKind::None | BodyKind::Raw => Vec::new(),
    };
    let key = idempotency_key(request)?;
    let claimed = match (&key, agent) {
        (Some(key), Some(me)) if method != Method::Get && !route.secret => {
            let hash = match route.body {
                BodyKind::Raw => header_value(request, "X-Sha256")
                    .unwrap_or_default()
                    .to_ascii_lowercase(),
                BodyKind::Json | BodyKind::None => store::body_hash(&json),
            };
            match app.store.claim_key(me, key, method.as_str(), path, &hash)? {
                Claim::Fresh => Some((me.clone(), key.clone())),
                Claim::Replay { status, body } => {
                    let body = serde_json::from_str(&body).map_err(|e| ApiError::internal("replay a response", &e))?;
                    return Ok(Reply::Json { status, body });
                }
                Claim::InFlight => {
                    return Err(ApiError::new(
                        Code::RateLimited,
                        format!("a request with Idempotency-Key {key} is still running"),
                        "Retry-After: 1. The retry will get the stored answer.",
                    ));
                }
                Claim::Conflict => {
                    return Err(ApiError::new(
                        Code::IdempotencyConflict,
                        format!("Idempotency-Key {key} was used for a different request"),
                        "Use a new key for a new request; reuse a key only to retry the same one.",
                    ));
                }
            }
        }
        _ => None,
    };

    let mut call = Call {
        caller,
        client,
        params,
        query,
        json,
        request,
    };
    let result = (route.handler)(app, &mut call);
    if let Some((me, key)) = claimed {
        let stored = match &result {
            Ok(Reply::Json { status, body }) => Some((*status, body.clone())),
            Err(e) if e.code != Code::Internal && e.code != Code::RateLimited => Some((e.code.status(), e.body())),
            Ok(Reply::Markdown(_) | Reply::File(_)) | Err(_) => None,
        };
        let saved = match stored {
            Some((status, body)) => app.store.finish_key(&me, &key, status, &body.to_string()),
            None => app.store.release_key(&me, &key),
        };
        if let Err(e) = saved {
            tracing::warn!(target: "crewwire::http", error = %e.message, "could not save the idempotent answer");
        }
    }
    result
}

/// The client headers were `X-Rack-*` before the rename to crewwire (decision #135): for one
/// release an `X-Crew-*` header that is absent is read under its old name, so clients from before
/// keep working; the new name wins when both are sent.
const HEADER_PREFIX: &str = "X-Crew-";
const OLD_HEADER_PREFIX: &str = "X-Rack-";

fn header_in<'r>(request: &'r Request, name: &str) -> Option<&'r str> {
    exact_header(request, name).or_else(|| {
        let rest = name
            .get(..HEADER_PREFIX.len())?
            .eq_ignore_ascii_case(HEADER_PREFIX)
            .then(|| &name[HEADER_PREFIX.len()..])?;
        exact_header(request, &format!("{OLD_HEADER_PREFIX}{rest}"))
    })
}

fn exact_header<'r>(request: &'r Request, name: &str) -> Option<&'r str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

/// Whether the caller is a client from before the rename: it names itself only in the old
/// headers, so what it updates to is the old program (`Program::Rack`).
fn legacy_client(request: &Request) -> bool {
    exact_header(request, "X-Crew-Version").is_none() && exact_header(request, "X-Rack-Version").is_some()
}

fn header_value(request: &Request, name: &str) -> Option<String> {
    header_in(request, name).map(str::to_owned)
}

fn authenticate(app: &App, request: &Request) -> ApiResult<Caller> {
    let Some(value) = header_value(request, "Authorization") else {
        return Err(ApiError::new(Code::NoToken, "missing Authorization header", AUTH_HINT));
    };
    let token = value.strip_prefix("Bearer ").map(str::trim).unwrap_or_default();
    app.registry
        .authenticate(token)
        .ok_or_else(|| ApiError::new(Code::BadToken, "unknown token", AUTH_HINT))
}

/// The single validation point of `X-Crew-Version` and `X-Crew-Os`. A missing or
/// invalid value is dropped, never an error: it only feeds `GET /agents`, and
/// must not fail the request it rides on.
fn software(request: &Request) -> Software {
    let label = |name| header_in(request, name).and_then(|v| v.parse().ok());
    Software {
        rack_version: label("X-Crew-Version"),
        os: label("X-Crew-Os"),
    }
}

fn idempotency_key(request: &Request) -> ApiResult<Option<String>> {
    let Some(key) = header_value(request, "Idempotency-Key") else {
        return Ok(None);
    };
    let ok = (1..=limits::IDEMPOTENCY_KEY_CHARS).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic());
    if ok {
        Ok(Some(key))
    } else {
        Err(ApiError::bad_request(format!(
            "Idempotency-Key must be 1 to {} printable ASCII characters",
            limits::IDEMPOTENCY_KEY_CHARS
        )))
    }
}

fn read_json_body(request: &mut Request) -> ApiResult<Vec<u8>> {
    let mut buf = Vec::with_capacity(request.body_length().unwrap_or(0).min(64 * 1024));
    request
        .as_reader()
        .take(JSON_REQUEST_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| ApiError::bad_request(format!("could not read the body: {e}")))?;
    if buf.len() as u64 > JSON_REQUEST_BYTES {
        return Err(ApiError::new(
            Code::TooLarge,
            "JSON request body is too large",
            format!(
                "Job bodies are limited to {} KiB, reports to {} MiB.",
                limits::BODY_BYTES / 1024,
                limits::REPORT_BYTES >> 20
            ),
        ));
    }
    Ok(buf)
}

/// Adds a header; names are ours and values are digests or fixed text, so a
/// value tiny_http refuses is dropped rather than failing the answer.
fn with_header<R: Read>(response: Response<R>, name: &str, value: &str) -> Response<R> {
    match Header::from_bytes(name.as_bytes(), value.as_bytes()) {
        Ok(h) => response.with_header(h),
        Err(()) => {
            tracing::warn!(target: "crewwire::http", header = name, "dropped an invalid header value");
            response
        }
    }
}

fn json_response(status: u16, body: &Value) -> Response<std::io::Cursor<Vec<u8>>> {
    with_header(
        Response::from_string(body.to_string()).with_status_code(status),
        "Content-Type",
        "application/json",
    )
}

fn error_response(err: &ApiError) -> Response<std::io::Cursor<Vec<u8>>> {
    json_response(err.code.status(), &err.body())
}

fn into_response(reply: Reply) -> (u16, ResponseBox) {
    match reply {
        Reply::Json { status, body } => (status, json_response(status, &body).boxed()),
        Reply::Markdown(text) => (
            200,
            with_header(
                Response::from_string(text),
                "Content-Type",
                "text/markdown; charset=utf-8",
            )
            .boxed(),
        ),
        Reply::File(download) => (
            200,
            with_header(
                with_header(
                    Response::from_file(download.file),
                    "Content-Type",
                    "application/octet-stream",
                ),
                "X-Sha256",
                &download.sha256,
            )
            .boxed(),
        ),
    }
}

fn ok(body: Value) -> ApiResult<Reply> {
    Ok(Reply::Json { status: 200, body })
}

#[cfg(test)]
mod tests;
