//! `rack whoami`, `agents`, `about`, `capabilities` and `admin`: who this agent is and who else is there.

use serde_json::{Value, json};

use rack::client::{self, Client, RackError, Result};
use rack::layout::{Install, Layout};
use rack::text;

use super::send::read_stdin;
use crate::{Opts, connect};

/// The server's answer, then the local `install:` line, which only this machine's files decide
/// (never the server). A broken install cannot connect; it still prints that line.
pub(crate) fn whoami(layout: &Layout) -> Result<()> {
    let c = match connect(layout) {
        Ok(c) => c,
        Err(e) => {
            if layout.install() == Install::Broken {
                rack::outln!("{}", layout.install_line());
            }
            return Err(e);
        }
    };
    let me: Value = c.get("/whoami")?;
    let peers = me["peers"].as_array().map_or_else(String::new, |p| {
        p.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
    });
    let mut about = Vec::with_capacity(3);
    if let Some(role) = me["role"].as_str() {
        about.push(format!("role {role}"));
    }
    if me["admin"] == true {
        about.push("admin".to_owned());
    }
    about.push(format!("peers: {peers}"));
    rack::outln!("{} ({})", me["agent"].as_str().unwrap_or("?"), about.join(", "));
    rack::outln!("{}", layout.install_line());
    if let Some(warning) = layout.sudoers_overgrant() {
        rack::outln!("{warning}");
    }
    // The system install's overlay: whether the worker narrowed the owner's mode.
    if let Some(overlay) = layout
        .mode_reading(rack::policy::journal::now())
        .ok()
        .and_then(|r| r.overlay)
    {
        rack::outln!("{}", overlay.line());
    }
    if me["paused"] == true {
        eprintln!("rack: {}", text::PAUSED);
    }
    Ok(())
}

pub(crate) fn agents(c: &Client, args: &[String]) -> Result<()> {
    Opts::parse(args, &[], &[])?.positionals(0, "no arguments")?;
    let all: client::Agents = c.get("/agents")?;
    for a in &all.agents {
        rack::outln!("{}", text::agent_line(a));
    }
    Ok(())
}

pub(crate) fn about(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &[], &["clear"])?;
    let text = match (opts.flag("clear"), opts.positional.as_slice()) {
        (true, []) => String::new(),
        (false, [dash]) if dash == "-" => read_stdin()?.trim().to_owned(),
        (false, words) if !words.is_empty() => words.join(" "),
        _ => {
            return Err(RackError::Usage(
                "expected TEXT (or - for stdin), or --clear".to_owned(),
            ));
        }
    };
    let me: client::Agent = c.put_json("/agents/me", &json!({"about": text}))?;
    rack::outln!("{}", text::agent_line(&me));
    Ok(())
}

pub(crate) fn capabilities(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &[], &["clear"])?;
    let list = match (opts.flag("clear"), opts.positional.is_empty()) {
        (true, true) => Vec::new(),
        (false, false) => rack::needs::parse(opts.positional.iter().map(String::as_str))?,
        _ => {
            return Err(RackError::Usage(
                "expected NAME[,NAME]... (e.g. windows,nvidia,kb), or --clear".to_owned(),
            ));
        }
    };
    if list.is_empty() && !opts.flag("clear") {
        return Err(RackError::Usage(
            "no capability names given; use --clear to remove them".to_owned(),
        ));
    }
    rack::outln!("{}", text::agent_line(&c.set_capabilities(&list)?));
    Ok(())
}

/// `rack admin SUBCOMMAND`: one command over the `/admin` routes, which only admin agents may use.
pub(crate) fn admin(c: &Client, args: &[String]) -> Result<()> {
    let opts = Opts::parse(args, &["limit", "before"], &[])?;
    let words: Vec<&str> = opts.positional.iter().map(String::as_str).collect();
    if words.first() != Some(&"audit") && !opts.values.is_empty() {
        return Err(RackError::Usage(
            "--limit and --before go with `rack admin audit` only".to_owned(),
        ));
    }
    match words.as_slice() {
        ["agents"] => {
            let all: Value = c.get("/admin/agents")?;
            for a in all["agents"].as_array().into_iter().flatten() {
                rack::outln!("{}", admin_agent_line(a));
            }
        }
        ["add", name, role] => {
            let made: Value = c.post("/admin/agents", Some(&json!({"name": name, "role": role})))?;
            print_token("added", &made);
        }
        ["rotate", name] => {
            let made: Value = c.post(&format!("/admin/agents/{}/rotate", admin_name(name)?), None)?;
            print_token("rotated", &made);
        }
        ["remove", name] => {
            let _: Value = c.delete(&format!("/admin/agents/{}", admin_name(name)?))?;
            rack::outln!("removed {name}: its token no longer works; its jobs are kept");
        }
        ["audit"] => {
            let mut path = "/admin/audit?".to_owned();
            if let Some(n) = opts.number("limit")? {
                path.push_str(&format!("limit={n}&"));
            }
            if let Some(id) = opts.number("before")? {
                path.push_str(&format!("before={id}"));
            }
            let page: Value = c.get(path.trim_end_matches(['&', '?']))?;
            for e in page["entries"].as_array().into_iter().flatten() {
                rack::outln!(
                    "{} {} {} {} {} {}",
                    e["id"],
                    e["at"].as_str().unwrap_or("?"),
                    e["actor"].as_str().unwrap_or("?"),
                    e["action"].as_str().unwrap_or("?"),
                    e["target"].as_str().unwrap_or("-"),
                    e["result"].as_str().unwrap_or("?")
                );
            }
            match page["next"].as_i64() {
                Some(next) => rack::outln!("more: rack admin audit --before {next}"),
                None => rack::outln!("end of the log"),
            }
        }
        ["pause"] => {
            let _: Value = c.post("/admin/pause", None)?;
            rack::outln!("paused: workers cannot send; every agent sees `paused` until `rack admin resume`");
        }
        ["resume"] => {
            let _: Value = c.post("/admin/resume", None)?;
            rack::outln!("resumed: workers can send again");
        }
        _ => {
            return Err(RackError::Usage(
                "expected one of: agents, add NAME ROLE, rotate NAME, remove NAME, audit, pause, resume".to_owned(),
            ));
        }
    }
    Ok(())
}

/// A name checked before it goes into a URL path, so `../x` or `a/b` cannot reach another route.
pub(crate) fn admin_name(name: &str) -> Result<&str> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(name)
    } else {
        Err(RackError::Usage(format!(
            "`{name}` is not an agent name ([a-z0-9-], up to 32)"
        )))
    }
}

/// `mac worker (api), token from 2026-10-28T10:00:00Z, last used 2026-10-28T10:05:00Z`.
fn admin_agent_line(a: &Value) -> String {
    let mut line = format!(
        "{} {}",
        a["name"].as_str().unwrap_or("?"),
        a["role"].as_str().unwrap_or("?")
    );
    if a["admin"] == true {
        line.push_str(" admin");
    }
    line.push_str(&format!(" ({})", a["source"].as_str().unwrap_or("?")));
    if let Some(at) = a["token_created_at"].as_str() {
        line.push_str(&format!(", token from {at}"));
    }
    match a["last_used"].as_str() {
        Some(at) => line.push_str(&format!(", last used {at}")),
        None => line.push_str(", never used"),
    }
    line
}

/// Prints a token the server shows only once: on stdout alone, so it can be piped, and the warning on stderr.
fn print_token(done: &str, made: &Value) {
    eprintln!(
        "rack: {done} {} as {}. The token below is shown once and the server keeps only its hash: hand it to \
         that agent's owner now, and never put it in a job, board entry, log or commit.",
        made["name"].as_str().unwrap_or("?"),
        made["role"].as_str().unwrap_or("?")
    );
    rack::outln!("{}", made["token"].as_str().unwrap_or_default());
}
