//! `rack attach` and `get-attachment`: files that travel with a job.

use std::path::{Path, PathBuf};

use rack::client::{self, AttachmentInfo, Client, RackError, Result, job_id};
use rack::upload::{self, Mode};

use crate::Opts;

/// Uploads one path of `rack attach` or `--attach`: a file in one request when
/// it is small, otherwise in resumable chunks with a progress line on stderr; a
/// directory packed into `NAME.tar` first.
pub(crate) fn attach_path(c: &Client, job: &str, path: &Path, mode: Mode) -> Result<AttachmentInfo> {
    let mut stderr = std::io::stderr();
    let opts = upload::Options {
        mode,
        progress: Some(&mut stderr),
        ..upload::Options::default()
    };
    upload::upload_path(c, job, path, opts)
}

pub(crate) fn attach(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &[], &["resume"])?;
    let Some((id, files)) = opts.positional.split_first().filter(|(_, f)| !f.is_empty()) else {
        return Err(RackError::Usage("expected JOB FILE...".to_owned()));
    };
    let id = job_id(id)?;
    let mode = if opts.flag("resume") { Mode::Resume } else { Mode::Auto };
    for file in files {
        let a = attach_path(c, id, Path::new(file), mode)?;
        rack::outln!("{id} attached {} ({} bytes, sha256 {})", a.name, a.size, a.sha256);
    }
    Ok(())
}

pub(crate) fn get_attachment(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["out", "extract", "max-bytes", "max-files"], &["overwrite"])?;
    let [id, name] = opts.positionals(2, "JOB and NAME")? else {
        return Err(RackError::Usage("expected JOB and NAME".to_owned()));
    };
    let name = client::download_name(name)?;
    let extract_only = opts.flag("overwrite") || opts.value("max-bytes").is_some() || opts.value("max-files").is_some();
    if let Some(dir) = opts.value("extract") {
        if opts.value("out").is_some() {
            return Err(RackError::Usage("--out and --extract do not go together".to_owned()));
        }
        if !name.ends_with(".tar") {
            return Err(RackError::Usage(format!(
                "--extract unpacks a .tar attachment; {name} is not one (download it without --extract)"
            )));
        }
        let defaults = rack::tar::Limits::default();
        let limits = rack::tar::Limits {
            max_bytes: opts.number("max-bytes")?.map_or(defaults.max_bytes, i64::unsigned_abs),
            max_entries: opts
                .number("max-files")?
                .map_or(defaults.max_entries, i64::unsigned_abs),
            overwrite: if opts.flag("overwrite") {
                rack::tar::Overwrite::Allow
            } else {
                rack::tar::Overwrite::Refuse
            },
        };
        let (sha, done) = upload::extract_attachment(c, job_id(id)?, name, Path::new(dir), &limits)?;
        rack::outln!(
            "{name} extracted into {dir}: {} files, {} dirs, {} bytes (sha256 {sha} verified)",
            done.files,
            done.dirs,
            done.bytes
        );
        return Ok(());
    }
    if extract_only {
        return Err(RackError::Usage(
            "--overwrite, --max-bytes and --max-files go with --extract DIR".to_owned(),
        ));
    }
    let dest = PathBuf::from(opts.value("out").unwrap_or(name));
    let sha = c.download_verified(job_id(id)?, name, &dest)?;
    rack::outln!("{} saved, sha256 {sha} verified", dest.display());
    Ok(())
}
