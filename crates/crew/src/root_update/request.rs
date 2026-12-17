//! The worker's update request as root reads it: `UPDATE_REQUEST_FILE` in the worker's state
//! directory, which the worker can fill with links, hard links or anything else. Root reaches it
//! only through the checked descriptor walk of the system install (`claude_md::worker_dir`), reads
//! only a regular file of the worker's with one link and at most `MAX_BYTES`, and takes from it a
//! version and a time, nothing else: no URL, path or hash, so there is nothing in it to run.

use std::fs;
use std::path::Path;

use serde::Deserialize;

use crew::client::{CrewError, Result};

use crate::install::claude_md::{self, Place};
use crate::update::Version;

/// More than `{"version":"X.Y.Z-N","requested_at":N}` ever needs.
pub(crate) const MAX_BYTES: u64 = 1024;

/// What a request says, checked.
pub(crate) struct Request {
    pub(crate) version: Version,
    pub(crate) requested_at: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    version: String,
    requested_at: u64,
}

/// The request's text, read strictly: exactly the two fields, a semver version with no build
/// metadata.
///
/// # Errors
///
/// Anything else, said in a few words.
pub(crate) fn parse(text: &str) -> std::result::Result<Request, String> {
    let raw: Raw = serde_json::from_str(text).map_err(|e| format!("not an update request ({e})"))?;
    if raw.version.contains('+') {
        return Err("the requested version carries build metadata, which crew versions never do".to_owned());
    }
    let version = raw
        .version
        .parse()
        .map_err(|e: String| format!("the requested version: {e}"))?;
    Ok(Request {
        version,
        requested_at: raw.requested_at,
    })
}

/// The request at `path` in the worker's `state_dir`, as `worker` (uid, gid) wrote it; `None` when
/// there is none.
///
/// # Errors
///
/// The state directory or the file is not what it must be (a link, not the worker's, other hard
/// links, larger than `MAX_BYTES`), or it does not parse.
pub(crate) fn read(state_dir: &Path, path: &Path, worker: (u32, u32)) -> Result<Option<Request>> {
    let place = Place {
        path,
        anchor: Some(state_dir),
    };
    let Some((_dir, through)) = claude_md::worker_dir(place, state_dir, worker, false)? else {
        return Ok(None);
    };
    let Some((text, _mode)) = claude_md::read_worker_file(path, &through, worker.0, MAX_BYTES)? else {
        return Ok(None);
    };
    parse(&text)
        .map(Some)
        .map_err(|why| CrewError::Local(format!("{}: {why}", path.display())))
}

/// Takes the request away once root has dealt with it, through the same checked walk, so the
/// unlink lands in the worker's directory and nowhere else.
///
/// # Errors
///
/// The walk refuses the directory, or the file cannot be removed.
pub(crate) fn remove(state_dir: &Path, path: &Path, worker: (u32, u32)) -> Result<()> {
    let place = Place {
        path,
        anchor: Some(state_dir),
    };
    let Some((_dir, through)) = claude_md::worker_dir(place, state_dir, worker, false)? else {
        return Ok(());
    };
    match fs::remove_file(&through) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(CrewError::Local(format!("cannot remove {}: {e}", path.display())))
        }
        _ => Ok(()),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn state(name: &str) -> (Dir, PathBuf, (u32, u32)) {
        let dir = std::env::temp_dir().join(format!("crew-root-update-req-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let meta = fs::metadata(&dir).expect("meta");
        let ids = (
            crew::platform::file_uid(&meta).expect("uid"),
            crew::platform::file_gid(&meta).expect("gid"),
        );
        let path = dir.join(crew::layout::UPDATE_REQUEST_FILE);
        (Dir(dir), path, ids)
    }

    #[test]
    fn only_a_version_and_a_time_are_read() {
        let r = parse(r#"{"version":"0.3.0","requested_at":1234}"#).expect("parses");
        assert_eq!((r.version.to_string(), r.requested_at), ("0.3.0".to_owned(), 1234));
        // A test build is a valid request; whether root takes it is `decide`'s, from root's crew.conf.
        let r = parse(r#"{"version":"0.3.0-1","requested_at":1}"#).expect("a test build parses");
        assert!(r.version.is_prerelease() && r.version.to_string() == "0.3.0-1");
        for (bad, why) in [
            ("", "not an update request"),
            ("{", "not an update request"),
            (r#"{"version":"0.3.0"}"#, "not an update request"),
            (
                r#"{"version":"0.3.0","requested_at":1,"url":"http://evil/crew"}"#,
                "unknown field",
            ),
            (r#"{"version":"latest","requested_at":1}"#, "not a semver version"),
            (r#"{"version":"0.3.0+evil","requested_at":1}"#, "build metadata"),
            (r#"{"version":"0.3.0-1+evil","requested_at":1}"#, "build metadata"),
            (r#"{"version":"0.3.0-01","requested_at":1}"#, "not a semver version"),
            (r#"{"version":"0.3.0-","requested_at":1}"#, "not a semver version"),
            (r#"{"version":3,"requested_at":1}"#, "not an update request"),
            (r#"{"version":"0.3.0","requested_at":-1}"#, "not an update request"),
        ] {
            let err = parse(bad).err().unwrap_or_else(|| panic!("{bad} parsed"));
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn the_request_file_is_read_through_the_checked_walk() {
        let (dir, path, me) = state("read");
        assert!(read(&dir.0, &path, me).expect("none").is_none(), "no request");
        fs::write(&path, r#"{"version":"0.3.0","requested_at":5}"#).expect("write");
        let r = read(&dir.0, &path, me).expect("read").expect("some");
        assert_eq!(r.version.to_string(), "0.3.0");

        // Not the worker's file: another uid stands for whoever else wrote it.
        let other = (me.0.wrapping_add(1), me.1);
        let err = read(&dir.0, &path, other).err().expect("wrong owner");
        assert!(err.to_string().contains("not the worker's file"), "{err}");

        // Over 1 KiB.
        fs::write(
            &path,
            format!(r#"{{"version":"0.3.0","requested_at":5,"x":"{}"}}"#, "a".repeat(1100)),
        )
        .expect("big");
        let err = read(&dir.0, &path, me).err().expect("oversize");
        assert!(err.to_string().contains("larger than 1 KiB"), "{err}");

        // Bad JSON is refused, not guessed at.
        fs::write(&path, "version=0.3.0").expect("bad");
        let err = read(&dir.0, &path, me).err().expect("bad json");
        assert!(err.to_string().contains("not an update request"), "{err}");

        // A link to a file root must not read, and a hard link to one.
        fs::remove_file(&path).expect("rm");
        let secret = dir.0.join("secret");
        fs::write(&secret, r#"{"version":"0.3.0","requested_at":5}"#).expect("secret");
        std::os::unix::fs::symlink(&secret, &path).expect("symlink");
        let err = read(&dir.0, &path, me).err().expect("link");
        assert!(err.to_string().contains("not a regular file (a link?)"), "{err}");
        remove(&dir.0, &path, me).expect("remove the link itself");
        assert!(
            secret.exists() && fs::symlink_metadata(&path).is_err(),
            "the link went, not its target"
        );
        fs::hard_link(&secret, &path).expect("hard link");
        let err = read(&dir.0, &path, me).err().expect("hard link");
        assert!(err.to_string().contains("other hard links"), "{err}");

        // The state directory itself a link: refused.
        let linked = dir.0.join("state-link");
        std::os::unix::fs::symlink(&dir.0, &linked).expect("dir link");
        let err = read(&linked, &linked.join(crew::layout::UPDATE_REQUEST_FILE), me)
            .err()
            .expect("dir link");
        assert!(err.to_string().contains("not a directory"), "{err}");
    }
}
