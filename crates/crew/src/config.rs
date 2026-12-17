//! Where `crew` and `crewwire-mcp` find the server URL and token, and the `crew daemon` switches.
//! One implementation, so the two binaries cannot disagree on precedence; the files come from
//! the `Layout` they resolved at start.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::client::{CrewError, Result, local};
use crate::layout::{Install, Layout};

/// Server URL and token. Per key, the environment wins over the file in
/// `CREW_CONFIG`, which wins over the default `crew.conf`; a layout without environment overrides
/// (a system install) reads the default `crew.conf` only.
///
/// # Errors
///
/// A file that cannot be read, or no URL or no token anywhere.
pub fn credentials(layout: &Layout) -> Result<(String, String)> {
    credentials_from(layout).map(|(url, token, _)| (url, token))
}

/// `credentials`, plus the default `crew.conf` when it supplied the URL or the token: the file a
/// uid beside a system install must be told is not the worker's (`Layout::system_elsewhere`).
///
/// # Errors
///
/// As `credentials`.
pub fn credentials_from(layout: &Layout) -> Result<(String, String, Option<PathBuf>)> {
    credentials_in(layout, &|name| crate::legacy::var_os(name))
}

#[cfg(test)]
fn credentials_with(env: &dyn Fn(&str) -> Option<OsString>) -> Result<(String, String)> {
    credentials_in(&Layout::user_with(env), env).map(|(url, token, _)| (url, token))
}

fn credentials_in(
    layout: &Layout,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Result<(String, String, Option<PathBuf>)> {
    // A system install's worker gets its server and token from root's crew.conf only: from its
    // own environment it could point itself at a server it chose.
    let var = |name: &str| env(name).filter(|v| !v.is_empty() && layout.env_overrides());
    let mut url = var("CREW_URL").map(|v| v.to_string_lossy().into_owned());
    let mut token = var("CREW_TOKEN").map(|v| v.to_string_lossy().into_owned());
    let default_file = match layout.crew_conf() {
        Ok(path) => Some(path),
        // A broken system install says so, rather than asking for variables it would ignore.
        Err(e) if layout.install() == Install::Broken => return Err(e),
        Err(_) => None,
    };
    if let Some(path) = layout.crew_config() {
        let text = std::fs::read_to_string(path).map_err(|e| local(&format!("read {}", path.display()), e))?;
        fill(&text, &mut url, &mut token);
    }
    // Skipped once both keys are set, so an unreadable default file cannot break an explicit setup.
    let mut used = None;
    if let (Some(path), true) = (&default_file, url.is_none() || token.is_none()) {
        let before = (url.is_some(), token.is_some());
        read_default(path, &mut url, &mut token)?;
        if before != (url.is_some(), token.is_some()) {
            used = Some(path.clone());
        }
    }
    let at = default_file.map_or_else(String::new, |p| format!(", or put it in {}", p.display()));
    let url = url.ok_or_else(|| {
        CrewError::Usage(format!(
            "set CREW_URL (e.g. http://127.0.0.1:7878) or `url = \"...\"` in CREW_CONFIG{at}"
        ))
    })?;
    let token = token.ok_or_else(|| {
        CrewError::Usage(format!(
            "set CREW_TOKEN (ask the server owner) or `token = \"...\"` in CREW_CONFIG{at}"
        ))
    })?;
    Ok((url, token, used))
}

/// The `crew daemon` switches of `crew.conf`: `daemon_inject_main`, `daemon_notify` and
/// `daemon_child`, or `inject_main`, `notify` and `child` under a `[daemon]` header, and the
/// child's caps under `[daemon.child]`. The switches default to false.
#[derive(Default, Debug, PartialEq)]
pub struct DaemonSettings {
    /// Whether a daemon whose agent is `main` writes hand-offs into its session; the owner's
    /// call (an open question of decision #92), so off unless the owner sets it.
    pub inject_main: bool,
    pub notify: bool,
    /// When the daemon hands jobs to a `claude` child of its own (decision #92, phase 3).
    pub child: ChildUse,
    pub child_caps: ChildCaps,
}

/// `daemon_child`: `false` (the default: never), `fallback` (only when no live session of the
/// registry can take the job) or `true` (always, never a session; also `crew daemon --child`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum ChildUse {
    #[default]
    Never,
    Fallback,
    Always,
}

/// The caps of the daemon's `claude` child, `[daemon.child]` of crew.conf. Conservative by
/// default, since the child spends the owner's subscription with nobody watching.
#[derive(Clone, Debug, PartialEq)]
pub struct ChildCaps {
    /// `--model`; `haiku` by default.
    pub model: String,
    /// `--tools`, a comma-separated list of tool names.
    pub tools: String,
    /// Launches of a child in any 60 minutes.
    pub launches_per_hour: u32,
    /// Turns written to one child before it is replaced by a fresh one.
    pub turns_per_child: u32,
    /// USD one turn may cost (from `total_cost_usd`, when the stream reports it).
    pub max_turn_usd: f64,
    /// USD all turns of one UTC day may cost.
    pub max_day_usd: f64,
    /// Seconds after a turn before a job the agent has not read is delivered again.
    pub ack_secs: u64,
    /// Child launches in a row that end with no `result` before launches pause for an hour.
    pub failing_launches: u32,
    /// `unlimited = true`: no USD caps (nor `--max-budget-usd`) and no turns per child; launches
    /// per hour become `LAUNCHES_MAX`. What stays: the rate-limit pause, one child, the turn cut,
    /// the failing-launch pause, `--max-turns` and the one retry per job.
    pub unlimited: bool,
    /// `--max-turns` of a child that works on a task.
    pub max_turns_task: u32,
    /// `--max-turns` of a child that answers a message or report expecting a reply (or reads a
    /// comment or result).
    pub max_turns_reply: u32,
    /// Whether main's suggested model (`model` of a job, among `ESCALATION_MODELS`) may replace
    /// `model` for that job (level 2 of decision #124). Off by default: the sender's hint alone
    /// never spends more.
    pub allow_escalation: bool,
    /// `turns.jsonl`, the record of the child's turns, is rotated at this size (task #126).
    pub log_max_bytes: u64,
    /// Rotated copies of `turns.jsonl` kept, 1 to `layout::TURNS_LOG_KEEP_MAX`.
    pub log_keep: u32,
    /// A turn's raw stream file stops growing at this size, with one `truncated` marker.
    pub turn_stream_max_bytes: u64,
    /// The stream files of this many latest turns are kept; older ones are deleted.
    pub turn_streams_keep: u32,
}

/// The most launches per hour `launches_per_hour` allows, and what `unlimited` uses.
pub const LAUNCHES_MAX: u32 = 60;
/// The most `max_turns_task` and `max_turns_reply` allow.
const MAX_TURNS_MAX: u64 = 200;
/// What `CLAUDE_CODE_MAX_OUTPUT_TOKENS` bounds each of the child's responses to (tool inputs
/// included, so a `Write` of about 30 KB still fits).
pub const CHILD_MAX_OUTPUT_TOKENS: &str = "8192";

impl ChildCaps {
    /// Launches allowed in any 60 minutes.
    #[must_use]
    pub fn launch_cap(&self) -> u32 {
        if self.unlimited {
            LAUNCHES_MAX
        } else {
            self.launches_per_hour
        }
    }
}

impl Default for ChildCaps {
    fn default() -> Self {
        Self {
            model: "haiku".to_owned(),
            tools: "Bash,Read,Grep,Glob,Edit,Write".to_owned(),
            launches_per_hour: 6,
            turns_per_child: 10,
            max_turn_usd: 0.10,
            max_day_usd: 2.00,
            ack_secs: 300,
            failing_launches: 3,
            unlimited: false,
            max_turns_task: 30,
            max_turns_reply: 8,
            allow_escalation: false,
            log_max_bytes: 1 << 20,
            log_keep: 4,
            turn_stream_max_bytes: 2 << 20,
            turn_streams_keep: 50,
        }
    }
}

/// The daemon switches, from the file in `CREW_CONFIG` if set, else the default `crew.conf`.
///
/// # Errors
///
/// The file exists but cannot be read, or a value is out of its range.
pub fn daemon_settings(layout: &Layout) -> Result<DaemonSettings> {
    let Some((path, text)) = conf_text(layout)? else {
        return Ok(DaemonSettings::default());
    };
    parse_daemon_settings(&text).map_err(|why| CrewError::Local(format!("{}: {why}", path.display())))
}

/// The file the switches are read from, `CREW_CONFIG` if set, else the default `crew.conf`, and its
/// text; `None` when there is no such file (or no config directory).
fn conf_text(layout: &Layout) -> Result<Option<(PathBuf, String)>> {
    let path: PathBuf = match layout.crew_config() {
        Some(p) => p.to_path_buf(),
        None => match layout.crew_conf() {
            Ok(path) => path,
            Err(_) => return Ok(None),
        },
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some((path, text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(local(&format!("read {}", path.display()), e)),
    }
}

/// `[update]` of crew.conf (decision #128): how updates are checked and whether the daemon applies
/// them. Read from the same file as the daemon switches.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct UpdateSettings {
    /// `auto`: the daemon of a user install applies a newer release the server announces, signed
    /// with the pinned key. Off unless the owner opts in.
    pub auto: bool,
    /// `pre`: the daemon's updates take test builds too (`crew update --pre` for the command).
    pub pre: bool,
    /// `require_signature`: unset, a signature is required exactly when a key is pinned.
    pub require_signature: Option<bool>,
}

/// # Errors
///
/// The file exists but cannot be read, or an `[update]` key is unknown or not `true`/`false`.
pub fn update_settings(layout: &Layout) -> Result<UpdateSettings> {
    let Some((path, text)) = conf_text(layout)? else {
        return Ok(UpdateSettings::default());
    };
    parse_update_settings(&text).map_err(|why| CrewError::Local(format!("{}: {why}", path.display())))
}

fn parse_update_settings(text: &str) -> std::result::Result<UpdateSettings, String> {
    let mut settings = UpdateSettings::default();
    let mut in_update = false;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_update = name.trim() == "update";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| in_update) else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim().trim_matches('"'));
        let switch = match value {
            "true" => true,
            "false" => false,
            other => return Err(format!("[update] {key} must be true or false, not `{other}`")),
        };
        match key {
            "auto" => settings.auto = switch,
            "pre" => settings.pre = switch,
            "require_signature" => settings.require_signature = Some(switch),
            other => return Err(format!("unknown key `{other}` in [update]")),
        }
    }
    Ok(settings)
}

#[cfg(test)]
fn daemon_settings_with(env: &dyn Fn(&str) -> Option<OsString>) -> Result<DaemonSettings> {
    daemon_settings(&Layout::user_with(env))
}

fn parse_daemon_settings(text: &str) -> std::result::Result<DaemonSettings, String> {
    let mut settings = DaemonSettings::default();
    let mut section = String::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            name.trim().clone_into(&mut section);
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = match (section.as_str(), key.trim()) {
            ("", k) => k.to_owned(),
            ("daemon", k) => format!("daemon_{k}"),
            ("daemon.child", k) => format!("daemon.child.{k}"),
            _ => continue,
        };
        let value = value.trim().trim_matches('"');
        let switch = |v: &str| match v {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(format!("{key} must be true or false, not `{other}`")),
        };
        let caps = &mut settings.child_caps;
        match key.as_str() {
            "daemon_inject_main" => settings.inject_main = switch(value)?,
            "daemon_notify" => settings.notify = switch(value)?,
            "daemon_child" => {
                settings.child = match value {
                    "true" => ChildUse::Always,
                    "fallback" => ChildUse::Fallback,
                    "false" => ChildUse::Never,
                    other => return Err(format!("{key} must be true, fallback or false, not `{other}`")),
                }
            }
            "daemon.child.model" => {
                caps.model = word(&key, value, 64, |c| c.is_ascii_alphanumeric() || ".-_".contains(c))?
            }
            "daemon.child.tools" => caps.tools = tools(&key, value)?,
            "daemon.child.launches_per_hour" => {
                caps.launches_per_hour = number(&key, value, 1, u64::from(LAUNCHES_MAX))?;
            }
            "daemon.child.failing_launches" => caps.failing_launches = number(&key, value, 1, 20)?,
            "daemon.child.unlimited" => caps.unlimited = switch(value)?,
            "daemon.child.turns_per_child" => caps.turns_per_child = number(&key, value, 1, 100)?,
            "daemon.child.ack_secs" => caps.ack_secs = number(&key, value, 30, 86_400)?,
            "daemon.child.max_turn_usd" => caps.max_turn_usd = usd(&key, value)?,
            "daemon.child.max_day_usd" => caps.max_day_usd = usd(&key, value)?,
            "daemon.child.max_turns_task" => caps.max_turns_task = number(&key, value, 1, MAX_TURNS_MAX)?,
            "daemon.child.max_turns_reply" => caps.max_turns_reply = number(&key, value, 1, MAX_TURNS_MAX)?,
            "daemon.child.allow_escalation" => caps.allow_escalation = switch(value)?,
            "daemon.child.log_max_bytes" => caps.log_max_bytes = number(&key, value, 64 * 1024, 64 << 20)?,
            "daemon.child.log_keep" => {
                caps.log_keep = number(&key, value, 1, u64::from(crate::layout::TURNS_LOG_KEEP_MAX))?;
            }
            "daemon.child.turn_stream_max_bytes" => {
                caps.turn_stream_max_bytes = number(&key, value, 4096, 64 << 20)?;
            }
            "daemon.child.turn_streams_keep" => caps.turn_streams_keep = number(&key, value, 1, 1000)?,
            k if k.starts_with("daemon.child.") => return Err(format!("unknown key `{}` in [daemon.child]", &k[13..])),
            _ => {}
        }
    }
    Ok(settings)
}

/// A value that goes into the child's argv as one argument: plain characters only, never a
/// leading `-` that `claude` would read as an option.
fn word(key: &str, value: &str, max: usize, ok: impl Fn(char) -> bool) -> std::result::Result<String, String> {
    let good = (1..=max).contains(&value.len()) && !value.starts_with('-') && value.chars().all(ok);
    if good {
        Ok(value.to_owned())
    } else {
        Err(format!(
            "{key} must be 1 to {max} letters, digits or `._-`, not `{value}`"
        ))
    }
}

fn tools(key: &str, value: &str) -> std::result::Result<String, String> {
    let names: Vec<&str> = value.split(',').map(str::trim).collect();
    let good = names.len() <= 32
        && names.iter().all(|n| {
            n.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && n.len() <= 64
                && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    if good {
        Ok(names.join(","))
    } else {
        Err(format!(
            "{key} must be tool names separated by commas (Bash,Read), not `{value}`"
        ))
    }
}

fn number<T: TryFrom<u64>>(key: &str, value: &str, min: u64, max: u64) -> std::result::Result<T, String> {
    value
        .parse::<u64>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .and_then(|n| T::try_from(n).ok())
        .ok_or_else(|| format!("{key} must be a whole number from {min} to {max}, not `{value}`"))
}

fn usd(key: &str, value: &str) -> std::result::Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n > 0.0 && *n <= 100.0)
        .ok_or_else(|| format!("{key} must be a number of USD above 0 and at most 100, not `{value}`"))
}

/// The only variables the daemon's `claude` child gets: the environment is cleared (as `env -i`)
/// and these are copied from the daemon's own, when set. No API key ever reaches it, so the child
/// runs on the owner's subscription login (in `CLAUDE_CONFIG_DIR`, or `~/.claude`), and no
/// `CREW_*` variable either: the child's `crew` finds the same `crew.conf` the daemon did. Three
/// are set here, never copied: `CREW_UNATTENDED=1` (`hook::UNATTENDED_VAR`), which reaches the hook
/// through `claude` and only adds denies (background forms, unasked messages), so a process that
/// sets it can tighten its own hook, never loosen it; `CLAUDE_CODE_MAX_OUTPUT_TOKENS`
/// (`CHILD_MAX_OUTPUT_TOKENS`), which bounds each response; and
/// `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, which keeps `claude` from calls a job does not
/// need (telemetry, error reports, update checks) (decision #124). Two more name the turn the child
/// is started for, `CREW_TURN` (`turn`, `t<N>`) and `CREW_JOBS` (`jobs`, its job ids joined by
/// commas), so the hook's audit lines say which turn a call belongs to (task #126); they attribute
/// only, and allow nothing.
#[must_use]
pub fn child_env(turn: &str, jobs: &str) -> Vec<(&'static str, OsString)> {
    [crate::platform::HOME_VAR, "PATH", "USER", "LANG", "CLAUDE_CONFIG_DIR"]
        .into_iter()
        .chain(crate::platform::CHILD_ENV_EXTRA.iter().copied())
        .filter_map(|name| std::env::var_os(name).map(|v| (name, v)))
        .chain([
            (crate::policy::hook::UNATTENDED_VAR, OsString::from("1")),
            ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", OsString::from(CHILD_MAX_OUTPUT_TOKENS)),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", OsString::from("1")),
            (crate::policy::hook::attribution::TURN_VAR, OsString::from(turn)),
            (crate::policy::hook::attribution::JOBS_VAR, OsString::from(jobs)),
        ])
        .collect()
}

fn read_default(path: &Path, url: &mut Option<String>, token: &mut Option<String>) -> Result<()> {
    match std::fs::read_to_string(path) {
        Ok(text) => fill(&text, url, token),
        // Absent is the normal case for anyone configuring through the environment.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(local(&format!("read {}", path.display()), e)),
    }
    Ok(())
}

/// The server and token one config file names, read as `credentials` reads it; `None` when it
/// cannot be read or lacks either. For a file outside any layout (the installer compares two).
#[must_use]
pub fn file_credentials(path: &Path) -> Option<(String, String)> {
    let (mut url, mut token) = (None, None);
    fill(&std::fs::read_to_string(path).ok()?, &mut url, &mut token);
    Some((url?, token?))
}

/// Sets only the keys still empty, so earlier sources keep priority.
fn fill(text: &str, url: &mut Option<String>, token: &mut Option<String>) {
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "url" if url.is_none() => *url = Some(value.to_owned()),
            "token" if token.is_none() => *token = Some(value.to_owned()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;

    use super::*;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("crew-config-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("crew")).expect("create");
            Self(dir)
        }

        fn write_default(&self, text: &str) {
            fs::write(self.0.join("crew/crew.conf"), text).expect("write");
        }

        fn resolve(&self, vars: &[(&str, &str)]) -> Result<(String, String)> {
            let mut map: HashMap<String, OsString> = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).into())).collect();
            // Both keys, so the test follows whichever one the platform reads.
            map.insert("APPDATA".to_owned(), self.0.clone().into());
            map.insert("XDG_CONFIG_HOME".to_owned(), self.0.clone().into());
            credentials_with(&|n| map.get(n).cloned())
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pair(url: &str, token: &str) -> (String, String) {
        (url.to_owned(), token.to_owned())
    }

    #[test]
    fn default_file_is_used_when_nothing_is_set() {
        let home = Home::new("default");
        home.write_default("url = \"http://h:1\"\ntoken = \"t0\"\n");
        assert_eq!(home.resolve(&[]).expect("resolve"), pair("http://h:1", "t0"));
    }

    #[test]
    fn env_beats_crew_config_beats_default_per_key() {
        let home = Home::new("order");
        home.write_default("url = \"http://default\"\ntoken = \"default\"\n");
        let custom = home.0.join("custom.conf");
        fs::write(&custom, "url = \"http://custom\"\ntoken = \"custom\"\n").expect("write");
        let custom = custom.to_str().expect("utf8");
        assert_eq!(
            home.resolve(&[("CREW_URL", "http://env"), ("CREW_CONFIG", custom)])
                .expect("resolve"),
            pair("http://env", "custom")
        );
        assert_eq!(
            home.resolve(&[("CREW_TOKEN", "env")]).expect("resolve"),
            pair("http://default", "env")
        );
    }

    #[test]
    fn missing_default_file_falls_through_to_the_usage_error() {
        let home = Home::new("missing");
        let err = home.resolve(&[]).expect_err("nothing configured").to_string();
        assert!(err.contains("CREW_URL") && err.contains("crew.conf"), "{err}");
        let err = home
            .resolve(&[("CREW_URL", "http://x")])
            .expect_err("no token")
            .to_string();
        assert!(err.contains("CREW_TOKEN"), "{err}");
    }

    #[test]
    fn unreadable_default_file_is_a_local_error() {
        let home = Home::new("unreadable");
        // A directory named crew.conf cannot be read as a file, on any platform.
        fs::create_dir(home.0.join("crew/crew.conf")).expect("mkdir");
        let err = home.resolve(&[]).expect_err("unreadable");
        assert!(matches!(err, CrewError::Local(_)), "{err}");
    }

    #[test]
    fn daemon_settings_read_flat_keys_and_a_daemon_section() {
        assert_eq!(parse_daemon_settings("url = \"x\"\n"), Ok(DaemonSettings::default()));
        let flat = parse_daemon_settings("daemon_notify = true\ndaemon_inject_main = \"false\"\n").expect("flat");
        assert_eq!(
            flat,
            DaemonSettings {
                inject_main: false,
                notify: true,
                ..DaemonSettings::default()
            }
        );
        let section = parse_daemon_settings("token = \"t\"\n[daemon]\ninject_main = true\n[other]\nnotify = true\n")
            .expect("section");
        assert_eq!(
            section,
            DaemonSettings {
                inject_main: true,
                notify: false,
                ..DaemonSettings::default()
            }
        );
        let err = parse_daemon_settings("daemon_notify = yes\n").expect_err("bad");
        assert!(err.contains("daemon_notify must be true or false"), "{err}");
        let home = Home::new("daemon-settings");
        home.write_default("daemon_notify = true\n");
        let map: HashMap<String, OsString> = [("XDG_CONFIG_HOME", home.0.clone()), ("APPDATA", home.0.clone())]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.into()))
            .collect();
        assert!(daemon_settings_with(&|n| map.get(n).cloned()).expect("read").notify);
    }

    #[test]
    fn the_child_switch_and_its_caps_are_read_and_checked() {
        let s = parse_daemon_settings("daemon_child = fallback\n").expect("flat");
        assert_eq!((s.child, s.child_caps), (ChildUse::Fallback, ChildCaps::default()));
        let s = parse_daemon_settings(
            "[daemon]\nchild = true\n[daemon.child]\nmodel = \"sonnet\"\ntools = \"Bash, Read\"\n\
             launches_per_hour = 2\nturns_per_child = 3\nmax_turn_usd = 0.05\nmax_day_usd = 1\nack_secs = 60\n\
             failing_launches = 5\nunlimited = true\nmax_turns_task = 12\nmax_turns_reply = 3\n\
             allow_escalation = true\nlog_max_bytes = 65536\nlog_keep = 20\nturn_stream_max_bytes = 4096\n\
             turn_streams_keep = 3\n",
        )
        .expect("section");
        assert_eq!(s.child, ChildUse::Always);
        assert_eq!(
            s.child_caps,
            ChildCaps {
                model: "sonnet".to_owned(),
                tools: "Bash,Read".to_owned(),
                launches_per_hour: 2,
                turns_per_child: 3,
                max_turn_usd: 0.05,
                max_day_usd: 1.0,
                ack_secs: 60,
                failing_launches: 5,
                unlimited: true,
                max_turns_task: 12,
                max_turns_reply: 3,
                allow_escalation: true,
                log_max_bytes: 65536,
                log_keep: 20,
                turn_stream_max_bytes: 4096,
                turn_streams_keep: 3,
            }
        );
        assert_eq!(
            s.child_caps.launch_cap(),
            LAUNCHES_MAX,
            "unlimited lifts launches to the floor of 60"
        );
        assert_eq!(ChildCaps::default().launch_cap(), 6);
        assert!(!ChildCaps::default().unlimited, "off by default");
        assert!(!ChildCaps::default().allow_escalation, "off by default");
        for (bad, says) in [
            ("daemon_child = maybe", "true, fallback or false"),
            (
                "[daemon.child]\nmodel = \"--dangerously-skip-permissions\"",
                "model must be",
            ),
            ("[daemon.child]\nmodel = \"a b\"", "model must be"),
            ("[daemon.child]\ntools = \"Bash,\"", "tools must be"),
            ("[daemon.child]\nlaunches_per_hour = 0", "from 1 to 60"),
            ("[daemon.child]\nturns_per_child = 101", "from 1 to 100"),
            ("[daemon.child]\nack_secs = 5", "from 30 to 86400"),
            ("[daemon.child]\nmax_day_usd = NaN", "USD above 0"),
            ("[daemon.child]\nmax_turn_usd = -1", "USD above 0"),
            ("[daemon.child]\nbudget = 3", "unknown key `budget`"),
            ("[daemon.child]\nunlimited = yes", "unlimited must be true or false"),
            ("[daemon.child]\nfailing_launches = 0", "from 1 to 20"),
            ("[daemon.child]\nmax_turns_task = 0", "from 1 to 200"),
            ("[daemon.child]\nmax_turns_reply = 201", "from 1 to 200"),
            ("[daemon.child]\nlog_keep = 0", "from 1 to 20"),
            ("[daemon.child]\nlog_keep = 21", "from 1 to 20"),
            ("[daemon.child]\nlog_max_bytes = 1", "from 65536 to 67108864"),
            ("[daemon.child]\nturn_stream_max_bytes = 100", "from 4096 to 67108864"),
            ("[daemon.child]\nturn_streams_keep = 0", "from 1 to 1000"),
            (
                "[daemon.child]\nallow_escalation = yes",
                "allow_escalation must be true or false",
            ),
        ] {
            let err = parse_daemon_settings(bad).expect_err(bad);
            assert!(err.contains(says), "{bad}: {err}");
        }
    }

    /// The worker of a system install reads root's `crew.conf` only: `CREW_URL`, `CREW_TOKEN` and
    /// `CREW_CONFIG` would let it pick its own server.
    #[cfg(unix)]
    #[test]
    fn update_settings_come_from_their_section_only() {
        assert_eq!(parse_update_settings("url = \"x\"\n"), Ok(UpdateSettings::default()));
        let s = parse_update_settings(
            "auto = true\n[daemon]\nauto = true\n[update]\nauto = true\npre = \"false\"\nrequire_signature = false\n",
        )
        .expect("read");
        assert_eq!(
            s,
            UpdateSettings {
                auto: true,
                pre: false,
                require_signature: Some(false)
            }
        );
        let off = parse_update_settings("[update]\npre = true\n[other]\nauto = maybe\n").expect("other section");
        assert!(off.pre && !off.auto && off.require_signature.is_none());
        let err = parse_update_settings("[update]\nauto = yes\n").expect_err("bad");
        assert!(err.contains("[update] auto must be true or false"), "{err}");
        let err = parse_update_settings("[update]\nkey = true\n").expect_err("unknown");
        assert!(err.contains("unknown key `key` in [update]"), "{err}");
    }

    #[test]
    fn a_system_install_ignores_the_environment() {
        use crate::layout::SystemRoot;
        use crate::layout::system::tests::{Fake, install_toml};
        let home = Home::new("system");
        let dir = home.0.join("crew");
        home.write_default("url = \"http://root\"\ntoken = \"root\"\n");
        let custom = home.0.join("custom.conf");
        fs::write(&custom, "url = \"http://custom\"\ntoken = \"custom\"\n").expect("write");
        let vars: HashMap<&str, OsString> = [
            ("CREW_URL", OsString::from("http://env")),
            ("CREW_TOKEN", "env".into()),
            ("CREW_CONFIG", custom.into()),
        ]
        .into_iter()
        .collect();
        let env = |n: &str| vars.get(n).cloned();
        let f = Fake::with_install(&install_toml(
            "actions",
            &format!("policy_dir = \"{}\"\n", dir.display()),
        ));
        let layout = Layout::resolve_with(&f, &SystemRoot::real(), &env);
        assert_eq!(layout.install(), Install::System, "{}", layout.install_line());
        assert_eq!(
            credentials_in(&layout, &env).expect("root's file"),
            ("http://root".to_owned(), "root".to_owned(), Some(dir.join("crew.conf")))
        );
        fs::remove_file(dir.join("crew.conf")).expect("remove");
        let err = credentials_in(&layout, &env).expect_err("no file").to_string();
        assert!(err.contains(&dir.join("crew.conf").display().to_string()), "{err}");
    }

    /// The owner's own uid beside a system install (rtx): the user install, whose `crew.conf` is
    /// reported as used so `crew` can warn that it is not the worker's.
    #[test]
    fn another_uid_beside_a_system_install_reports_its_own_file() {
        use crate::layout::SystemRoot;
        use crate::layout::system::tests::{Fake, install_toml};
        let home = Home::new("elsewhere");
        home.write_default("url = \"http://old\"\ntoken = \"stale\"\n");
        let mut f = Fake::with_install(&install_toml("actions", ""));
        f.euid = Some(4321);
        let resolve = |vars: &[(&str, &str)]| {
            let mut map: HashMap<String, OsString> = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).into())).collect();
            map.insert("APPDATA".to_owned(), home.0.clone().into());
            map.insert("XDG_CONFIG_HOME".to_owned(), home.0.clone().into());
            let env = |n: &str| map.get(n).cloned();
            let layout = Layout::resolve_with(&f, &SystemRoot::real(), &env);
            assert_eq!(layout.install(), Install::User);
            let elsewhere = layout.system_elsewhere().expect("the machine's system install");
            assert_eq!(elsewhere.crew_conf, Path::new("/etc/crew/crew.conf"));
            credentials_in(&layout, &env).expect("credentials")
        };
        let conf = home.0.join("crew/crew.conf");
        assert_eq!(
            resolve(&[]),
            ("http://old".to_owned(), "stale".to_owned(), Some(conf.clone()))
        );
        assert_eq!(
            resolve(&[("CREW_TOKEN", "t")]).2,
            Some(conf),
            "the URL still comes from it"
        );
        assert_eq!(resolve(&[("CREW_URL", "http://e"), ("CREW_TOKEN", "t")]).2, None);
    }

    #[test]
    fn complete_env_ignores_the_default_file() {
        let home = Home::new("env-only");
        fs::create_dir(home.0.join("crew/crew.conf")).expect("mkdir");
        let got = home
            .resolve(&[("CREW_URL", "http://e"), ("CREW_TOKEN", "t")])
            .expect("resolve");
        assert_eq!(got, pair("http://e", "t"));
    }
}
