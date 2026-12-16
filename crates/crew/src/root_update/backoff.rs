//! How often root's updater may act: at most one update per `AFTER_SUCCESS_SECS`, and nothing for
//! `AFTER_FAILURE_SECS` after a failed attempt. The record is root's (`ROOT_UPDATE_DIR`, root:root
//! 755, the file 644), outside the worker's state directory, so the worker can read how the last
//! attempt went but cannot reset the wait by deleting or replacing the file.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crew::client::{CrewError, Result};
use crew::layout::Trust;
use crew::policy::journal;

pub(crate) const AFTER_SUCCESS_SECS: u64 = 600;
pub(crate) const AFTER_FAILURE_SECS: u64 = 3600;

/// The last attempt. Written with `ok = false` before anything is downloaded, so an attempt cut
/// short (a crash, a timeout of the unit) counts as a failure.
#[derive(Serialize, Deserialize)]
pub(crate) struct State {
    pub(crate) last_attempt: u64,
    pub(crate) ok: bool,
    pub(crate) version: String,
    pub(crate) result: String,
}

/// From when the next attempt may run; `None`: now. A clock set back does not shorten the wait.
pub(crate) fn next_allowed(state: Option<&State>) -> Option<u64> {
    let s = state?;
    let wait = if s.ok { AFTER_SUCCESS_SECS } else { AFTER_FAILURE_SECS };
    Some(s.last_attempt.saturating_add(wait))
}

/// The record at `path`, which must pass the root-file check (`trust`) first.
///
/// # Errors
///
/// The file fails that check or cannot be read. A damaged record is an attempt that failed just
/// now: root wrote it, so damage means something went wrong.
pub(crate) fn read(path: &Path, trust: &Trust, now: u64) -> Result<Option<State>> {
    if let Some(why) = trust.check(path) {
        return Err(CrewError::Local(format!(
            "the root updater's record cannot be trusted: {why}"
        )));
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CrewError::Local(format!("cannot read {}: {e}", path.display()))),
    };
    Ok(Some(serde_json::from_str(&text).unwrap_or_else(|e| State {
        last_attempt: now,
        ok: false,
        version: String::new(),
        result: format!("the previous record was damaged ({e})"),
    })))
}

/// Replaces the record (atomically, mode 644).
///
/// # Errors
///
/// It cannot be written.
pub(crate) fn write(path: &Path, state: &State) -> Result<()> {
    let text = serde_json::to_string(state).map_err(|e| CrewError::Local(e.to_string()))?;
    journal::write_atomic(path, &format!("{text}\n"), 0o644).map_err(CrewError::Local)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(at: u64, ok: bool) -> State {
        State {
            last_attempt: at,
            ok,
            version: "0.3.0".to_owned(),
            result: String::new(),
        }
    }

    #[test]
    fn ten_minutes_after_an_update_an_hour_after_a_failure() {
        assert_eq!(next_allowed(None), None);
        assert_eq!(next_allowed(Some(&state(1000, true))), Some(1600));
        assert_eq!(next_allowed(Some(&state(1000, false))), Some(4600));
        assert_eq!(next_allowed(Some(&state(u64::MAX, false))), Some(u64::MAX));
    }

    #[cfg(unix)]
    #[test]
    fn the_record_survives_and_a_damaged_one_counts_as_a_failure() {
        let dir = std::env::temp_dir().join(format!("crew-root-update-backoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("state.json");
        let trust = Trust::OwnerPrivate;
        assert!(read(&path, &trust, 5).expect("none").is_none());
        write(&path, &state(1000, true)).expect("write");
        let back = read(&path, &Trust::OwnerPrivate, 5);
        // 644 fails the owner-private rule: the check runs before the read.
        assert!(back.is_err(), "the trust check runs first");
        crew::platform::set_mode(&path, 0o600).expect("chmod");
        let back = read(&path, &trust, 5).expect("read").expect("some");
        assert!(back.ok && back.last_attempt == 1000);
        std::fs::write(&path, "{").expect("damage");
        crew::platform::set_mode(&path, 0o600).expect("chmod");
        let damaged = read(&path, &trust, 77).expect("read").expect("some");
        assert!(!damaged.ok && damaged.last_attempt == 77, "{}", damaged.result);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
