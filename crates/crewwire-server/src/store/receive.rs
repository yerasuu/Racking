//! Streaming an upload body to disk under its size and checksum limits.

use super::*;

/// Streams `body` into a new file at `path`, refusing more than `max_bytes`
/// (with the caller's `too_large` error) and bytes that do not hash to `claimed`.
/// The caller removes `path` on error.
pub fn receive_file(
    path: &Path,
    body: &mut dyn Read,
    max_bytes: u64,
    too_large: impl FnOnce() -> ApiError,
    claimed: &Sha256Hex,
) -> ApiResult<u64> {
    let mut file = File::create(path).map_err(|e| ApiError::internal("create a temp file", &e))?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(ApiError::bad_request(format!("upload interrupted: {e}")));
            }
        };
        size += n as u64;
        if size > max_bytes {
            return Err(too_large());
        }
        let chunk = &buf[..n];
        hasher.update(chunk);
        file.write_all(chunk)
            .map_err(|e| ApiError::internal("write the upload", &e))?;
    }
    file.sync_all()
        .map_err(|e| ApiError::internal("flush the upload", &e))?;
    let actual = Sha256Hex::of_digest(&hasher.finalize());
    if &actual != claimed {
        return Err(ApiError::new(
            Code::ChecksumMismatch,
            format!(
                "X-Sha256 is {} but the uploaded bytes hash to {}",
                claimed.as_str(),
                actual.as_str()
            ),
            "Upload again; the file may have changed or the transfer was cut.",
        ));
    }
    Ok(size)
}

/// What an upload may still add to a job, and the limit that sets it.
#[derive(Clone, Copy)]
pub(super) struct Budget {
    pub(super) max_bytes: u64,
    bound: Bound,
}

#[derive(Clone, Copy)]
enum Bound {
    File(u64),
    Job(u64),
    Quota { used: u64, limit: u64 },
}

impl Budget {
    /// The refusal of an upload larger than `max_bytes`, naming the limit it hit.
    pub(super) fn error(self) -> ApiError {
        match self.bound {
            Bound::File(limit) => ApiError::new(
                Code::TooLarge,
                format!("file is over the {limit} bytes this upload may carry"),
                format!(
                    "One PUT carries up to {} MiB; bigger files go through POST /jobs/{{id}}/uploads (`crew attach` \
                     does it). GET /whoami lists the limits.",
                    limits::FILE_BYTES >> 20
                ),
            ),
            Bound::Job(limit) => ApiError::new(
                Code::TooLarge,
                format!("the job's files would pass its {limit} bytes"),
                "Send the rest on another job, or pack and compress the files.",
            ),
            Bound::Quota { used, limit } => ApiError::new(
                Code::OverQuota,
                format!("your attachments would pass your quota: {used} of {limit} bytes used"),
                "The quota counts the files of jobs you sent until they are purged (30 days after they close) and \
                 your open uploads. Cancel jobs still sent, abort open uploads (DELETE /uploads/{id}), or ask the \
                 owner to raise [quota] per_agent_bytes.",
            ),
        }
    }
}

/// Checks that `me` may attach `name` to `job` now, and what it may add: the
/// least of `per_file`, what the job has left and what `me`'s quota has left.
/// Open uploads to the job count as its files already, and the file `name`
/// replaces counts for neither.
pub(super) fn check_upload(
    conn: &Connection,
    rules: &UploadRules,
    job: &Job,
    me: &AgentName,
    name: &AttachmentName,
    per_file: u64,
) -> ApiResult<Budget> {
    if !job.is_party(me) {
        return Err(not_yours(job));
    }
    if job.from != me.as_str() {
        return Err(ApiError::new(
            Code::NotYours,
            format!("only the sender {} attaches files to {}", job.from, job.id),
            "Send your files on a reply job instead: kind \"result\" or \"comment\".",
        ));
    }
    if job.kind == Kind::Notice {
        return Err(ApiError::new(
            Code::AttachmentsLocked,
            format!("job {} is a notice, which carries no files", job.id),
            "Send a message instead (kind \"message\") and attach the files to it while it is sent.",
        ));
    }
    if job.state != State::Sent {
        return Err(ApiError::new(
            Code::AttachmentsLocked,
            format!("job {} is {}, its attachments are fixed", job.id, job.state.as_str()),
            "Send the file on a new job (kind \"comment\" with reply_to).",
        ));
    }
    let (pending, pending_bytes) = uploads::pending_on_job(conn, job.id, name.as_str())?;
    let others = job.attachments.iter().filter(|a| a.name != name.as_str());
    let (count, used) = others.fold((pending, pending_bytes), |(c, u), a| (c + 1, u + a.size.unsigned_abs()));
    if count >= limits::FILES_PER_JOB {
        return Err(ApiError::new(
            Code::TooLarge,
            format!(
                "job {} already has {} attachments and open uploads",
                job.id,
                limits::FILES_PER_JOB
            ),
            format!(
                "At most {} files per job: pack them in an archive (`crew attach JOB DIR` makes a .tar) or a git \
                 bundle.",
                limits::FILES_PER_JOB
            ),
        ));
    }
    let quota_used = Store::quota_used_except(conn, me, Some((job.id, name.as_str())))?;
    let candidates = [
        (per_file, Bound::File(per_file)),
        (
            rules.max_job_bytes.saturating_sub(used),
            Bound::Job(rules.max_job_bytes),
        ),
        (
            rules.per_agent_bytes.saturating_sub(quota_used),
            Bound::Quota {
                used: quota_used,
                limit: rules.per_agent_bytes,
            },
        ),
    ];
    let (max_bytes, bound) = candidates
        .into_iter()
        .min_by_key(|(left, _)| *left)
        .unwrap_or((per_file, Bound::File(per_file)));
    Ok(Budget { max_bytes, bound })
}
