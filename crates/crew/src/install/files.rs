//! The file operations of the installer: every write goes to a temporary file next to its target
//! and is renamed over it, so a reader never sees half a file and a running binary is replaced,
//! not rewritten.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crew::platform;

fn tmp_name(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no file name", path.display()),
        )
    })?;
    Ok(path.with_file_name(format!(
        ".{}.crewwire-tmp-{}",
        name.to_string_lossy(),
        std::process::id()
    )))
}

/// Writes `bytes` to `path` through a temporary file, with permission bits `mode`.
pub(super) fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let tmp = stage(path, bytes, mode, None)?;
    commit(&tmp, path)
}

/// Writes `bytes` to a new temporary file next to `path` (its name starts with `.` and holds a
/// `.`, so neither `sudo` nor systemd reads it as a drop-in), with mode `mode` and, when given, the
/// owner and group `owner`, and returns it. Nothing is left behind on failure.
pub(super) fn stage(path: &Path, bytes: &[u8], mode: u32, owner: Option<(u32, u32)>) -> io::Result<PathBuf> {
    let tmp = tmp_name(path)?;
    let _ = fs::remove_file(&tmp);
    let result = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        platform::private_mode(&mut opts);
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // The owner first: a chown may clear mode bits, never the reverse.
        if let Some((uid, gid)) = owner {
            platform::set_owner(&tmp, uid, gid)?;
        }
        platform::set_mode(&tmp, mode)
    })();
    match result {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Renames a staged file over `path` and makes the rename durable; the staged file is removed
/// when the rename fails.
pub(super) fn commit(tmp: &Path, path: &Path) -> io::Result<()> {
    if let Err(e) = fs::rename(tmp, path) {
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    if let Some(dir) = path.parent() {
        let _ = platform::sync_dir(dir);
    }
    Ok(())
}

/// Creates `path` and the missing directories above it; `path` itself is private to its owner
/// when `private`, the ones above get the default mode.
pub(super) fn create_dir(path: &Path, private: bool) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut builder = DirBuilder::new();
    if private {
        platform::private_dir_mode(&mut builder);
    }
    builder.create(path)
}

/// Whether `path` is a regular file holding exactly `bytes`, with the mode bits `mode` where the
/// system has them.
pub(super) fn is_file_with(path: &Path, bytes: &[u8], mode: u32) -> io::Result<bool> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !meta.is_file() || meta.len() != bytes.len() as u64 {
        return Ok(false);
    }
    let mode_ok = platform::file_mode(&meta).is_none_or(|m| m & 0o777 == mode);
    Ok(mode_ok && fs::read(path)? == bytes)
}
