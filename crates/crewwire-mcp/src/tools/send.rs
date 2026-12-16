//! The tools that create jobs: tasks, messages, notices, broadcasts and reports.

use super::*;

pub(super) fn send(c: &Client, a: args::SendJob) -> Outcome {
    let needs = crew::needs::parse(a.needs.iter().map(String::as_str))?;
    if a.force && needs.is_empty() {
        return Err(Failure("`force` only goes with `needs`".to_owned()));
    }
    let on_missing = if a.force {
        crew::needs::OnMissing::SendAnyway
    } else {
        crew::needs::OnMissing::Refuse
    };
    let warning = crew::needs::gate(c, &a.to, &needs, on_missing)?;
    let mut job = json!({"to": a.to, "title": a.title, "body": a.body, "tags": a.tags});
    if let Some(o) = a.origin {
        job["origin"] = json!({"repo": o.repo, "id": o.id, "url": o.url});
    }
    if let Some(k) = a.kind {
        job["kind"] = json!(k.as_str());
    }
    if let Some(r) = a.reply_to {
        job["reply_to"] = json!(r.as_str());
    }
    if let Some(o) = a.outcome {
        job["outcome"] = json!(o.to_client().as_str());
    }
    if let Some(p) = a.priority {
        job["priority"] = json!(p.as_str());
    }
    if let Some(m) = a.model {
        job["model"] = json!(m);
    }
    if let Some(p) = a.profile {
        job["profile"] = json!(p);
    }
    if let Some(l) = a.limits {
        job["limits"] = json!(l);
    }
    let created = c.create_job(&job)?;
    let warning = warning.map(|w| format!("Warning: {w}.\n")).unwrap_or_default();
    Ok(format!(
        "{warning}{} {} sent to {} (state {}). Attach files with crewwire_attach while it is still sent.",
        created.id, created.kind, created.to, created.state
    ))
}

/// Creates `job`, then uploads `attachments` (paths under the root) to it. A
/// failed upload leaves the job sent, so the error says how to finish.
fn create_with_files(ctx: &Ctx, job: &Value, attachments: &[String]) -> Result<(Job, String), Failure> {
    let created = ctx.client.create_job(job)?;
    let mut files = String::new();
    for path in attachments {
        match upload(ctx, &created.id, path) {
            Ok(info) => {
                let _ = write!(files, " Attached {} ({} bytes).", info.name, info.size);
            }
            Err(Failure(e)) => {
                return Err(Failure(format!(
                    "{} was sent to {}, but {path} was not attached: {e}\nRetry with crewwire_attach while it is \
                     still sent.",
                    created.id, created.to
                )));
            }
        }
    }
    Ok((created, files))
}

/// Sends `job` (its `to` a list or `"*"`) and uploads `attachments` to every job it made, so each
/// recipient gets its own copy. The answer names each job and each name skipped.
fn broadcast(ctx: &Ctx, job: &Value, attachments: &[String]) -> Outcome {
    let sent = ctx.client.create_broadcast(job)?;
    let mut failed = Vec::new();
    for copy in &sent.jobs {
        for path in attachments {
            if let Err(Failure(e)) = upload(ctx, &copy.id, path) {
                failed.push(format!("{path} to {} ({}): {e}", copy.id, copy.to));
            }
        }
    }
    let mut out = format!("{}.", sent.line());
    let jobs: Vec<String> = sent.jobs.iter().map(|j| format!("{} to {}", j.id, j.to)).collect();
    let _ = write!(out, " Jobs: {}.", jobs.join(", "));
    if !attachments.is_empty() && failed.is_empty() {
        let _ = write!(out, " Attached {} to each.", text::files(attachments.len()));
    }
    for s in &sent.skipped {
        let _ = write!(out, " Not sent to {}: {}.", s.to, s.reason);
    }
    if failed.is_empty() {
        Ok(out)
    } else {
        Err(Failure(format!(
            "{out}\nNot attached: {}. Retry with crewwire_attach while each job is still sent.",
            failed.join("; ")
        )))
    }
}

pub(super) fn say(ctx: &Ctx, a: args::Say) -> Outcome {
    let to = a.to.to()?;
    let mut job = json!({"to": to.to_json(), "kind": "message", "body": a.text, "tags": a.tags});
    if let Some(t) = a.title {
        job["title"] = json!(t);
    }
    if let Some(r) = a.reply_to {
        job["reply_to"] = json!(r.as_str());
    }
    if let Some(e) = a.expects_reply {
        job["expects_reply"] = json!(e);
    }
    if let Some(p) = a.priority {
        job["priority"] = json!(p.as_str());
    }
    if let Some(m) = a.model {
        job["model"] = json!(m);
    }
    if to.is_broadcast() {
        return broadcast(ctx, &job, &a.attachments);
    }
    let (created, files) = create_with_files(ctx, &job, &a.attachments)?;
    Ok(format!("{} message sent to {}.{files}", created.id, created.to))
}

pub(super) fn ask(ctx: &Ctx, a: args::Ask) -> Outcome {
    let c = &ctx.client;
    let mut out = String::new();
    let asked = match (a.resume, a.to, a.text) {
        (Some(id), None, None) if a.attachments.is_empty() && a.priority.is_none() => {
            let job: Job = c.get(&format!("/jobs/{}", id.as_str()))?;
            if !job.expects_reply || !text::is_delivery(&job.kind) {
                return Err(Failure(format!(
                    "{} is a {} that expects no reply; resume takes a job id an earlier crewwire_ask returned",
                    job.id, job.kind
                )));
            }
            job
        }
        (None, Some(to), Some(text)) => {
            if let Some(warning) = crew::ask::absence(c, &to) {
                let _ = writeln!(out, "Warning: {warning}; the question was sent anyway.");
            }
            let mut job = json!({"to": to, "kind": "message", "body": text, "expects_reply": true});
            if let Some(p) = a.priority {
                job["priority"] = json!(p.as_str());
            }
            create_with_files(ctx, &job, &a.attachments)?.0
        }
        _ => {
            return Err(Failure(
                "give `to` and `text` to ask a question, or only `resume` (the job id an earlier crewwire_ask \
                 returned) to wait for its reply again"
                    .to_owned(),
            ));
        }
    };
    let secs = a.timeout.get();
    let deadline = Instant::now() + Duration::from_secs(secs);
    let since = i64::try_from(a.since).unwrap_or(i64::MAX);
    match crew::ask::wait_reply(c, &asked, since, deadline)? {
        Some(found) => {
            let r = &found.reply;
            let _ = writeln!(out, "Reply to {} from {}:", asked.id, asked.to);
            out.push_str(&data_block(|out| {
                let _ = writeln!(out, "{}", job_line(r, Direction::In));
            }));
            if r.body.is_none() || r.body_truncated {
                let _ = writeln!(out, "Read it whole with crewwire_show {}.", r.id);
            }
        }
        None => {
            let _ = writeln!(
                out,
                "{} sent to {}, no reply within {secs} s. Call crewwire_ask with resume=\"{}\" to wait again, or \
                 crewwire_wait (on=outbox) to see it answered and then crewwire_inbox for the reply.",
                asked.id, asked.to, asked.id
            );
        }
    }
    Ok(out)
}

pub(super) fn notify(ctx: &Ctx, a: args::Notify) -> Outcome {
    let to = a.to.to()?;
    let mut job = json!({"to": to.to_json(), "kind": "notice", "body": a.text});
    if let Some(t) = a.title {
        job["title"] = json!(t);
    }
    if let Some(p) = a.priority {
        job["priority"] = json!(p.as_str());
    }
    if to.is_broadcast() {
        return broadcast(ctx, &job, &[]);
    }
    let created = ctx.client.create_job(&job)?;
    Ok(format!("{} notice sent to {}.", created.id, created.to))
}

/// The server's report limit, checked before reading a file so a huge one is never loaded.
const REPORT_BYTES: u64 = 1024 * 1024;

pub(super) fn report(ctx: &Ctx, a: args::Report) -> Outcome {
    let body = match (a.body, a.path) {
        (Some(body), None) => body,
        (None, Some(path)) => {
            let file = ctx.root.file_to_send(&path)?;
            if file.len > REPORT_BYTES {
                return Err(Failure(format!(
                    "{path} is {} bytes, over the {REPORT_BYTES} a report may hold; attach it instead",
                    file.len
                )));
            }
            std::fs::read_to_string(&file.path)
                .map_err(|e| Failure(format!("cannot read {path} as UTF-8 text: {e}; attach it instead")))?
        }
        (Some(_), Some(_)) | (None, None) => {
            return Err(Failure(
                "give the report text as `body` or as a file `path`, exactly one".to_owned(),
            ));
        }
    };
    let to = a.to.to()?;
    let mut job = json!({"to": to.to_json(), "kind": "report", "title": a.title, "body": body, "tags": a.tags});
    if let Some(e) = a.expects_reply {
        job["expects_reply"] = json!(e);
    }
    if let Some(p) = a.priority {
        job["priority"] = json!(p.as_str());
    }
    if let Some(m) = a.model {
        job["model"] = json!(m);
    }
    if to.is_broadcast() {
        return broadcast(ctx, &job, &a.attachments);
    }
    let (created, files) = create_with_files(ctx, &job, &a.attachments)?;
    Ok(format!(
        "{} report sent to {} ({}).{files}",
        created.id,
        created.to,
        text::size(created.body_size)
    ))
}
