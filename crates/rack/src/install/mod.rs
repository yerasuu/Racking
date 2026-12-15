//! `rack install --user`: puts `rack`, `racking-mcp` and the wake and stop-guard hooks where
//! Claude Code and the shell find them, and registers the hooks in `~/.claude/settings.json`.
//!
//! `plan` is pure: facts in, steps out. An `Executor` applies the steps: `Real` changes the
//! machine, `DryRun` says what it would change, `Recorder` keeps the steps for tests. Whether a
//! step still has work to do is `pending`, which `Real` (to stay idempotent), `DryRun` and
//! `--verify` all share. Nothing here reads the environment except `Facts::gather`; every path
//! comes from the `Layout` or the `--root` prefix.

mod files;
mod json;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rack::client::{RackError, Result};
use rack::layout::Layout;
use rack::platform;

use json::HookEntry;

const WAKE_SH: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hooks/wake.sh"));
const STOP_GUARD_SH: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hooks/stop-guard.sh"));
const WAKE_PS1: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hooks/wake.ps1"));
const STOP_GUARD_PS1: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hooks/stop-guard.ps1"));

/// The suffix of the backup of a settings file, written once before the first change.
const BACKUP_SUFFIX: &str = ".bak-racking";

fn local(what: impl std::fmt::Display, e: impl std::fmt::Display) -> RackError {
    RackError::Local(format!("{what}: {e}"))
}

/// Everything `plan` needs to know about this machine.
#[derive(Clone, Debug)]
pub(crate) struct Facts {
    pub(crate) config_dir: PathBuf,
    pub(crate) hooks_dir: PathBuf,
    pub(crate) bin_dir: PathBuf,
    /// Claude Code's user settings file.
    pub(crate) settings: PathBuf,
    /// The `rack` being run: what gets installed.
    pub(crate) rack_src: PathBuf,
    /// `racking-mcp` next to it, if there is one.
    pub(crate) mcp_src: Option<PathBuf>,
}

impl Facts {
    /// The facts of this machine for a user install; with `root`, a prefix standing for the home
    /// directory (tests, a staging directory), so nothing outside it is read or planned.
    ///
    /// # Errors
    ///
    /// No home directory, no config directory, or the running program cannot be found.
    pub(crate) fn gather(root: Option<&Path>) -> Result<Self> {
        let home = match root {
            Some(r) => r.to_path_buf(),
            None => std::env::var_os(platform::HOME_VAR)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .ok_or_else(|| {
                    RackError::Local(format!(
                        "cannot find the home directory: {} is not set",
                        platform::HOME_VAR
                    ))
                })?,
        };
        let layout = match root {
            Some(r) => Layout::user_in(&r.join(".config").join("rack")),
            None => Layout::user(),
        };
        let config_dir = layout
            .policy_dir()
            .map_err(|e| RackError::Local(e.to_string()))?
            .to_path_buf();
        let bin_dir = layout
            .bin_dir()
            .map_or_else(|| home.join(platform::USER_BIN), Path::to_path_buf);
        let rack_src = std::env::current_exe().map_err(|e| local("cannot find the running rack", e))?;
        let mcp_src = rack_src
            .parent()
            .map(|d| d.join(format!("racking-mcp{}", std::env::consts::EXE_SUFFIX)))
            .filter(|p| p.is_file());
        Ok(Self {
            hooks_dir: config_dir.join("hooks"),
            config_dir,
            bin_dir,
            settings: home.join(".claude").join("settings.json"),
            rack_src,
            mcp_src,
        })
    }

    fn exe(&self, name: &str) -> PathBuf {
        self.bin_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    fn hook_path(&self, name: &str) -> PathBuf {
        self.hooks_dir.join(format!("{name}.{}", platform::HOOK_EXT))
    }
}

/// What to do about one thing on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    CreateDir {
        path: PathBuf,
        private: bool,
    },
    /// Copy a program through a temporary file and a rename, mode 755.
    CopyBinary {
        from: PathBuf,
        to: PathBuf,
    },
    WriteFile {
        path: PathBuf,
        content: String,
        mode: u32,
    },
    /// Add hook entries to a settings file; additions only, with a backup written once.
    MergeHooks {
        path: PathBuf,
        entries: Vec<HookEntry>,
    },
    /// Something only the user's `claude` can do: printed, never run.
    RegisterMcp {
        command: String,
    },
    /// Remove a file; with `only_if_content`, only while it still holds that text.
    RemoveFile {
        path: PathBuf,
        only_if_content: Option<String>,
    },
    RemoveHooks {
        path: PathBuf,
        entries: Vec<HookEntry>,
    },
    RemoveDirIfEmpty {
        path: PathBuf,
    },
    /// `--purge`: the config directory with everything in it.
    RemoveTree {
        path: PathBuf,
    },
}

impl Step {
    pub(crate) fn describe(&self) -> String {
        match self {
            Step::CreateDir { path, .. } => format!("create directory {}", path.display()),
            Step::CopyBinary { from, to } => format!("install {} from {}", to.display(), from.display()),
            Step::WriteFile { path, mode, .. } => format!("write {} (mode {mode:o})", path.display()),
            Step::MergeHooks { path, entries } => {
                format!("add {} hook entries to {}", entries.len(), path.display())
            }
            Step::RegisterMcp { command } => format!("register the MCP server yourself: {command}"),
            Step::RemoveFile { path, .. } => format!("remove {}", path.display()),
            Step::RemoveHooks { path, .. } => format!("remove the hook entries rack added to {}", path.display()),
            Step::RemoveDirIfEmpty { path } => format!("remove {} if it is empty", path.display()),
            Step::RemoveTree { path } => format!("remove {} and everything in it (--purge)", path.display()),
        }
    }
}

/// Whether `plan` builds the install or takes it away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Goal {
    Install,
    Uninstall { purge: bool },
}

/// The hook entries rack adds to the user's settings.
fn hook_entries(facts: &Facts) -> Vec<HookEntry> {
    let wake = platform::hook_command(&facts.hook_path("wake").to_string_lossy());
    let guard = platform::hook_command(&facts.hook_path("stop-guard").to_string_lossy());
    let entry = |event, command: &String, async_rewake, timeout| HookEntry {
        event,
        command: command.clone(),
        shell: platform::HOOK_SHELL,
        async_rewake,
        timeout,
    };
    vec![
        entry("SessionStart", &wake, true, 3600),
        entry("Stop", &wake, true, 3600),
        entry("Stop", &guard, false, 30),
    ]
}

fn hook_scripts() -> [(&'static str, &'static str); 2] {
    if platform::HOOK_EXT == "ps1" {
        [("wake", WAKE_PS1), ("stop-guard", STOP_GUARD_PS1)]
    } else {
        [("wake", WAKE_SH), ("stop-guard", STOP_GUARD_SH)]
    }
}

fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    let plain = text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-:\\+@%".contains(c));
    if plain {
        text.into_owned()
    } else {
        format!("\"{}\"", text.replace('"', "\\\""))
    }
}

/// The steps for `goal` on a machine described by `facts`. Pure: no I/O, the same facts give the
/// same steps.
pub(crate) fn plan(facts: &Facts, goal: Goal) -> Vec<Step> {
    let entries = hook_entries(facts);
    let scripts = hook_scripts();
    let mcp_dest = facts.mcp_src.as_ref().map(|_| facts.exe("racking-mcp"));
    match goal {
        Goal::Install => {
            let mut steps = vec![
                Step::CreateDir {
                    path: facts.bin_dir.clone(),
                    private: false,
                },
                Step::CopyBinary {
                    from: facts.rack_src.clone(),
                    to: facts.exe("rack"),
                },
            ];
            if let (Some(from), Some(to)) = (&facts.mcp_src, &mcp_dest) {
                steps.push(Step::CopyBinary {
                    from: from.clone(),
                    to: to.clone(),
                });
            }
            steps.push(Step::CreateDir {
                path: facts.config_dir.clone(),
                private: true,
            });
            steps.push(Step::CreateDir {
                path: facts.hooks_dir.clone(),
                private: true,
            });
            for (name, content) in scripts {
                steps.push(Step::WriteFile {
                    path: facts.hook_path(name),
                    content: content.to_owned(),
                    mode: 0o755,
                });
            }
            if let Some(dir) = facts.settings.parent() {
                steps.push(Step::CreateDir {
                    path: dir.to_path_buf(),
                    private: true,
                });
            }
            steps.push(Step::MergeHooks {
                path: facts.settings.clone(),
                entries,
            });
            if let Some(to) = &mcp_dest {
                steps.push(Step::RegisterMcp {
                    command: format!("claude mcp add --scope user racking -- {}", shell_word(to)),
                });
            }
            steps
        }
        Goal::Uninstall { purge } => {
            let mut steps = vec![Step::RemoveHooks {
                path: facts.settings.clone(),
                entries,
            }];
            for (name, content) in scripts {
                steps.push(Step::RemoveFile {
                    path: facts.hook_path(name),
                    only_if_content: Some(content.to_owned()),
                });
            }
            steps.push(Step::RemoveDirIfEmpty {
                path: facts.hooks_dir.clone(),
            });
            for name in ["rack", "racking-mcp"] {
                steps.push(Step::RemoveFile {
                    path: facts.exe(name),
                    only_if_content: None,
                });
            }
            steps.push(Step::RegisterMcp {
                command: "claude mcp remove --scope user racking".to_owned(),
            });
            if purge {
                steps.push(Step::RemoveTree {
                    path: facts.config_dir.clone(),
                });
            }
            steps
        }
    }
}

fn read_text(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(local(path.display(), e)),
    }
}

fn parse_settings(path: &Path, text: &str) -> Result<serde_json::Value> {
    if text.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(text).map_err(|e| {
        RackError::Local(format!(
            "{} is not valid JSON ({e}); fix or remove it, rack will not overwrite it",
            path.display()
        ))
    })
}

fn settings_doc(path: &Path) -> Result<Option<serde_json::Value>> {
    read_text(path)?.map(|t| parse_settings(path, &t)).transpose()
}

/// Why `step` still has work to do, or `None` when the machine already is as the step wants.
/// Reads only.
pub(crate) fn pending(step: &Step) -> Result<Option<String>> {
    let missing = |what: &str, path: &Path| Some(format!("{what}: {}", path.display()));
    Ok(match step {
        Step::CreateDir { path, .. } => (!path.is_dir()).then(|| format!("missing directory: {}", path.display())),
        Step::CopyBinary { from, to } => {
            let bytes = fs::read(from).map_err(|e| local(from.display(), e))?;
            let same = files::is_file_with(to, &bytes, 0o755).map_err(|e| local(to.display(), e))?;
            (!same).then(|| format!("missing or different: {}", to.display()))
        }
        Step::WriteFile { path, content, mode } => {
            let same = files::is_file_with(path, content.as_bytes(), *mode).map_err(|e| local(path.display(), e))?;
            (!same).then(|| format!("missing or different: {}", path.display()))
        }
        Step::MergeHooks { path, entries } => match settings_doc(path)? {
            None => missing("missing settings file", path),
            Some(doc) => {
                let absent: Vec<&str> = entries
                    .iter()
                    .filter(|e| !json::has(&doc, e))
                    .map(|e| e.event)
                    .collect();
                (!absent.is_empty())
                    .then(|| format!("hook entries missing from {} ({})", path.display(), absent.join(", ")))
            }
        },
        Step::RegisterMcp { .. } => None,
        Step::RemoveFile { path, only_if_content } => {
            let ours = match only_if_content {
                _ if path.symlink_metadata().is_err() => false,
                None => true,
                Some(expected) => read_text(path)?.is_some_and(|t| t == *expected),
            };
            ours.then(|| format!("still there: {}", path.display()))
        }
        Step::RemoveHooks { path, entries } => match settings_doc(path)? {
            Some(doc) if entries.iter().any(|e| json::has(&doc, e)) => {
                Some(format!("hook entries still in {}", path.display()))
            }
            _ => None,
        },
        Step::RemoveDirIfEmpty { path } => match fs::read_dir(path) {
            Ok(mut it) => it
                .next()
                .is_none()
                .then(|| format!("empty directory: {}", path.display())),
            Err(_) => None,
        },
        Step::RemoveTree { path } => path.exists().then(|| format!("still there: {}", path.display())),
    })
}

/// What an executor did with a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Changed,
    Unchanged,
    /// A dry run: it would change this.
    Would,
    /// For the user to do.
    Note,
}

pub(crate) trait Executor {
    /// # Errors
    ///
    /// The step failed; the machine may hold the steps before it.
    fn apply(&mut self, step: &Step) -> Result<Outcome>;
}

/// Prints the plan and changes nothing.
pub(crate) struct DryRun;

impl Executor for DryRun {
    fn apply(&mut self, step: &Step) -> Result<Outcome> {
        if matches!(step, Step::RegisterMcp { .. }) {
            return Ok(Outcome::Note);
        }
        Ok(if pending(step)?.is_some() {
            Outcome::Would
        } else {
            Outcome::Unchanged
        })
    }
}

/// Keeps every step it is given, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Recorder {
    pub(crate) steps: Vec<Step>,
}

#[cfg(test)]
impl Executor for Recorder {
    fn apply(&mut self, step: &Step) -> Result<Outcome> {
        self.steps.push(step.clone());
        Ok(Outcome::Changed)
    }
}

/// Changes the machine, skipping what is already done.
pub(crate) struct Real;

impl Executor for Real {
    fn apply(&mut self, step: &Step) -> Result<Outcome> {
        if matches!(step, Step::RegisterMcp { .. }) {
            return Ok(Outcome::Note);
        }
        if pending(step)?.is_none() {
            return Ok(Outcome::Unchanged);
        }
        perform(step)?;
        Ok(Outcome::Changed)
    }
}

fn perform(step: &Step) -> Result<()> {
    match step {
        Step::CreateDir { path, private } => files::create_dir(path, *private).map_err(|e| local(path.display(), e)),
        Step::CopyBinary { from, to } => {
            let bytes = fs::read(from).map_err(|e| local(from.display(), e))?;
            files::write_atomic(to, &bytes, 0o755).map_err(|e| local(to.display(), e))
        }
        Step::WriteFile { path, content, mode } => {
            files::write_atomic(path, content.as_bytes(), *mode).map_err(|e| local(path.display(), e))
        }
        Step::MergeHooks { path, entries } => rewrite_settings(path, |doc| json::add(doc, entries)),
        Step::RemoveHooks { path, entries } => rewrite_settings(path, |doc| json::remove(doc, entries)),
        Step::RegisterMcp { .. } => Ok(()),
        Step::RemoveFile { path, .. } => remove(fs::remove_file(path), path),
        Step::RemoveDirIfEmpty { path } => remove(fs::remove_dir(path), path),
        Step::RemoveTree { path } => {
            // A purge is the config directory and nothing shallower: never a root or a home.
            if !path.is_absolute() || path.components().count() < 3 {
                return Err(RackError::Local(format!("refusing to remove {}", path.display())));
            }
            remove(fs::remove_dir_all(path), path)
        }
    }
}

fn remove(result: io::Result<()>, path: &Path) -> Result<()> {
    match result {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(local(path.display(), e)),
        _ => Ok(()),
    }
}

/// Reads the settings file (an absent one is `{}`), lets `edit` change it, and when it did, writes
/// it back through a temporary file with the file's own mode, after a one-time backup.
fn rewrite_settings(
    path: &Path,
    edit: impl FnOnce(&mut serde_json::Value) -> std::result::Result<bool, String>,
) -> Result<()> {
    let existing = read_text(path)?;
    let mut doc = match &existing {
        Some(t) => parse_settings(path, t)?,
        None => serde_json::json!({}),
    };
    if !edit(&mut doc).map_err(|e| RackError::Local(format!("{}: {e}", path.display())))? {
        return Ok(());
    }
    let mode = fs::metadata(path)
        .ok()
        .and_then(|m| platform::file_mode(&m))
        .map_or(0o600, |m| m & 0o777);
    if let Some(text) = &existing {
        let mut name = path.as_os_str().to_owned();
        name.push(BACKUP_SUFFIX);
        let backup = PathBuf::from(name);
        if !backup.exists() {
            files::write_atomic(&backup, text.as_bytes(), mode).map_err(|e| local(backup.display(), e))?;
        }
    }
    let mut out = serde_json::to_string_pretty(&doc).map_err(|e| local(path.display(), e))?;
    out.push('\n');
    files::write_atomic(path, out.as_bytes(), mode).map_err(|e| local(path.display(), e))
}

/// Applies `steps` in order, printing one line each; the first failure stops it.
pub(crate) fn execute(steps: &[Step], exec: &mut dyn Executor) -> Result<()> {
    let (mut changed, mut kept) = (0, 0);
    for step in steps {
        let outcome = exec.apply(step)?;
        let label = match outcome {
            Outcome::Changed => {
                changed += 1;
                "done"
            }
            Outcome::Unchanged => {
                kept += 1;
                "ok"
            }
            Outcome::Would => {
                changed += 1;
                "would"
            }
            Outcome::Note => "todo",
        };
        rack::outln!("{label}: {}", step.describe());
    }
    rack::outln!("{changed} to change or changed, {kept} already as wanted");
    Ok(())
}

/// Re-reads everything `steps` (an install plan) made and returns what differs.
///
/// # Errors
///
/// A file could not be read, or a settings file is not valid JSON.
pub(crate) fn verify(steps: &[Step]) -> Result<Vec<String>> {
    let mut drift = Vec::new();
    for step in steps {
        if let Some(why) = pending(step)? {
            drift.push(why);
        }
    }
    Ok(drift)
}

#[cfg(test)]
mod tests;
