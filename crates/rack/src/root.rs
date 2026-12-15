//! Runs one root action through `sudo -n` (decision #100): no shell, a clean environment, stdin
//! closed, a timeout that ends it, and output kept up to a cap. What may run, and with which
//! arguments, is `policy::root`'s call; this module only runs the argv it is given.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Where `sudo` may live. Fixed, so no `PATH` from a job or a session picks the program that is
/// handed the action.
pub const SUDO_PATHS: &[&str] = &["/usr/bin/sudo", "/bin/sudo", "/usr/sbin/sudo", "/sbin/sudo"];
/// The only variables the action sees: sudo resets the environment anyway (`env_reset`), and this
/// keeps the worker's own from ever reaching it.
pub const CLEAN_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
/// After the timeout, how long a SIGTERM (which sudo relays to the command) gets before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(5);
/// How long the output readers get after the process ended: a daemon the action left behind may
/// hold the pipes open forever.
const DRAIN_WAIT: Duration = Duration::from_secs(2);

/// The first `sudo` of `SUDO_PATHS` that exists.
#[must_use]
pub fn find_sudo() -> Option<PathBuf> {
    SUDO_PATHS.iter().map(PathBuf::from).find(|p| p.is_file())
}

/// How the action ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Exited(i32),
    /// Ended by a signal it did not get from us.
    Signalled,
    /// Ran past its timeout and was stopped.
    TimedOut,
    /// `sudo -n` refused before running anything: no sudoers line for this argv, or one that wants
    /// a password. The text is sudo's own line.
    NotConfigured(String),
}

#[derive(Debug)]
pub struct Outcome {
    pub status: Status,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Output beyond `max_output_bytes` (stdout and stderr together) was dropped.
    pub truncated: bool,
    pub duration: Duration,
}

/// sudo's own refusals under `-n`; anything else on stderr is the command's.
const SUDO_REFUSALS: &[&str] = &[
    "a password is required",
    "a terminal is required",
    "is not allowed to execute",
    "may not run sudo",
    "is not in the sudoers file",
];

fn sudo_refusal(stderr: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .find(|l| {
            (l.starts_with("sudo:") || l.starts_with("Sorry, user")) && SUDO_REFUSALS.iter().any(|r| l.contains(r))
        })
        .map(|l| l.chars().take(200).collect())
}

/// Runs `sudo -n -- argv...` and waits for it, at most `timeout`.
///
/// # Errors
///
/// `sudo` could not be started.
pub fn run(sudo: &Path, argv: &[String], timeout: Duration, max_output_bytes: u64) -> std::io::Result<Outcome> {
    let start = Instant::now();
    let mut child = Command::new(sudo)
        .arg("-n")
        .arg("--")
        .args(argv)
        .env_clear()
        .env("PATH", CLEAN_PATH)
        .env("LANG", "C")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let budget = Arc::new(AtomicU64::new(max_output_bytes));
    let truncated = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    for (which, pipe) in [
        (0, child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>)),
        (1, child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)),
    ] {
        let Some(mut pipe) = pipe else { continue };
        let (budget, truncated, tx) = (Arc::clone(&budget), Arc::clone(&truncated), tx.clone());
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut buf = [0u8; 8192];
            // Reads to the end even past the cap, so a chatty command never blocks on a full pipe.
            while let Ok(n @ 1..) = pipe.read(&mut buf) {
                // Both readers draw on one budget; a plain loop, since `fetch_update` is deprecated
                // and its successor is newer than this crate's rust-version.
                let mut room = budget.load(Ordering::SeqCst);
                while let Err(now) = budget.compare_exchange_weak(
                    room,
                    room.saturating_sub(n as u64),
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    room = now;
                }
                let take = usize::try_from(room).map_or(n, |r| r.min(n));
                kept.extend_from_slice(&buf[..take]);
                if take < n {
                    truncated.store(true, Ordering::SeqCst);
                }
            }
            // The receiver is gone only after DRAIN_WAIT, when this output no longer matters.
            let _ = tx.send((which, kept));
        });
    }
    drop(tx);
    let status = wait(&mut child, timeout)?;
    let mut out = [Vec::new(), Vec::new()];
    let drain_until = Instant::now() + DRAIN_WAIT;
    while let Ok((which, kept)) = rx.recv_timeout(drain_until.saturating_duration_since(Instant::now())) {
        out[which] = kept;
    }
    let [stdout, stderr] = out;
    let status = match status {
        Some(s) => match s.code() {
            Some(1) => sudo_refusal(&stderr).map_or(Status::Exited(1), Status::NotConfigured),
            Some(code) => Status::Exited(code),
            None => Status::Signalled,
        },
        None => Status::TimedOut,
    };
    Ok(Outcome {
        status,
        stdout,
        stderr,
        truncated: truncated.load(Ordering::SeqCst),
        duration: start.elapsed(),
    })
}

/// The exit status, or `None` when the timeout passed and the process was stopped: SIGTERM first,
/// which sudo relays to the root command, then SIGKILL to sudo after `TERM_GRACE`.
fn wait(child: &mut Child, timeout: Duration) -> std::io::Result<Option<std::process::ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok(Some(s));
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    terminate(child.id());
    let grace = Instant::now() + TERM_GRACE;
    while Instant::now() < grace {
        if child.try_wait()?.is_some() {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // SIGKILL cannot be relayed: a root command that ignored SIGTERM may outlive sudo (SECURITY.md).
    let _ = child.kill();
    let _ = child.wait();
    Ok(None)
}

/// SIGTERM through the system's `kill`, argv only: std offers SIGKILL alone.
fn terminate(pid: u32) {
    if let Some(kill) = ["/usr/bin/kill", "/bin/kill"].iter().find(|p| Path::new(p).is_file()) {
        let _ = Command::new(kill)
            .args(["-TERM", "--", &pid.to_string()])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A fake `sudo` in its own temp dir: a shell script, never the real one.
    pub(crate) struct FakeSudo {
        pub dir: PathBuf,
        pub path: PathBuf,
    }

    impl FakeSudo {
        /// `body` runs with the arguments sudo got (`-n -- argv...`).
        pub(crate) fn new(name: &str, body: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rack-fake-sudo-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dir");
            let path = dir.join("sudo");
            fs::write(&path, format!("#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\n{body}\n")).expect("script");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
            wait_until_executable(&path);
            Self { dir, path }
        }

        /// Logs its arguments and environment to `log`, then runs the argv after `-n --`.
        pub(crate) fn passing(name: &str) -> Self {
            Self::new(
                name,
                "d=$(dirname \"$0\")\nprintf '%s\\n' \"$@\" > \"$d/args\"\nenv > \"$d/env\"\n\
                 [ \"$1\" = -n ] && [ \"$2\" = -- ] || exit 99\nshift 2\nexec \"$@\"",
            )
        }

        pub(crate) fn file(&self, name: &str) -> String {
            fs::read_to_string(self.dir.join(name)).unwrap_or_default()
        }
    }

    /// Tests run in parallel threads, and a `fork` in another test copies the write handle of the
    /// script just written until that child execs: running the script meanwhile fails with
    /// `ETXTBSY` ("text file busy"). The stray copies close on their own within moments, so run
    /// the script's `--probe` exit until it no longer fails that way.
    fn wait_until_executable(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match Command::new(path).arg("--probe").status() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => {
                    result.expect("probe the fake sudo");
                    return;
                }
            }
        }
    }

    impl Drop for FakeSudo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn runs_with_no_shell_and_a_clean_environment() {
        let sudo = FakeSudo::passing("clean");
        let out = run(
            &sudo.path,
            &argv(&["/usr/bin/echo", "a;b", "$(id)"]),
            Duration::from_secs(10),
            1000,
        )
        .expect("run");
        assert_eq!(out.status, Status::Exited(0));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "a;b $(id)\n", "literal arguments");
        assert_eq!(sudo.file("args"), "-n\n--\n/usr/bin/echo\na;b\n$(id)\n");
        let env = sudo.file("env");
        assert!(env.contains(&format!("PATH={CLEAN_PATH}")), "{env}");
        assert!(env.contains("LANG=C"), "{env}");
        for leak in ["HOME=", "RACK_", "CLAUDE", "USER="] {
            assert!(!env.lines().any(|l| l.starts_with(leak)), "{leak} leaked: {env}");
        }
        assert!(!out.truncated);
    }

    #[test]
    fn exit_codes_and_refusals() {
        let sudo = FakeSudo::passing("codes");
        let out = run(&sudo.path, &argv(&["/usr/bin/false"]), Duration::from_secs(10), 100).expect("run");
        assert_eq!(out.status, Status::Exited(1), "a plain failure is no refusal");
        let refusing = FakeSudo::new("refusing", "echo 'sudo: a password is required' >&2\nexit 1");
        let out = run(&refusing.path, &argv(&["/usr/bin/true"]), Duration::from_secs(10), 100).expect("run");
        assert_eq!(
            out.status,
            Status::NotConfigured("sudo: a password is required".to_owned())
        );
        let sorry = FakeSudo::new(
            "sorry",
            "echo 'Sorry, user me is not allowed to execute /usr/bin/true as root on box.' >&2\nexit 1",
        );
        let out = run(&sorry.path, &argv(&["/usr/bin/true"]), Duration::from_secs(10), 100).expect("run");
        assert!(matches!(out.status, Status::NotConfigured(_)), "{:?}", out.status);
    }

    #[test]
    fn the_timeout_stops_it() {
        let sudo = FakeSudo::passing("timeout");
        let started = Instant::now();
        let out = run(
            &sudo.path,
            &argv(&["/usr/bin/sleep", "30"]),
            Duration::from_millis(300),
            100,
        )
        .expect("run");
        assert_eq!(out.status, Status::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn output_is_capped_and_flagged() {
        let sudo = FakeSudo::passing("cap");
        let out = run(
            &sudo.path,
            &argv(&["/usr/bin/seq", "1", "100000"]),
            Duration::from_secs(20),
            100,
        )
        .expect("run");
        assert_eq!(out.status, Status::Exited(0), "drained to the end");
        assert_eq!(out.stdout.len() + out.stderr.len(), 100);
        assert!(out.truncated);
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("1\n2\n3\n"));
    }
}
