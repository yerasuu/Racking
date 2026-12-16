//! Linux and macOS. Where the two differ, the item says so: `/proc` is Linux only (the parent
//! process, a command line, the uid behind `/etc/passwd`), so macOS takes the fallback the code
//! always had there; the notifier is `notify-send` on Linux and `osascript` on macOS.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::ConfigBase;
use crate::client::Result;

pub const CONFIG_BASE: ConfigBase = ConfigBase::Xdg;
pub const HOME_VAR: &str = "HOME";
pub const USER_BIN: &str = ".local/bin";
pub const OLD_USER_BIN: &str = USER_BIN;
pub const HOOK_EXT: &str = "sh";
pub const HOOK_SHELL: Option<&str> = None;

pub fn hook_command(script: &str) -> String {
    format!("\"{script}\"")
}
pub const FILE_MODES: bool = true;
pub const WINDOWS_PATHS: bool = false;
/// macOS file systems ignore case by default, like Windows ones; Linux ones do not.
pub const FOLDS_CASE: bool = cfg!(target_os = "macos");
pub const ROOT_ACTIONS: bool = true;
pub const RUNNING_EXE_LOCKED: bool = false;
pub const SYSTEM_INSTALL: bool = cfg!(target_os = "linux");
pub const INBOX_NEEDS_TOKEN: bool = false;

#[cfg(not(target_os = "macos"))]
pub const NOTIFIER: &str = "notify-send";
#[cfg(not(target_os = "macos"))]
pub const NOTIFIER_NAME: &str = "notify-send on PATH";
#[cfg(target_os = "macos")]
pub const NOTIFIER: &str = "osascript";
#[cfg(target_os = "macos")]
pub const NOTIFIER_NAME: &str = "osascript on PATH";

pub const CLAUDE_EXE: &str = "claude";
pub const CHILD_ENV_EXTRA: &[&str] = &[];

pub fn low_priority_command(program: &Path) -> Command {
    match ["/usr/bin/nice", "/bin/nice"]
        .into_iter()
        .map(Path::new)
        .find(|p| p.is_file())
    {
        Some(nice) => {
            let mut cmd = Command::new(nice);
            cmd.args(["-n", "10"]).arg(program);
            cmd
        }
        None => Command::new(program),
    }
}

pub type InboxConn = UnixStream;

/// How long one write to an inbox may block: a session that stopped reading must not stall the
/// daemon, which serves every job of the agent from one thread.
const WRITE_WAIT: Duration = Duration::from_secs(5);

pub fn private_mode(opts: &mut OpenOptions) -> &mut OpenOptions {
    opts.mode(0o600)
}

pub fn private_dir_mode(builder: &mut DirBuilder) -> &mut DirBuilder {
    builder.mode(0o700)
}

pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

pub fn set_file_mode(file: &File, mode: u32) -> io::Result<()> {
    file.set_permissions(fs::Permissions::from_mode(mode))
}

pub fn file_uid(meta: &Metadata) -> Option<u32> {
    Some(meta.uid())
}

pub fn file_mode(meta: &Metadata) -> Option<u32> {
    Some(meta.mode())
}

pub fn is_executable(meta: &Metadata) -> bool {
    meta.permissions().mode() & 0o111 != 0
}

pub fn hard_link_id(meta: &Metadata) -> Option<(u64, u64)> {
    (meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

pub fn file_id(meta: &Metadata) -> Option<(u64, u64)> {
    Some((meta.dev(), meta.ino()))
}

pub fn give_to(file: &File, uid: u32) -> io::Result<()> {
    std::os::unix::fs::fchown(file, Some(uid), None)
}

pub fn set_owner(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    std::os::unix::fs::lchown(path, Some(uid), Some(gid))
}

pub fn set_file_owner(file: &File, uid: u32, gid: u32) -> io::Result<()> {
    std::os::unix::fs::fchown(file, Some(uid), Some(gid))
}

pub fn opened_dir_path(dir: &File) -> Option<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    cfg!(target_os = "linux").then(|| std::path::PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())))
}

pub fn file_gid(meta: &Metadata) -> Option<u32> {
    Some(meta.gid())
}

pub fn set_owner_and_mode(path: &Path, uid: u32, gid: u32, mode: u32) -> io::Result<()> {
    let before = fs::symlink_metadata(path)?;
    if before.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is a link", path.display()),
        ));
    }
    if !(before.is_dir() || before.is_file()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is neither a directory nor a regular file", path.display()),
        ));
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    // A link or another file swapped in between the lstat and the open is a different inode.
    if (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
        return Err(io::Error::other(format!(
            "{} was replaced while being opened",
            path.display()
        )));
    }
    // The owner first: a chown may clear mode bits, never the reverse.
    std::os::unix::fs::fchown(&file, Some(uid), Some(gid))?;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

pub fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

pub fn run_as(cmd: &mut Command, uid: u32, gid: u32) -> io::Result<&mut Command> {
    use std::os::unix::process::CommandExt;
    Ok(cmd.uid(uid).gid(gid))
}

pub fn drop_check(uid: u32, gid: u32) -> String {
    use std::os::unix::process::CommandExt;
    let Some(program) = ["/usr/bin/true", "/bin/true"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
    else {
        return "drop check: no /usr/bin/true to run".to_owned();
    };
    // Only the system's `true` runs here, with this process's uid at most: never a downloaded file.
    let step = |with_uid: bool| {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .gid(gid);
        if with_uid {
            cmd.uid(uid);
        }
        cmd.status().map(|_| ())
    };
    let shown = |r: &io::Result<()>| match r {
        Ok(()) => "ok".to_owned(),
        Err(e) => match e.raw_os_error() {
            Some(n) => format!("errno {n} {:?}", e.kind()),
            None => format!("{e}"),
        },
    };
    let gid_only = step(false);
    let both = step(true);
    let verdict = match (&gid_only, &both) {
        (Err(_), _) => format!("setgid {gid} is refused here"),
        (Ok(()), Err(_)) => format!("setuid {uid} is refused here"),
        (Ok(()), Ok(())) => "the drop works, so the exec of the candidate itself was refused".to_owned(),
    };
    format!(
        "drop check with {program}: gid {gid} alone {}, as {uid}:{gid} {}: {verdict}",
        shown(&gid_only),
        shown(&both)
    )
}

pub fn spawn_retryable(e: &io::Error) -> bool {
    // EPERM, EBUSY, ETXTBSY: the same numbers on Linux and macOS.
    matches!(e.raw_os_error(), Some(1 | 16 | 26))
}

pub fn effective_uid() -> Option<u32> {
    // The owner of `/proc/self` is the effective uid, so no libc call is needed; where /proc is
    // missing (macOS), a fresh file is owned by the (file-system) uid, the same for a plain process.
    if let Ok(meta) = fs::metadata("/proc/self") {
        return Some(meta.uid());
    }
    let probe = std::env::temp_dir().join(format!("crew-uid-{}", std::process::id()));
    let uid = File::create(&probe).and_then(|f| f.metadata()).map(|m| m.uid()).ok();
    let _ = fs::remove_file(&probe);
    uid
}

#[cfg(target_os = "linux")]
pub fn own_passwd() -> Option<(u32, String)> {
    let uid = fs::metadata("/proc/self").ok()?.uid();
    Some((uid, fs::read_to_string("/etc/passwd").ok()?))
}

#[cfg(not(target_os = "linux"))]
pub fn own_passwd() -> Option<(u32, String)> {
    None
}

#[cfg(target_os = "linux")]
pub fn parent_pid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (comm) state ppid ...`: comm may hold spaces and parentheses, so read after the last `)`.
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
pub fn parent_pid(_pid: u32) -> Option<u32> {
    None
}

#[cfg(target_os = "linux")]
pub fn process_args(pid: u32) -> Vec<String> {
    fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap_or_default()
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

#[cfg(not(target_os = "linux"))]
pub fn process_args(_pid: u32) -> Vec<String> {
    Vec::new()
}

#[cfg(target_os = "linux")]
pub fn own_parent() -> Result<u32> {
    parent_pid(std::process::id())
        .ok_or_else(|| crate::client::CrewError::Local("cannot read this process's parent from /proc".to_owned()))
}

#[cfg(not(target_os = "linux"))]
pub fn own_parent() -> Result<u32> {
    Ok(std::os::unix::process::parent_id())
}

#[cfg(target_os = "linux")]
pub fn process_alive(pid: u32, uid: Option<u32>) -> std::result::Result<(), &'static str> {
    let meta = fs::metadata(format!("/proc/{pid}")).map_err(|_| "process gone")?;
    if uid.is_some_and(|u| u != meta.uid()) {
        return Err("process of another user");
    }
    Ok(())
}

// NOTE: untested (macOS, BSD): `kill -0` from the system, with argv only.
#[cfg(not(target_os = "linux"))]
pub fn process_alive(pid: u32, _uid: Option<u32>) -> std::result::Result<(), &'static str> {
    let ran = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match ran {
        Ok(s) if s.success() => Ok(()),
        _ => Err("process gone"),
    }
}

/// The system's `kill`, by absolute path only: never one found on `PATH`.
fn kill_program() -> Option<&'static str> {
    ["/usr/bin/kill", "/bin/kill"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
}

/// Runs `kill SIGNAL -- TARGET`; whether it succeeded (for `-0`: whether the target exists).
fn kill(signal: &str, target: &str) -> bool {
    kill_program().is_some_and(|kill| {
        Command::new(kill)
            .args([signal, "--", target])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

pub fn terminate(pid: u32) {
    kill("-TERM", &pid.to_string());
}

pub fn own_process_group(cmd: &mut Command) -> &mut Command {
    std::os::unix::process::CommandExt::process_group(cmd, 0)
}

pub fn signal_group(pgid: u32, hard: bool) {
    // A pgid of 0 or 1 would name the caller's own group or every process.
    if pgid > 1 {
        kill(if hard { "-KILL" } else { "-TERM" }, &format!("-{pgid}"));
    }
}

pub fn group_alive(pgid: u32) -> bool {
    pgid > 1 && kill("-0", &format!("-{pgid}"))
}

/// The guard's script: `$1` the group, `$2` the system's `kill`. At its stdin's end it gives the
/// group 5 s to end by itself (the child sees its own stdin end at the same moment), then SIGTERM,
/// 5 s more, then SIGKILL. It ignores the terminal's SIGINT and SIGHUP (they reach the daemon's
/// group, where the guard lives), not SIGTERM, so a service manager's stop never waits for it.
const GUARD: &str = "trap '' INT HUP; read -r line; sleep 5; \"$2\" -TERM -- \"-$1\" 2>/dev/null || exit 0; \
                     sleep 5; \"$2\" -KILL -- \"-$1\" 2>/dev/null; exit 0";

pub fn group_guard(pgid: u32) -> Option<std::process::Child> {
    let kill = kill_program()?;
    if pgid <= 1 {
        return None;
    }
    Command::new("/bin/sh")
        .args(["-c", GUARD, "crew-group-guard", &pgid.to_string(), kill])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

pub fn shutdown_flag() -> io::Result<std::sync::Arc<std::sync::atomic::AtomicBool>> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    for signal in [SIGTERM, SIGINT] {
        signal_hook::flag::register(signal, std::sync::Arc::clone(&flag))?;
    }
    Ok(flag)
}

pub fn notify_service(socket: &std::ffi::OsStr, message: &str) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixDatagram;
    let bytes = socket.as_bytes();
    let sock = UnixDatagram::unbound()?;
    match bytes.split_first() {
        Some((b'@', name)) => send_abstract(&sock, name, message),
        Some((b'/', _)) => sock.send_to(message.as_bytes(), Path::new(socket)).map(|_| ()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NOTIFY_SOCKET is neither an absolute path nor an abstract name",
        )),
    }
}

#[cfg(target_os = "linux")]
fn send_abstract(sock: &std::os::unix::net::UnixDatagram, name: &[u8], message: &str) -> io::Result<()> {
    use std::os::linux::net::SocketAddrExt;
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    sock.send_to_addr(message.as_bytes(), &addr).map(|_| ())
}

#[cfg(not(target_os = "linux"))]
fn send_abstract(_sock: &std::os::unix::net::UnixDatagram, _name: &[u8], _message: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "abstract socket names are Linux only",
    ))
}

pub fn reexec(exe: &Path, args: &[std::ffi::OsString]) -> io::Error {
    use std::os::unix::process::CommandExt;
    Command::new(exe).args(args).exec()
}

pub fn open_terminal() -> io::Result<(File, File)> {
    Ok((
        File::open("/dev/tty")?,
        OpenOptions::new().write(true).open("/dev/tty")?,
    ))
}

#[cfg(not(target_os = "macos"))]
pub fn notifier_command(program: &Path, title: &str, text: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(["--app-name=crew", "--", title, text]);
    cmd
}

#[cfg(target_os = "macos")]
pub fn notifier_command(program: &Path, title: &str, text: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.args([
        "-e",
        "on run argv",
        "-e",
        "display notification (item 2 of argv) with title (item 1 of argv)",
        "-e",
        "end run",
        title,
        text,
    ]);
    cmd
}

pub fn connect_inbox(path: &Path) -> io::Result<InboxConn> {
    let conn = UnixStream::connect(path)?;
    conn.set_write_timeout(Some(WRITE_WAIT))?;
    Ok(conn)
}

pub fn inbox_alive(path: &Path) -> bool {
    path.exists()
}

pub fn usable_socket(path: &Path, uid: Option<u32>) -> std::result::Result<(), &'static str> {
    if !path.is_absolute() {
        return Err("socket path not absolute");
    }
    let meta = fs::symlink_metadata(path).map_err(|_| "socket gone")?;
    if !meta.file_type().is_socket() {
        return Err("not a socket");
    }
    if uid.is_some_and(|u| u != meta.uid()) {
        return Err("socket of another user");
    }
    Ok(())
}

fn alias_tmp(link: &Path) -> io::Result<std::path::PathBuf> {
    let name = link
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the alias has no file name"))?;
    Ok(link.with_file_name(format!(".{}.alias-{}", name.to_string_lossy(), std::process::id())))
}

pub fn make_alias(link: &Path, target: &Path) -> io::Result<()> {
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the program has no file name"))?;
    let tmp = alias_tmp(link)?;
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(name, &tmp)?;
    fs::rename(&tmp, link).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

pub fn is_alias(link: &Path, target: &Path) -> bool {
    fs::read_link(link).is_ok_and(|to| Some(to.as_os_str()) == target.file_name())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("crew-platform-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn private_files_and_dirs_get_their_modes() {
        let dir = temp("modes");
        let file = dir.join("f");
        private_mode(OpenOptions::new().write(true).create_new(true))
            .open(&file)
            .expect("create");
        let mode = |p: &Path| file_mode(&fs::metadata(p).expect("meta")).expect("mode") & 0o777;
        assert_eq!(mode(&file), 0o600);
        let sub = dir.join("a/b");
        private_dir_mode(DirBuilder::new().recursive(true))
            .create(&sub)
            .expect("mkdir");
        assert_eq!(mode(&sub), 0o700);
        set_mode(&file, 0o755).expect("chmod");
        assert_eq!(mode(&file), 0o755);
        assert!(is_executable(&fs::metadata(&file).expect("meta")));
        assert_eq!(
            file_uid(&fs::metadata(&file).expect("meta")),
            effective_uid(),
            "a new file is the process's"
        );
        assert!(sync_dir(&dir).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_file_with_several_links_has_a_link_id() {
        let dir = temp("links");
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::write(&a, "x").expect("a");
        assert_eq!(hard_link_id(&fs::metadata(&a).expect("meta")), None);
        fs::hard_link(&a, &b).expect("link");
        let id = hard_link_id(&fs::metadata(&a).expect("meta")).expect("linked");
        assert_eq!(hard_link_id(&fs::metadata(&b).expect("meta")), Some(id));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_id_tells_files_apart_and_a_file_is_given_to_its_own_owner() {
        let dir = temp("ids");
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::write(&a, "x").expect("a");
        fs::write(&b, "x").expect("b");
        let opened = File::open(&a).expect("open");
        let id = |p: &Path| file_id(&fs::symlink_metadata(p).expect("meta"));
        assert_eq!(file_id(&opened.metadata().expect("meta")), id(&a));
        assert_ne!(id(&a), id(&b));
        let uid = file_uid(&opened.metadata().expect("meta")).expect("uid");
        give_to(&opened, uid).expect("chown to itself");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Root's `chmod` of the worker's directories goes through one descriptor: a link planted at
    /// the path is refused and its target keeps its mode (a path `chmod` would follow it).
    #[test]
    fn owner_and_mode_are_set_through_the_descriptor_never_a_link() {
        let dir = temp("own");
        let me = fs::metadata(&dir).expect("meta");
        let (uid, gid) = (me.uid(), me.gid());
        let sub = dir.join("sub");
        fs::create_dir(&sub).expect("sub");
        set_owner_and_mode(&sub, uid, gid, 0o750).expect("own the directory");
        let mode = |p: &Path| fs::metadata(p).expect("meta").mode() & 0o7777;
        assert_eq!(mode(&sub), 0o750);
        let file = dir.join("f");
        fs::write(&file, "x").expect("file");
        set_owner_and_mode(&file, uid, gid, 0o640).expect("own the file");
        assert_eq!(mode(&file), 0o640);
        let victim = dir.join("victim");
        fs::create_dir(&victim).expect("victim");
        set_mode(&victim, 0o700).expect("chmod");
        let link = dir.join("link");
        std::os::unix::fs::symlink(&victim, &link).expect("link");
        let err = set_owner_and_mode(&link, uid, gid, 0o777).expect_err("a link");
        assert!(err.to_string().contains("is a link"), "{err}");
        assert_eq!(mode(&victim), 0o700, "the link's target is untouched");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn this_process_is_alive_and_has_a_parent() {
        assert_eq!(process_alive(std::process::id(), effective_uid()), Ok(()));
        let parent = own_parent().expect("parent");
        assert_eq!(parent, std::os::unix::process::parent_id());
        if cfg!(target_os = "linux") {
            assert_eq!(parent_pid(std::process::id()), Some(parent));
            assert!(!process_args(std::process::id()).is_empty());
            assert_eq!(
                process_alive(std::process::id(), effective_uid().map(|u| u + 1)),
                Err("process of another user")
            );
        } else {
            assert_eq!(parent_pid(std::process::id()), None);
            assert!(process_args(std::process::id()).is_empty());
        }
    }

    /// A real SIGTERM, then SIGINT, to this test process: each sets the flag, and neither ends the
    /// process any more.
    #[test]
    fn sigterm_and_sigint_set_the_shutdown_flag_instead_of_ending_the_process() {
        use std::sync::atomic::Ordering;
        let flag = shutdown_flag().expect("register");
        assert!(!flag.load(Ordering::SeqCst));
        for signal in ["-TERM", "-INT"] {
            assert!(kill(signal, &std::process::id().to_string()), "{signal}");
            let start = std::time::Instant::now();
            while !flag.swap(false, Ordering::SeqCst) {
                assert!(start.elapsed() < Duration::from_secs(5), "{signal} never set the flag");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn a_socket_must_be_absolute_a_socket_and_its_owners() {
        let dir = temp("sock");
        let sock = dir.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        let me = effective_uid();
        assert_eq!(usable_socket(&sock, me), Ok(()));
        assert!(inbox_alive(&sock));
        assert!(connect_inbox(&sock).is_ok());
        assert_eq!(usable_socket(&sock, me.map(|u| u + 1)), Err("socket of another user"));
        assert_eq!(usable_socket(&dir, me), Err("not a socket"));
        assert_eq!(
            usable_socket(Path::new("rel.sock"), me),
            Err("socket path not absolute")
        );
        assert_eq!(usable_socket(&dir.join("gone.sock"), me), Err("socket gone"));
        assert!(!inbox_alive(&dir.join("gone.sock")));
        let _ = fs::remove_dir_all(&dir);
    }
}
