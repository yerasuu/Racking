//! `rack send`, `say`, `notify`, `ask` and `report`: the commands that create jobs.

use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use rack::client::{self, Client, Job, RackError, Result, job_id, local};
use rack::text;
use rack::upload::Mode;

use super::attachments::attach_path;
use super::inbox::incoming_line;
use crate::Opts;
use crate::state::State;

pub(crate) fn read_stdin() -> Result<String> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| local("read the body from stdin", e))?;
    Ok(text)
}

pub(crate) fn body_arg(opts: &Opts) -> Result<String> {
    match opts.value("body") {
        Some("-") => read_stdin(),
        Some(text) => Ok(text.to_owned()),
        None => Ok(String::new()),
    }
}

/// Creates a job and uploads its files. Returns the job and the ` (N files)` suffix of its line.
pub(crate) fn create_and_attach(c: &Client, job: &Value, files: &[&str]) -> Result<(Job, String)> {
    let created = c.create_job(job)?;
    for file in files {
        if let Err(e) = attach_path(c, &created.id, Path::new(file), Mode::Auto) {
            rack::outln!("{} sent to {} but {file} was not attached: {e}", created.id, created.to);
            return Err(RackError::Local(format!(
                "retry with: rack attach {} {file}",
                created.id
            )));
        }
    }
    let attached = match files.len() {
        0 => String::new(),
        n => format!(" ({})", text::files(n)),
    };
    Ok((created, attached))
}

/// Sends `job` (its `to` a list or `*`) and uploads `files` to every job it made, so each recipient
/// gets its own copy. Prints `g12 sent to 3 of 4: b, c, d (skipped: 1)`, and each skipped name on stderr.
fn broadcast(c: &Client, job: &Value, files: &[&str]) -> Result<()> {
    let sent = c.create_broadcast(job)?;
    let mut failed = Vec::new();
    for copy in &sent.jobs {
        for file in files {
            if let Err(e) = attach_path(c, &copy.id, Path::new(file), Mode::Auto) {
                eprintln!("rack: {file} was not attached to {} ({}): {e}", copy.id, copy.to);
                failed.push(format!("rack attach {} {file}", copy.id));
            }
        }
    }
    let each = match files.len() {
        0 => String::new(),
        n if failed.is_empty() => format!(" ({} each)", text::files(n)),
        _ => " (some files missing)".to_owned(),
    };
    rack::outln!("{}{each}", sent.line());
    for s in &sent.skipped {
        eprintln!("rack: not sent to {}: {}", s.to, s.reason);
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(RackError::Local(format!("retry with: {}", failed.join("; "))))
    }
}

/// Prints the line for a task, comment or result just sent.
pub(crate) fn print_sent((created, attached): (Job, String)) {
    rack::outln!(
        "{} {} sent to {}: {}{attached}",
        created.id,
        created.kind,
        created.to,
        created.title
    );
}

/// `TO TEXT...` of `say` and `notify`: the words after TO joined by spaces, or stdin for a lone `-`.
fn to_and_text(opts: &Opts) -> Result<(&str, String)> {
    let Some((to, words)) = opts.positional.split_first() else {
        return Err(RackError::Usage("expected TO and TEXT".to_owned()));
    };
    let text = match words {
        [dash] if dash == "-" => read_stdin()?,
        _ => words.join(" "),
    };
    if text.trim().is_empty() {
        return Err(RackError::Usage(
            "expected some TEXT after TO (or - to read stdin)".to_owned(),
        ));
    }
    Ok((to, text))
}

/// Adds `--priority`, `--expects-reply`, `--reply-to` and `--model` to a new job, when given.
fn common_fields(job: &mut Value, opts: &Opts) {
    if let Some(p) = opts.value("priority") {
        job["priority"] = json!(p);
    }
    if let Some(m) = opts.value("model") {
        job["model"] = json!(m);
    }
    if opts.flag("expects-reply") {
        job["expects_reply"] = json!(true);
    }
    if let Some(r) = opts.value("reply-to") {
        job["reply_to"] = json!(r);
    }
}

pub(crate) fn say(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(
        args,
        &["reply-to", "priority", "attach", "tag", "model"],
        &["expects-reply"],
    )?;
    let (to, body) = to_and_text(&opts)?;
    let to = client::To::parse(to)?;
    let mut job = json!({"to": to.to_json(), "kind": "message", "body": body,
        "tags": opts.all("tag").collect::<Vec<_>>()});
    common_fields(&mut job, &opts);
    let files: Vec<&str> = opts.all("attach").collect();
    if to.is_broadcast() {
        return broadcast(c, &job, &files);
    }
    let (created, attached) = create_and_attach(c, &job, &files)?;
    rack::outln!("{} sent to {}{attached}", created.id, created.to);
    Ok(())
}

pub(crate) fn notify(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["priority", "reply-to"], &[])?;
    if opts.value("reply-to").is_some() {
        return Err(RackError::Usage(
            "a notice answers nothing; reply with `rack say TO TEXT --reply-to JOB`".to_owned(),
        ));
    }
    let (to, body) = to_and_text(&opts)?;
    let to = client::To::parse(to)?;
    let mut job = json!({"to": to.to_json(), "kind": "notice", "body": body});
    common_fields(&mut job, &opts);
    if to.is_broadcast() {
        return broadcast(c, &job, &[]);
    }
    let created = c.create_job(&job)?;
    rack::outln!("{} sent to {}", created.id, created.to);
    Ok(())
}

pub(crate) fn ask(c: &Client, args: &[String], state_path: &Path) -> Result<()> {
    let opts = Opts::parse(args, &["timeout", "attach", "priority", "resume"], &[])?;
    let timeout = opts.number("timeout")?.unwrap_or(60);
    let mut st = State::load(state_path)?;
    let asked = match opts.value("resume") {
        Some(id) => {
            if !opts.positional.is_empty() || opts.value("attach").is_some() || opts.value("priority").is_some() {
                return Err(RackError::Usage(
                    "--resume JOB takes only --timeout; the message was sent already".to_owned(),
                ));
            }
            let job: Job = c.get(&format!("/jobs/{}", job_id(id)?))?;
            if !job.expects_reply || !text::is_delivery(&job.kind) {
                return Err(RackError::Usage(format!(
                    "{} is a {} that expects no reply; `rack ask --resume` waits for replies to `rack ask`",
                    job.id, job.kind
                )));
            }
            job
        }
        None => {
            let (to, body) = to_and_text(&opts)?;
            if let Some(warning) = rack::ask::absence(c, to) {
                eprintln!("rack: {warning}; sending anyway");
            }
            let mut job = json!({"to": to, "kind": "message", "body": body, "expects_reply": true});
            common_fields(&mut job, &opts);
            let files: Vec<&str> = opts.all("attach").collect();
            create_and_attach(c, &job, &files)?.0
        }
    };
    let deadline = Instant::now() + Duration::from_secs(timeout.unsigned_abs());
    let Some(found) = rack::ask::wait_reply(c, &asked, st.inbox_since, deadline)? else {
        rack::outln!(
            "{} sent to {}, no reply yet (still waiting: rack wait / rack show {})",
            asked.id,
            asked.to,
            asked.id
        );
        return Ok(());
    };
    for j in &found.earlier {
        rack::outln!("{}", incoming_line(j));
    }
    rack::outln!("{}", incoming_line(&found.reply));
    if found.after_cursor {
        st.inbox_since = found.reply.seq;
        st.save(state_path)?;
    }
    Ok(())
}

pub(crate) fn report(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(
        args,
        &["file", "body", "attach", "priority", "tag", "model"],
        &["expects-reply"],
    )?;
    let [to, title] = opts.positionals(2, "TO and TITLE (quote a title with spaces)")? else {
        return Err(RackError::Usage("expected TO and TITLE".to_owned()));
    };
    let body = match (opts.value("file"), opts.value("body")) {
        (Some(_), Some(_)) => {
            return Err(RackError::Usage(
                "give the report as --file or --body, not both".to_owned(),
            ));
        }
        (Some(path), None) => {
            std::fs::read_to_string(path).map_err(|e| local(&format!("read {path} (UTF-8 text)"), e))?
        }
        (None, _) => body_arg(&opts)?,
    };
    let to = client::To::parse(to)?;
    let mut job = json!({"to": to.to_json(), "kind": "report", "title": title, "body": body,
        "tags": opts.all("tag").collect::<Vec<_>>()});
    common_fields(&mut job, &opts);
    let files: Vec<&str> = opts.all("attach").collect();
    if to.is_broadcast() {
        return broadcast(c, &job, &files);
    }
    let (created, attached) = create_and_attach(c, &job, &files)?;
    rack::outln!("{} sent to {}: {}{attached}", created.id, created.to, created.title);
    Ok(())
}

pub(crate) fn send(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(
        args,
        &[
            "body", "tag", "origin", "attach", "kind", "reply-to", "outcome", "priority", "model", "needs", "profile",
            "limit",
        ],
        &["force"],
    )?;
    let [to, title] = opts.positionals(2, "TO and TITLE (quote a title with spaces)")? else {
        return Err(RackError::Usage("expected TO and TITLE".to_owned()));
    };
    let needs = rack::needs::parse(opts.all("needs"))?;
    if opts.flag("force") && needs.is_empty() {
        return Err(RackError::Usage("--force only goes with --needs".to_owned()));
    }
    let origin = match opts.value("origin") {
        Some(o) => {
            let (repo, id) = o
                .split_once('#')
                .ok_or_else(|| RackError::Usage(format!("--origin `{o}` must look like repo#id")))?;
            json!({"repo": repo, "id": id})
        }
        None => Value::Null,
    };
    let mut job = json!({
        "to": to,
        "title": title,
        "body": body_arg(&opts)?,
        "tags": opts.all("tag").collect::<Vec<_>>(),
        "origin": origin,
    });
    for (field, opt) in [
        ("kind", "kind"),
        ("reply_to", "reply-to"),
        ("outcome", "outcome"),
        ("priority", "priority"),
        ("model", "model"),
        ("profile", "profile"),
    ] {
        if let Some(v) = opts.value(opt) {
            job[field] = json!(v);
        }
    }
    // Sent as written: the worker parses them with its own grammar (its paths may be Windows ones).
    let limits: Vec<&str> = opts.all("limit").collect();
    if !limits.is_empty() {
        job["limits"] = json!(limits);
    }
    let on_missing = if opts.flag("force") {
        rack::needs::OnMissing::SendAnyway
    } else {
        rack::needs::OnMissing::Refuse
    };
    if let Some(warning) = rack::needs::gate(c, to, &needs, on_missing)? {
        eprintln!("rack: {warning}");
    }
    let files: Vec<&str> = opts.all("attach").collect();
    print_sent(create_and_attach(c, &job, &files)?);
    Ok(())
}
