//! Who is online. Activity, and the `rack_version` and `os` that clients send as
//! headers on every request, are kept in memory per agent and written to SQLite
//! at most once every `FLUSH_SECS` per agent, so serving a request never costs a
//! write; a restart loses at most that much. `about` and `capabilities`
//! (`PUT /agents/me`) are rare and written at once.
//!
//! The delivery daemon (`crew daemon`) labels its requests `X-Crew-Client: daemon`; its own
//! last request is kept apart (`daemon_seen`), since it says whether the machine receives jobs
//! on its own, not whether an agent works, so it never makes the agent `online`. The first
//! sighting is written at once, because the overdue sweep reads it from the store to decide
//! whether `deliver` and `handoff` apply.
//!
//! The daemon also publishes a summary of the agent it runs (`child` in `PUT /agents/me`). It is
//! kept in memory like presence and written at most once a minute, and shown only while the daemon
//! is around: one not seen for `CHILD_SECS` takes it away, and comes back without it.

use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::clock::{self, Clock};
use crate::error::ApiResult;
use crate::types::{AgentName, Label};

/// An agent is online when its last request is at most this old, or while it is inside a wait.
pub const ONLINE_SECS: i64 = 90;
const FLUSH_SECS: i64 = 60;
/// A child summary is shown while the daemon was seen at most this long ago, and dropped once it was not.
pub const CHILD_SECS: i64 = 300;
const NEVER: i64 = i64::MIN;

/// What an agent published about itself.
#[derive(Default, Clone)]
pub struct Info {
    pub about: Option<String>,
    pub rack_version: Option<String>,
    pub os: Option<String>,
    /// What the agent says it has; empty when it published nothing.
    pub capabilities: Vec<String>,
}

/// A change to `Info`, per field: `None` keeps it, `Some(None)` clears it.
/// `capabilities` is replaced whole; an empty list clears it.
#[derive(Default)]
pub struct InfoUpdate {
    pub about: Option<Option<String>>,
    pub rack_version: Option<Option<String>>,
    pub os: Option<Option<String>>,
    pub capabilities: Option<Vec<String>>,
}

impl InfoUpdate {
    /// Whether it changes nothing, so the caller can skip the store.
    pub fn is_empty(&self) -> bool {
        self.about.is_none() && self.rack_version.is_none() && self.os.is_none() && self.capabilities.is_none()
    }
}

impl Info {
    fn updated(&self, change: InfoUpdate) -> Self {
        Self {
            about: change.about.unwrap_or_else(|| self.about.clone()),
            rack_version: change.rack_version.unwrap_or_else(|| self.rack_version.clone()),
            os: change.os.unwrap_or_else(|| self.os.clone()),
            capabilities: change.capabilities.unwrap_or_else(|| self.capabilities.clone()),
        }
    }
}

/// What the agent's child (the agent session its daemon launches) is doing, as the daemon says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChildState {
    Idle,
    Running,
    Paused,
    Failing,
    Off,
}

impl ChildState {
    pub fn as_str(self) -> &'static str {
        match self {
            ChildState::Idle => "idle",
            ChildState::Running => "running",
            ChildState::Paused => "paused",
            ChildState::Failing => "failing",
            ChildState::Off => "off",
        }
    }
}

impl std::str::FromStr for ChildState {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "idle" => Ok(ChildState::Idle),
            "running" => Ok(ChildState::Running),
            "paused" => Ok(ChildState::Paused),
            "failing" => Ok(ChildState::Failing),
            "off" => Ok(ChildState::Off),
            other => Err(format!(
                "`{}` must be idle, running, paused, failing or off",
                crate::types::truncate(other, 20)
            )),
        }
    }
}

/// The daemon's summary of its child, already validated: a state, times in Unix seconds, a count and
/// a short code. Never free text, since every agent reads it in `GET /agents`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Child {
    pub state: ChildState,
    pub paused_until: Option<i64>,
    pub launches_hour: Option<u32>,
    pub last_turn_at: Option<i64>,
    pub last_stop_reason: Option<String>,
}

impl Child {
    fn to_json(&self) -> Value {
        json!({
            "state": self.state.as_str(),
            "paused_until": self.paused_until.map(clock::rfc3339),
            "launches_hour": self.launches_hour,
            "last_turn_at": self.last_turn_at.map(clock::rfc3339),
            "last_stop_reason": self.last_stop_reason,
        })
    }
}

/// What `touch_daemon` hands the caller to write when a write is due: the daemon's time and its
/// child summary as memory has it (`None` once dropped).
pub struct DaemonFlush {
    pub at: i64,
    pub child: Option<Child>,
}

/// The client software a request named in `X-Crew-Version` and `X-Crew-Os`, already validated.
#[derive(Default)]
pub struct Software {
    pub rack_version: Option<Label>,
    pub os: Option<Label>,
}

/// What `touch` hands the caller to write to the store, when a write is due.
pub struct Flush {
    pub at: i64,
    pub rack_version: Option<String>,
    pub os: Option<String>,
}

/// An agent's row as the store kept it across a restart.
pub struct Stored {
    pub name: String,
    pub last_seen: Option<i64>,
    pub daemon_seen: Option<i64>,
    pub info: Info,
    pub child: Option<Child>,
}

struct Slot {
    name: AgentName,
    last_seen: AtomicI64,
    /// The `last_seen` last written to the store, to throttle writes.
    flushed: AtomicI64,
    /// Waits in progress: counted, not flagged, since one agent may run several at once.
    waiting: AtomicU32,
    /// The last request labelled `X-Crew-Client: daemon`, and the daemon's waits in progress.
    daemon_seen: AtomicI64,
    daemon_flushed: AtomicI64,
    daemon_waiting: AtomicU32,
    /// Read on every request and `GET /agents`; written only by `PUT /agents/me` and
    /// when a request names different software, so reads dominate.
    info: RwLock<Info>,
    /// The daemon's summary of its child; written by `PUT /agents/me`, read by `GET /agents`.
    child: RwLock<Option<Child>>,
    /// When `child` was last written to the store, to throttle writes.
    child_flushed: AtomicI64,
}

pub struct Presence {
    clock: Clock,
    /// Read on every request; written only when the admin API adds or removes an agent.
    slots: RwLock<Vec<Arc<Slot>>>,
}

impl Slot {
    fn new(name: AgentName, seen: i64, daemon_seen: i64, info: Info, child: Option<Child>) -> Self {
        Self {
            name,
            last_seen: AtomicI64::new(seen),
            flushed: AtomicI64::new(seen),
            waiting: AtomicU32::new(0),
            daemon_seen: AtomicI64::new(daemon_seen),
            daemon_flushed: AtomicI64::new(daemon_seen),
            daemon_waiting: AtomicU32::new(0),
            info: RwLock::new(info),
            child: RwLock::new(child),
            child_flushed: AtomicI64::new(daemon_seen),
        }
    }
}

impl Presence {
    /// One slot per configured agent; stored rows of agents no longer configured are ignored.
    pub fn new<'a>(names: impl ExactSizeIterator<Item = &'a AgentName>, mut stored: Vec<Stored>, clock: Clock) -> Self {
        let mut slots = Vec::with_capacity(names.len());
        let now = clock.now();
        for name in names {
            let kept = stored
                .iter()
                .position(|s| s.name == name.as_str())
                .map(|i| stored.swap_remove(i));
            let seen = kept.as_ref().and_then(|k| k.last_seen).unwrap_or(NEVER);
            let daemon_seen = kept.as_ref().and_then(|k| k.daemon_seen).unwrap_or(NEVER);
            // A summary older than its daemon's presence describes a child nobody runs any more.
            let fresh = daemon_seen != NEVER && now.saturating_sub(daemon_seen) <= CHILD_SECS;
            let (info, child) = kept.map(|k| (k.info, k.child.filter(|_| fresh))).unwrap_or_default();
            slots.push(Arc::new(Slot::new(name.clone(), seen, daemon_seen, info, child)));
        }
        Self {
            clock,
            slots: RwLock::new(slots),
        }
    }

    fn slot(&self, agent: &AgentName) -> Option<Arc<Slot>> {
        let slots = self.slots.read().unwrap_or_else(PoisonError::into_inner);
        slots.iter().find(|s| &s.name == agent).map(Arc::clone)
    }

    /// Starts tracking an agent the admin API created; it has never been seen.
    pub fn add(&self, agent: &AgentName) {
        let mut slots = self.slots.write().unwrap_or_else(PoisonError::into_inner);
        if !slots.iter().any(|s| &s.name == agent) {
            slots.push(Arc::new(Slot::new(agent.clone(), NEVER, NEVER, Info::default(), None)));
        }
    }

    /// Stops listing a removed agent. A request already holding its slot finishes harmlessly.
    pub fn remove(&self, agent: &AgentName) {
        let mut slots = self.slots.write().unwrap_or_else(PoisonError::into_inner);
        slots.retain(|s| &s.name != agent);
    }

    /// Unix seconds of the agent's last request, or `None` if never seen.
    pub fn last_seen(&self, agent: &AgentName) -> Option<i64> {
        self.slot(agent)
            .map(|s| s.last_seen.load(Ordering::Relaxed))
            .filter(|t| *t != NEVER)
    }

    /// Records activity of `agent` now, and the software it named if that changed.
    /// Returns what to write to the store when its last write is `FLUSH_SECS`
    /// old; only one caller gets it.
    #[must_use]
    pub fn touch(&self, agent: &AgentName, software: Software) -> Option<Flush> {
        let slot = self.slot(agent)?;
        let now = self.clock.now();
        slot.last_seen.fetch_max(now, Ordering::Relaxed);
        let changed = |new: &Option<Label>, old: &Option<String>| {
            new.as_ref().is_some_and(|n| old.as_deref() != Some(n.as_str()))
        };
        let stale = {
            let info = slot.info.read().unwrap_or_else(PoisonError::into_inner);
            changed(&software.rack_version, &info.rack_version) || changed(&software.os, &info.os)
        };
        // The write lock is taken only when the software changed, so the usual request only reads.
        if stale {
            let mut info = slot.info.write().unwrap_or_else(PoisonError::into_inner);
            if let Some(v) = software.rack_version {
                info.rack_version = Some(v.into_inner());
            }
            if let Some(os) = software.os {
                info.os = Some(os.into_inner());
            }
        }
        let flushed = slot.flushed.load(Ordering::Relaxed);
        let due = now.saturating_sub(flushed) >= FLUSH_SECS
            && slot
                .flushed
                .compare_exchange(flushed, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok();
        if !due {
            return None;
        }
        let info = slot.info.read().unwrap_or_else(PoisonError::into_inner);
        Some(Flush {
            at: now,
            rack_version: info.rack_version.clone(),
            os: info.os.clone(),
        })
    }

    /// Records a request of the agent's delivery daemon; it is not the agent's own activity, so
    /// `last_seen` and `online` stay as they were. Returns what to write to the store: at once
    /// the first time ever, so the overdue sweep learns of the daemon without delay, then at most
    /// once every `FLUSH_SECS`. A daemon back after more than `CHILD_SECS` away drops the child
    /// summary it left, so a stale one is never shown again.
    #[must_use]
    pub fn touch_daemon(&self, agent: &AgentName) -> Option<DaemonFlush> {
        let slot = self.slot(agent)?;
        let now = self.clock.now();
        let before = slot.daemon_seen.fetch_max(now, Ordering::Relaxed);
        if slot.daemon_waiting.load(Ordering::Relaxed) == 0 && now.saturating_sub(before) > CHILD_SECS {
            *slot.child.write().unwrap_or_else(PoisonError::into_inner) = None;
        }
        let flushed = slot.daemon_flushed.load(Ordering::Relaxed);
        // `NEVER` is `i64::MIN`, so a daemon never written is always due.
        let due = now.saturating_sub(flushed) >= FLUSH_SECS
            && slot
                .daemon_flushed
                .compare_exchange(flushed, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok();
        if !due {
            return None;
        }
        let child = slot.child.read().unwrap_or_else(PoisonError::into_inner).clone();
        Some(DaemonFlush { at: now, child })
    }

    /// Replaces the agent's child summary in memory. Returns it when its last write to the store is
    /// `FLUSH_SECS` old, so a daemon that posts often costs one write a minute; the daemon's own
    /// flush (`touch_daemon`) writes whatever came in between.
    #[must_use]
    pub fn set_child(&self, agent: &AgentName, child: Child) -> Option<Child> {
        let slot = self.slot(agent)?;
        let now = self.clock.now();
        *slot.child.write().unwrap_or_else(PoisonError::into_inner) = Some(child.clone());
        let flushed = slot.child_flushed.load(Ordering::Relaxed);
        let due = now.saturating_sub(flushed) >= FLUSH_SECS
            && slot
                .child_flushed
                .compare_exchange(flushed, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok();
        due.then_some(child)
    }

    pub fn begin_daemon_wait(&self, agent: &AgentName) {
        if let Some(slot) = self.slot(agent) {
            slot.daemon_waiting.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Ends a wait of `begin_daemon_wait`; its end is a daemon request too.
    pub fn end_daemon_wait(&self, agent: &AgentName) {
        if let Some(slot) = self.slot(agent) {
            slot.daemon_waiting.fetch_sub(1, Ordering::Relaxed);
            slot.daemon_seen.fetch_max(self.clock.now(), Ordering::Relaxed);
        }
    }

    pub fn begin_wait(&self, agent: &AgentName) {
        if let Some(slot) = self.slot(agent) {
            slot.waiting.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Ends a wait started with `begin_wait`; the end counts as activity, as `touch`.
    #[must_use]
    pub fn end_wait(&self, agent: &AgentName) -> Option<Flush> {
        if let Some(slot) = self.slot(agent) {
            slot.waiting.fetch_sub(1, Ordering::Relaxed);
        }
        self.touch(agent, Software::default())
    }

    /// Applies `change` to the agent's info once `save` stored the result. The
    /// write lock is held across `save` so two updates reach the store in the
    /// same order as memory.
    pub fn update_info(
        &self,
        agent: &AgentName,
        change: InfoUpdate,
        save: impl FnOnce(&Info) -> ApiResult<()>,
    ) -> ApiResult<Value> {
        if let Some(slot) = self.slot(agent) {
            let mut info = slot.info.write().unwrap_or_else(PoisonError::into_inner);
            let next = info.updated(change);
            save(&next)?;
            *info = next;
        }
        Ok(self.agent_json(agent))
    }

    /// `{"agents": [...]}`, every configured agent in config order. Carries no token or admin flag.
    pub fn to_json(&self) -> Value {
        let now = self.clock.now();
        let slots = self.slots.read().unwrap_or_else(PoisonError::into_inner);
        json!({"agents": slots.iter().map(|s| entry(s, now)).collect::<Vec<_>>()})
    }

    pub fn agent_json(&self, agent: &AgentName) -> Value {
        let now = self.clock.now();
        self.slot(agent).map_or(Value::Null, |s| entry(&s, now))
    }
}

fn entry(slot: &Slot, now: i64) -> Value {
    let waiting = slot.waiting.load(Ordering::Relaxed) > 0;
    let seen = slot.last_seen.load(Ordering::Relaxed);
    // An agent blocked in a wait is connected right now, so it is seen now.
    let last_seen = if waiting {
        Some(now)
    } else {
        (seen != NEVER).then_some(seen)
    };
    let idle = last_seen.map(|t| now.saturating_sub(t).max(0));
    let daemon_waiting = slot.daemon_waiting.load(Ordering::Relaxed) > 0;
    let daemon_seen = slot.daemon_seen.load(Ordering::Relaxed);
    let daemon_last = if daemon_waiting {
        Some(now)
    } else {
        (daemon_seen != NEVER).then_some(daemon_seen)
    };
    let daemon_idle = daemon_last.map(|t| now.saturating_sub(t).max(0));
    let info = slot.info.read().unwrap_or_else(PoisonError::into_inner);
    let child = if daemon_waiting || daemon_idle.is_some_and(|i| i <= CHILD_SECS) {
        slot.child
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(Child::to_json)
    } else {
        None
    };
    json!({
        "name": slot.name.as_str(),
        "online": waiting || idle.is_some_and(|i| i <= ONLINE_SECS),
        "last_seen": last_seen.map(clock::rfc3339),
        "idle_secs": idle,
        "rack_version": info.rack_version,
        "os": info.os,
        "about": info.about,
        "capabilities": info.capabilities,
        "daemon": daemon_waiting || daemon_idle.is_some_and(|i| i <= ONLINE_SECS),
        "daemon_last_seen": daemon_last.map(clock::rfc3339),
        "daemon_idle_secs": daemon_idle,
        "child": child,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<AgentName> {
        ["linux", "windows"]
            .iter()
            .map(|n| n.parse().unwrap_or_else(|e: String| panic!("{e}")))
            .collect()
    }

    fn at(flush: Option<Flush>) -> Option<i64> {
        flush.map(|f| f.at)
    }

    fn software(version: &str, os: &str) -> Software {
        Software {
            rack_version: version.parse().ok(),
            os: os.parse().ok(),
        }
    }

    fn online(p: &Presence, agent: &AgentName) -> (bool, Value) {
        let e = p.agent_json(agent);
        (e["online"] == true, e["idle_secs"].clone())
    }

    #[test]
    fn online_rule_follows_the_clock() {
        let clock = Clock::manual(1_000_000);
        let names = names();
        let p = Presence::new(names.iter(), Vec::new(), clock.clone());
        let win = &names[1];
        assert_eq!(online(&p, win), (false, Value::Null), "never seen");
        assert_eq!(p.agent_json(win)["last_seen"], Value::Null);

        assert_eq!(
            at(p.touch(win, Software::default())),
            Some(1_000_000),
            "first activity is written"
        );
        clock.advance(ONLINE_SECS);
        assert_eq!(online(&p, win), (true, json!(ONLINE_SECS)));
        clock.advance(1);
        assert_eq!(online(&p, win), (false, json!(ONLINE_SECS + 1)));
        assert_eq!(p.agent_json(win)["last_seen"], "1970-01-12T13:46:40Z");
    }

    #[test]
    fn a_wait_keeps_an_agent_online() {
        let clock = Clock::manual(1_000_000);
        let names = names();
        let p = Presence::new(names.iter(), Vec::new(), clock.clone());
        let win = &names[1];
        let _ = p.touch(win, Software::default());
        p.begin_wait(win);
        p.begin_wait(win);
        clock.advance(600);
        assert_eq!(online(&p, win), (true, json!(0)));
        let _ = p.end_wait(win);
        assert_eq!(online(&p, win), (true, json!(0)), "one wait still runs");
        let _ = p.end_wait(win);
        clock.advance(ONLINE_SECS + 1);
        assert_eq!(
            online(&p, win),
            (false, json!(ONLINE_SECS + 1)),
            "last_seen is the end of the wait"
        );
    }

    #[test]
    fn the_daemon_is_shown_apart_and_written_first_then_throttled() {
        let clock = Clock::manual(1_000_000);
        let names = names();
        let p = Presence::new(names.iter(), Vec::new(), clock.clone());
        let win = &names[1];
        let e = p.agent_json(win);
        assert_eq!(
            (e["daemon"].clone(), e["daemon_idle_secs"].clone()),
            (json!(false), Value::Null)
        );
        assert_eq!(
            p.touch_daemon(win).map(|f| f.at),
            Some(1_000_000),
            "the first sighting is written at once"
        );
        assert!(p.touch_daemon(win).is_none());
        let e = p.agent_json(win);
        assert_eq!(
            (e["daemon"].clone(), e["online"].clone()),
            (json!(true), json!(false)),
            "not the agent"
        );
        assert_eq!(e["last_seen"], Value::Null);
        p.begin_daemon_wait(win);
        clock.advance(ONLINE_SECS + 5);
        assert_eq!(p.agent_json(win)["daemon"], true, "a waiting daemon is present");
        p.end_daemon_wait(win);
        clock.advance(ONLINE_SECS + 1);
        let e = p.agent_json(win);
        assert_eq!(
            (e["daemon"].clone(), e["daemon_idle_secs"].clone()),
            (json!(false), json!(ONLINE_SECS + 1))
        );
        assert_eq!(
            p.touch_daemon(win).map(|f| f.at),
            Some(1_000_000 + 2 * ONLINE_SECS + 6),
            "due again after FLUSH_SECS"
        );
        let stored = vec![Stored {
            name: "windows".to_owned(),
            last_seen: None,
            daemon_seen: Some(999_000),
            info: Info::default(),
            child: None,
        }];
        let p = Presence::new(names.iter(), stored, Clock::manual(1_000_000));
        assert_eq!(p.agent_json(win)["daemon_idle_secs"], 1_000, "kept across a restart");
    }

    #[test]
    fn writes_are_throttled() {
        let clock = Clock::manual(1_000_000);
        let names = names();
        let stored = vec![Stored {
            name: "windows".to_owned(),
            last_seen: Some(999_990),
            daemon_seen: None,
            info: Info {
                about: Some("kept".to_owned()),
                ..Info::default()
            },
            child: None,
        }];
        let p = Presence::new(names.iter(), stored, clock.clone());
        let win = &names[1];
        assert_eq!(p.agent_json(win)["about"], "kept");
        assert_eq!(at(p.touch(win, Software::default())), None, "written 10 s ago");
        clock.advance(49);
        assert_eq!(at(p.touch(win, software("0.2.0", "windows"))), None);
        assert_eq!(
            p.agent_json(win)["rack_version"],
            "0.2.0",
            "memory is current before the write"
        );
        clock.advance(1);
        let flush = p.touch(win, Software::default()).expect("due");
        assert_eq!(
            (flush.at, flush.rack_version.as_deref(), flush.os.as_deref()),
            (1_000_050, Some("0.2.0"), Some("windows"))
        );
        assert_eq!(at(p.touch(win, Software::default())), None);
    }

    #[test]
    fn requests_without_software_keep_it() {
        let names = names();
        let p = Presence::new(names.iter(), Vec::new(), Clock::manual(0));
        let linux = &names[0];
        let _ = p.touch(linux, software("0.1.0", "linux"));
        let _ = p.touch(linux, Software::default());
        let e = p.agent_json(linux);
        assert_eq!(
            (e["rack_version"].clone(), e["os"].clone()),
            (json!("0.1.0"), json!("linux"))
        );
    }

    #[test]
    fn info_updates_keep_or_clear_fields() {
        let names = names();
        let p = Presence::new(names.iter(), Vec::new(), Clock::manual(0));
        let linux = &names[0];
        let set = InfoUpdate {
            about: Some(Some("on the desk".to_owned())),
            os: Some(Some("linux".to_owned())),
            ..InfoUpdate::default()
        };
        let e = p.update_info(linux, set, |_| Ok(())).expect("update");
        assert_eq!(
            (e["about"].clone(), e["os"].clone()),
            (json!("on the desk"), json!("linux"))
        );
        let clear = InfoUpdate {
            about: Some(None),
            ..InfoUpdate::default()
        };
        let e = p.update_info(linux, clear, |_| Ok(())).expect("update");
        assert_eq!((e["about"].clone(), e["os"].clone()), (Value::Null, json!("linux")));
        assert_eq!(e["capabilities"], json!([]), "none published yet");
        let caps = |list: &[&str]| InfoUpdate {
            capabilities: Some(list.iter().map(|c| (*c).to_owned()).collect()),
            ..InfoUpdate::default()
        };
        let e = p
            .update_info(linux, caps(&["kb", "nvidia"]), |_| Ok(()))
            .expect("update");
        assert_eq!(e["capabilities"], json!(["kb", "nvidia"]));
        let e = p.update_info(linux, InfoUpdate::default(), |_| Ok(())).expect("update");
        assert_eq!(e["capabilities"], json!(["kb", "nvidia"]), "left out is kept");
        let e = p.update_info(linux, caps(&[]), |_| Ok(())).expect("update");
        assert_eq!(e["capabilities"], json!([]), "an empty list clears");
        let failed = InfoUpdate {
            os: Some(None),
            ..InfoUpdate::default()
        };
        let err = p.update_info(linux, failed, |_| {
            Err(crate::error::ApiError::bad_request("store down"))
        });
        assert!(err.is_err());
        assert_eq!(p.agent_json(linux)["os"], "linux", "memory follows the store");
    }

    #[test]
    fn child_writes_are_throttled_and_ride_on_the_daemon_flush() {
        let clock = Clock::manual(1_000_000);
        let names = names();
        let p = Presence::new(names.iter(), Vec::new(), clock.clone());
        let win = &names[1];
        let child = |state| Child {
            state,
            paused_until: None,
            launches_hour: Some(1),
            last_turn_at: None,
            last_stop_reason: None,
        };
        assert!(p.touch_daemon(win).is_some_and(|f| f.child.is_none()));
        assert_eq!(
            p.set_child(win, child(ChildState::Idle)),
            Some(child(ChildState::Idle)),
            "first post written"
        );
        clock.advance(30);
        assert_eq!(p.set_child(win, child(ChildState::Running)), None, "throttled");
        assert_eq!(p.agent_json(win)["child"]["state"], "running", "memory is current");
        clock.advance(30);
        let flush = p.touch_daemon(win).expect("daemon flush due");
        assert_eq!(
            flush.child,
            Some(child(ChildState::Running)),
            "the daemon flush writes it"
        );
        assert_eq!(
            p.set_child(win, child(ChildState::Off)).map(|c| c.state),
            Some(ChildState::Off)
        );
        assert_eq!(p.agent_json(&names[0])["child"], Value::Null);
    }
}
