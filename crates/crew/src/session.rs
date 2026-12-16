//! `crew session register|unregister`: the registry of this user's Claude Code sessions that
//! `crew daemon` hands jobs to. A `SessionStart` hook registers the session it runs in, a
//! `SessionEnd` hook removes it; the daemon prunes what a crash left behind.
//!
//! One file per session, `<config dir>/sessions/<pid>.json` (directory 700, file 600, written
//! atomically), holding the session's inbox socket, its token, its working directory, its pid
//! and when it registered. The token comes from the hook's environment only: it is never an
//! argument, never printed and never logged, and nothing here derives `Debug`, so it cannot
//! leak through a `{:?}`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crew::client::{CrewError, Result, local};
use crew::policy::journal;

use crew::platform::{self, usable_socket};

use crate::listen::{SOCKET_VAR, TOKEN_VAR};
use crate::mode_cmd::is_claude_code;

/// An entry older than this is dropped even if its process seems alive: by then the pid has
/// likely been reused, and a session that really lives that long registers again on resume.
pub const MAX_AGE_SECS: u64 = 7 * 24 * 3600;
/// How far up the process tree `register` looks for Claude Code above the hook's shell.
const ANCESTORS: usize = 16;

#[derive(Serialize, Deserialize)]
pub struct Session {
    pub pid: u32,
    pub socket: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub cwd: PathBuf,
    /// Unix seconds.
    pub started: u64,
}

pub fn dir(config_dir: &Path) -> PathBuf {
    config_dir.join(crew::layout::SESSIONS_DIR)
}

fn entry_path(config_dir: &Path, pid: u32) -> PathBuf {
    dir(config_dir).join(format!("{pid}.json"))
}

/// `crew session register [--pid PID]`, from a `SessionStart` hook.
pub fn register(config_dir: &Path, pid: Option<u32>) -> Result<()> {
    let socket = std::env::var_os(SOCKET_VAR)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            CrewError::Usage(format!(
                "no session inbox: {SOCKET_VAR} is not set (run crew session register from a Claude Code \
                 SessionStart hook)"
            ))
        })?;
    let token = std::env::var(TOKEN_VAR).ok().filter(|t| !t.is_empty());
    if platform::INBOX_NEEDS_TOKEN && token.is_none() {
        return Err(CrewError::Usage(format!(
            "on Windows the session's pipe needs its token ({TOKEN_VAR}): run crew session register from that \
             session's hook"
        )));
    }
    if let Err(why) = usable_socket(&socket, own_uid()) {
        return Err(CrewError::Local(format!(
            "the session inbox {} is not usable ({why}); nothing registered",
            socket.display()
        )));
    }
    let pid = match pid {
        Some(p) => p,
        None => session_pid()?,
    };
    let cwd = std::env::current_dir().map_err(|e| local("read the current directory", e))?;
    let entry = Session {
        pid,
        socket,
        token,
        cwd,
        started: journal::now(),
    };
    crate::daemon::create_private_dir(&dir(config_dir))?;
    let text = serde_json::to_string(&entry).map_err(|e| local("encode the session entry", e))?;
    journal::write_private(&entry_path(config_dir, pid), &text).map_err(CrewError::Local)?;
    // Best effort: a stale entry left by a crash goes now rather than at the daemon's next look.
    let _ = live(config_dir, own_uid(), journal::now());
    Ok(())
}

/// `crew session unregister [--pid PID]`, from a `SessionEnd` hook. Nothing to do is fine.
pub fn unregister(config_dir: &Path, pid: Option<u32>) -> Result<()> {
    let pid = match pid {
        Some(p) => p,
        None => session_pid()?,
    };
    let path = entry_path(config_dir, pid);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(local(&format!("remove {}", path.display()), e)),
    }
}

/// The pid that names this session: the nearest Claude Code process above this one (the hook
/// runs through a shell that exits at once), else the parent. Only Linux can read the process
/// tree; elsewhere `platform::parent_pid` ends the walk at once, so it is the parent (macOS), or
/// `platform::own_parent` asks for `--pid` (Windows).
fn session_pid() -> Result<u32> {
    let parent = platform::own_parent()?;
    let mut pid = parent;
    for _ in 0..ANCESTORS {
        if pid <= 1 {
            break;
        }
        if is_claude_code(&platform::process_args(pid)) {
            return Ok(pid);
        }
        match platform::parent_pid(pid) {
            Some(p) => pid = p,
            None => break,
        }
    }
    Ok(parent)
}

pub fn own_uid() -> Option<u32> {
    platform::effective_uid()
}

/// Every usable session, after removing the entries that are not: a dead pid, a file or process
/// or socket of another uid, a socket that is gone, a damaged file, or an entry older than
/// `MAX_AGE_SECS`. Returns the sessions and, for the log, each removed pid (file name) with why.
pub fn live(config_dir: &Path, uid: Option<u32>, now: u64) -> (Vec<Session>, Vec<(String, &'static str)>) {
    let mut sessions = Vec::new();
    let mut pruned = Vec::new();
    let Ok(entries) = fs::read_dir(dir(config_dir)) else {
        return (sessions, pruned);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        // Temp files of `write_private` in flight, or left by a crash: not entries.
        if name.starts_with('.') {
            continue;
        }
        match check(&path, &name, uid, now) {
            Ok(s) => sessions.push(s),
            Err(why) => {
                if fs::remove_file(&path).is_ok() {
                    pruned.push((name, why));
                }
            }
        }
    }
    (sessions, pruned)
}

/// Whether the entry at `path` (file name `name`) is a session the daemon may write to.
fn check(path: &Path, name: &str, uid: Option<u32>, now: u64) -> std::result::Result<Session, &'static str> {
    let meta = fs::symlink_metadata(path).map_err(|_| "unreadable")?;
    if !meta.is_file() {
        return Err("not a regular file");
    }
    // Windows files have no uid or mode here: their entries go by the profile's ACL.
    if let Some(owner) = platform::file_uid(&meta)
        && uid.is_some_and(|u| u != owner)
    {
        return Err("owned by another user");
    }
    if platform::file_mode(&meta).is_some_and(|m| m & 0o077 != 0) {
        return Err("readable by others");
    }
    let pid: u32 = name
        .strip_suffix(".json")
        .and_then(|p| p.parse().ok())
        .ok_or("not named PID.json")?;
    let text = fs::read_to_string(path).map_err(|_| "unreadable")?;
    let session: Session = serde_json::from_str(&text).map_err(|_| "damaged")?;
    if session.pid != pid {
        return Err("damaged");
    }
    if now.saturating_sub(session.started) > MAX_AGE_SECS {
        return Err("too old");
    }
    platform::process_alive(pid, uid)?;
    usable_socket(&session.socket, uid)?;
    Ok(session)
}

/// The session to hand jobs to: the newest one working in `workdir` (the worker's folder), else
/// the newest of all. Paths compare after resolving links, so `/home/me/w` and a link to it match.
pub fn choose<'a>(sessions: &'a [Session], workdir: Option<&Path>) -> Option<&'a Session> {
    let canonical = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let workdir = workdir.map(canonical);
    let newest = |list: &mut dyn Iterator<Item = &'a Session>| list.max_by_key(|s| (s.started, s.pid));
    workdir
        .and_then(|w| newest(&mut sessions.iter().filter(|s| canonical(&s.cwd) == w)))
        .or_else(|| newest(&mut sessions.iter()))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("crew-session-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            crate::daemon::create_private_dir(&dir(&root)).expect("dir");
            Self(root)
        }

        fn write(&self, session: &Session) -> PathBuf {
            let path = entry_path(&self.0, session.pid);
            journal::write_private(&path, &serde_json::to_string(session).expect("json")).expect("write");
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn session(pid: u32, socket: &Path, cwd: &str, started: u64) -> Session {
        Session {
            pid,
            socket: socket.to_path_buf(),
            token: Some("secret-token".to_owned()),
            cwd: PathBuf::from(cwd),
            started,
        }
    }

    /// A pid that ran and is gone: a child that exited and was reaped.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().expect("true");
        let pid = child.id();
        child.wait().expect("reap");
        pid
    }

    #[test]
    fn live_keeps_good_entries_and_prunes_dead_old_foreign_and_socketless_ones() {
        let d = Dir::new("prune");
        let sock = d.0.join("s.sock");
        let _listener = UnixListener::bind(&sock).expect("bind");
        let now = journal::now();
        let me = std::process::id();
        let uid = own_uid();
        let good = d.write(&session(me, &sock, "/w", now));
        assert_eq!(fs::metadata(&good).expect("meta").permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(dir(&d.0)).expect("meta").permissions().mode() & 0o777,
            0o700
        );
        d.write(&session(dead_pid(), &sock, "/w", now));
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("sleep");
        d.write(&session(child.id(), &d.0.join("gone.sock"), "/w", now));
        let old = 1;
        d.write(&session(old, &sock, "/w", now - MAX_AGE_SECS - 1));
        fs::write(dir(&d.0).join("77.json"), "{").expect("damaged");
        fs::set_permissions(dir(&d.0).join("77.json"), fs::Permissions::from_mode(0o600)).expect("chmod");

        let (kept, pruned) = live(&d.0, uid, now);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(kept.iter().map(|s| s.pid).collect::<Vec<_>>(), [me]);
        let mut why: Vec<&str> = pruned.iter().map(|(_, w)| *w).collect();
        why.sort_unstable();
        assert_eq!(why, ["damaged", "process gone", "socket gone", "too old"]);
        assert_eq!(
            fs::read_dir(dir(&d.0)).expect("dir").count(),
            1,
            "pruned files are gone"
        );
    }

    #[test]
    fn another_uid_or_loose_permissions_are_pruned() {
        let d = Dir::new("uid");
        let sock = d.0.join("s.sock");
        let _listener = UnixListener::bind(&sock).expect("bind");
        let now = journal::now();
        let path = d.write(&session(std::process::id(), &sock, "/w", now));
        let other = own_uid().map(|u| u + 1);
        assert!(matches!(
            check(&path, &format!("{}.json", std::process::id()), other, now),
            Err("owned by another user")
        ));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(matches!(
            check(&path, &format!("{}.json", std::process::id()), own_uid(), now),
            Err("readable by others")
        ));
        assert!(matches!(usable_socket(&sock, other), Err("socket of another user")));
        assert!(matches!(usable_socket(&d.0, own_uid()), Err("not a socket")));
        assert!(matches!(
            usable_socket(Path::new("rel.sock"), own_uid()),
            Err("socket path not absolute")
        ));
    }

    #[test]
    fn choose_prefers_the_worker_folder_then_the_newest() {
        let sock = Path::new("/s");
        let sessions = [
            session(10, sock, "/work", 100),
            session(11, sock, "/elsewhere", 300),
            session(12, sock, "/work", 200),
        ];
        assert_eq!(choose(&sessions, Some(Path::new("/work"))).map(|s| s.pid), Some(12));
        assert_eq!(choose(&sessions, Some(Path::new("/none"))).map(|s| s.pid), Some(11));
        assert_eq!(choose(&sessions, None).map(|s| s.pid), Some(11));
        assert!(choose(&[], None).is_none());
    }
}
