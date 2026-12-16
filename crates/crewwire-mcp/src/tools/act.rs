//! The tools that move a job: accept, reject, result and close.

use super::*;

pub(super) fn accept(c: &Client, a: args::Job) -> Outcome {
    let j = c.accept(a.job.as_str())?;
    Ok(format!(
        "{} {}. Do the work, then report with crewwire_result.",
        j.id, j.state
    ))
}

pub(super) fn reject(c: &Client, a: args::Reject) -> Outcome {
    let j: Job = c.post(
        &format!("/jobs/{}/reject", a.job.as_str()),
        Some(&json!({"reason": a.reason})),
    )?;
    Ok(format!("{} {}.", j.id, j.state))
}

pub(super) fn result(c: &Client, a: args::ReportResult) -> Outcome {
    let original: Job = c.get(&format!("/jobs/{}", a.job.as_str()))?;
    let job = client::result_job(&original, a.outcome.to_client(), a.title.as_deref(), &a.body);
    let created: Job = c.post("/jobs", Some(&job))?;
    Ok(format!(
        "{} result sent to {}, answering {}. Attach files to {} with crewwire_attach.",
        created.id, created.to, original.id, created.id
    ))
}

pub(super) fn close(c: &Client, a: args::Job) -> Outcome {
    receipts::require(c, "crewwire_close")?;
    let j: Job = c.post(&format!("/jobs/{}/close", a.job.as_str()), None)?;
    Ok(format!(
        "{} closed: {}{}.",
        j.id,
        j.state,
        j.reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default()
    ))
}
