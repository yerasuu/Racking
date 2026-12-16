//! The two files the policy keeps next to it: the active profile, written only by
//! `crew policy decide --accept` and read by the hook, and the audit log of every decision.
//! Both are private to the owner (mode 600 on Unix).

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The audit log is rotated once it reaches this size; three old files are kept.
pub const AUDIT_MAX_BYTES: u64 = 1 << 20;
pub const AUDIT_KEEP: u32 = 3;
/// Reasons are cut to this length in the log so a long one cannot carry a job's content.
const REASON_MAX: usize = 300;

pub fn active_path(dir: &Path) -> PathBuf {
    dir.join(crate::layout::ACTIVE_FILE)
}

pub fn audit_path(dir: &Path) -> PathBuf {
    dir.join(crate::layout::AUDIT_LOG)
}

#[must_use]
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The profile a worker is working in, for one accepted task, until `expires_at` (Unix seconds).
#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Active {
    pub job: String,
    pub profile: String,
    pub from: String,
    /// The sender's role as the server set it on the job; absent in files written before the audit
    /// lines carried it, and from a server without the field, so it reads back as `None`.
    #[serde(default)]
    pub from_role: Option<String>,
    pub accepted_at: u64,
    pub expires_at: u64,
}

/// The active profile at `now`, if any. An expired one counts as none.
///
/// # Errors
///
/// A file that exists but cannot be read or parsed: the caller denies, since it cannot tell what
/// the owner's last decision was.
pub fn read_active(path: &Path, now: u64) -> Result<Option<Active>, String> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let active: Active =
        serde_json::from_str(&text).map_err(|e| format!("{} is damaged ({e}); delete it", path.display()))?;
    Ok((active.expires_at > now).then_some(active))
}

/// Replaces the active profile atomically, so the hook never reads half a file.
///
/// # Errors
///
/// The file could not be written.
pub fn write_active(path: &Path, active: &Active) -> Result<(), String> {
    let text = serde_json::to_string(active).map_err(|e| e.to_string())?;
    write_private(path, &text)
}

/// Replaces `path` with `text` atomically (a private temp file renamed over it), mode 600 on Unix.
///
/// # Errors
///
/// The file could not be written.
pub fn write_private(path: &Path, text: &str) -> Result<(), String> {
    write_atomic(path, text, 0o600)
}

/// Replaces `path` with `text` atomically: a temp file created private, synced, given `mode` (Unix
/// permission bits; nothing on Windows) and renamed over `path`.
///
/// # Errors
///
/// The file could not be written.
pub fn write_atomic(path: &Path, text: &str, mode: u32) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let (tmp, mut f) = new_temp(path, &name)?;
        let written = (|| {
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            if mode != 0o600 {
                crate::platform::set_file_mode(&f, mode)?;
            }
            fs::rename(&tmp, path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    };
    write().map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// One temp file per process and write, so two writers never share (and truncate) one.
static WRITES: AtomicU64 = AtomicU64::new(0);

/// A new temp file next to `path`, created exclusively: its name is guessable, and in a directory
/// someone else can write (the worker's, for root) a link planted under that name must never be
/// followed, so an existing name is skipped, never opened.
fn new_temp(path: &Path, name: &str) -> std::io::Result<(PathBuf, File)> {
    let mut last = None;
    for _ in 0..64 {
        let n = WRITES.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()));
        match private(OpenOptions::new().write(true).create_new(true)).open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free temporary name")))
}

/// Ends the active profile; nothing to do when there is none.
///
/// # Errors
///
/// The file exists and could not be removed.
pub fn clear_active(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove {}: {e}", path.display())),
    }
}

fn private(opts: &mut OpenOptions) -> &mut OpenOptions {
    crate::platform::private_mode(opts)
}

/// One line of the audit log. Never a job body, a command line or a token.
pub struct Entry<'a> {
    pub source: &'a str,
    pub decision: &'a str,
    pub job: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub from: Option<&'a str>,
    pub from_role: Option<&'a str>,
    pub tool: Option<&'a str>,
    /// The worker's effective mode when the line was written (`crew mode`); `None` for lines that
    /// do not depend on it.
    pub mode: Option<&'a str>,
    pub reason: &'a str,
    /// Set only on the hook's lines for the daemon's unattended child: which turn and jobs the call
    /// belongs to, and for Bash a short hash of the command (`Attribution`).
    pub child: Option<&'a Attribution>,
}

/// What ties a hook line of the unattended child to the daemon's turn record (`turns.jsonl`) and
/// the turn's raw stream: the turn id, its job ids, and for Bash the first 12 hex digits of the
/// SHA-256 of the command text, so a line can be matched to a `tool_use` of the stream without the
/// log holding the command itself. Ids and a hash only, never content.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Attribution {
    pub turn: Option<String>,
    /// Comma-separated job ids.
    pub jobs: Option<String>,
    pub command_sha256: Option<String>,
}

impl Entry<'_> {
    fn json(&self, at: u64) -> Value {
        let reason: String = self.reason.chars().take(REASON_MAX).collect();
        let mut line = json!({
            "at": at,
            "source": self.source,
            "decision": self.decision,
            "job": self.job,
            "profile": self.profile,
            "from": self.from,
            "from_role": self.from_role,
            "tool": self.tool,
            "mode": self.mode,
            "reason": reason,
        });
        if let Some(a) = self.child {
            line["turn"] = json!(a.turn);
            line["jobs"] = json!(a.jobs);
            if let Some(hash) = &a.command_sha256 {
                line["command_sha256"] = json!(hash);
            }
        }
        line
    }
}

/// Appends `entry` to the log at `path`, rotating it first once it reached `AUDIT_MAX_BYTES`.
///
/// # Errors
///
/// The log could not be written; callers turn an allow into a deny then, so nothing is allowed
/// without a trace.
pub fn audit(path: &Path, entry: &Entry) -> Result<(), String> {
    append(path, &entry.json(now()))
}

/// `audit` for root in a system install, whose log lies in the worker's directory, which the
/// worker can write: never through a link, never into a file the worker does not own, and a new
/// log is created (never through a link) and handed to the worker so it can still append. It does
/// not rotate; the worker's next line does.
///
/// # Errors
///
/// The log could not be written, or is not the worker's plain file.
pub fn audit_for(path: &Path, entry: &Entry, worker_uid: u32) -> Result<(), String> {
    let line = format!("{}\n", entry.json(now()));
    let write = || -> std::io::Result<()> {
        let mut f = match private(OpenOptions::new().append(true).create_new(true)).open(path) {
            Ok(f) => {
                crate::platform::give_to(&f, worker_uid)?;
                f
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(path)?;
                if !meta.is_file() || crate::platform::file_uid(&meta).is_some_and(|u| u != worker_uid) {
                    return Err(std::io::Error::other(format!(
                        "not a plain file of the worker (uid {worker_uid})"
                    )));
                }
                let f = OpenOptions::new().append(true).open(path)?;
                if crate::platform::file_id(&f.metadata()?) != crate::platform::file_id(&meta) {
                    return Err(std::io::Error::other("it was replaced while being opened"));
                }
                f
            }
            Err(e) => return Err(e),
        };
        f.write_all(line.as_bytes())
    };
    write().map_err(|e| format!("cannot write the audit log {}: {e}", path.display()))
}

/// One line of the audit log for `crew root run` (decision #100): who asked, the action and its
/// arguments, how it ended. Never the environment, never the action's output.
pub struct RootEntry<'a> {
    /// `refuse`, `allow` (written before the action runs) or `done`.
    pub decision: &'a str,
    pub action: &'a str,
    /// `KEY=VALUE` as the worker gave them, each cut to `REASON_MAX`.
    pub args: &'a [String],
    /// The login name the action runs for.
    pub user: Option<&'a str>,
    pub job: Option<&'a str>,
    pub from: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub mode: &'a str,
    pub exit: Option<i32>,
    /// `exited`, `signalled`, `timed-out` or `not-configured`, for `done`.
    pub status: Option<&'a str>,
    pub truncated: Option<bool>,
    pub duration_ms: Option<u64>,
    pub reason: &'a str,
}

impl RootEntry<'_> {
    fn json(&self, at: u64) -> Value {
        let cut = |s: &str| s.chars().take(REASON_MAX).collect::<String>();
        json!({
            "at": at,
            "source": "root",
            "decision": self.decision,
            "action": self.action,
            "args": self.args.iter().take(32).map(|a| cut(a)).collect::<Vec<_>>(),
            "user": self.user,
            "job": self.job,
            "from": self.from,
            "profile": self.profile,
            "mode": self.mode,
            "exit": self.exit,
            "status": self.status,
            "truncated": self.truncated,
            "duration_ms": self.duration_ms,
            "reason": cut(self.reason),
        })
    }
}

/// Appends a `crew root` line to the log at `path`, rotating as `audit` does.
///
/// # Errors
///
/// The log could not be written; `crew root run` then runs nothing.
pub fn audit_root(path: &Path, entry: &RootEntry) -> Result<(), String> {
    append(path, &entry.json(now()))
}

fn append(path: &Path, value: &Value) -> Result<(), String> {
    append_bounded(path, value, AUDIT_MAX_BYTES, AUDIT_KEEP, 0o600)
        .map_err(|e| format!("cannot write the audit log {}: {e}", path.display()))
}

/// Appends `value` as one JSON line to the log at `path`, rotating it first once it reached
/// `max_bytes` (`path.1` the newest of `keep` old files, the oldest dropped), the audit log's way.
/// A new file is created private, then given `mode` (Unix permission bits; nothing on Windows),
/// so a reader the mode allows can read it and nobody else ever could.
///
/// # Errors
///
/// The log could not be rotated or written.
pub fn append_bounded(path: &Path, value: &Value, max_bytes: u64, keep: u32, mode: u32) -> std::io::Result<()> {
    let line = format!("{value}\n");
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    if fs::metadata(path).is_ok_and(|m| m.len() >= max_bytes) {
        rotate(path, keep.max(1))?;
    }
    let mut f: File = private(OpenOptions::new().append(true).create(true)).open(path)?;
    if mode != 0o600 {
        crate::platform::set_file_mode(&f, mode)?;
    }
    f.write_all(line.as_bytes())
}

/// `path.N`: the Nth newest rotated copy of a log.
#[must_use]
pub fn rotated(path: &Path, n: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

fn rotate(path: &Path, keep: u32) -> std::io::Result<()> {
    for n in (1..keep).rev() {
        let from = rotated(path, n);
        if from.exists() {
            fs::rename(&from, rotated(path, n + 1))?;
        }
    }
    fs::rename(path, rotated(path, 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::tests::Fixture;

    /// Root's lines in the worker's log: a new log is the worker's, a link or someone else's file is
    /// refused. This test's uid stands for the worker (a real chown needs root).
    #[cfg(unix)]
    #[test]
    fn root_appends_to_the_workers_log_only_through_no_link() {
        use std::os::unix::fs::MetadataExt;
        let f = Fixture::new("audit-for");
        let log = audit_path(&f.conf);
        let me = fs::metadata(&f.conf).expect("dir").uid();
        audit_for(&log, &entry("first"), me).expect("new log");
        audit_for(&log, &entry("second"), me).expect("append");
        let text = fs::read_to_string(&log).expect("log");
        assert_eq!(text.lines().count(), 2, "{text}");
        assert_eq!(fs::metadata(&log).expect("meta").uid(), me);
        let err = audit_for(&log, &entry("x"), me + 1).expect_err("not the worker's");
        assert!(err.contains("not a plain file of the worker"), "{err}");
        let other = f.conf.join("elsewhere.log");
        fs::rename(&log, &other).expect("move");
        std::os::unix::fs::symlink(&other, &log).expect("link");
        assert!(audit_for(&log, &entry("x"), me).is_err(), "never through a link");
        assert_eq!(fs::read_to_string(&other).expect("other").lines().count(), 2);
    }

    /// The temp names are guessable, so links planted under every name this process may pick next
    /// must be skipped, never written through (root writes next to the worker's files).
    #[cfg(unix)]
    #[test]
    fn an_atomic_write_never_follows_a_planted_temp_link() {
        let f = Fixture::new("atomic-links");
        let victim = f.root.join("victim");
        fs::write(&victim, "untouched").expect("victim");
        let target = f.conf.join("state.json");
        let start = WRITES.load(Ordering::Relaxed);
        let planted: Vec<PathBuf> = (start..start + 32)
            .map(|n| f.conf.join(format!(".state.json.{}.{n}.tmp", std::process::id())))
            .collect();
        for link in &planted {
            std::os::unix::fs::symlink(&victim, link).expect("plant");
        }
        write_atomic(&target, "new", 0o644).expect("written past the links");
        assert_eq!(fs::read_to_string(&victim).expect("victim"), "untouched");
        assert_eq!(fs::read_to_string(&target).expect("target"), "new");
        assert!(!fs::symlink_metadata(&target).expect("meta").file_type().is_symlink());
        for link in &planted {
            let _ = fs::remove_file(link);
        }
    }

    fn entry(reason: &str) -> Entry<'_> {
        Entry {
            source: "decide",
            decision: "deny",
            job: Some("j1"),
            profile: None,
            from: Some("linux"),
            from_role: Some("worker"),
            tool: None,
            mode: None,
            reason,
            child: None,
        }
    }

    #[test]
    fn audit_lines_are_json_and_rotate_keeping_three() {
        let f = Fixture::new("audit");
        let log = audit_path(&f.conf);
        audit(&log, &entry("first")).expect("audit");
        let line: Value = serde_json::from_str(fs::read_to_string(&log).expect("read").trim()).expect("json");
        assert_eq!(line["decision"], "deny");
        assert_eq!(line["from_role"], "worker");
        for round in 0..5 {
            fs::write(&log, vec![b'x'; AUDIT_MAX_BYTES as usize]).expect("fill");
            audit(&log, &entry(&format!("round {round}"))).expect("audit");
        }
        assert!(fs::metadata(&log).expect("log").len() < 1000);
        for n in 1..=AUDIT_KEEP {
            assert!(rotated(&log, n).exists(), "{n}");
        }
        assert!(!rotated(&log, AUDIT_KEEP + 1).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&log).expect("log").permissions().mode() & 0o777, 0o600);
        }
    }

    /// The turn records' log: its own size and count, and the mode the layout asks for.
    #[test]
    fn bounded_logs_rotate_by_their_own_limits_and_take_their_mode() {
        let f = Fixture::new("bounded");
        let log = f.conf.join("turns.jsonl");
        for n in 0..10 {
            append_bounded(&log, &json!({"turn": format!("t{n}")}), 40, 2, 0o640).expect("append");
        }
        assert!(rotated(&log, 2).exists() && !rotated(&log, 3).exists());
        assert!(fs::read_to_string(&log).expect("log").contains("t9"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&log).expect("log").permissions().mode() & 0o777, 0o640);
        }
    }

    /// A line of the unattended child carries its turn, jobs and command hash; others do not.
    #[test]
    fn only_the_child_s_lines_carry_attribution() {
        let a = Attribution {
            turn: Some("t3".to_owned()),
            jobs: Some("j7".to_owned()),
            command_sha256: Some("0123456789ab".to_owned()),
        };
        let line = Entry {
            child: Some(&a),
            ..entry("x")
        }
        .json(1);
        assert_eq!(
            (
                line["turn"].as_str(),
                line["jobs"].as_str(),
                line["command_sha256"].as_str()
            ),
            (Some("t3"), Some("j7"), Some("0123456789ab"))
        );
        let plain = entry("x").json(1);
        assert!(plain.get("turn").is_none() && plain.get("command_sha256").is_none());
    }

    #[test]
    fn long_reasons_are_cut() {
        let e = entry(&"x".repeat(5000)).json(1);
        assert_eq!(e["reason"].as_str().expect("reason").len(), REASON_MAX);
    }

    #[test]
    fn active_expires_and_damage_is_an_error() {
        let f = Fixture::new("active");
        let path = active_path(&f.conf);
        assert_eq!(read_active(&path, 10).expect("none"), None);
        let a = Active {
            job: "j1".to_owned(),
            profile: "workdir".to_owned(),
            from: "linux".to_owned(),
            from_role: Some("main".to_owned()),
            accepted_at: 10,
            expires_at: 20,
        };
        write_active(&path, &a).expect("write");
        assert_eq!(read_active(&path, 15).expect("read"), Some(a));
        assert_eq!(read_active(&path, 20).expect("expired"), None);
        fs::write(&path, "{").expect("damage");
        assert!(read_active(&path, 15).is_err());
        clear_active(&path).expect("clear");
        clear_active(&path).expect("clear twice");
    }

    #[test]
    fn active_written_before_from_role_still_loads() {
        let f = Fixture::new("active-old");
        let path = active_path(&f.conf);
        fs::write(
            &path,
            r#"{"job":"j1","profile":"workdir","from":"linux","accepted_at":10,"expires_at":20}"#,
        )
        .expect("write");
        let a = read_active(&path, 15).expect("read").expect("active");
        assert_eq!((a.from.as_str(), a.from_role), ("linux", None));
    }
}
