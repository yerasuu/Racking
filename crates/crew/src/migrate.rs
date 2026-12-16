//! The user install's move from the old name (decision #135): the first safe command of `crew`
//! (`version`, `install`, `daemon`, `whoami`, or any of them as `rack`) copies `~/.config/rack`
//! (`%APPDATA%\rack`) to `~/.config/crew` (`%APPDATA%\crew`) when the old directory holds a
//! `rack.conf` and the new one does not exist yet. A copy, never a move: the old directory stays as
//! it was, so an old `rack` still running keeps its files. `rack.conf` becomes `crew.conf`; locks
//! and the old hook scripts are not copied (`crew install --user` writes the new hooks). The copy
//! is made in a private directory beside the new one and renamed into place, so a crash leaves no
//! half directory under the new name and the next run starts over; an existing new directory is
//! never written to.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::layout::{CREW_CONF, Install, Layout};
use crate::{legacy, platform};

/// The prefix of the staging directory, beside the new one.
const STAGE_PREFIX: &str = ".crew-migrating-";
/// A staging directory older than this was left by a crash and is removed.
const STALE: Duration = Duration::from_secs(3600);
/// The old hook scripts' directory, which `crew install --user` replaces.
const HOOKS_DIR: &str = "hooks";

/// What a copy did.
#[derive(Debug, PartialEq, Eq)]
pub struct Copied {
    pub old: PathBuf,
    pub new: PathBuf,
    pub files: usize,
    /// Entries left out because they are links, which a copy does not follow.
    pub links: Vec<PathBuf>,
}

impl Copied {
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "crew: copied the old config directory {} to {} ({} files, {} renamed to {}); the old directory is left \
             as it was: remove it once crew works",
            self.old.display(),
            self.new.display(),
            self.files,
            legacy::CONF,
            CREW_CONF
        )];
        lines.extend(
            self.links
                .iter()
                .map(|l| format!("crew: not copied, a link: {}", l.display())),
        );
        lines
    }
}

/// The copy for this process's user install, as lines for stderr; nothing when there is nothing
/// to copy. Never fails the command it runs before: a failure is a line too.
#[must_use]
pub fn user(layout: &Layout) -> Vec<String> {
    // Root's own config is no user install of an agent; a system install moves in its installer.
    if layout.install() != Install::User || platform::effective_uid() == Some(0) {
        return Vec::new();
    }
    let Ok(new) = layout.policy_dir() else {
        return Vec::new();
    };
    let Some(old) = old_dir(new) else {
        return Vec::new();
    };
    match copy_config(&old, new) {
        Ok(Some(copied)) => copied.lines(),
        Ok(None) => Vec::new(),
        Err(e) => vec![format!(
            "crew: could not copy the old config directory {} to {} ({e}); copy it by hand (rename {} to {})",
            old.display(),
            new.display(),
            legacy::CONF,
            CREW_CONF
        )],
    }
}

/// The old directory beside `new`, when `new` is the default one (`.../crew`).
fn old_dir(new: &Path) -> Option<PathBuf> {
    (new.file_name()? == "crew").then(|| new.with_file_name(legacy::CONFIG_DIR))
}

/// Copies `old` to `new` when `old` holds the old `rack.conf` and `new` does not exist.
///
/// # Errors
///
/// A file could not be read or written; `new` is then still absent.
pub fn copy_config(old: &Path, new: &Path) -> io::Result<Option<Copied>> {
    if !old.join(legacy::CONF).is_file() || fs::symlink_metadata(new).is_ok() {
        return Ok(None);
    }
    let parent = new
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the config directory has no parent"))?;
    remove_stale_stages(parent);
    let stage = parent.join(format!("{STAGE_PREFIX}{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    let mut copied = Copied {
        old: old.to_path_buf(),
        new: new.to_path_buf(),
        files: 0,
        links: Vec::new(),
    };
    let result = make_private_dir(&stage)
        .and_then(|()| copy_tree(old, &stage, true, &mut copied))
        .and_then(|()| {
            // Checked again right before: another process may have finished first.
            if fs::symlink_metadata(new).is_ok() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "taken"));
            }
            fs::rename(&stage, new)
        });
    match result {
        Ok(()) => {
            let _ = platform::sync_dir(parent);
            Ok(Some(copied))
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            if fs::symlink_metadata(new).is_ok() {
                // Another `crew` made the new directory meanwhile: its copy stands.
                Ok(None)
            } else {
                Err(e)
            }
        }
    }
}

fn make_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    platform::private_dir_mode(&mut builder);
    builder.create(path)
}

/// Copies the entries of `from` into the existing `to`, links left out.
fn copy_tree(from: &Path, to: &Path, top: bool, copied: &mut Copied) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let text = name.to_string_lossy();
        let kind = entry.file_type()?;
        // Every lock (`daemon.lock`, `mode.json.lock`, the watch locks) belongs to a running process.
        if (top && text == HOOKS_DIR) || text.ends_with(".lock") {
            continue;
        }
        let source = entry.path();
        if kind.is_symlink() {
            copied.links.push(source);
            continue;
        }
        let target = if top && text == legacy::CONF {
            to.join(CREW_CONF)
        } else {
            to.join(&name)
        };
        if kind.is_dir() {
            make_private_dir(&target)?;
            copy_tree(&source, &target, false, copied)?;
        } else if kind.is_file() {
            // `fs::copy` carries the permission bits over, so a private file stays private.
            fs::copy(&source, &target)?;
            copied.files += 1;
        }
    }
    Ok(())
}

/// Staging directories a crash left, older than `STALE`: they may hold a copy of the token.
fn remove_stale_stages(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry.file_name().to_string_lossy().starts_with(STAGE_PREFIX)
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() > STALE);
        if stale {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("crew-migrate-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn old_config(base: &Path) -> PathBuf {
        let old = base.join("rack");
        fs::create_dir_all(old.join("spool/srv")).expect("spool");
        fs::create_dir_all(old.join("hooks")).expect("hooks");
        fs::write(old.join("rack.conf"), "url = \"http://s\"\ntoken = \"t\"\n").expect("conf");
        fs::write(old.join("policy.toml"), "x").expect("policy");
        fs::write(old.join("mode.json"), "{}").expect("mode");
        fs::write(old.join("update.pub"), "key").expect("key");
        fs::write(old.join("state.json"), "{}").expect("state");
        fs::write(old.join("daemon.lock"), "").expect("lock");
        fs::write(old.join("mode.json.lock"), "").expect("lock");
        fs::write(old.join("hooks/wake.sh"), "rack watch").expect("hook");
        fs::write(old.join("spool/srv/j1.json"), "{}").expect("job");
        old
    }

    #[test]
    fn the_old_directory_is_copied_once_and_kept() {
        let d = Dir::new("copy");
        let old = old_config(&d.0);
        let new = d.0.join("crew");
        let copied = copy_config(&old, &new).expect("copy").expect("copied");
        assert_eq!(copied.files, 6, "{copied:?}");
        assert_eq!(
            fs::read_to_string(new.join("crew.conf")).expect("conf"),
            "url = \"http://s\"\ntoken = \"t\"\n"
        );
        for kept in [
            "policy.toml",
            "mode.json",
            "update.pub",
            "state.json",
            "spool/srv/j1.json",
        ] {
            assert!(new.join(kept).is_file(), "{kept}");
        }
        for left in ["rack.conf", "daemon.lock", "mode.json.lock", "hooks"] {
            assert!(!new.join(left).exists(), "{left}");
        }
        assert!(old.join("rack.conf").is_file(), "the old directory stays");
        assert!(old.join("hooks/wake.sh").is_file());
        assert!(
            copied.lines()[0].contains("rack.conf renamed to crew.conf"),
            "{:?}",
            copied.lines()
        );
        // A second run, or one with a new directory already there, changes nothing.
        fs::write(new.join("crew.conf"), "mine").expect("edit");
        assert_eq!(copy_config(&old, &new).expect("again"), None);
        assert_eq!(fs::read_to_string(new.join("crew.conf")).expect("conf"), "mine");
        let leftovers: Vec<_> = fs::read_dir(&d.0)
            .expect("list")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(STAGE_PREFIX))
            .collect();
        assert!(leftovers.is_empty(), "no staging directory is left");
    }

    #[test]
    fn nothing_without_an_old_rack_conf() {
        let d = Dir::new("none");
        fs::create_dir_all(d.0.join("rack")).expect("old");
        fs::write(d.0.join("rack/policy.toml"), "x").expect("policy");
        assert_eq!(copy_config(&d.0.join("rack"), &d.0.join("crew")).expect("copy"), None);
        assert!(!d.0.join("crew").exists());
    }

    #[cfg(unix)]
    #[test]
    fn modes_are_kept_and_links_left_out() {
        use std::os::unix::fs::PermissionsExt;
        let d = Dir::new("modes");
        let old = old_config(&d.0);
        fs::set_permissions(old.join("rack.conf"), fs::Permissions::from_mode(0o600)).expect("chmod");
        std::os::unix::fs::symlink("/etc/passwd", old.join("evil")).expect("link");
        let new = d.0.join("crew");
        let copied = copy_config(&old, &new).expect("copy").expect("copied");
        assert_eq!(copied.links, [old.join("evil")]);
        assert!(fs::symlink_metadata(new.join("evil")).is_err());
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&new.join("crew.conf")), 0o600);
        assert_eq!(mode(&new), 0o700);
    }

    #[test]
    fn only_the_default_directory_has_an_old_one() {
        assert_eq!(
            old_dir(Path::new("/h/.config/crew")),
            Some(PathBuf::from("/h/.config/rack"))
        );
        assert_eq!(old_dir(Path::new("/elsewhere/agent")), None);
    }
}
