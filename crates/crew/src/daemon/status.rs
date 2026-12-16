//! `crew daemon --status` (task #126): what the daemon and its child are doing, read from local
//! files only, so it needs neither the server nor the token, and works for the owner and, in a
//! system install, for root. It never writes anything.
//!
//! The daemon keeps `DAEMON_STATUS_FILE` for it: its pid, version and start time, written once it
//! holds the lock, and the last error it met. Everything else is the daemon's own state: the lock
//! (held while it runs), the spool's sidecars, the child's caps state, the current turn, the turn
//! records and the update record. Root reads files of the worker's directory: never through a
//! link, never a file over its size bound, and every string it prints is cleaned of control
//! characters and bounded, so a file the worker wrote cannot forge output.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crew::client::{CrewError, Result, job_id};
use crew::config::{self, ChildUse};
use crew::layout::{
    CHILD_STATE_FILE, CHILD_TURN_FILE, DAEMON_STATUS_FILE, Install, Layout, TURNS_LOG, UPDATE_REQUEST_FILE,
};
use crew::policy::hook::attribution::{read_current, turn_id};
use crew::policy::journal;

use super::child::record::rfc3339;

/// Turns shown.
const LAST_TURNS: usize = 5;
/// The biggest state file read; the turn log is bounded by `log_max_bytes` (at most 64 MiB).
const SMALL_MAX: u64 = 1 << 20;
const LOG_MAX: u64 = 64 << 20;
/// Strings printed are cut to this many characters.
const TEXT_MAX: usize = 300;
const HOUR: u64 = 3600;

/// `DAEMON_STATUS_FILE`.
#[derive(Serialize, Deserialize, Default)]
struct StatusFile {
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    started: Option<u64>,
    #[serde(default)]
    last_error: Option<LastError>,
}

#[derive(Serialize, Deserialize)]
struct LastError {
    at: u64,
    text: String,
}

/// The mode of the files the daemon writes for the owner to read (`DAEMON_STATUS_FILE`, the turn
/// records): 640 in a system install, the worker's and its group's; 600 in the user install.
pub fn record_mode(layout: &Layout) -> u32 {
    if layout.install() == Install::System {
        0o640
    } else {
        0o600
    }
}

/// Records the start of a daemon that holds the lock: its pid, version and time. A previous run's
/// last error is kept until a new one comes.
pub fn started(state_dir: &Path, mode: u32, now: u64) {
    let path = state_dir.join(DAEMON_STATUS_FILE);
    let mut status = read_status(&path).unwrap_or_default();
    status.pid = Some(std::process::id());
    status.version = Some(env!("CARGO_PKG_VERSION").to_owned());
    status.started = Some(now);
    save(&path, &status, mode);
}

/// Records `text` as the daemon's last error.
pub fn error(state_dir: &Path, mode: u32, text: &str, now: u64) {
    let path = state_dir.join(DAEMON_STATUS_FILE);
    let mut status = read_status(&path).unwrap_or_default();
    status.last_error = Some(LastError {
        at: now,
        text: clean(text),
    });
    save(&path, &status, mode);
}

fn save(path: &Path, status: &StatusFile, mode: u32) {
    let written = serde_json::to_string(status)
        .map_err(|e| e.to_string())
        .and_then(|text| journal::write_atomic(path, &text, mode));
    if let Err(e) = written {
        eprintln!("crew: daemon: {e}");
    }
}

fn read_status(path: &Path) -> Option<StatusFile> {
    serde_json::from_str(&read_plain(path, SMALL_MAX)?).ok()
}

/// A regular file's text (never through a link), when it is at most `max` bytes.
fn read_plain(path: &Path, max: u64) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path).ok()?.take(max).read_to_string(&mut text).ok()?;
    Some(text)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&read_plain(path, SMALL_MAX)?).ok()
}

/// Control characters escaped, cut to `TEXT_MAX` characters.
fn clean(text: &str) -> String {
    text.chars()
        .take(TEXT_MAX)
        .map(|c| {
            if c.is_control() {
                c.escape_debug().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

fn clean_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(clean(s)),
        Value::Array(items) => Value::Array(items.iter().take(64).map(clean_value).collect()),
        Value::Object(map) => Value::Object(map.iter().take(64).map(|(k, v)| (clean(k), clean_value(v))).collect()),
        other => other.clone(),
    }
}

/// `crew daemon --status [--json] [--spool DIR]`.
///
/// # Errors
///
/// No config directory, or the install is broken.
pub fn show(layout: &Layout, spool: Option<&str>, as_json: bool) -> Result<()> {
    let state = layout.state_dir()?;
    let spool_root = match spool {
        Some(dir) => PathBuf::from(dir),
        None => layout.spool_dir()?,
    };
    let report = gather(layout, state, &spool_root, journal::now());
    if as_json {
        let text = serde_json::to_string_pretty(&report).map_err(|e| CrewError::Local(e.to_string()))?;
        crew::outln!("{text}");
    } else {
        crew::out!("{}", render(&report));
    }
    Ok(())
}

fn gather(layout: &Layout, state: &Path, spool_root: &Path, now: u64) -> Value {
    let lock = layout.daemon_lock().ok();
    let alive = lock.as_deref().is_some_and(crate::install::system::lock_held);
    let status = read_status(&state.join(DAEMON_STATUS_FILE)).unwrap_or_default();
    let daemon = json!({
        "alive": alive,
        "pid": if alive { status.pid } else { None },
        "version": status.version.as_deref().map(clean),
        "started": status.started.map(rfc3339),
        "uptime_secs": if alive { status.started.map(|s| now.saturating_sub(s)) } else { None },
    });
    let (settings, config_error) = match config::daemon_settings(layout) {
        Ok(s) => (s, None),
        Err(e) => (config::DaemonSettings::default(), Some(clean(&e.to_string()))),
    };
    let mode = layout.mode(now).ok().map(|m| m.mode);
    let turns = last_turns(&state.join(TURNS_LOG));
    let child = child(state, &settings, mode, alive, turns.last(), now);
    let update = layout.update_state().ok().and_then(|p| read_json(&p)).map(|u| {
        json!({
            "last_attempt": u["last_attempt"].as_u64().map(rfc3339),
            "version": u["version"].as_str().map(clean),
            "result": u["result"].as_str().map(clean),
        })
    });
    let request = read_json(&state.join(UPDATE_REQUEST_FILE)).map(|r| {
        json!({
            "version": r["version"].as_str().map(clean),
            "requested_at": r["requested_at"].as_u64().map(rfc3339),
        })
    });
    json!({
        "crew_version": env!("CARGO_PKG_VERSION"),
        "state_dir": state.display().to_string(),
        "daemon": daemon,
        "mode": mode.map(|m| m.as_str()),
        "spool": spool_counts(spool_root),
        "child": child,
        "turns": turns,
        "update": update,
        "update_request": request,
        "last_error": status.last_error.map(|e| json!({"at": rfc3339(e.at), "text": clean(&e.text)})),
        "config_error": config_error,
    })
}

/// Jobs of every server's spool under `root`, by the track of their sidecar (none is pending).
fn spool_counts(root: &Path) -> Value {
    let mut counts: Map<String, Value> = [
        "pending",
        "launched",
        "handed_off",
        "failed",
        "gave_up",
        "skipped",
        "stopped",
    ]
    .iter()
    .map(|t| ((*t).to_owned(), json!(0)))
    .collect();
    let mut jobs = 0u64;
    let servers = fs::read_dir(root).into_iter().flatten().flatten();
    for server in servers.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        for entry in fs::read_dir(server.path()).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".json").filter(|i| job_id(i).is_ok()) else {
                continue;
            };
            jobs += 1;
            let track = read_json(&server.path().join(format!("{id}.attempts.json")))
                .and_then(|a| a["track"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "pending".to_owned());
            if let Some(n) = counts.get_mut(&track) {
                *n = json!(n.as_u64().unwrap_or(0) + 1);
            }
        }
    }
    counts.insert("jobs".to_owned(), json!(jobs));
    counts.insert("dir".to_owned(), json!(root.display().to_string()));
    Value::Object(counts)
}

fn child(
    state: &Path,
    settings: &config::DaemonSettings,
    mode: Option<crew::policy::mode::Mode>,
    alive: bool,
    last: Option<&Value>,
    now: u64,
) -> Value {
    let caps = &settings.child_caps;
    let budget = read_json(&state.join(CHILD_STATE_FILE)).unwrap_or(Value::Null);
    let launches = budget["launches"].as_array().map_or(0, |l| {
        l.iter().filter_map(Value::as_u64).filter(|t| t + HOUR > now).count()
    });
    let paused_until = budget["paused_until"].as_u64().filter(|u| *u > now);
    let failing = budget["failing"].as_u64().unwrap_or(0);
    let current = read_current(&state.join(CHILD_TURN_FILE))
        .filter(|c| alive && turn_id(&c.turn) && c.jobs.iter().all(|j| job_id(j).is_ok()));
    let use_ = match settings.child {
        ChildUse::Never => "false",
        ChildUse::Fallback => "fallback",
        ChildUse::Always => "true",
    };
    let state_name = if settings.child == ChildUse::Never || mode == Some(crew::policy::mode::Mode::Off) {
        "off"
    } else if paused_until.is_some() {
        "paused"
    } else if current.is_some() {
        "running"
    } else if failing > 0 {
        "failing"
    } else {
        "idle"
    };
    json!({
        "state": state_name,
        "daemon_child": use_,
        "launches_this_hour": launches,
        "launch_cap": caps.launch_cap(),
        "paused_until": paused_until.map(rfc3339),
        "pause_reason": paused_until.and(budget["pause_reason"].as_str().map(clean)),
        "failing_launches": failing,
        "day_usd": budget["day_usd"].as_f64(),
        "last_stop": last.and_then(|t| t["stop"].as_str()),
        "turn": current.map(|c| json!({
            "turn": c.turn,
            "jobs": c.jobs,
            "pid": c.pid,
            "started": rfc3339(c.started),
        })),
    })
}

/// The last `LAST_TURNS` records, oldest first, with the rotated log's end when the live one has
/// fewer. Only the record's own keys, cleaned.
fn last_turns(log: &Path) -> Vec<Value> {
    let read = |path: &Path| -> Vec<Value> {
        read_plain(path, LOG_MAX)
            .map(|text| {
                text.lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .filter(|v| v["turn"].as_str().is_some_and(turn_id))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut turns = read(log);
    if turns.len() < LAST_TURNS {
        let mut older = read(&journal::rotated(log, 1));
        older.append(&mut turns);
        turns = older;
    }
    let skip = turns.len().saturating_sub(LAST_TURNS);
    turns
        .into_iter()
        .skip(skip)
        .map(|t| {
            let keys = [
                "turn",
                "pid",
                "started",
                "ended",
                "jobs",
                "model",
                "max_turns",
                "stop",
                "cost_usd",
                "tool_calls",
                "tools",
                "exit_code",
                "stream_truncated",
            ];
            Value::Object(keys.iter().map(|k| ((*k).to_owned(), clean_value(&t[*k]))).collect())
        })
        .collect()
}

/// `2h 05m`, `3d 4h`, `45s`.
fn duration(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < HOUR => format!("{}m {:02}s", s / 60, s % 60),
        s if s < 86_400 => format!("{}h {:02}m", s / HOUR, s % HOUR / 60),
        s => format!("{}d {}h", s / 86_400, s % 86_400 / HOUR),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => "-".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// One turn's line: `t12 2026-12-16T10:00:00Z jobs j7 stop ok cost 0.0021 USD tools 5 (Bash 3, Read 2)`.
fn turn_line(t: &Value) -> String {
    let jobs: Vec<String> = t["jobs"]
        .as_array()
        .map_or_else(Vec::new, |j| j.iter().map(text).collect());
    let cost = t["cost_usd"]
        .as_f64()
        .map_or_else(|| "unknown".to_owned(), |c| format!("{c:.4} USD"));
    let tools: Vec<String> = t["tools"].as_object().map_or_else(Vec::new, |m| {
        m.iter().map(|(n, c)| format!("{n} {}", text(c))).collect()
    });
    let tools = if tools.is_empty() {
        text(&t["tool_calls"])
    } else {
        format!("{} ({})", text(&t["tool_calls"]), tools.join(", "))
    };
    format!(
        "{} {} jobs {} stop {} cost {cost} tools {tools}",
        text(&t["turn"]),
        text(&t["ended"]),
        jobs.join(","),
        text(&t["stop"])
    )
}

fn render(r: &Value) -> String {
    let mut out = Vec::new();
    let d = &r["daemon"];
    if d["alive"] == true {
        out.push(format!(
            "daemon: running, pid {}, crew {}, up {} (since {})",
            text(&d["pid"]),
            text(&d["version"]),
            d["uptime_secs"].as_u64().map_or_else(|| "-".to_owned(), duration),
            text(&d["started"])
        ));
    } else {
        out.push(format!(
            "daemon: not running (no process holds the lock in {})",
            text(&r["state_dir"])
        ));
    }
    out.push(format!("mode: {}", text(&r["mode"])));
    let s = &r["spool"];
    out.push(format!(
        "spool: {} pending, {} handed off, {} failed, {} gave up; {} launched, {} skipped, {} stopped ({} jobs in {})",
        text(&s["pending"]),
        text(&s["handed_off"]),
        text(&s["failed"]),
        text(&s["gave_up"]),
        text(&s["launched"]),
        text(&s["skipped"]),
        text(&s["stopped"]),
        text(&s["jobs"]),
        text(&s["dir"])
    ));
    let c = &r["child"];
    out.push(format!(
        "child: {} (daemon_child {}); launches {} of {} this hour; failing launches {}; last stop {}",
        text(&c["state"]),
        text(&c["daemon_child"]),
        text(&c["launches_this_hour"]),
        text(&c["launch_cap"]),
        text(&c["failing_launches"]),
        text(&c["last_stop"])
    ));
    if c["paused_until"].is_string() {
        out.push(format!(
            "child: paused until {} ({})",
            text(&c["paused_until"]),
            text(&c["pause_reason"])
        ));
    }
    if let Some(t) = c["turn"].as_object() {
        let jobs: Vec<String> = t["jobs"]
            .as_array()
            .map_or_else(Vec::new, |j| j.iter().map(text).collect());
        out.push(format!(
            "child: turn {} running since {}, jobs {}, claude child {}",
            text(&t["turn"]),
            text(&t["started"]),
            jobs.join(","),
            text(&t["pid"])
        ));
    }
    let turns = r["turns"].as_array().map_or(&[][..], Vec::as_slice);
    if turns.is_empty() {
        out.push("turns: none recorded".to_owned());
    } else {
        out.push(format!("turns (last {}, oldest first):", turns.len()));
        out.extend(turns.iter().map(|t| format!("  {}", turn_line(t))));
    }
    match r["update"].as_object() {
        Some(u) => out.push(format!(
            "update: last attempt {}, version {}: {}",
            text(&u["last_attempt"]),
            text(&u["version"]),
            text(&u["result"])
        )),
        None => out.push("update: no attempt recorded".to_owned()),
    }
    if let Some(q) = r["update_request"].as_object() {
        out.push(format!(
            "update request: version {} at {}",
            text(&q["version"]),
            text(&q["requested_at"])
        ));
    }
    match r["last_error"].as_object() {
        Some(e) => out.push(format!("last error: {}: {}", text(&e["at"]), text(&e["text"]))),
        None => out.push("last error: none recorded".to_owned()),
    }
    if r["config_error"].is_string() {
        out.push(format!("config: {}", text(&r["config_error"])));
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_cleaning() {
        assert_eq!(duration(45), "45s");
        assert_eq!(duration(125), "2m 05s");
        assert_eq!(duration(2 * HOUR + 300), "2h 05m");
        assert_eq!(duration(3 * 86_400 + 4 * HOUR), "3d 4h");
        assert_eq!(clean("a\nb\u{1b}[2J"), "a\\nb\\u{1b}[2J");
        assert_eq!(clean(&"x".repeat(1000)).len(), TEXT_MAX);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_read() {
        let dir = std::env::temp_dir().join(format!("crew-status-links-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("secret"), "{\"version\":\"secret\"}").expect("secret");
        std::os::unix::fs::symlink(dir.join("secret"), dir.join(DAEMON_STATUS_FILE)).expect("link");
        assert!(read_status(&dir.join(DAEMON_STATUS_FILE)).is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
