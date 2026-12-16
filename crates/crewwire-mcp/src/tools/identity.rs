//! `crewwire_guide`, `crewwire_whoami` and `crewwire_agents`.

use super::*;

/// The same texts as `crew guide`; needs no server, so it is answered from the binary.
pub(super) fn guide(a: args::Guide) -> Outcome {
    let topic = match (&a.command, a.changes) {
        (None, false) => Topic::Overview,
        (None, true) => Topic::Changes,
        (Some(name), false) => Topic::Command(name),
        (Some(_), true) => return Err(Failure("give `command` or `changes`, not both".to_owned())),
    };
    crew::guide::render(&topic).map_err(Failure)
}

pub(super) fn whoami(ctx: &Ctx) -> Outcome {
    let me: Value = ctx.client.get("/whoami")?;
    let peers = me["peers"].as_array().map_or_else(String::new, |p| {
        p.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
    });
    let limits = &me["limits"];
    let role = match me["role"].as_str() {
        Some("main") => " Your role is main: the agent the owner talks to.".to_owned(),
        Some(role) => format!(" Your role is {role}."),
        None => String::new(),
    };
    let paused = if me["paused"] == true {
        format!("\nWARNING: {}.", text::PAUSED)
    } else {
        String::new()
    };
    // A server older than links answers 404; it then simply has nothing to say about them.
    let links = match ctx.client.get::<Value>("/agent-links") {
        Ok(mine) => linked_with(&mine),
        Err(_) => String::new(),
    };
    Ok(format!(
        "You are agent {}.{role} Peers you can send to: {peers}.{links}{paused}\nLimits: title {} chars, body {} bytes \
         (notice {}, report {}), {} tags, {} files of {} bytes per job; crewwire_wait blocks at most {} s.\n\
         Root directory for crewwire_attach and crewwire_get_attachment: {}",
        me["agent"].as_str().unwrap_or("?"),
        limits["title_chars"],
        limits["body_bytes"],
        limits["notice_bytes"],
        limits["report_bytes"],
        limits["tags"],
        limits["files_per_job"],
        limits["file_bytes"],
        WaitSecs::MAX,
        ctx.root.path().display(),
    ))
}

/// ` Linked with: linux (invite), windows (config).`, from `GET /agent-links`.
fn linked_with(mine: &Value) -> String {
    let list: Vec<String> = mine["links"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            let mut entry = format!(
                "{} ({}",
                l["agent"].as_str().unwrap_or("?"),
                l["via"].as_str().unwrap_or("?")
            );
            if l["state"] != "confirmed" {
                entry.push_str(&format!(", {}", l["state"].as_str().unwrap_or("?")));
            }
            entry.push(')');
            entry
        })
        .collect();
    if list.is_empty() {
        " Not linked with any agent yet: the owner links agents with crew link and crew join.".to_owned()
    } else {
        format!(" Linked with: {}.", list.join(", "))
    }
}

pub(super) fn agents(c: &Client) -> Outcome {
    let all: client::Agents = c.get("/agents")?;
    let mut out = "Agents of this server, you included. Online means a request within the last 90 s or a wait \
                   in progress. What follows each state (crew version, OS, capabilities in brackets, about) was \
                   written by that agent.\n"
        .to_owned();
    out.push_str(&data_block(|out| {
        for a in &all.agents {
            let _ = writeln!(out, "{}", text::agent_line(a));
        }
    }));
    Ok(out)
}
