//! What the daemon tells its service manager and how it ends for it.
//!
//! `Notify`: the `sd_notify` protocol by hand (`platform::notify_service`, no dependency): with
//! `NOTIFY_SOCKET` set (a unit with `Type=notify`), `EXTEND_TIMEOUT_USEC` while it waits for the
//! server at start, `READY=1` once the spool is open, then `WATCHDOG=1` every loop pass, so
//! `WatchdogSec=` restarts a daemon whose loop stopped coming round, and `STOPPING=1` when a stop
//! signal starts its drain (`shutdown`), which still sends `WATCHDOG=1`. Without the variable it
//! sends nothing.
//!
//! `Failure`: the exit code, so `Restart=on-failure` with `RestartPreventExitStatus=1` restarts
//! what may heal (`EXIT_TEMPFAIL`, 75) and leaves to the owner what will not (`EXIT_FATAL`, 1).
//! After an update (`EXIT_UPDATED`, 10) the same rule starts the new binary.

use std::ffi::OsString;
use std::time::Duration;

use crew::client::CrewError;
use crew::platform;

/// The variable a service manager sets to the socket it listens on.
const SOCKET_VAR: &str = "NOTIFY_SOCKET";
/// How much longer the start may take, asked before each attempt to reach the server at start: a
/// machine often boots before its network, and the start must not time out meanwhile. More than
/// one request can take with its retries (`HTTP_TIMEOUT`).
const START_EXTEND: Duration = Duration::from_secs(300);
/// Every request of the daemon ends within this: longer than the server's wait (55 s), shorter
/// than the unit's `WatchdogSec=120` and than the child's turn limit (`child::TURN_SECS`).
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(75);

/// Exit code of a failure the owner must fix: 401, 403, a server without receipts or deliveries,
/// running as root, another daemon holding the lock. `RestartPreventExitStatus=1` keeps it down.
pub const EXIT_FATAL: u8 = 1;
/// `EX_TEMPFAIL` of sysexits.h: a local failure that may heal (a full disk while spooling, an odd
/// server id, an unreadable directory, a lock that cannot be taken), restarted by `on-failure`.
pub const EXIT_TEMPFAIL: u8 = 75;

/// The exit after an update the daemon applied (`autoupdate`), under a service manager: not 0,
/// so `Restart=on-failure` starts the new binary, and not 75, so the log tells it from a failure.
pub const EXIT_UPDATED: u8 = 10;

/// Whether a service manager runs the daemon and restarts it on a non-zero exit: systemd sets
/// `INVOCATION_ID` for every unit it starts (and `NOTIFY_SOCKET` for `Type=notify`). Otherwise
/// the daemon starts the new binary itself after an update.
pub fn supervised() -> bool {
    ["INVOCATION_ID", SOCKET_VAR]
        .into_iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

/// Why `Daemon::run` ended, and with which exit code.
#[derive(Debug)]
pub struct Failure {
    pub error: CrewError,
    pub code: u8,
}

impl Failure {
    /// One the owner must fix, whatever its kind.
    pub fn fatal(error: CrewError) -> Self {
        Self {
            error,
            code: EXIT_FATAL,
        }
    }
}

impl From<CrewError> for Failure {
    /// A usage error stays 2, a 401 or 403 is fatal, and anything else may heal by itself.
    fn from(error: CrewError) -> Self {
        let code = match &error {
            CrewError::Usage(_) => 2,
            CrewError::Api { status: 401 | 403, .. } => EXIT_FATAL,
            CrewError::Api { .. } | CrewError::Transport(_) | CrewError::Local(_) | CrewError::Unmet(_) => {
                EXIT_TEMPFAIL
            }
        };
        Self { error, code }
    }
}

/// The `sd_notify` side of the daemon.
pub struct Notify {
    socket: Option<OsString>,
    /// A failed send is reported once, not every pass.
    warned: bool,
}

impl Notify {
    pub fn from_env() -> Self {
        Self::at(std::env::var_os(SOCKET_VAR))
    }

    fn at(socket: Option<OsString>) -> Self {
        Self {
            socket: socket.filter(|s| !s.is_empty()),
            warned: false,
        }
    }

    /// Still starting: the server is not reachable yet.
    pub fn starting(&mut self) {
        self.send(&format!("EXTEND_TIMEOUT_USEC={}", START_EXTEND.as_micros()));
    }

    pub fn ready(&mut self) {
        self.send("READY=1");
    }

    /// One loop pass came round.
    pub fn alive(&mut self) {
        self.send("WATCHDOG=1");
    }

    /// A stop signal came: the daemon drains, then exits.
    pub fn stopping(&mut self) {
        self.send("STOPPING=1");
    }

    fn send(&mut self, message: &str) {
        let Some(socket) = &self.socket else {
            return;
        };
        if let Err(e) = platform::notify_service(socket, message)
            && !self.warned
        {
            self.warned = true;
            eprintln!("crew: daemon: cannot notify the service manager ({e}); a unit with Type=notify will not see it");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_401_403_are_fatal_among_errors_and_local_ones_are_restartable() {
        let api = |status| CrewError::Api {
            status,
            code: "x".to_owned(),
            message: String::new(),
            hint: String::new(),
        };
        let code = |e: CrewError| Failure::from(e).code;
        assert_eq!(code(api(401)), EXIT_FATAL);
        assert_eq!(code(api(403)), EXIT_FATAL);
        assert_eq!(code(api(409)), EXIT_TEMPFAIL);
        assert_eq!(
            code(CrewError::Local("No space left on device".to_owned())),
            EXIT_TEMPFAIL
        );
        assert_eq!(code(CrewError::Transport("reset".to_owned())), EXIT_TEMPFAIL);
        assert_eq!(code(CrewError::Usage("x".to_owned())), 2);
        assert_eq!(Failure::fatal(CrewError::Local("root".to_owned())).code, EXIT_FATAL);
        assert_eq!(EXIT_TEMPFAIL, 75, "EX_TEMPFAIL, which the unit does not prevent");
        assert_eq!(
            EXIT_UPDATED, 10,
            "restarted by on-failure, told apart from 1, 2, 3, 75 and 86"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_notify_datagrams_reach_a_fake_socket_and_nothing_is_sent_without_one() {
        use std::os::unix::net::UnixDatagram;
        let dir = std::env::temp_dir().join(format!("crew-sd-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("notify.sock");
        let server = UnixDatagram::bind(&path).expect("bind");
        server.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let mut notify = Notify::at(Some(path.clone().into_os_string()));
        notify.starting();
        notify.ready();
        notify.alive();
        notify.stopping();
        let mut got = Vec::new();
        for _ in 0..4 {
            let mut buf = [0u8; 256];
            let n = server.recv(&mut buf).expect("datagram");
            got.push(String::from_utf8_lossy(&buf[..n]).into_owned());
        }
        assert_eq!(
            got,
            ["EXTEND_TIMEOUT_USEC=300000000", "READY=1", "WATCHDOG=1", "STOPPING=1"]
        );
        assert!(!notify.warned);
        let mut gone = Notify::at(Some(dir.join("gone.sock").into_os_string()));
        gone.alive();
        assert!(gone.warned, "a missing socket is reported once");
        let mut none = Notify::at(Some(OsString::new()));
        none.ready();
        assert!(none.socket.is_none() && !none.warned);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
