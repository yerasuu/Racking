//! Everything `crew` does differently per operating system, behind one set of names
//! (`docs/architecture.md`). `unix.rs` (Linux and macOS) and `windows.rs` implement the same
//! signatures; the documented wrappers below are the only way the rest of the crate reaches them,
//! so a missing or mistyped implementation fails the build of that target. No file outside this
//! directory may test the operating system with `cfg` (`tests/platform_gate.rs`).
//!
//! Where Windows has no implementation yet, its module returns what `crew` always did there: no
//! check, an `Unsupported` error, or the message the caller shows.

use std::fs::{DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::path::Path;
use std::process::Command;

use crate::client::Result;

#[cfg(unix)]
#[path = "unix.rs"]
mod imp;
#[cfg(windows)]
#[path = "windows.rs"]
mod imp;

/// Where the per-user configuration directory is found (`crew::layout`, which owns the variable
/// names and reads them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigBase {
    /// `$XDG_CONFIG_HOME` (absolute only), else `$HOME/.config`.
    Xdg,
    /// `%APPDATA%`.
    AppData,
}

/// This system's configuration base.
pub const CONFIG_BASE: ConfigBase = imp::CONFIG_BASE;

/// The variable that names the user's home directory: `HOME`, or `USERPROFILE` on Windows.
pub const HOME_VAR: &str = imp::HOME_VAR;

/// Where the user's programs go, below the home directory (`~/.local/bin`; `AppData\Local\crewwire\bin`
/// on Windows, where `install.ps1` puts them).
pub const USER_BIN: &str = imp::USER_BIN;

/// Where they went before the rename to crewwire (decision #135): the same `~/.local/bin`, or
/// `AppData\Local\Racking\bin` on Windows, where the old `rack.exe` is still on the user's PATH.
pub const OLD_USER_BIN: &str = imp::OLD_USER_BIN;

/// The extension of the hook scripts Claude Code runs here: `sh`, or `ps1` on Windows.
pub const HOOK_EXT: &str = imp::HOOK_EXT;

/// The `shell` a hook command in `settings.json` names, if it needs one (`powershell` on Windows).
pub const HOOK_SHELL: Option<&str> = imp::HOOK_SHELL;

/// The `command` of a Claude Code hook that runs the script at `script` (a path, no quote in it).
#[must_use]
pub fn hook_command(script: &str) -> String {
    imp::hook_command(script)
}

/// Files carry a Unix owner uid and permission bits, so `file_uid` and `file_mode` answer and the
/// ownership rules (`Trust`, root actions, the system install) can be checked. False on Windows,
/// where files have ACLs that `crew` does not read.
pub const FILE_MODES: bool = imp::FILE_MODES;

/// Paths and the variables a command line uses for them are spelled the Windows way (drive
/// letters, `\`, `%USERPROFILE%`, `%APPDATA%`): the policy compares them without case and the
/// protected set looks for those spellings.
pub const WINDOWS_PATHS: bool = imp::WINDOWS_PATHS;

/// The file systems of this system ignore case by default (Windows and macOS, not Linux), so the
/// protected set and the limits compare paths folded.
pub const FOLDS_CASE: bool = imp::FOLDS_CASE;

/// `crew root` can run actions here (through `sudo`); Windows has no implementation yet and gets
/// `root_cmd::WINDOWS`.
pub const ROOT_ACTIONS: bool = imp::ROOT_ACTIONS;

/// `crew install --system` can set this machine up (decision #101): Linux only, since it needs
/// `useradd`, `visudo`, systemd and file owners. macOS and Windows refuse it.
pub const SYSTEM_INSTALL: bool = imp::SYSTEM_INSTALL;

/// The system refuses to overwrite or delete a running executable (Windows), so `crew update`
/// moves the old one aside instead of renaming over it.
pub const RUNNING_EXE_LOCKED: bool = imp::RUNNING_EXE_LOCKED;

/// A Claude Code session's inbox needs its token on the auth line (Windows' named pipe); on Unix
/// the socket's owner is the check and the token is optional.
pub const INBOX_NEEDS_TOKEN: bool = imp::INBOX_NEEDS_TOKEN;

/// The desktop notifier's executable, looked up on `PATH`.
pub const NOTIFIER: &str = imp::NOTIFIER;
/// How `crew daemon --notify` names the notifier when it finds none.
pub const NOTIFIER_NAME: &str = imp::NOTIFIER_NAME;

/// The executable of Claude Code that `crew daemon`'s child runs, looked up on `PATH` (`claude`, or
/// the native installer's `claude.exe` on Windows).
pub const CLAUDE_EXE: &str = imp::CLAUDE_EXE;

/// Variables a `claude` child needs besides `HOME`, `PATH`, `USER`, `LANG` and `CLAUDE_CONFIG_DIR`
/// to start at all: none on Unix; on Windows the system and profile folders a program cannot run
/// without (untested).
pub const CHILD_ENV_EXTRA: &[&str] = imp::CHILD_ENV_EXTRA;

/// A command that runs `program` at low priority, so a daemon's `claude` child never competes with
/// the owner's own work: through `nice -n 10` on Unix (found in `/usr/bin` or `/bin`; without it,
/// at normal priority), with the below-normal priority class on Windows. Arguments go after it.
#[must_use]
pub fn low_priority_command(program: &Path) -> Command {
    imp::low_priority_command(program)
}

/// A connection to a session's inbox: a Unix socket, or a named pipe opened as a file on Windows.
pub type InboxConn = imp::InboxConn;

/// Makes a file `opts` creates readable and writable by its owner only (mode 600). On Windows the
/// file inherits the ACL of its folder, which in the user's profile is private to that user.
pub fn private_mode(opts: &mut OpenOptions) -> &mut OpenOptions {
    imp::private_mode(opts)
}

/// Makes the directories `builder` creates private to their owner (mode 700); nothing on Windows.
pub fn private_dir_mode(builder: &mut DirBuilder) -> &mut DirBuilder {
    imp::private_dir_mode(builder)
}

/// Makes `link` the old name of the program `target` beside it, for the alias release after the
/// rename (`crate::legacy`): a symbolic link to `target`'s file name on Unix, swapped in for
/// whatever `link` was by a rename; on Windows, where a link needs a privilege, a copy of
/// `target`, written beside `link` and renamed over it.
///
/// # Errors
///
/// `target` has no file name, or the link or copy could not be made.
pub fn make_alias(link: &Path, target: &Path) -> io::Result<()> {
    imp::make_alias(link, target)
}

/// Whether `link` already is what `make_alias(link, target)` makes.
#[must_use]
pub fn is_alias(link: &Path, target: &Path) -> bool {
    imp::is_alias(link, target)
}

/// Sets the permission bits of `path`; succeeds without doing anything on Windows.
///
/// # Errors
///
/// The permissions could not be changed.
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    imp::set_mode(path, mode)
}

/// Sets the permission bits of an open file (`fchmod`), so a link swapped in at its path is never
/// what changes; succeeds without doing anything on Windows.
///
/// # Errors
///
/// The permissions could not be changed.
pub fn set_file_mode(file: &File, mode: u32) -> io::Result<()> {
    imp::set_file_mode(file, mode)
}

/// The owner uid of a file; `None` where files have none (`FILE_MODES` false).
#[must_use]
pub fn file_uid(meta: &Metadata) -> Option<u32> {
    imp::file_uid(meta)
}

/// The raw Unix mode of a file (type and permission bits: mask what you compare); `None` where
/// files have none (`FILE_MODES` false).
#[must_use]
pub fn file_mode(meta: &Metadata) -> Option<u32> {
    imp::file_mode(meta)
}

/// Whether any execute bit is set; always false on Windows, where nothing marks a file executable.
#[must_use]
pub fn is_executable(meta: &Metadata) -> bool {
    imp::is_executable(meta)
}

/// `(device, inode)` of a file with more than one hard link, which may be another file under a
/// second name; `None` for a single link, and always on Windows (std has no file id there).
#[must_use]
pub fn hard_link_id(meta: &Metadata) -> Option<(u64, u64)> {
    imp::hard_link_id(meta)
}

/// `(device, inode)` of any file, to tell that the file opened is the one inspected before (a
/// link swapped in between would differ); `None` on Windows, where std has no file id.
#[must_use]
pub fn file_id(meta: &Metadata) -> Option<(u64, u64)> {
    imp::file_id(meta)
}

/// Gives an open file to `uid` (its group unchanged): root writing a new file in the worker's
/// directory hands it over, so the worker can still append to it. Does nothing on Windows.
///
/// # Errors
///
/// The owner could not be changed (not root, say).
pub fn give_to(file: &File, uid: u32) -> io::Result<()> {
    imp::give_to(file, uid)
}

/// Sets the owner and group of `path` without following a final link (`lchown`), so a link
/// planted where the installer expects its file is never used to hand another file to someone.
/// Fails with `Unsupported` on Windows.
///
/// # Errors
///
/// The owner could not be changed (not root, say), or the system has no file owners.
pub fn set_owner(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    imp::set_owner(path, uid, gid)
}

/// Sets the owner, group and permission bits of the directory or regular file at `path` through
/// one open descriptor (`fchown`, `fchmod`), never through a link: a link at `path` is refused, and
/// so is an inode swapped in between the check and the open. For root changing a place someone
/// else can write next to (the worker's state directory), where a path-based `chmod` would follow
/// a link planted after the check. Fails with `Unsupported` on Windows.
///
/// # Errors
///
/// `path` is a link or something other than a directory or a file, was replaced while opened, or
/// the owner or mode could not be changed.
pub fn set_owner_and_mode(path: &Path, uid: u32, gid: u32, mode: u32) -> io::Result<()> {
    imp::set_owner_and_mode(path, uid, gid, mode)
}

/// Sets the owner and group of an open file or directory (`fchown`), so the change lands on the
/// inode that was checked, whatever its path says by now. Fails with `Unsupported` on Windows.
///
/// # Errors
///
/// The owner could not be changed.
pub fn set_file_owner(file: &File, uid: u32, gid: u32) -> io::Result<()> {
    imp::set_file_owner(file, uid, gid)
}

/// A path that names the open directory `dir` itself, not whatever its old path names now
/// (`/proc/self/fd/N` on Linux): root writing in a directory someone else can rename gets
/// `openat`'s guarantee without binding it. `None` where no such path exists (macOS, Windows),
/// which only the system install, Linux only, needs.
#[must_use]
pub fn opened_dir_path(dir: &File) -> Option<std::path::PathBuf> {
    imp::opened_dir_path(dir)
}

/// The group id of a file; `None` where files have none (`FILE_MODES` false).
#[must_use]
pub fn file_gid(meta: &Metadata) -> Option<u32> {
    imp::file_gid(meta)
}

/// Makes a rename in `dir` durable. Windows cannot open a directory as a file; NTFS journals the
/// rename itself, so it does nothing there.
///
/// # Errors
///
/// The directory could not be opened or synced.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    imp::sync_dir(dir)
}

/// Makes `cmd` run as `uid`:`gid` with no supplementary groups (std's `setgroups(0)` before
/// `setuid`), so a program root starts holds none of root's rights. Unix only: Windows has no uid
/// and answers `Unsupported`; nothing there calls it, since the system install is Linux only.
///
/// # Errors
///
/// `Unsupported` on Windows.
pub fn run_as(cmd: &mut Command, uid: u32, gid: u32) -> io::Result<&mut Command> {
    imp::run_as(cmd, uid, gid)
}

/// Tells which step of `run_as` this process cannot take, for the message of a failed spawn as
/// `uid`:`gid`. std's spawn reports one errno for the whole of setgid, setgroups, setuid and
/// execve; this runs the system's `true` (never a downloaded file) twice: with only the gid
/// changed (still this process's uid), then as `uid`:`gid` the way `run_as` does. One line: each
/// step's result and what follows from them (`setgid G refused`, `setuid U refused`, or the drop
/// works and the exec of the program itself was refused). Windows: says there is no uid.
#[must_use]
pub fn drop_check(uid: u32, gid: u32) -> String {
    imp::drop_check(uid, gid)
}

/// Whether a failed spawn may pass a moment later: EPERM, EBUSY or ETXTBSY on Unix (a file just
/// written, renamed or chmod-ed may briefly refuse an exec); a busy file on Windows.
#[must_use]
pub fn spawn_retryable(e: &io::Error) -> bool {
    imp::spawn_retryable(e)
}

/// The process's effective uid: the owner of `/proc/self` on Linux, else of a fresh temp file.
/// `None` where there is no uid (Windows), or when neither can be read.
#[must_use]
pub fn effective_uid() -> Option<u32> {
    imp::effective_uid()
}

/// This process's uid (the owner of `/proc/self`) and the text of `/etc/passwd`, for the callers
/// that look up its user's name or home there. Linux only; `None` elsewhere.
#[must_use]
pub fn own_passwd() -> Option<(u32, String)> {
    imp::own_passwd()
}

/// The parent of `pid`, from `/proc/PID/stat`. Linux only: `None` elsewhere, which ends any walk
/// up the process tree at once.
#[must_use]
pub fn parent_pid(pid: u32) -> Option<u32> {
    imp::parent_pid(pid)
}

/// The command line of `pid`; empty when it cannot be read, and always outside Linux.
#[must_use]
pub fn process_args(pid: u32) -> Vec<String> {
    imp::process_args(pid)
}

/// This process's parent pid.
///
/// # Errors
///
/// Linux: `/proc` cannot be read. Windows: always (no parent pid without an API `crew` does not
/// bind), a usage error that asks for `--pid PID`.
pub fn own_parent() -> Result<u32> {
    imp::own_parent()
}

/// Whether `pid` runs, as `uid` where that can be told: `/proc/PID` on Linux, `kill -0` on other
/// Unix systems; Windows cannot tell and answers yes. The error is the reason, for a log line.
///
/// # Errors
///
/// `"process gone"`, or `"process of another user"` (Linux).
pub fn process_alive(pid: u32, uid: Option<u32>) -> std::result::Result<(), &'static str> {
    imp::process_alive(pid, uid)
}

/// Asks `pid` to end (SIGTERM through the system's `kill`, argv only: std offers SIGKILL alone).
/// Nothing on Windows, where the caller's `Child::kill` after its grace period is all there is.
pub fn terminate(pid: u32) {
    imp::terminate(pid);
}

/// Makes the process `cmd` starts the leader of a new process group (`setpgid(0, 0)` in the child,
/// through std), so `signal_group` reaches everything it starts, background jobs included, and the
/// terminal's SIGINT does not. Nothing on Windows.
pub fn own_process_group(cmd: &mut Command) -> &mut Command {
    imp::own_process_group(cmd)
}

/// Sends SIGTERM, or SIGKILL when `hard`, to every process of the group `pgid` (the system's
/// `kill -- -PGID`, argv only). Ignores a pgid of 0 or 1. Nothing on Windows.
pub fn signal_group(pgid: u32, hard: bool) {
    imp::signal_group(pgid, hard);
}

/// Whether any process of the group `pgid` still runs (`kill -0 -- -PGID`); always false on
/// Windows.
#[must_use]
pub fn group_alive(pgid: u32) -> bool {
    imp::group_alive(pgid)
}

/// A small `/bin/sh` that ends the group `pgid` (5 s of grace, SIGTERM, 5 s, SIGKILL) once its stdin
/// reaches its end, that is once every holder of the pipe's other end is gone: the caller keeps
/// the `Child`'s stdin open for as long as the group may run, so a caller that dies without
/// stopping the group (SIGKILL, a crash, a signal it does not catch) still takes the group with it.
/// The caller kills the guard first when it ends the group itself. It ignores SIGINT and SIGHUP,
/// not SIGTERM. `None` on Windows, or when `/bin/sh` or the system's `kill` cannot be found or
/// started.
#[must_use]
pub fn group_guard(pgid: u32) -> Option<std::process::Child> {
    imp::group_guard(pgid)
}

/// A flag that SIGTERM and SIGINT set from now on, instead of ending the process (`signal-hook`,
/// which keeps the handler async-signal-safe: it only stores `true`). Each signal sets it again,
/// so a caller that resets it after reading it sees a second one. On Windows a flag nothing sets:
/// std offers no Ctrl-C handler without `unsafe`, so Ctrl-C still ends the process at once there.
///
/// # Errors
///
/// A handler could not be registered; the signals keep their default action.
pub fn shutdown_flag() -> io::Result<std::sync::Arc<std::sync::atomic::AtomicBool>> {
    imp::shutdown_flag()
}

/// Sends `message` (`READY=1`, `WATCHDOG=1`...) as one datagram to the service manager's
/// `NOTIFY_SOCKET` (`sd_notify`, by hand: an absolute path, or `@name` for an abstract socket on
/// Linux).
///
/// # Errors
///
/// The socket cannot be reached, or the name is neither form; always `Unsupported` on Windows.
pub fn notify_service(socket: &std::ffi::OsStr, message: &str) -> io::Result<()> {
    imp::notify_service(socket, message)
}

/// Replaces this process with `exe ARGS` (Unix `exec`: same pid, so a supervisor that watches it
/// keeps watching), after a daemon has updated its own binary. Returns only on failure; on Windows
/// always, with `Unsupported`, since std has no way to replace a process there.
pub fn reexec(exe: &Path, args: &[std::ffi::OsString]) -> io::Error {
    imp::reexec(exe, args)
}

/// The controlling terminal, for reading and writing, so a question is answered by the person at it
/// and never by stdin (a script or an agent): `/dev/tty`, or `CONIN$` and `CONOUT$` on Windows.
///
/// # Errors
///
/// There is no terminal (a service, a detached process).
pub fn open_terminal() -> io::Result<(File, File)> {
    imp::open_terminal()
}

/// The notifier at `program` (found from `NOTIFIER`) showing `title` and `text`, as an argument
/// list, never a shell. On Windows the text reaches a constant toast script through the
/// environment, not the script text.
#[must_use]
pub fn notifier_command(program: &Path, title: &str, text: &str) -> Command {
    imp::notifier_command(program, title, text)
}

/// Connects to a session's inbox; on Unix a write blocks at most 5 s, so a session that stopped
/// reading cannot stall the daemon.
///
/// # Errors
///
/// `NotFound` or `ConnectionRefused` when the session is gone; any other connection error.
pub fn connect_inbox(path: &Path) -> io::Result<InboxConn> {
    imp::connect_inbox(path)
}

/// Cheap check between waits that a session's inbox is still there. On Windows a probe would take
/// one of the pipe's instances, so it answers yes and the next write finds out.
#[must_use]
pub fn inbox_alive(path: &Path) -> bool {
    imp::inbox_alive(path)
}

/// A Unix socket at an absolute path, owned by `uid` where given: a socket planted by another
/// user, or a path that is something else, is never written to. Windows' named pipes are not
/// checked.
///
/// # Errors
///
/// Why the socket is not usable, for the caller's message or log.
pub fn usable_socket(path: &Path, uid: Option<u32>) -> std::result::Result<(), &'static str> {
    imp::usable_socket(path, uid)
}
