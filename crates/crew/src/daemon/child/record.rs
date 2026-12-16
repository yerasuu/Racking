//! The evidence of what the unattended child did (task #126): every turn gets an id (`t<N>`,
//! monotone, kept in the child's state file), a stream file with the turn's raw stream-json events
//! (`turns/t<N>.jsonl`, bounded, the latest `turn_streams_keep` kept), and at its end one JSON line
//! in `turns.jsonl` (rotated as the audit log is) and one summary line in the journal.
//!
//! The record holds ids, counts, codes and the cost, never a title, a body or a tool's input: the
//! child works on untrusted content. The stream file holds exactly what the child wrote, so it may
//! quote a job; it is protected like the spool (the hook denies the child's tools on it) and is
//! never printed.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use serde_json::{Value, json};

use crew::config::ChildCaps;
use crew::layout::{CHILD_TURN_FILE, TURNS_DIR, TURNS_LOG};
use crew::platform;
use crew::policy::hook::attribution::{CurrentTurn, turn_id};
use crew::policy::journal;

use super::plan::Plan;

/// Distinct tool names counted per turn; more count as `other`.
const TOOL_NAMES_MAX: usize = 64;

/// Where the records go and how big they may grow.
pub struct Records {
    state_dir: PathBuf,
    /// The mode of every file written here: 640 in a system install (the worker's, readable by
    /// its group), 600 in the user install.
    mode: u32,
    log_max_bytes: u64,
    log_keep: u32,
    stream_max_bytes: u64,
    streams_keep: u32,
}

/// One turn while it runs, then until its record is written.
pub struct TurnLog {
    pub id: String,
    pid: u32,
    started: u64,
    jobs: Vec<String>,
    model: String,
    max_turns: u32,
    tools: BTreeMap<String, u32>,
    stream: Option<File>,
    stream_bytes: u64,
    truncated: bool,
    stop: &'static str,
    cost: Option<f64>,
    ended: u64,
}

/// `2026-12-16T10:00:00Z`.
pub fn rfc3339(secs: u64) -> String {
    crew::policy::mode::utc(secs).replacen(' ', "T", 1).replace(" UTC", "Z")
}

/// `t12` -> 12.
fn turn_number(id: &str) -> Option<u64> {
    turn_id(id).then(|| id[1..].parse().ok()).flatten()
}

impl Records {
    pub fn new(state_dir: &Path, mode: u32, caps: &ChildCaps) -> Self {
        Self {
            state_dir: state_dir.to_path_buf(),
            mode,
            log_max_bytes: caps.log_max_bytes,
            log_keep: caps.log_keep,
            stream_max_bytes: caps.turn_stream_max_bytes,
            streams_keep: caps.turn_streams_keep,
        }
    }

    fn dir(&self) -> PathBuf {
        self.state_dir.join(TURNS_DIR)
    }

    pub fn log_path(&self) -> PathBuf {
        self.state_dir.join(TURNS_LOG)
    }

    fn current_path(&self) -> PathBuf {
        self.state_dir.join(CHILD_TURN_FILE)
    }

    /// The highest turn number any record or stream file names, so a lost state file cannot make
    /// turn ids start again and overwrite older streams.
    pub fn highest_turn(&self) -> u64 {
        let in_dir = fs::read_dir(self.dir())
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        name.strip_suffix(".jsonl").and_then(turn_number)
                    })
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        let in_log = fs::read_to_string(self.log_path())
            .ok()
            .and_then(|text| {
                text.lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .filter_map(|v| v["turn"].as_str().and_then(turn_number))
                    .max()
            })
            .unwrap_or(0);
        in_dir.max(in_log)
    }

    /// A new turn of the child `pid`, its stream file opened (or none, said once, when it cannot be).
    pub fn start(&self, id: String, pid: u32, jobs: &[String], plan: &Plan, now: u64) -> TurnLog {
        let stream = match self.open_stream(&id) {
            Ok(f) => Some(f),
            Err(e) => {
                eprintln!("crew: daemon: turn {id}: no stream file ({e})");
                None
            }
        };
        TurnLog {
            id,
            pid,
            started: now,
            jobs: jobs.to_vec(),
            model: plan.model.clone(),
            max_turns: plan.max_turns,
            tools: BTreeMap::new(),
            stream,
            stream_bytes: 0,
            truncated: false,
            stop: "unknown",
            cost: None,
            ended: now,
        }
    }

    fn open_stream(&self, id: &str) -> std::io::Result<File> {
        let dir = self.dir();
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        platform::private_dir_mode(&mut builder);
        builder.create(&dir)?;
        let path = dir.join(format!("{id}.jsonl"));
        // Never through whatever is there already (a link included): it goes, a new file comes.
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let f = platform::private_mode(OpenOptions::new().write(true).create_new(true)).open(&path)?;
        if self.mode != 0o600 {
            platform::set_file_mode(&f, self.mode)?;
        }
        Ok(f)
    }

    /// Writes the current-turn file the hook reads (`hook::attribution`): before the turn reaches
    /// the child, so its first tool call already finds it.
    pub fn set_current(&self, first: &str, log: &TurnLog) {
        let current = CurrentTurn {
            first: first.to_owned(),
            turn: log.id.clone(),
            jobs: log.jobs.clone(),
            pid: log.pid,
            started: log.started,
        };
        let written = serde_json::to_string(&current)
            .map_err(|e| e.to_string())
            .and_then(|text| journal::write_atomic(&self.current_path(), &text, self.mode));
        if let Err(e) = written {
            eprintln!("crew: daemon: {e}");
        }
    }

    pub fn clear_current(&self) {
        if let Err(e) = journal::clear_active(&self.current_path()) {
            eprintln!("crew: daemon: {e}");
        }
    }

    /// Ends `log`: closes its stream, appends its record to `turns.jsonl`, writes the journal line
    /// and deletes the streams older than the last `streams_keep`.
    pub fn write(&self, mut log: TurnLog, exit: Option<ExitStatus>) {
        drop(log.stream.take());
        let record = log.record(exit);
        if let Err(e) = journal::append_bounded(&self.log_path(), &record, self.log_max_bytes, self.log_keep, self.mode)
        {
            eprintln!("crew: daemon: cannot write {}: {e}", self.log_path().display());
        }
        eprintln!("crew: daemon: {}", log.summary());
        self.prune_streams();
    }

    fn prune_streams(&self) {
        let Ok(entries) = fs::read_dir(self.dir()) else {
            return;
        };
        let mut turns: Vec<(u64, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let n = name.strip_suffix(".jsonl").and_then(turn_number)?;
                Some((n, e.path()))
            })
            .collect();
        turns.sort_unstable_by_key(|t| std::cmp::Reverse(t.0));
        let keep = usize::try_from(self.streams_keep).unwrap_or(usize::MAX);
        for (_, path) in turns.into_iter().skip(keep) {
            let _ = fs::remove_file(path);
        }
    }
}

impl TurnLog {
    /// One line of the child's stdout: into the stream file while it has room (then one marker),
    /// and its `tool_use` blocks counted by name.
    pub fn observe(&mut self, records: &Records, raw: &[u8], event: Option<&Value>) {
        if let Some(event) = event.filter(|e| e["type"] == "assistant")
            && let Some(blocks) = event["message"]["content"].as_array()
        {
            for block in blocks.iter().filter(|b| b["type"] == "tool_use") {
                let name = block["name"].as_str().filter(|n| tool_name(n)).unwrap_or("?");
                let name = if self.tools.contains_key(name) || self.tools.len() < TOOL_NAMES_MAX {
                    name
                } else {
                    "other"
                };
                *self.tools.entry(name.to_owned()).or_default() += 1;
            }
        }
        let Some(stream) = self.stream.as_mut().filter(|_| !self.truncated) else {
            return;
        };
        let newline = !raw.ends_with(b"\n");
        let len = u64::try_from(raw.len()).unwrap_or(u64::MAX) + u64::from(newline);
        let written = if self.stream_bytes.saturating_add(len) > records.stream_max_bytes {
            self.truncated = true;
            let marker = json!({"type": "truncated", "turn": self.id, "after_bytes": self.stream_bytes});
            writeln!(stream, "{marker}")
        } else {
            self.stream_bytes += len;
            stream
                .write_all(raw)
                .and_then(|()| if newline { stream.write_all(b"\n") } else { Ok(()) })
        };
        if let Err(e) = written {
            eprintln!("crew: daemon: turn {}: stream file: {e}; no more of it", self.id);
            self.stream = None;
        }
    }

    /// How the turn ended: `ok`, or the code of what ended it (`turn_error`, `turn_timeout`...).
    pub fn end(&mut self, stop: &'static str, cost: Option<f64>, now: u64) {
        self.stop = stop;
        self.cost = cost;
        self.ended = now;
    }

    fn tool_calls(&self) -> u32 {
        self.tools.values().sum()
    }

    fn record(&self, exit: Option<ExitStatus>) -> Value {
        json!({
            "turn": self.id,
            "pid": self.pid,
            "started": rfc3339(self.started),
            "ended": rfc3339(self.ended),
            "jobs": self.jobs,
            "model": self.model,
            "max_turns": self.max_turns,
            "stop": self.stop,
            "cost_usd": self.cost,
            "tool_calls": self.tool_calls(),
            "tools": self.tools,
            "exit_code": exit.and_then(|s| s.code()),
            "exit": exit.map(|s| s.to_string()),
            "stream_bytes": self.stream_bytes,
            "stream_truncated": self.truncated,
        })
    }

    /// `turn t12 ended: jobs j7,j8 stop ok cost 0.0021 USD tools 5 (Bash 3, Read 2)`.
    fn summary(&self) -> String {
        let cost = self
            .cost
            .map_or_else(|| "unknown".to_owned(), |c| format!("{c:.4} USD"));
        let tools = if self.tools.is_empty() {
            "0".to_owned()
        } else {
            let each: Vec<String> = self.tools.iter().map(|(n, c)| format!("{n} {c}")).collect();
            format!("{} ({})", self.tool_calls(), each.join(", "))
        };
        format!(
            "turn {} ended: jobs {} stop {} cost {cost} tools {tools}",
            self.id,
            self.jobs.join(","),
            self.stop
        )
    }
}

/// A tool name as Claude Code writes them (`Bash`, `mcp__server__tool`): never free text.
fn tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(dir: &Path, caps: &ChildCaps) -> Records {
        Records::new(dir, 0o600, caps)
    }

    fn plan() -> Plan {
        Plan {
            model: "haiku".to_owned(),
            tools: "Bash".to_owned(),
            max_turns: 8,
        }
    }

    #[test]
    fn streams_are_bounded_and_only_the_latest_are_kept() {
        let dir = std::env::temp_dir().join(format!("crew-records-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let caps = ChildCaps {
            turn_stream_max_bytes: 100,
            turn_streams_keep: 2,
            ..ChildCaps::default()
        };
        let r = records(&dir, &caps);
        for n in 1..=4u64 {
            let mut log = r.start(format!("t{n}"), 42, &["j1".to_owned()], &plan(), n);
            for _ in 0..5 {
                let line = br#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#;
                let event: Value = serde_json::from_slice(line).expect("json");
                log.observe(&r, line, Some(&event));
            }
            log.end("ok", Some(0.001), n + 1);
            r.write(log, None);
        }
        let stream = fs::read_to_string(dir.join("turns/t4.jsonl")).expect("stream");
        let lines: Vec<&str> = stream.lines().collect();
        assert_eq!(lines.len(), 2, "one event fits in 100 bytes, then the marker: {stream}");
        let marker: Value = serde_json::from_str(lines[1]).expect("json");
        assert_eq!(
            (marker["type"].as_str(), marker["turn"].as_str()),
            (Some("truncated"), Some("t4"))
        );
        let mut names: Vec<String> = fs::read_dir(dir.join("turns"))
            .expect("dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["t3.jsonl", "t4.jsonl"], "the two latest");
        let log = fs::read_to_string(r.log_path()).expect("log");
        let last: Value = serde_json::from_str(log.lines().last().expect("line")).expect("json");
        assert_eq!(last["tools"]["Bash"], 5, "counted past the stream's bound");
        assert_eq!(last["stream_truncated"], true);
        assert_eq!(r.highest_turn(), 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_log_rotates_keeping_log_keep_files() {
        let dir = std::env::temp_dir().join(format!("crew-records-rotate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let caps = ChildCaps {
            log_max_bytes: 300,
            log_keep: 2,
            ..ChildCaps::default()
        };
        let r = records(&dir, &caps);
        for n in 1..=12u64 {
            let mut log = r.start(format!("t{n}"), 42, &["j1".to_owned()], &plan(), n);
            log.end("ok", None, n);
            r.write(log, None);
        }
        let log = r.log_path();
        assert!(fs::metadata(&log).expect("log").len() < 1000);
        assert!(journal::rotated(&log, 1).exists() && journal::rotated(&log, 2).exists());
        assert!(!journal::rotated(&log, 3).exists(), "log_keep 2");
        let last = fs::read_to_string(&log).expect("log");
        assert!(last.contains("\"turn\":\"t12\""), "{last}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn odd_tool_names_are_not_copied() {
        let dir = std::env::temp_dir().join(format!("crew-records-names-{}", std::process::id()));
        let r = records(&dir, &ChildCaps::default());
        let mut log = r.start("t1".to_owned(), 1, &[], &plan(), 0);
        let event = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "Read the secret plan"},
            {"type": "tool_use", "name": "mcp__crewwire__crewwire_show"},
            {"type": "text", "text": "Bash"}
        ]}});
        log.observe(&r, event.to_string().as_bytes(), Some(&event));
        assert_eq!(
            log.summary(),
            "turn t1 ended: jobs  stop unknown cost unknown tools 2 (? 1, mcp__crewwire__crewwire_show 1)"
        );
        drop(log);
        let _ = fs::remove_dir_all(&dir);
    }
}
