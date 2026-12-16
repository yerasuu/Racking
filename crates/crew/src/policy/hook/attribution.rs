//! Which turn of the daemon's unattended child a hook call belongs to (task #126), for the audit
//! line: the daemon sets `CREW_TURN` and `CREW_JOBS` in the child's environment when it starts it,
//! and, since one child runs several turns, writes the turn it runs now to `CHILD_TURN_FILE` in
//! its state directory before it writes that turn into the child's stdin. The file wins while it
//! names the same child (its `first` is the child's `CREW_TURN`); otherwise the environment speaks.
//!
//! Attribution only: nothing here allows or denies anything. Values that are not turn and job ids
//! are dropped, so neither the environment nor the file can put text into the audit log.

use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::client::{hex, job_id};
use crate::policy::journal::Attribution;

/// The id of the child's first turn, set by the daemon (`config::child_env`).
pub const TURN_VAR: &str = "CREW_TURN";
/// The comma-separated job ids of that turn.
pub const JOBS_VAR: &str = "CREW_JOBS";
/// Job ids kept per turn; a turn names one job today.
const JOBS_MAX: usize = 50;
/// The current-turn file is a few hundred bytes; anything bigger is not the daemon's.
const FILE_MAX: u64 = 16 * 1024;
/// Hex digits of the command's SHA-256 kept in the line.
const HASH_HEX: usize = 12;

/// The turn the child runs now (`CHILD_TURN_FILE`).
#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct CurrentTurn {
    /// The turn the child was started for: its `CREW_TURN`.
    pub first: String,
    pub turn: String,
    pub jobs: Vec<String>,
    /// The child's pid.
    pub pid: u32,
    /// Unix seconds.
    pub started: u64,
}

/// Whether `id` is a turn id, `t` and 1 to 19 digits.
#[must_use]
pub fn turn_id(id: &str) -> bool {
    id.strip_prefix('t')
        .is_some_and(|d| (1..=19).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
}

/// The job ids of a comma-separated list, or `None` when any of them is not one.
fn job_list<'a>(ids: impl Iterator<Item = &'a str>) -> Option<String> {
    let ids: Vec<&str> = ids.take(JOBS_MAX + 1).collect();
    let good = !ids.is_empty() && ids.len() <= JOBS_MAX && ids.iter().all(|id| job_id(id).is_ok());
    good.then(|| ids.join(","))
}

/// The current-turn file, when it is a small plain file that parses.
#[must_use]
pub fn read_current(path: &Path) -> Option<CurrentTurn> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > FILE_MAX {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(FILE_MAX)
        .read_to_string(&mut text)
        .ok()?;
    serde_json::from_str(&text).ok()
}

/// The first `HASH_HEX` hex digits of the SHA-256 of `text`.
#[must_use]
pub fn short_sha256(text: &str) -> String {
    let mut digest = hex(&Sha256::digest(text.as_bytes()));
    digest.truncate(HASH_HEX);
    digest
}

/// The attribution of one hook call of the unattended child: `env_turn` and `env_jobs` are the
/// child's `CREW_TURN` and `CREW_JOBS`, `current` the daemon's current-turn file, `stdin` the hook
/// input (for a Bash command's hash).
#[must_use]
pub fn attribution(env_turn: Option<&OsStr>, env_jobs: Option<&OsStr>, current: &Path, stdin: &str) -> Attribution {
    let env_turn = env_turn.and_then(OsStr::to_str).filter(|t| turn_id(t));
    let env_jobs = env_jobs.and_then(OsStr::to_str).and_then(|j| job_list(j.split(',')));
    let file = env_turn
        .and_then(|first| read_current(current).filter(|c| c.first == first))
        .filter(|c| turn_id(&c.turn));
    let (turn, jobs) = match file {
        Some(c) => (Some(c.turn.clone()), job_list(c.jobs.iter().map(String::as_str))),
        None => (env_turn.map(str::to_owned), env_jobs),
    };
    let input: Option<Value> = serde_json::from_str(stdin).ok();
    let command_sha256 = input
        .as_ref()
        .filter(|v| v["tool_name"] == "Bash")
        .and_then(|v| v["tool_input"]["command"].as_str())
        .map(short_sha256);
    Attribution {
        turn,
        jobs,
        command_sha256,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_only_and_the_current_turn_of_the_same_child_wins() {
        let dir = std::env::temp_dir().join(format!("crew-attribution-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("daemon-turn.json");
        let bash = r#"{"tool_name":"Bash","tool_input":{"command":"ls -la"}}"#;
        let os = |s: &str| Some(OsStr::new(s).to_owned());
        let got = attribution(os("t3").as_deref(), os("j7,j8").as_deref(), &file, bash);
        assert_eq!(
            got,
            Attribution {
                turn: Some("t3".to_owned()),
                jobs: Some("j7,j8".to_owned()),
                command_sha256: Some(short_sha256("ls -la")),
            }
        );
        assert_eq!(short_sha256("ls -la").len(), 12);
        let current = |first: &str| CurrentTurn {
            first: first.to_owned(),
            turn: "t5".to_owned(),
            jobs: vec!["j9".to_owned()],
            pid: 1,
            started: 0,
        };
        std::fs::write(&file, serde_json::to_string(&current("t3")).expect("json")).expect("write");
        let read = r#"{"tool_name":"Read","tool_input":{"file_path":"/x"}}"#;
        let got = attribution(os("t3").as_deref(), os("j7").as_deref(), &file, read);
        assert_eq!(
            (got.turn.as_deref(), got.jobs.as_deref(), got.command_sha256),
            (Some("t5"), Some("j9"), None),
            "a later turn of the same child"
        );
        std::fs::write(&file, serde_json::to_string(&current("t4")).expect("json")).expect("write");
        let got = attribution(os("t3").as_deref(), os("j7").as_deref(), &file, read);
        assert_eq!(got.turn.as_deref(), Some("t3"), "another child's file is ignored");
        // Text that is not an id never reaches the line.
        let got = attribution(os("t3; rm").as_deref(), os("j7,title").as_deref(), &file, "{");
        assert_eq!(got, Attribution::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
