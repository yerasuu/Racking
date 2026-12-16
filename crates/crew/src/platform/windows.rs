//! Windows. `crew` binds no Windows API (no extra crate), so several operations have no
//! implementation yet and keep what `crew` always did here: no owner or mode checks (the files
//! rely on the ACL of the user's profile), no process tree, no `crew root`. Each such item says
//! so; giving it a real implementation is a change of behaviour, with its own task and tests.

use std::fs::{DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::path::Path;
use std::process::Command;

use super::ConfigBase;
use crate::client::{CrewError, Result};

pub const CONFIG_BASE: ConfigBase = ConfigBase::AppData;
pub const HOME_VAR: &str = "USERPROFILE";
pub const USER_BIN: &str = "AppData\\Local\\crewwire\\bin";
pub const OLD_USER_BIN: &str = "AppData\\Local\\Racking\\bin";
pub const HOOK_EXT: &str = "ps1";
pub const HOOK_SHELL: Option<&str> = Some("powershell");

pub fn hook_command(script: &str) -> String {
    format!("powershell -NoProfile -ExecutionPolicy Bypass -File \"{script}\"")
}
pub const FILE_MODES: bool = false;
pub const WINDOWS_PATHS: bool = true;
pub const FOLDS_CASE: bool = true;
/// Planned: per-action elevated scheduled tasks the owner creates (decision #100, phase 3).
pub const ROOT_ACTIONS: bool = false;
pub const RUNNING_EXE_LOCKED: bool = true;
pub const SYSTEM_INSTALL: bool = false;
pub const INBOX_NEEDS_TOKEN: bool = true;
pub const NOTIFIER: &str = "powershell.exe";
pub const NOTIFIER_NAME: &str = "powershell.exe on PATH";

pub type InboxConn = File;

/// The toast script: constant, reading its text from the environment.
const TOAST: &str = "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
$x = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); \
$t = $x.GetElementsByTagName('text'); \
$t.Item(0).AppendChild($x.CreateTextNode($env:CREW_NOTIFY_TITLE)) > $null; \
$t.Item(1).AppendChild($x.CreateTextNode($env:CREW_NOTIFY_TEXT)) > $null; \
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe').Show([Windows.UI.Notifications.ToastNotification]::new($x))";

/// The file inherits the ACL of its folder, private to the user in the user's profile.
pub fn private_mode(opts: &mut OpenOptions) -> &mut OpenOptions {
    opts
}

pub fn private_dir_mode(builder: &mut DirBuilder) -> &mut DirBuilder {
    builder
}

pub fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

pub fn set_file_mode(_file: &File, _mode: u32) -> io::Result<()> {
    Ok(())
}

pub fn file_uid(_meta: &Metadata) -> Option<u32> {
    None
}

pub fn file_mode(_meta: &Metadata) -> Option<u32> {
    None
}

pub fn is_executable(_meta: &Metadata) -> bool {
    false
}

pub fn hard_link_id(_meta: &Metadata) -> Option<(u64, u64)> {
    None
}

pub fn file_id(_meta: &Metadata) -> Option<(u64, u64)> {
    None
}

pub fn give_to(_file: &File, _uid: u32) -> io::Result<()> {
    Ok(())
}

pub fn set_owner(_path: &Path, _uid: u32, _gid: u32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "files have no owner uid on Windows",
    ))
}

pub fn set_file_owner(_file: &File, _uid: u32, _gid: u32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "files have no owner uid on Windows",
    ))
}

pub fn opened_dir_path(_dir: &File) -> Option<std::path::PathBuf> {
    None
}

pub fn set_owner_and_mode(_path: &Path, _uid: u32, _gid: u32, _mode: u32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "files have no owner uid on Windows",
    ))
}

pub fn file_gid(_meta: &Metadata) -> Option<u32> {
    None
}

pub fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// NOTE: no uid on Windows; the system install that needs it is Linux only.
pub fn run_as(_cmd: &mut Command, _uid: u32, _gid: u32) -> io::Result<&mut Command> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no uid to run as on Windows",
    ))
}

/// NOTE: no uid on Windows, so no drop to check.
pub fn drop_check(_uid: u32, _gid: u32) -> String {
    "no uid to drop to on Windows".to_owned()
}

pub fn spawn_retryable(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ResourceBusy | io::ErrorKind::ExecutableFileBusy
    )
}

/// NOTE: no uid on Windows; an elevated token cannot be told cheaply either (SECURITY.md).
pub fn effective_uid() -> Option<u32> {
    None
}

pub fn own_passwd() -> Option<(u32, String)> {
    None
}

pub fn parent_pid(_pid: u32) -> Option<u32> {
    None
}

pub fn process_args(_pid: u32) -> Vec<String> {
    Vec::new()
}

// NOTE: untested. Windows offers no parent pid without an API crew does not bind, so the hook
// passes it (docs/hooks/settings.windows.example.json).
pub fn own_parent() -> Result<u32> {
    Err(CrewError::Usage(
        "on Windows pass --pid PID (the Claude Code process the hook runs under)".to_owned(),
    ))
}

// NOTE: untested. Without a process API, Windows entries go only by age and `unregister`.
pub fn process_alive(_pid: u32, _uid: Option<u32>) -> std::result::Result<(), &'static str> {
    Ok(())
}

pub fn terminate(_pid: u32) {}

/// No process groups without a Windows API: the child's own processes are not tracked.
pub fn own_process_group(cmd: &mut Command) -> &mut Command {
    cmd
}

pub fn signal_group(_pgid: u32, _hard: bool) {}

pub fn group_alive(_pgid: u32) -> bool {
    false
}

pub fn group_guard(_pgid: u32) -> Option<std::process::Child> {
    None
}

/// NOTE: std has no Ctrl-C handler without `unsafe` and `crew` binds no Windows API, so nothing
/// sets this flag: Ctrl-C or a stop ends the daemon at once, as before.
pub fn shutdown_flag() -> io::Result<std::sync::Arc<std::sync::atomic::AtomicBool>> {
    Ok(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))
}

pub fn notify_service(_socket: &std::ffi::OsStr, _message: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no service manager notification on Windows",
    ))
}

pub fn reexec(_exe: &Path, _args: &[std::ffi::OsString]) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "Windows cannot replace a running process")
}

pub fn open_terminal() -> io::Result<(File, File)> {
    Ok((File::open("CONIN$")?, OpenOptions::new().write(true).open("CONOUT$")?))
}

pub const CLAUDE_EXE: &str = "claude.exe";
pub const CHILD_ENV_EXTRA: &[&str] = &[
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "USERNAME",
    "PATHEXT",
    "COMSPEC",
];

/// `BELOW_NORMAL_PRIORITY_CLASS` of the process creation flags.
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

pub fn low_priority_command(program: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(program);
    cmd.creation_flags(BELOW_NORMAL_PRIORITY_CLASS);
    cmd
}

pub fn notifier_command(program: &Path, title: &str, text: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", TOAST])
        .env("CREW_NOTIFY_TITLE", title)
        .env("CREW_NOTIFY_TEXT", text);
    cmd
}

// NOTE: untested. A named pipe opens like a file (`\\.\pipe\...`); the docs say the path is in the
// variable but do not show its form.
pub fn connect_inbox(path: &Path) -> io::Result<InboxConn> {
    OpenOptions::new().write(true).open(path)
}

pub fn inbox_alive(_path: &Path) -> bool {
    true
}

pub fn usable_socket(_path: &Path, _uid: Option<u32>) -> std::result::Result<(), &'static str> {
    Ok(())
}

pub fn make_alias(link: &Path, target: &Path) -> io::Result<()> {
    let name = link
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the alias has no file name"))?;
    let tmp = link.with_file_name(format!(".{}.alias-{}", name.to_string_lossy(), std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(target, &tmp)?;
    std::fs::rename(&tmp, link).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub fn is_alias(link: &Path, target: &Path) -> bool {
    matches!((std::fs::read(link), std::fs::read(target)), (Ok(a), Ok(b)) if a == b)
}
