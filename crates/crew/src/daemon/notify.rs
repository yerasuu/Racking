//! `crew daemon --notify`: a desktop notification when a job this agent sent goes overdue, the
//! owner's chosen last escalation to a person (with `crew overdue` in main). It polls
//! `GET /overdue` slowly and shows each job and stage at most once, remembered in
//! `<config dir>/daemon-notified.json` (mode 600) so a restart does not repeat them.
//!
//! The notifier runs with argv only, no shell: `notify-send` (Linux), `osascript` (macOS,
//! untested), PowerShell (Windows, untested, the text passed through the environment so it is
//! never part of the script). The text holds job ids, stages and agent names only, never a title
//! or a body.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crew::client::{Client, job_id};
use crew::platform;
use crew::policy::journal;
use crew::receipts::{self, Overdue};

use super::handoff::agent_name;

/// Seconds between two looks at `GET /overdue`.
pub const POLL_SECS: u64 = 60;
/// More new overdue jobs than this in one look become one notification.
const COLLAPSE_ABOVE: usize = 5;
/// The notifier gets this long, then is killed, so a hung one cannot stall the daemon.
const NOTIFIER_WAIT: Duration = Duration::from_secs(10);
const TITLE: &str = "Crewwire";

/// The ids and stages already shown, as `j7 read`.
#[derive(Serialize, Deserialize, Default)]
struct Shown {
    shown: BTreeSet<String>,
}

/// One overdue job, reduced to what a notification may say.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Late {
    pub id: String,
    pub stage: String,
    pub from: String,
    pub to: String,
}

impl Late {
    fn key(&self) -> String {
        format!("{} {}", self.id, self.stage)
    }
}

pub struct Notify {
    state: PathBuf,
    /// `all=1`: the agent is main or admin, so every agent's overdue jobs are its owner's concern.
    all: bool,
    next_at: u64,
    warned: bool,
}

impl Notify {
    /// `state` is `Layout::notified_file`.
    pub fn new(state: PathBuf, all: bool) -> Self {
        Self {
            state,
            all,
            next_at: 0,
            warned: false,
        }
    }

    /// Looks at the overdue jobs when the poll is due; returns when the next look is.
    pub fn maybe_poll(&mut self, client: &Client, now: u64) -> u64 {
        if now >= self.next_at {
            self.next_at = now + POLL_SECS;
            match client.get::<Overdue>(receipts::overdue_path(self.all)) {
                Ok(list) => self.show(&list, find_notifier().as_ref()),
                Err(e) => eprintln!("crew: daemon: reading the overdue jobs: {e}; trying again later"),
            }
        }
        self.next_at
    }

    fn show(&mut self, list: &Overdue, notifier: Option<&Notifier>) {
        let late: Vec<Late> = list.jobs.iter().filter_map(late).collect();
        let mut seen = load(&self.state);
        let current: BTreeSet<String> = late.iter().map(Late::key).collect();
        let before = seen.shown.len();
        // Forget what is no longer overdue, so the file stays as small as the list.
        seen.shown.retain(|k| current.contains(k));
        let new: Vec<Late> = late.into_iter().filter(|l| !seen.shown.contains(&l.key())).collect();
        if new.is_empty() {
            if seen.shown.len() != before {
                save(&self.state, &seen);
            }
            return;
        }
        let Some(notifier) = notifier else {
            if !self.warned {
                self.warned = true;
                eprintln!(
                    "crew: daemon: --notify found no desktop notifier ({}); overdue jobs show in crew \
                     overdue only",
                    platform::NOTIFIER_NAME
                );
            }
            return;
        };
        for text in texts(&new) {
            if let Err(e) = notifier.run(&text) {
                eprintln!("crew: daemon: the desktop notifier failed: {e}");
            }
        }
        // Recorded even when the notifier failed: once per job and stage, never a loop.
        seen.shown.extend(new.iter().map(Late::key));
        save(&self.state, &seen);
        eprintln!("crew: daemon: notified {} overdue job(s)", new.len());
    }
}

/// An entry of `GET /overdue` with every field checked against its known shape; one that does
/// not fit is left out rather than shown.
fn late(j: &receipts::OverdueJob) -> Option<Late> {
    let stage = j.stage.as_deref()?;
    let stage_ok = (1..=16).contains(&stage.len()) && stage.bytes().all(|b| b.is_ascii_lowercase());
    (job_id(&j.id).is_ok() && stage_ok && agent_name(&j.from) && agent_name(&j.to)).then(|| Late {
        id: j.id.clone(),
        stage: stage.to_owned(),
        from: j.from.clone(),
        to: j.to.clone(),
    })
}

/// One text per job, or one for all of them above `COLLAPSE_ABOVE`.
pub fn texts(new: &[Late]) -> Vec<String> {
    if new.len() > COLLAPSE_ABOVE {
        return vec![format!("{} jobs overdue (crew overdue)", new.len())];
    }
    new.iter()
        .map(|l| format!("{} overdue at {}: {} -> {}", l.id, l.stage, l.from, l.to))
        .collect()
}

fn load(path: &Path) -> Shown {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(path: &Path, shown: &Shown) {
    let written = serde_json::to_string(shown)
        .map_err(|e| e.to_string())
        .and_then(|text| journal::write_private(path, &text));
    if let Err(e) = written {
        eprintln!("crew: daemon: {e}");
    }
}

/// The platform's notifier, found on PATH.
pub struct Notifier(PathBuf);

fn find_notifier() -> Option<Notifier> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(platform::NOTIFIER))
        .find(|p| p.is_file())
        .map(Notifier)
}

impl Notifier {
    fn command(&self, text: &str) -> Command {
        platform::notifier_command(&self.0, TITLE, text)
    }

    fn run(&self, text: &str) -> std::io::Result<()> {
        let mut child = self
            .command(text)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let start = Instant::now();
        loop {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            if start.elapsed() > NOTIFIER_WAIT {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no answer in 10 s; killed",
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(n: u32) -> Late {
        Late {
            id: format!("j{n}"),
            stage: "read".to_owned(),
            from: "linux".to_owned(),
            to: "windows".to_owned(),
        }
    }

    #[test]
    fn up_to_five_one_each_above_one_for_all() {
        let five: Vec<Late> = (1..=5).map(l).collect();
        let t = texts(&five);
        assert_eq!(t.len(), 5);
        assert_eq!(t[0], "j1 overdue at read: linux -> windows");
        let six: Vec<Late> = (1..=6).map(l).collect();
        assert_eq!(texts(&six), ["6 jobs overdue (crew overdue)"]);
    }

    #[test]
    fn entries_of_odd_shape_are_left_out() {
        let entry = |id: &str, stage: Option<&str>, from: &str| receipts::OverdueJob {
            id: id.to_owned(),
            kind: "task".to_owned(),
            from: from.to_owned(),
            to: "windows".to_owned(),
            title: "Secret title".to_owned(),
            state: "sent".to_owned(),
            stage: stage.map(str::to_owned),
            age_secs: 0,
        };
        assert_eq!(late(&entry("j1", Some("read"), "linux")), Some(l(1)));
        assert!(late(&entry("j1", None, "linux")).is_none());
        assert!(late(&entry("x1", Some("read"), "linux")).is_none());
        assert!(late(&entry("j1", Some("READ\n"), "linux")).is_none());
        assert!(late(&entry("j1", Some("read"), "Linux; rm")).is_none());
    }
}
