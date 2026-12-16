//! The one way the system installer runs another program (`groupadd`, `useradd`, `usermod`,
//! `userdel`, `groupdel`, `visudo`, `systemctl`): an argument list, never a shell, with a clean
//! environment. Behind a trait so unit tests record the calls instead of making them.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crew::client::{CrewError, Result};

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

    /// For the system installer, which runs these programs as root: only the directories of
    /// `PATH` that nobody but root (`root_uid`: 0, or a debug build's `CREW_TEST_ROOT_UID`) can
    /// change, all the way up to `/`, since a program planted in any other would run as root;
    /// none left, the usual system ones.
    pub(crate) fn for_root(root_uid: u32) -> Self {
        let dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| {
                std::env::split_paths(&p)
                    .filter(|d| d.is_absolute() && only_root_writes(d, root_uid))
                    .collect()
            })
            .unwrap_or_default();
        if dirs.is_empty() {
            return Self {
                dirs: FALLBACK_DIRS.iter().map(PathBuf::from).collect(),
            };
        }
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
            .ok_or_else(|| CrewError::Local(format!("{program} is not on PATH")))?;
        let out = Command::new(&exe)
            .args(args)
            .env_clear()
            .env("PATH", self.path_var())
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| CrewError::Local(format!("cannot run {}: {e}", exe.display())))?;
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

/// sudo's usual `secure_path`, for a `PATH` with no directory only root can write.
const FALLBACK_DIRS: &[&str] = &["/usr/sbin", "/usr/bin", "/sbin", "/bin"];

/// Whether `dir`, once its links are resolved, and every directory above it are owned by root
/// (`root_uid` or 0) and not writable by group or others; above it, a sticky directory (`/tmp`)
/// may be, since nobody can replace another's entry there. Where files have no owner
/// (`platform::FILE_MODES`), nothing passes and the fixed directories are used.
fn only_root_writes(dir: &Path, root_uid: u32) -> bool {
    let Ok(real) = std::fs::canonicalize(dir) else {
        return false;
    };
    real.ancestors().enumerate().all(|(depth, d)| {
        let Ok(m) = std::fs::metadata(d) else {
            return false;
        };
        let (Some(uid), Some(mode)) = (crew::platform::file_uid(&m), crew::platform::file_mode(&m)) else {
            return false;
        };
        let sticky = depth > 0 && mode & 0o1000 != 0;
        m.is_dir() && (uid == 0 || uid == root_uid) && (mode & 0o022 == 0 || sticky)
    })
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && crew::platform::is_executable(&m))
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn root_runs_programs_only_from_directories_only_root_writes() {
        let top = std::env::temp_dir().join(format!("crew-runner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        let (good, open) = (top.join("good"), top.join("open"));
        std::fs::create_dir_all(&good).expect("good");
        std::fs::create_dir_all(&open).expect("open");
        let top = std::fs::canonicalize(&top).expect("canonical");
        let (good, open) = (top.join("good"), top.join("open"));
        crew::platform::set_mode(&top, 0o755).expect("chmod");
        crew::platform::set_mode(&good, 0o755).expect("chmod");
        crew::platform::set_mode(&open, 0o777).expect("chmod");
        let me = crew::platform::file_uid(&std::fs::metadata(&top).expect("meta")).expect("uid");
        // The temp directory is root's and sticky (`/tmp`), as `tests/install.rs` also needs.
        assert!(only_root_writes(&good, me), "below a sticky /tmp");
        assert!(!only_root_writes(&open, me), "writable by others");
        assert!(!only_root_writes(&good, me.wrapping_add(1)) || me == 0, "another owner");
        assert!(!only_root_writes(&top.join("absent"), me), "missing");
        crew::platform::set_mode(&top, 0o777).expect("chmod");
        assert!(!only_root_writes(&good, me), "a parent others may write, not sticky");
        crew::platform::set_mode(&top, 0o1777).expect("chmod");
        assert!(only_root_writes(&good, me), "a sticky parent, like /tmp");
        let _ = std::fs::remove_dir_all(&top);
    }
}
