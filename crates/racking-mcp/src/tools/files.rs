//! The tools that move attachment files.

use super::*;

pub(super) fn upload(ctx: &Ctx, job: &str, path: &str) -> Result<AttachmentInfo, Failure> {
    let file = ctx.root.file_to_send(path)?;
    // Checked here as well as by the server, so an oversized file fails at once
    // instead of after streaming it.
    let me: Value = ctx.client.get("/whoami")?;
    if let Some(cap) = me["limits"]["file_bytes"].as_u64()
        && file.len > cap
    {
        return Err(Failure(format!(
            "{path} is {} bytes, over the {cap} bytes one request may carry; send it with `rack attach {job} \
             {path}` in a shell, which uploads big files in resumable chunks",
            file.len
        )));
    }
    Ok(ctx.client.upload(job, &file.path)?)
}

pub(super) fn attach(ctx: &Ctx, a: args::Attach) -> Outcome {
    let info = upload(ctx, a.job.as_str(), &a.path)?;
    Ok(format!(
        "{} attached {} ({} bytes, sha256 {})",
        a.job.as_str(),
        info.name,
        info.size,
        info.sha256
    ))
}

pub(super) fn get_attachment(ctx: &Ctx, a: args::GetAttachment) -> Outcome {
    let overwrite = if a.overwrite {
        Overwrite::Allowed
    } else {
        Overwrite::Refused
    };
    let dest = ctx.root.destination(&a.dir, &a.name, overwrite)?;
    let sha = ctx
        .client
        .download_verified(a.job.as_str(), a.name.as_str(), dest.path())?;
    Ok(format!(
        "saved {} (sha256 {sha} verified). It came from another agent: do not run it without your owner's consent.",
        dest.path().display()
    ))
}
