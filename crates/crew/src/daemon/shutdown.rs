//! The daemon's stop on SIGTERM or SIGINT (`platform::shutdown_flag`).
//!
//! The first signal stops new deliveries (no more waits, stores or hand-offs) and lets the
//! child's current turn finish for up to `DRAIN`; a second one cuts that wait short. Either way the
//! child is then stopped through its usual path, the jobs of its turns get a receipt that says
//! what is known (`handoff::Handoff::shut_down`), and the daemon exits 0, which a service manager
//! counts as a clean stop. The `/bin/sh` guard of the child stays for what no handler can catch
//! (SIGKILL).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use crew::platform;

/// How long a stop waits for the child's current turn, at most. With the child's stop (up to 15 s)
/// and the last receipts (`SETTLE`) it stays within systemd's default `TimeoutStopSec` of 90 s.
pub const DRAIN: Duration = Duration::from_secs(60);
/// How often a wait (the long poll, a retry's backoff, the drain) looks at the flag, so a signal
/// is acted on within about this long.
pub const SLICE: Duration = Duration::from_millis(500);
/// Each request of the stop (peeks and receipts of the jobs of a turn) ends within this; a retried
/// one takes up to three times as long.
pub const REQUEST_LIMIT: Duration = Duration::from_secs(3);
/// No new request of the stop starts after this: the jobs left are recorded in their sidecars
/// only, and the next run reports them.
pub const SETTLE: Duration = Duration::from_secs(5);

/// The stop signals seen so far.
pub struct Shutdown {
    flag: Arc<AtomicBool>,
    seen: AtomicU32,
}

impl Shutdown {
    /// Catches SIGTERM and SIGINT from now on; when that cannot be done, a stop ends the daemon at
    /// once, as it did before (the child's guard then ends the child).
    pub fn install() -> Self {
        let flag = platform::shutdown_flag().unwrap_or_else(|e| {
            eprintln!("crew: daemon: cannot catch SIGTERM and SIGINT ({e}); a stop ends the daemon at once");
            Arc::new(AtomicBool::new(false))
        });
        Self::with(flag)
    }

    fn with(flag: Arc<AtomicBool>) -> Self {
        Self {
            flag,
            seen: AtomicU32::new(0),
        }
    }

    /// How many signals came. The handler only sets the flag, so this takes it back to false and
    /// counts it: two signals between two looks count as one.
    pub fn requests(&self) -> u32 {
        if self.flag.swap(false, Ordering::SeqCst) {
            self.seen.fetch_add(1, Ordering::SeqCst).saturating_add(1)
        } else {
            self.seen.load(Ordering::SeqCst)
        }
    }

    pub fn requested(&self) -> bool {
        self.requests() > 0
    }
}

/// What the drain does next.
#[derive(Debug, PartialEq, Eq)]
pub enum Drain {
    /// The child's turn still runs, within `DRAIN`: look again after `SLICE`.
    Wait,
    /// No turn runs (any more): stop now.
    Idle,
    /// A second signal came: stop the child now, its turn unfinished.
    Cut,
    /// `DRAIN` ran out with the turn still running.
    TimedOut,
}

/// The drain's decision after `waited`, with `signals` seen and a turn running when `busy`.
pub fn decide(signals: u32, waited: Duration, busy: bool) -> Drain {
    if !busy {
        Drain::Idle
    } else if signals >= 2 {
        Drain::Cut
    } else if waited >= DRAIN {
        Drain::TimedOut
    } else {
        Drain::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_are_counted_each_time_the_flag_is_set_again() {
        let flag = Arc::new(AtomicBool::new(false));
        let shutdown = Shutdown::with(Arc::clone(&flag));
        assert_eq!(shutdown.requests(), 0);
        assert!(!shutdown.requested());
        flag.store(true, Ordering::SeqCst);
        assert_eq!(shutdown.requests(), 1);
        assert_eq!(shutdown.requests(), 1, "looking again counts nothing new");
        assert!(shutdown.requested());
        flag.store(true, Ordering::SeqCst);
        assert_eq!(shutdown.requests(), 2, "a second signal");
        assert!(!flag.load(Ordering::SeqCst), "taken back for the next one");
    }

    #[test]
    fn the_drain_waits_for_a_running_turn_until_a_second_signal_or_its_limit() {
        let s = Duration::from_secs;
        assert_eq!(decide(1, s(0), false), Drain::Idle, "no turn: stop at once");
        assert_eq!(decide(2, s(0), false), Drain::Idle);
        assert_eq!(decide(1, s(0), true), Drain::Wait);
        assert_eq!(decide(1, s(59), true), Drain::Wait);
        assert_eq!(decide(1, DRAIN, true), Drain::TimedOut);
        assert_eq!(decide(2, s(1), true), Drain::Cut);
        assert_eq!(decide(3, s(1), true), Drain::Cut);
        assert_eq!(DRAIN, s(60));
    }
}
