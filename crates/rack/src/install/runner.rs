//! The one way the system installer runs another program (`groupadd`, `useradd`, `usermod`,
//! `userdel`, `groupdel`, `visudo`, `systemctl`): an argument list, never a shell, with a clean
//! environment. Behind a trait so unit tests record the calls instead of making them.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rack::client::{RackError, Result};

/// What a program said and how it ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ran {
    /// `None`: killed by a signal.
    pub(crate) code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl Ran {
    pub(crate) fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// Its output for a message, on one line.
    pub(crate) fn said(&self) -> String {
        let text = format!("{} {}", self.stdout.trim(), self.stderr.trim());
        text.trim()
            .chars()
            .take(400)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect()
    }
}

pub(crate) trait Runner {
    /// Runs `program` (a bare name, found on the search path) with `args`.
    ///
    /// # Errors
    ///
    /// The program is not found or could not be started; a non-zero exit is a `Ran`, not an error.
    fn run(&self, program: &str, args: &[String]) -> Result<Ran>;

    /// Where `program` is, if it can be run.
    fn find(&self, program: &str) -> Option<PathBuf>;
}

/// Runs real programs from the absolute directories of `PATH` (as root under `sudo`, that is
/// sudo's `secure_path`), with only `PATH` and `LC_ALL=C` in their environment.
pub(crate) struct PathRunner {
    dirs: Vec<PathBuf>,
}

impl PathRunner {
    pub(crate) fn from_env() -> Self {
        let dirs = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).filter(|d| d.is_absolute()).collect())
            .unwrap_or_default();
        Self { dirs }
    }

    fn path_var(&self) -> std::ffi::OsString {
        std::env::join_paths(&self.dirs).unwrap_or_default()
    }
}

impl Runner for PathRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<Ran> {
        let exe = self
            .find(program)
            .ok_or_else(|| RackError::Local(format!("{program} is not on PATH")))?;
        let out = Command::new(&exe)
            .args(args)
            .env_clear()
            .env("PATH", self.path_var())
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| RackError::Local(format!("cannot run {}: {e}", exe.display())))?;
        Ok(Ran {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn find(&self, program: &str) -> Option<PathBuf> {
        self.dirs.iter().map(|d| d.join(program)).find(|p| executable(p))
    }
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && rack::platform::is_executable(&m))
}

/// Records every call and answers from a script, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Recording {
    pub(crate) calls: std::cell::RefCell<Vec<String>>,
    /// Programs `find` says are missing.
    pub(crate) missing: Vec<&'static str>,
    /// (call prefix, answer): the first whose prefix starts the call answers it; else exit 0.
    pub(crate) answers: Vec<(&'static str, Ran)>,
}

#[cfg(test)]
impl Runner for Recording {
    fn run(&self, program: &str, args: &[String]) -> Result<Ran> {
        let call = std::iter::once(program.to_owned())
            .chain(args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        self.calls.borrow_mut().push(call.clone());
        Ok(self
            .answers
            .iter()
            .find(|(prefix, _)| call.starts_with(prefix))
            .map_or_else(
                || Ran {
                    code: Some(0),
                    ..Ran::default()
                },
                |(_, r)| r.clone(),
            ))
    }

    fn find(&self, program: &str) -> Option<PathBuf> {
        (!self.missing.contains(&program)).then(|| PathBuf::from("/usr/sbin").join(program))
    }
}
