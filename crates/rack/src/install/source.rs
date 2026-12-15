//! A program `rack install --system` copies into `/usr/local/bin` as root: read once, so the plan,
//! its sha256 and what is installed are the same bytes, and judged by who could have changed it.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rack::client::{Result, hex};
use rack::platform;
use sha2::{Digest, Sha256};

use super::local;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Program {
    pub(crate) from: PathBuf,
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) sha256: String,
    /// Why root must not install it: someone other than root or the owner who ran `sudo` could
    /// have written the file or replaced it in its directory.
    pub(crate) problem: Option<String>,
}

/// The bytes would fill a plan's debug output; their hash says the same.
impl fmt::Debug for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Program")
            .field("from", &self.from)
            .field("sha256", &self.sha256)
            .field("problem", &self.problem)
            .finish_non_exhaustive()
    }
}

impl Program {
    /// Reads `from` once. `trusted` are the uids that may own it and its directory: root's
    /// (`root_uid`) and the owner's who ran `sudo` (`SUDO_UID`), who could run anything as root
    /// anyway. The file's owner and mode come from the opened file, so a swap between the check
    /// and the read cannot slip another file in.
    ///
    /// # Errors
    ///
    /// The file cannot be opened or read.
    pub(crate) fn read(from: &Path, trusted: &[u32]) -> Result<Self> {
        let mut file = File::open(from).map_err(|e| local(from.display(), e))?;
        let meta = file.metadata().map_err(|e| local(from.display(), e))?;
        let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.read_to_end(&mut bytes).map_err(|e| local(from.display(), e))?;
        let dir = from.parent().unwrap_or(Path::new("/"));
        let problem = if meta.is_file() {
            writable_by_others(from, &meta, trusted).or_else(|| match std::fs::metadata(dir) {
                Ok(m) => writable_by_others(dir, &m, trusted),
                Err(e) => Some(format!("cannot inspect {}: {e}", dir.display())),
            })
        } else {
            Some(format!("{} is not a regular file", from.display()))
        };
        Ok(Self {
            from: from.to_path_buf(),
            sha256: hex(&Sha256::digest(&bytes)),
            bytes: bytes.into(),
            problem,
        })
    }
}

/// Nothing is checked where files have no owner (`platform::FILE_MODES`): no system install there.
fn writable_by_others(path: &Path, meta: &std::fs::Metadata, trusted: &[u32]) -> Option<String> {
    let uid = platform::file_uid(meta)?;
    if !trusted.contains(&uid) {
        return Some(format!(
            "{} is owned by uid {uid}, neither root nor you: its owner could change what root installs",
            path.display()
        ));
    }
    let mode = platform::file_mode(meta)?;
    (mode & 0o022 != 0).then(|| {
        format!(
            "{} has mode {:o}: group and others could change what root installs (chmod go-w)",
            path.display(),
            mode & 0o7777
        )
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_source_others_could_write_is_a_problem() {
        let dir = std::env::temp_dir().join(format!("rack-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let dir = std::fs::canonicalize(&dir).expect("canonical");
        platform::set_mode(&dir, 0o755).expect("chmod dir");
        let prog = dir.join("rack");
        std::fs::write(&prog, b"bytes").expect("write");
        platform::set_mode(&prog, 0o755).expect("chmod");
        let me = platform::file_uid(&std::fs::metadata(&prog).expect("meta")).expect("uid");

        let p = Program::read(&prog, &[0, me]).expect("read");
        assert_eq!(p.problem, None);
        assert_eq!(&*p.bytes, b"bytes");
        assert_eq!(
            p.sha256,
            "277089d91c0bdf4f2e6862ba7e4a07605119431f5d13f726dd352b06f1b206a9"
        );
        let other = Program::read(&prog, &[0]).expect("read");
        assert!(
            other
                .problem
                .as_deref()
                .is_some_and(|w| w.contains("neither root nor you")),
            "{other:?}"
        );

        platform::set_mode(&prog, 0o775).expect("chmod");
        let p = Program::read(&prog, &[0, me]).expect("read");
        assert!(p.problem.as_deref().is_some_and(|w| w.contains("mode 775")), "{p:?}");
        platform::set_mode(&prog, 0o755).expect("chmod");

        platform::set_mode(&dir, 0o777).expect("chmod dir");
        let p = Program::read(&prog, &[0, me]).expect("read");
        assert!(p.problem.as_deref().is_some_and(|w| w.contains("mode 777")), "{p:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
