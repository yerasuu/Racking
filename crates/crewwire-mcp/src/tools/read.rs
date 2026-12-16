//! The tools that list and show jobs: inbox, outbox, wait, show, thread, search and overdue.

use super::*;

#[derive(Clone, Copy)]
pub(super) enum Direction {
    In,
    Out,
}

fn listing(l: &Listing, direction: Direction, empty: &str) -> String {
    let mut out = if l.paused {
        format!("WARNING: {}.\n", text::PAUSED)
    } else {
        String::new()
    };
    if let Direction::In = direction {
        for j in &l.jobs {
            if let Some(p) = text::requested_profile(j) {
                let _ = writeln!(out, "{}: {REQUESTED_PROFILE}{p}", j.id);
            }
        }
    }
    out.push_str(&if l.jobs.is_empty() {
        format!("{empty}\n")
    } else {
        data_block(|out| {
            for j in &l.jobs {
                let _ = writeln!(out, "{}", job_line(j, direction));
            }
        })
    });
    let _ = writeln!(out, "next {} (pass it as `since` on your next call)", l.next);
    out
}

/// An incoming notice, message or report with its text; anything else as a state line.
pub(super) fn job_line(j: &Job, direction: Direction) -> String {
    if let (Direction::In, Some(line)) = (direction, text::incoming(j)) {
        return line;
    }
    let peer = match direction {
        Direction::In => format!("from {}{}", j.from, text::role_tag(j)),
        Direction::Out => format!("to {}{}", j.to, text::group_tag(j)),
    };
    let reply = j.reply_to.as_deref().map(|r| format!(" (re {r})")).unwrap_or_default();
    let files = match j.attachments.len() {
        0 => String::new(),
        n => format!(" [{n} file(s)]"),
    };
    let late = match direction {
        Direction::In => String::new(),
        Direction::Out => receipts::tag(j),
    };
    format!(
        "{} {}{late} {}{} {peer}{}{}{reply}: {:?}{files}",
        j.id,
        j.state,
        j.kind,
        text::priority_tag(j),
        text::model_tag(j),
        text::profile_tag(j),
        j.title
    )
}

pub(super) fn inbox(c: &Client, a: args::Inbox) -> Outcome {
    let mut path = format!("/inbox?since={}", a.since);
    if let Some(s) = &a.state {
        let _ = write!(path, "&state={}", s.as_str());
    }
    if let Some(n) = a.limit {
        let _ = write!(path, "&limit={n}");
    }
    Ok(listing(&c.get(&path)?, Direction::In, "No jobs."))
}

pub(super) fn wait(c: &Client, a: args::Wait) -> Outcome {
    let (endpoint, direction) = match a.on {
        WaitOn::Inbox => ("inbox", Direction::In),
        WaitOn::Outbox => ("outbox", Direction::Out),
    };
    let secs = a.timeout.get();
    let l: Listing = c.get(&format!("/{endpoint}/wait?since={}&timeout={secs}", a.since))?;
    let empty = format!(
        "Nothing new within {secs} s; call crewwire_wait again with since={}.",
        l.next
    );
    Ok(listing(&l, direction, &empty))
}

pub(super) fn show(c: &Client, a: args::Job) -> Outcome {
    let j: Job = c.get(&format!("/jobs/{}", a.job.as_str()))?;
    let mut out = format!(
        "{} {} from {} to {}, state {} (seq {})\n",
        j.id, j.kind, j.from, j.to, j.state, j.seq
    );
    if let Some(role) = &j.from_role {
        let _ = writeln!(out, "{SENDER_ROLE}{role}");
    }
    if let Some(p) = text::requested_profile(&j) {
        let _ = writeln!(out, "{REQUESTED_PROFILE}{p}");
    }
    // Outside the fence: the server writes receipts, never the sender. Only when the job is late
    // or closed, so the common read of a fresh job keeps the shape models already know.
    let late = j
        .delivery
        .as_ref()
        .is_some_and(|d| d.overdue_at.is_some() || d.dead_at.is_some());
    if let Some(d) = receipts::delivery_line(&j).filter(|_| late) {
        let _ = writeln!(out, "{d} (set by the server)");
    }
    out.push_str(&data_block(|out| {
        let _ = writeln!(out, "title: {:?}", j.title);
        if let Some(p) = j.priority.as_deref().filter(|p| *p != "normal") {
            let _ = writeln!(out, "priority: {p}");
        }
        if let Some(m) = &j.model {
            let _ = writeln!(out, "{SUGGESTED_MODEL}{m}");
        }
        if let Some(l) = j.limits.as_deref().filter(|l| !l.is_empty()) {
            let _ = writeln!(out, "{}{}", text::REQUESTED_LIMITS, l.join(" "));
        }
        if j.expects_reply && text::is_delivery(&j.kind) {
            let _ = writeln!(out, "reply expected: answer with crewwire_say, reply_to {}", j.id);
        }
        if let Some(o) = &j.origin {
            let _ = writeln!(out, "origin: {}#{}", o.repo, o.id);
        }
        if let Some(r) = &j.reply_to {
            let _ = writeln!(out, "reply_to: {r}");
        }
        if let Some(o) = &j.outcome {
            let _ = writeln!(out, "outcome: {o}");
        }
        if let Some(r) = &j.reason {
            let _ = writeln!(out, "reason: {r}");
        }
        if !j.tags.is_empty() {
            let _ = writeln!(out, "tags: {}", j.tags.join(", "));
        }
        for f in &j.attachments {
            let _ = writeln!(out, "attachment: {} ({} bytes, sha256 {})", f.name, f.size, f.sha256);
        }
        let _ = writeln!(out, "body:\n{}", j.body.as_deref().unwrap_or_default());
    }));
    Ok(out)
}

/// `Sender roles (set by the server): linux main, windows worker.` above the fence, when any job has a role.
fn sender_roles<'a>(jobs: impl Iterator<Item = &'a Job>) -> String {
    let roles = history::sender_roles(jobs);
    if roles.is_empty() {
        String::new()
    } else {
        format!("{SENDER_ROLES}{roles}.\n")
    }
}

pub(super) fn thread(c: &Client, a: args::Thread) -> Outcome {
    let bodies = if a.full {
        history::Bodies::Full
    } else {
        history::Bodies::Summary
    };
    let path = history::thread_path(
        a.job.as_str(),
        bodies,
        a.limit.as_ref().map(args::PageSize::get),
        a.after.as_deref(),
    )?;
    let t: history::Thread = c.get(&path)?;
    let mut out = format!(
        "Thread of {}, oldest first: id, kind (state for tasks), sender -> recipient, the job it answers, \
         time, text.\n",
        t.root
    );
    out.push_str(&sender_roles(t.jobs.iter().map(|e| &e.job)));
    out.push_str(&data_block(|out| {
        for entry in &t.jobs {
            let _ = writeln!(out, "{}", history::line(&entry.job));
        }
    }));
    out.push_str(&history::thread_footer(&t, |next| {
        format!("More jobs follow: call crewwire_thread again with after=\"{next}\".")
    }));
    Ok(out)
}

pub(super) fn search(c: &Client, a: args::Search) -> Outcome {
    let filters = history::Filters {
        text: a.query.as_deref(),
        from: a.from.as_deref(),
        to: a.to.as_deref(),
        kind: a.kind.as_deref(),
        state: a.state.as_deref(),
        since: a.since.as_deref(),
        until: a.until.as_deref(),
        limit: a.limit.as_ref().map(args::PageSize::get),
        after: a.after.as_deref(),
    };
    let found: history::Search = c.get(&history::search_path(&filters))?;
    if found.jobs.is_empty() {
        return Ok("No jobs found. Closed jobs are deleted 30 days after their last change.".to_owned());
    }
    let mut out = "Your jobs that match, newest first, as previews (crewwire_show reads one whole, crewwire_thread \
                   its conversation).\n"
        .to_owned();
    out.push_str(&sender_roles(found.jobs.iter()));
    out.push_str(&data_block(|out| {
        for j in &found.jobs {
            let _ = writeln!(out, "{}", history::line(j));
        }
    }));
    if let Some(next) = &found.next {
        let _ = writeln!(
            out,
            "More jobs match: call crewwire_search again with the same filters and after=\"{next}\"."
        );
    }
    Ok(out)
}

pub(super) fn outbox(c: &Client, a: args::Outbox) -> Outcome {
    let l: Listing = c.get(&format!("/outbox?since={}", a.since))?;
    Ok(listing(&l, Direction::Out, "No changes."))
}

pub(super) fn overdue(c: &Client, a: args::Overdue) -> Outcome {
    receipts::require(c, "crewwire_overdue")?;
    let list: receipts::Overdue = c.get(receipts::overdue_path(a.all))?;
    let mut out = if list.paused {
        format!("WARNING: {}.\n", text::PAUSED)
    } else {
        String::new()
    };
    if list.jobs.is_empty() {
        out.push_str("No overdue jobs.\n");
        return Ok(out);
    }
    out.push_str(&data_block(|out| {
        for j in &list.jobs {
            let _ = writeln!(out, "{}", receipts::line(j));
        }
    }));
    out.push_str(
        "Each waits for the step named after `overdue`: read (nobody read it) or result (no result yet). Ask the \
         recipient, or give up on one with crewwire_close.\n",
    );
    Ok(out)
}
