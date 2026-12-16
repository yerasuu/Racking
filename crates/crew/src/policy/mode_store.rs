//! Where the worker's mode is kept and who may change it (decision #101, phase 3;
//! `docs/layout.md`). Every reader and writer of the mode goes through a `ModeStore`, which
//! `Layout::mode_store` builds; no other module names the mode files (`tests/mode_gate.rs`).
//!
//! The user install: `mode.json` in the config directory, read and written as it always was.
//!
//! The system install: the owner's `mode.json` in the root-owned policy directory is the
//! authority. It counts only while it passes `Trust::Root` (a regular file owned by root that group
//! and others may not write, in root's directories); missing or untrusted, the mode is `off`. Only
//! root writes it (`sudo crew mode set`). In the worker's state directory lies its overlay,
//! `limits.json`, which the worker writes (`crew mode narrow`, `limit add`, `limit apply`) and which
//! may only narrow: a stricter mode, more limits. The mode in force is the stricter of the two. An
//! overlay that is damaged, asks for `open`, is a link, or is not a file of the worker that group
//! and others cannot write is ignored with a warning; a mode in it that does not narrow the owner's
//! is ignored the same way, while its limits still apply, since a limit only ever narrows.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::limits::Limit;
use super::mode::{self, Effective, Mode, Stored};
use crate::client::{CrewError, Result};
use crate::layout::{Dirs, SystemRoot, Trust};
use crate::platform;

/// The largest overlay read: a mode and a few limits.
const OVERLAY_MAX_BYTES: u64 = 64 * 1024;

/// Who changes the mode, which decides where a change goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writer {
    /// The user install: `mode.json` in the config directory, as always.
    User,
    /// Root in a system install (the owner's `sudo crew mode ...`): the owner's `mode.json`, with
    /// the worker's overlay folded in and then removed.
    Root,
    /// The worker in a system install: only its narrowing overlay.
    Worker,
}

/// The mode files of one install; see the module documentation.
#[derive(Clone, Debug)]
pub struct ModeStore {
    /// `mode.json`: the user's, or the owner's root-owned one in a system install.
    file: PathBuf,
    system: Option<System>,
}

#[derive(Clone, Debug)]
struct System {
    /// `limits.json` in the worker's state directory.
    overlay: PathBuf,
    root: SystemRoot,
    worker_uid: u32,
    /// This process's effective uid; `None` when it cannot be told (then never root).
    euid: Option<u32>,
}

/// The worker's overlay as it is stored. Times are Unix seconds.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    /// A mode stricter than the owner's; never `open`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<Limit>,
    #[serde(default)]
    pub set_at: u64,
}

/// What the system install's overlay did to the owner's mode.
#[derive(Debug, PartialEq, Eq)]
pub enum OverlayState {
    /// There is none.
    Absent,
    /// It narrows: the mode it set, if it did, the limits it added beyond the owner's, and why a
    /// mode in it was not applied.
    Narrowing {
        mode: Option<Mode>,
        limits: Vec<String>,
        ignored: Option<String>,
    },
    /// Nothing in it narrows what is in force; why.
    Idle(String),
    /// Unusable as a whole (damaged, `open`, a link, not the worker's...); why.
    Ignored(String),
}

impl OverlayState {
    /// The `overlay:` line of `crew mode show` and `crew whoami`, with control characters escaped
    /// since a reason may quote the worker's file.
    #[must_use]
    pub fn line(&self) -> String {
        let line = match self {
            Self::Absent => "overlay: none".to_owned(),
            Self::Narrowing { mode, limits, ignored } => {
                let mut parts = Vec::with_capacity(3);
                if let Some(m) = mode {
                    parts.push(format!("mode {m}"));
                }
                if !limits.is_empty() {
                    parts.push(format!("limits {}", limits.join(" ")));
                }
                if let Some(why) = ignored {
                    parts.push(format!("{why}, ignored"));
                }
                format!("overlay: narrowing ({})", parts.join("; "))
            }
            Self::Idle(why) => format!("overlay: not narrowing ({why})"),
            Self::Ignored(why) => format!("overlay: ignored ({why})"),
        };
        printable(&line)
    }
}

/// The mode in force, and in a system install what the overlay did (`None` in the user install).
#[derive(Debug)]
pub struct Reading {
    pub effective: Effective,
    pub overlay: Option<OverlayState>,
}

/// The locks a change holds from its read to its write; released when dropped.
#[must_use]
pub struct StoreLock {
    _held: Vec<fs::File>,
    /// Whether the worker's state directory is locked too. Root only tries it: the worker can
    /// hold that lock forever, and must never be able to veto the owner's change (`set off`).
    overlay: bool,
}

impl ModeStore {
    /// The user install's `mode.json` at `file`.
    #[must_use]
    pub fn user(file: PathBuf) -> Self {
        Self { file, system: None }
    }

    /// The user install with its `mode.json` in `dir`, for an explicit directory (tests).
    #[must_use]
    pub fn user_in(dir: &Path) -> Self {
        Self::user(dir.join(crate::layout::MODE_FILE))
    }

    /// A system install: the owner's `file` checked against `root`, the worker's `overlay`, and the
    /// uid of this process (`platform::effective_uid` in production), which makes it root's or the
    /// worker's writer.
    #[must_use]
    pub fn system(file: PathBuf, overlay: PathBuf, root: SystemRoot, worker_uid: u32, euid: Option<u32>) -> Self {
        Self {
            file,
            system: Some(System {
                overlay,
                root,
                worker_uid,
                euid,
            }),
        }
    }

    /// `mode.json`.
    #[must_use]
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The overlay, in a system install.
    #[must_use]
    pub fn overlay_file(&self) -> Option<&Path> {
        self.system.as_ref().map(|s| s.overlay.as_path())
    }

    #[must_use]
    pub fn writer(&self) -> Writer {
        match &self.system {
            None => Writer::User,
            Some(s) if s.euid == Some(s.root.uid()) => Writer::Root,
            Some(_) => Writer::Worker,
        }
    }

    /// Fails for the worker of a system install, which may not change the owner's mode: `what` is
    /// the `crew mode` subcommand it ran.
    ///
    /// # Errors
    ///
    /// The worker's writer, with what to run instead.
    pub fn require_owner(&self, what: &str) -> Result<()> {
        if self.writer() != Writer::Worker {
            return Ok(());
        }
        Err(CrewError::Local(format!(
            "in a system install only root changes the owner's mode: run it with sudo from your own terminal \
             (sudo crew mode {what}); the worker may only narrow it (crew mode narrow off, crew mode limit add, \
             crew mode limit apply)"
        )))
    }

    /// The uid that must keep owning the worker's files this process writes: the worker's when root
    /// writes them in a system install (`journal::audit_for`), `None` otherwise.
    #[must_use]
    pub fn audit_owner(&self) -> Option<u32> {
        match (&self.system, self.writer()) {
            (Some(s), Writer::Root) => Some(s.worker_uid),
            _ => None,
        }
    }

    /// The mode in force at `now`.
    #[must_use]
    pub fn read(&self, now: u64) -> Effective {
        self.reading(now).effective
    }

    /// The mode in force at `now`, and what the overlay did to it.
    #[must_use]
    pub fn reading(&self, now: u64) -> Reading {
        let Some(s) = &self.system else {
            return Reading {
                effective: mode::read(&self.file, now),
                overlay: None,
            };
        };
        let base = self.authoritative(s, now);
        let (effective, state) = match read_overlay(&s.overlay, s.worker_uid, now) {
            Ok(None) => (base, OverlayState::Absent),
            Err(why) => {
                warn(&format!("{why}; the overlay is ignored"));
                (base, OverlayState::Ignored(why))
            }
            Ok(Some(o)) => narrow(base, o, &s.overlay),
        };
        Reading {
            effective,
            overlay: Some(state),
        }
    }

    /// The owner's mode alone: `off` when `mode.json` is missing or fails `Trust::Root`.
    fn authoritative(&self, s: &System, now: u64) -> Effective {
        match fs::symlink_metadata(&self.file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Effective::fallback(
                    Mode::Off,
                    format!(
                        "{} does not exist: in a system install the mode is the owner's, off until set with \
                         sudo crew mode set NAME",
                        self.file.display()
                    ),
                );
            }
            Err(e) => return Effective::fallback(Mode::Off, format!("cannot inspect {}: {e}", self.file.display())),
            Ok(_) => {}
        }
        match Trust::Root(s.root.clone()).check(&self.file) {
            Some(why) => Effective::fallback(
                Mode::Off,
                format!("{why}; the owner sets the mode again with sudo crew mode set NAME"),
            ),
            None => mode::read(&self.file, now),
        }
    }

    /// Takes what a change holds across its read, decision and write: `mode.json.lock` for the user
    /// and for root, and the worker's state directory (locked as a directory, so root creates no
    /// file there) for the worker of a system install. Root only tries the state directory's lock
    /// once: `mode.json.lock` in root's directory alone orders root's changes, and a worker holding
    /// its own directory's lock must not block the owner's kill switch; then the overlay is folded
    /// in but left in place (`save`), which only keeps a narrowing.
    ///
    /// # Errors
    ///
    /// A directory is missing in a system install (`Dirs::check`), or a lock cannot be taken.
    pub fn lock(&self, dirs: Dirs) -> Result<StoreLock> {
        let parent = |p: &Path| {
            p.parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| CrewError::Local(format!("{} has no directory", p.display())))
        };
        let mut held = Vec::with_capacity(2);
        let mut overlay = true;
        if self.writer() != Writer::Worker {
            let dir = parent(&self.file)?;
            dirs.check(&dir)?;
            held.push(mode::lock(&dir).map_err(CrewError::Local)?);
        }
        if let Some(s) = &self.system {
            let dir = parent(&s.overlay)?;
            dirs.check(&dir)?;
            let file = fs::File::open(&dir);
            if self.writer() == Writer::Root {
                match file.map_err(|e| e.to_string()).and_then(|f| match f.try_lock() {
                    Ok(()) => Ok(f),
                    Err(fs::TryLockError::WouldBlock) => Err("another process holds it".to_owned()),
                    Err(fs::TryLockError::Error(e)) => Err(e.to_string()),
                }) {
                    Ok(f) => held.push(f),
                    Err(why) => {
                        overlay = false;
                        eprintln!(
                            "crew: warning: cannot lock the worker's {} ({}); the owner's change goes ahead and the \
                             worker's overlay is folded in but left in place",
                            printable(&dir.display().to_string()),
                            printable(&why)
                        );
                    }
                }
            } else {
                let file = file.map_err(|e| CrewError::Local(format!("cannot open {}: {e}", dir.display())))?;
                held.push(mode::wait_lock(file, &dir).map_err(CrewError::Local)?);
            }
        }
        Ok(StoreLock { _held: held, overlay })
    }

    /// What a change of the user or of root starts from, under `lock`: the stored mode (`auto` in
    /// the user install when none was set, `off` in a system install), and for root with the
    /// overlay folded in: its limits added, its mode taken when it narrows the owner's.
    ///
    /// # Errors
    ///
    /// `mode.json` is unusable (damaged, a link, untrusted...): the change must not guess.
    pub fn load(&self, now: u64) -> std::result::Result<Stored, String> {
        let Some(s) = &self.system else {
            return Ok(mode::load(&self.file, now)?.unwrap_or_else(|| unset(Mode::Auto, now)));
        };
        let exists = fs::symlink_metadata(&self.file).is_ok();
        if exists && let Some(why) = Trust::Root(s.root.clone()).check(&self.file) {
            return Err(why);
        }
        let mut stored = mode::load(&self.file, now)?.unwrap_or_else(|| unset(Mode::Off, now));
        if let Ok(Some(o)) = read_overlay(&s.overlay, s.worker_uid, now) {
            let in_force = self.authoritative(s, now).mode;
            if let Some(m) = o.mode.filter(|m| *m != in_force && m.narrows(in_force)) {
                stored.mode = m;
                stored.set_at = now;
                stored.expires_at = None;
                stored.then = None;
                stored.recipe = None;
            }
            stored.limits = mode::merge(std::mem::take(&mut stored.limits), o.limits);
        }
        Ok(stored)
    }

    /// Writes a change of the user or of root, under `lock`: the user's `mode.json` as always;
    /// root's `mode.json` mode 644, then the overlay it folded in is removed, unless `lock` could
    /// not take the worker's directory (the overlay then stays: it only narrows, and a worker
    /// writing it right now must not lose its narrowing).
    ///
    /// # Errors
    ///
    /// The file could not be written, or the worker tried (it writes only `save_overlay`).
    pub fn save(&self, stored: &Stored, lock: &StoreLock) -> std::result::Result<(), String> {
        let Some(s) = &self.system else {
            return mode::write(&self.file, stored);
        };
        if self.writer() != Writer::Root {
            return Err(format!(
                "{} is the owner's: only root writes it (sudo crew mode ...)",
                self.file.display()
            ));
        }
        mode::write_shared(&self.file, stored)?;
        if !lock.overlay {
            return Ok(());
        }
        match fs::remove_file(&s.overlay) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!(
                "{} is written, but the worker's overlay {} could not be removed ({e}), so it still narrows the mode",
                self.file.display(),
                s.overlay.display()
            )),
        }
    }

    /// The worker's overlay as it stands, under `lock`; an unusable one (ignored when read) is
    /// replaced by an empty one, since nothing in it was in force.
    #[must_use]
    pub fn overlay(&self, now: u64) -> Overlay {
        self.system
            .as_ref()
            .and_then(|s| read_overlay(&s.overlay, s.worker_uid, now).ok().flatten())
            .unwrap_or_default()
    }

    /// Writes the worker's overlay atomically, mode 600, under `lock`.
    ///
    /// # Errors
    ///
    /// Not a system install, an overlay that would not narrow (`open`), or the file could not be
    /// written.
    pub fn save_overlay(&self, overlay: &Overlay) -> std::result::Result<(), String> {
        let Some(s) = &self.system else {
            return Err("the user install has no overlay".to_owned());
        };
        if overlay.mode == Some(Mode::Open) {
            return Err("open never narrows a mode".to_owned());
        }
        let text = serde_json::to_string(overlay).map_err(|e| e.to_string())?;
        super::journal::write_private(&s.overlay, &text)
    }
}

/// A mode never set, as a change starts from it.
fn unset(mode: Mode, now: u64) -> Stored {
    Stored {
        mode,
        set_at: now,
        expires_at: None,
        then: None,
        limits: Vec::new(),
        recipe: None,
    }
}

/// The owner's mode narrowed by the overlay `o` read from `path`.
fn narrow(base: Effective, o: Overlay, path: &Path) -> (Effective, OverlayState) {
    let mut e = base;
    let before = e.limits.len();
    e.limits = mode::merge(std::mem::take(&mut e.limits), o.limits);
    let added: Vec<String> = e.limits[before..].iter().map(ToString::to_string).collect();
    let mut ignored = None;
    let applied = match o.mode {
        Some(m) if m == e.mode => None,
        Some(m) if m.narrows(e.mode) => {
            e = Effective {
                mode: m,
                set_at: Some(o.set_at),
                expires_at: None,
                then: None,
                fallback: Some(format!("narrowed by the worker's {}", path.display())),
                limits: e.limits,
                recipe: None,
            };
            Some(m)
        }
        Some(m) => {
            let why = format!("its mode {m} does not narrow {}", e.mode);
            warn(&format!("{}: {why}, so that part is ignored", path.display()));
            ignored = Some(why);
            None
        }
        None => None,
    };
    let state = if applied.is_some() || !added.is_empty() {
        OverlayState::Narrowing {
            mode: applied,
            limits: added,
            ignored,
        }
    } else {
        OverlayState::Idle(ignored.unwrap_or_else(|| "everything in it is already in force".to_owned()))
    };
    (e, state)
}

/// The overlay at `path`, `None` when there is none.
///
/// # Errors
///
/// Why it is ignored: a link or not a regular file, not the worker's, writable by group or others,
/// replaced while opened, too large, damaged, `open`, an invalid limit, or set in the future.
fn read_overlay(path: &Path, worker_uid: u32, now: u64) -> std::result::Result<Option<Overlay>, String> {
    let shown = path.display();
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot inspect {shown}: {e}")),
        Ok(m) => m,
    };
    if !meta.is_file() {
        return Err(format!("{shown} is not a plain file (a link?)"));
    }
    if let Some(uid) = platform::file_uid(&meta).filter(|u| *u != worker_uid) {
        return Err(format!(
            "{shown} is owned by uid {uid}, not the worker (uid {worker_uid})"
        ));
    }
    if let Some(bits) = platform::file_mode(&meta).map(|m| m & 0o777).filter(|m| m & 0o022 != 0) {
        return Err(format!("{shown} has mode {bits:o}: group and others may not write it"));
    }
    let file = fs::File::open(path).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let opened = file.metadata().map_err(|e| format!("cannot read {shown}: {e}"))?;
    if platform::file_id(&opened) != platform::file_id(&meta) {
        return Err(format!("{shown} was replaced while being read"));
    }
    let mut text = String::new();
    file.take(OVERLAY_MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read {shown}: {e}"))?;
    if text.len() as u64 > OVERLAY_MAX_BYTES {
        return Err(format!("{shown} is larger than {OVERLAY_MAX_BYTES} bytes"));
    }
    let o: Overlay = serde_json::from_str(&text).map_err(|e| format!("{shown} is damaged ({e})"))?;
    if o.mode == Some(Mode::Open) {
        return Err(format!("{shown} asks for mode open, which never narrows"));
    }
    for l in &o.limits {
        l.validate().map_err(|e| format!("{shown} is invalid: {e}"))?;
    }
    if o.set_at > now.saturating_add(mode::SKEW_SECS) {
        return Err(format!("{shown} is invalid: it was set in the future"));
    }
    Ok(Some(o))
}

/// One warning per process on stderr (never stdout, which is `crewwire-mcp`'s protocol and the
/// hook's answer), with control characters escaped since it may quote a file the worker wrote.
fn warn(why: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("crew: warning: {}", printable(why));
    }
}

fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_debug().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_store_reads_and_writes_mode_json_as_always() {
        let dir = std::env::temp_dir().join(format!("crew-mode-store-user-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let store = ModeStore::user_in(&dir);
        assert_eq!(store.writer(), Writer::User);
        assert_eq!(store.overlay_file(), None);
        assert!(store.require_owner("set auto").is_ok());
        assert_eq!(store.audit_owner(), None);
        let r = store.reading(10);
        assert_eq!((r.effective, r.overlay), (mode::read(store.file(), 10), None));
        assert_eq!(
            store.load(10).expect("load"),
            unset(Mode::Auto, 10),
            "never set is auto"
        );
        let lock = store.lock(Dirs::OnDemand).expect("lock");
        store
            .save(&mode::plan(Mode::Supervised, None, 5, Mode::Auto).expect("plan"), &lock)
            .expect("save");
        assert_eq!(store.read(10).mode, Mode::Supervised);
        assert!(store.save_overlay(&Overlay::default()).is_err(), "no overlay");
        fs::write(store.file(), "{").expect("damage");
        assert_eq!(store.read(10).mode, Mode::Off);
        assert!(store.load(10).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn modes_narrow_only_where_every_policy_agrees() {
        for m in Mode::ALL {
            assert!(Mode::Off.narrows(m) && m.narrows(Mode::Open) && m.narrows(m), "{m}");
        }
        assert!(Mode::Profile.narrows(Mode::Supervised));
        assert!(!Mode::Supervised.narrows(Mode::Profile));
        for (a, b) in [
            (Mode::Auto, Mode::Profile),
            (Mode::Profile, Mode::Auto),
            (Mode::Open, Mode::Auto),
        ] {
            assert!(!a.narrows(b), "{a} {b}");
        }
    }

    #[cfg(unix)]
    mod system {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        use super::*;

        /// A fabricated `/` owned by this test's uid, which stands for root (as `CREW_TEST_ROOT`
        /// and `CREW_TEST_ROOT_UID` do for the binary), with `etc/crew` and `var/lib/crew`.
        struct Tree {
            top: PathBuf,
            me: u32,
        }

        impl Tree {
            fn new(name: &str) -> Self {
                let top = std::env::temp_dir().join(format!("crew-mode-store-{name}-{}", std::process::id()));
                let _ = fs::remove_dir_all(&top);
                fs::create_dir_all(top.join("etc/crew")).expect("etc");
                fs::create_dir_all(top.join("var/lib/crew")).expect("var");
                let top = fs::canonicalize(&top).expect("canonical");
                for d in [&top, &top.join("etc"), &top.join("etc/crew")] {
                    chmod(d, 0o755);
                }
                let me = fs::metadata(&top).expect("top").uid();
                Self { top, me }
            }

            /// The store as root (`euid` the root uid) or as the worker (`euid` another uid); the
            /// worker's uid is this test's, so the overlays it writes are the worker's.
            fn store(&self, euid: u32, root_uid: u32) -> ModeStore {
                ModeStore::system(
                    self.mode(),
                    self.overlay(),
                    SystemRoot::for_test(&self.top, root_uid),
                    self.me,
                    Some(euid),
                )
            }

            fn root(&self) -> ModeStore {
                self.store(self.me, self.me)
            }

            fn worker(&self) -> ModeStore {
                self.store(self.me + 1, self.me)
            }

            fn mode(&self) -> PathBuf {
                self.top.join("etc/crew/mode.json")
            }

            fn overlay(&self) -> PathBuf {
                self.top.join("var/lib/crew/limits.json")
            }

            fn set(&self, m: Mode, limits: &[&str]) {
                let mut stored = mode::plan(m, None, 100, Mode::Auto).expect("plan");
                stored.limits = limits.iter().map(|l| l.parse().expect("limit")).collect();
                let root = self.root();
                let lock = root.lock(Dirs::Installed).expect("lock");
                root.save(&stored, &lock).expect("save");
            }

            fn overlay_text(&self, text: &str) {
                fs::write(self.overlay(), text).expect("overlay");
                chmod(&self.overlay(), 0o600);
            }
        }

        impl Drop for Tree {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.top);
            }
        }

        fn chmod(path: &Path, mode: u32) {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
        }

        fn why(e: &Effective) -> &str {
            e.fallback.as_deref().unwrap_or("")
        }

        #[test]
        fn a_trusted_mode_json_is_the_owners_mode_and_root_writes_it_644() {
            let t = Tree::new("trusted");
            assert_eq!(t.root().writer(), Writer::Root);
            assert_eq!(t.root().audit_owner(), Some(t.me));
            t.set(Mode::Supervised, &["net=none"]);
            assert_eq!(fs::metadata(t.mode()).expect("meta").mode() & 0o777, 0o644);
            let r = t.worker().reading(200);
            assert_eq!((r.effective.mode, r.effective.limits.len()), (Mode::Supervised, 1));
            assert_eq!(r.effective.fallback, None);
            assert_eq!(r.overlay, Some(OverlayState::Absent));
            assert_eq!(r.overlay.expect("state").line(), "overlay: none");
            let leftovers = fs::read_dir(t.top.join("etc/crew"))
                .expect("dir")
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .count();
            assert_eq!(leftovers, 0);
        }

        #[test]
        fn a_missing_or_untrusted_mode_json_is_off() {
            let t = Tree::new("untrusted");
            let e = t.worker().read(200);
            assert_eq!(e.mode, Mode::Off);
            assert!(why(&e).contains("does not exist"), "{e:?}");
            assert_eq!(
                t.root().load(200).expect("load").mode,
                Mode::Off,
                "a change starts from off"
            );

            t.set(Mode::Auto, &[]);
            assert_eq!(t.worker().read(200).mode, Mode::Auto);
            chmod(&t.mode(), 0o646);
            let e = t.worker().read(200);
            assert_eq!(e.mode, Mode::Off, "world-writable");
            assert!(
                why(&e).contains("chmod go-w") && why(&e).contains("sudo crew mode set"),
                "{e:?}"
            );
            assert!(t.root().load(200).is_err(), "no change from an untrusted file");
            chmod(&t.mode(), 0o664);
            assert_eq!(t.worker().read(200).mode, Mode::Off, "group-writable");
            chmod(&t.mode(), 0o640);
            assert_eq!(
                t.worker().read(200).mode,
                Mode::Auto,
                "group read is how the worker reads it"
            );
            chmod(&t.mode(), 0o644);

            let e = t.store(t.me + 1, t.me + 1).read(200);
            assert_eq!(e.mode, Mode::Off, "not root's");
            assert!(why(&e).contains("is owned by uid"), "{e:?}");

            chmod(&t.top.join("etc/crew"), 0o777);
            assert_eq!(t.worker().read(200).mode, Mode::Off, "a directory others may write");
            chmod(&t.top.join("etc/crew"), 0o755);

            let real = t.top.join("etc/crew/real.json");
            fs::rename(t.mode(), &real).expect("move");
            std::os::unix::fs::symlink(&real, t.mode()).expect("link");
            let e = t.worker().read(200);
            assert_eq!(e.mode, Mode::Off, "a link");
            assert!(why(&e).contains("is a link"), "{e:?}");
        }

        #[test]
        fn an_overlay_narrows_and_never_widens() {
            let t = Tree::new("overlay");
            t.set(Mode::Auto, &["net=none"]);
            let w = t.worker();
            assert_eq!(w.writer(), Writer::Worker);
            assert_eq!(w.audit_owner(), None);
            let _lock = w.lock(Dirs::Installed).expect("the worker locks its own directory");
            w.save_overlay(&Overlay {
                mode: Some(Mode::Off),
                limits: vec![
                    "run-deny=curl".parse().expect("limit"),
                    "net=none".parse().expect("limit"),
                ],
                set_at: 150,
            })
            .expect("narrow");
            assert_eq!(fs::metadata(t.overlay()).expect("meta").mode() & 0o777, 0o600);
            let r = w.reading(200);
            assert_eq!(r.effective.mode, Mode::Off);
            assert_eq!(r.effective.limits.len(), 2, "the owner's and the new one, once");
            assert!(
                why(&r.effective).contains("narrowed by the worker"),
                "{:?}",
                r.effective
            );
            let state = r.overlay.expect("state");
            assert_eq!(state.line(), "overlay: narrowing (mode off; limits run-deny=curl)");

            // A mode that does not narrow the owner's is ignored; its limits still narrow.
            t.overlay_text(r#"{"mode":"profile","limits":[{"kind":"tools-deny","values":["WebSearch"]}],"set_at":1}"#);
            let r = w.reading(200);
            assert_eq!((r.effective.mode, r.effective.limits.len()), (Mode::Auto, 2));
            assert_eq!(
                r.overlay.expect("state").line(),
                "overlay: narrowing (limits tools-deny=WebSearch; its mode profile does not narrow auto, ignored)"
            );
            t.overlay_text(r#"{"mode":"supervised","set_at":1}"#);
            let r = w.reading(200);
            assert_eq!(r.effective.mode, Mode::Auto);
            assert!(matches!(r.overlay, Some(OverlayState::Idle(_))), "{:?}", r.overlay);

            // Widening, damaged or foreign overlays are ignored as a whole.
            for (bad, why) in [
                (r#"{"mode":"open","set_at":1}"#, "asks for mode open"),
                ("{", "damaged"),
                (r#"{"mode":"off","set_at":1,"extra":1}"#, "damaged"),
                (
                    r#"{"limits":[{"kind":"fs-write","values":["rel"]}],"set_at":1}"#,
                    "invalid",
                ),
                (r#"{"mode":"off","set_at":99999}"#, "future"),
            ] {
                t.overlay_text(bad);
                let r = w.reading(200);
                assert_eq!((r.effective.mode, r.effective.limits.len()), (Mode::Auto, 1), "{bad}");
                match r.overlay {
                    Some(OverlayState::Ignored(w)) => assert!(w.contains(why), "{bad}: {w}"),
                    other => panic!("{bad}: {other:?}"),
                }
            }
            t.overlay_text(r#"{"mode":"off","set_at":1}"#);
            chmod(&t.overlay(), 0o622);
            assert!(
                matches!(w.reading(200).overlay, Some(OverlayState::Ignored(_))),
                "others may write it"
            );
            chmod(&t.overlay(), 0o600);
            let other_worker = ModeStore::system(
                t.mode(),
                t.overlay(),
                SystemRoot::for_test(&t.top, t.me),
                t.me + 7,
                Some(t.me + 7),
            );
            let r = other_worker.reading(200);
            assert_eq!(r.effective.mode, Mode::Auto, "not the worker's file");
            assert!(matches!(r.overlay, Some(OverlayState::Ignored(ref w)) if w.contains("not the worker")));
            fs::rename(t.overlay(), t.top.join("var/lib/crew/elsewhere.json")).expect("move");
            std::os::unix::fs::symlink(t.top.join("var/lib/crew/elsewhere.json"), t.overlay()).expect("link");
            assert!(
                matches!(w.reading(200).overlay, Some(OverlayState::Ignored(_))),
                "a link"
            );
            assert_eq!(w.overlay(200), Overlay::default(), "an ignored overlay starts over");
            assert!(
                w.save_overlay(&Overlay {
                    mode: Some(Mode::Open),
                    ..Overlay::default()
                })
                .is_err()
            );
        }

        /// `flock /var/lib/crew sleep infinity` by the worker must not veto the owner's `off`: root
        /// writes `mode.json` at once, folds the overlay in and leaves it (it only narrows).
        #[test]
        fn a_worker_holding_its_directory_lock_never_blocks_root() {
            let t = Tree::new("veto");
            t.set(Mode::Auto, &[]);
            t.overlay_text(r#"{"limits":[{"kind":"net","values":["none"]}],"set_at":1}"#);
            let held = fs::File::open(t.top.join("var/lib/crew")).expect("open");
            held.try_lock().expect("the worker's lock");
            let root = t.root();
            let started = std::time::Instant::now();
            let lock = root.lock(Dirs::Installed).expect("root locks its own file only");
            let mut stored = root.load(200).expect("load");
            assert_eq!(stored.limits.len(), 1, "the overlay is folded in");
            stored.mode = Mode::Off;
            root.save(&stored, &lock).expect("save");
            drop(lock);
            assert!(
                started.elapsed() < std::time::Duration::from_secs(2),
                "{:?}",
                started.elapsed()
            );
            assert!(t.overlay().exists(), "left in place while the worker holds the lock");
            let r = t.worker().reading(200);
            assert_eq!((r.effective.mode, r.effective.limits.len()), (Mode::Off, 1));
            drop(held);
            let lock = root.lock(Dirs::Installed).expect("lock");
            root.save(&root.load(200).expect("load"), &lock).expect("save");
            assert!(!t.overlay().exists(), "removed once root holds the lock");
        }

        #[test]
        fn only_root_writes_the_owners_mode_and_folds_the_overlay_in() {
            let t = Tree::new("writers");
            t.set(Mode::Auto, &[]);
            let w = t.worker();
            let err = w.require_owner("set auto").expect_err("worker").to_string();
            assert!(err.contains("run it with sudo from your own terminal"), "{err}");
            {
                let lock = w.lock(Dirs::Installed).expect("lock");
                assert!(w.save(&unset(Mode::Auto, 1), &lock).is_err());
            }
            assert!(t.root().require_owner("set auto").is_ok());
            assert_eq!(
                t.store(t.me + 1, t.me + 1).writer(),
                Writer::Root,
                "root is whoever the root uid is"
            );
            assert_eq!(
                ModeStore::system(t.mode(), t.overlay(), SystemRoot::for_test(&t.top, t.me), t.me, None).writer(),
                Writer::Worker,
                "an unknown uid is never root"
            );

            w.save_overlay(&Overlay {
                mode: Some(Mode::Off),
                limits: vec!["net=none".parse().expect("limit")],
                set_at: 150,
            })
            .expect("narrow");
            let root = t.root();
            let lock = root.lock(Dirs::Installed).expect("lock");
            let folded = root.load(200).expect("load");
            assert_eq!((folded.mode, folded.limits.len()), (Mode::Off, 1), "{folded:?}");
            root.save(&folded, &lock).expect("save");
            assert!(!t.overlay().exists(), "folded in, then removed");
            let r = w.reading(200);
            assert_eq!((r.effective.mode, r.effective.limits.len()), (Mode::Off, 1));
            assert_eq!(r.overlay, Some(OverlayState::Absent));
            assert!(t.top.join("etc/crew/mode.json.lock").exists());
        }
    }
}
