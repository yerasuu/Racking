//! `crew inbox`, `wait`, `outbox` and `pull`: listing what arrived and what was sent.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crew::client::{Client, CrewError, Job, Listing, Result};
use crew::receipts;
use crew::text;

use crate::Opts;
use crate::state::State;

fn summary_line(j: &Job, direction: Direction) -> String {
    let files = match j.attachments.len() {
        0 => String::new(),
        1 => " [1 file]".to_owned(),
        n => format!(" [{n} files]"),
    };
    let reply = j.reply_to.as_deref().map(|r| format!(" (re {r})")).unwrap_or_default();
    let (peer, late) = match direction {
        Direction::In => (format!("from {}{}", j.from, text::role_tag(j)), String::new()),
        Direction::Out => (format!("to {}{}", j.to, text::group_tag(j)), receipts::tag(j)),
    };
    let priority = text::priority_tag(j);
    let model = text::model_tag(j);
    let profile = text::profile_tag(j);
    format!(
        "{} {}{late} {}{priority} {peer}{model}{profile}{reply}: {}{files}",
        j.id, j.state, j.kind, j.title
    )
}

#[derive(Clone, Copy)]
enum Direction {
    In,
    Out,
}

/// An incoming notice, message or report with its text (see `text::incoming`); anything else as a state line.
pub(crate) fn incoming_line(j: &Job) -> String {
    text::incoming(j).unwrap_or_else(|| summary_line(j, Direction::In))
}

/// Incoming jobs as `incoming_line`; the outbox as state lines.
fn print_listing(l: &Listing, direction: Direction) {
    if l.paused {
        eprintln!("crew: {}", text::PAUSED);
    }
    for j in &l.jobs {
        match direction {
            Direction::In => crew::outln!("{}", incoming_line(j)),
            Direction::Out => crew::outln!("{}", summary_line(j, direction)),
        }
    }
    crew::outln!("next {}", l.next);
}

pub(crate) fn inbox(c: &Client, args: &[String], state_path: impl FnOnce() -> Result<PathBuf>) -> Result<()> {
    let opts = Opts::parse(args, &["since", "state", "limit"], &["unread", "count"])?;
    opts.positionals(0, "no arguments besides options")?;
    if opts.flag("unread") {
        if !opts.values.is_empty() {
            return Err(CrewError::Usage(
                "--unread starts at the saved cursor and takes only --count".to_owned(),
            ));
        }
        return unread(c, &state_path()?, opts.flag("count"));
    }
    if opts.flag("count") {
        return Err(CrewError::Usage("--count goes with --unread".to_owned()));
    }
    let mut path = format!("/inbox?since={}", opts.number("since")?.unwrap_or(0));
    if let Some(s) = opts.value("state") {
        if !s.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(CrewError::Usage(
                "--state must be a state name such as received".to_owned(),
            ));
        }
        path.push_str(&format!("&state={s}"));
    }
    if let Some(n) = opts.number("limit")? {
        path.push_str(&format!("&limit={n}"));
    }
    print_listing(&c.get(&path)?, Direction::In);
    Ok(())
}

/// Jobs past the `crew wait` cursor, peeked so they stay `sent` and still reach the agent
/// as new when it reads them. A full page prints as `200+`: enough for a guard that only asks "any?".
fn unread(c: &Client, state_path: &Path, count_only: bool) -> Result<()> {
    const PAGE: usize = 200;
    let since = State::load(state_path)?.inbox_since;
    let l: Listing = c.get(&format!("/inbox?since={since}&limit={PAGE}&peek=1"))?;
    if count_only {
        let more = if l.jobs.len() == PAGE { "+" } else { "" };
        crew::outln!("{}{more}", l.jobs.len());
    } else {
        for j in &l.jobs {
            crew::outln!("{}", incoming_line(j));
        }
    }
    Ok(())
}

pub(crate) fn wait(c: &Client, args: &[String], state_path: &Path) -> Result<()> {
    let opts = Opts::parse(args, &["since", "timeout"], &[])?;
    opts.positionals(0, "no arguments besides options")?;
    let mut st = State::load(state_path)?;
    let since = opts.number("since")?.unwrap_or(st.inbox_since);
    let timeout = opts.number("timeout")?.unwrap_or(25);
    let l: Listing = c.get(&format!("/inbox/wait?since={since}&timeout={timeout}"))?;
    print_listing(&l, Direction::In);
    st.inbox_since = l.next;
    st.save(state_path)
}

pub(crate) fn outbox(c: &Client, args: &[String], state_path: &Path) -> Result<()> {
    let opts = Opts::parse(args, &["since", "timeout"], &["wait"])?;
    opts.positionals(0, "no arguments besides options")?;
    if !opts.flag("wait") {
        let since = opts.number("since")?.unwrap_or(0);
        print_listing(&c.get(&format!("/outbox?since={since}"))?, Direction::Out);
        return Ok(());
    }
    let mut st = State::load(state_path)?;
    let since = opts.number("since")?.unwrap_or(st.outbox_since);
    let timeout = opts.number("timeout")?.unwrap_or(25);
    let l: Listing = c.get(&format!("/outbox/wait?since={since}&timeout={timeout}"))?;
    print_listing(&l, Direction::Out);
    st.outbox_since = l.next;
    st.save(state_path)
}

pub(crate) fn pull(c: &Client, args: &[String], state_path: &Path) -> Result<()> {
    let opts = Opts::parse(args, &["dir", "repo"], &["notes"])?;
    opts.positionals(0, "no arguments besides options")?;
    let reports = if opts.flag("notes") {
        crate::pull::Reports::Note
    } else {
        crate::pull::Reports::Skip
    };
    let repo = match opts
        .value("repo")
        .map(str::to_owned)
        .or_else(|| crew::legacy::var_os("CREW_REPO").and_then(|v| v.into_string().ok()))
    {
        Some(r) => r,
        None => std::env::current_dir()
            .ok()
            .and_then(|d| d.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .ok_or_else(|| CrewError::Usage("cannot name this repository; pass --repo NAME".to_owned()))?,
    };
    let dir = match opts.value("dir") {
        Some(d) => PathBuf::from(d),
        None => state_path
            .parent()
            .map_or_else(|| PathBuf::from("crew-files"), |p| p.join("files")),
    };
    let me: Value = c.get("/whoami")?;
    let me = me["agent"].as_str().unwrap_or_default().to_owned();
    let mut st = State::load(state_path)?;
    crate::pull::Pull {
        client: c,
        me: &me,
        repo: &repo,
        dir: &dir,
        state_path,
        reports,
    }
    .run(&mut st)
}
