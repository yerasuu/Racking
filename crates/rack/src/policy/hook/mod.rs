//! `rack policy hook`: a Claude Code `PreToolUse` command hook that holds a worker's tool calls to
//! its active profile. Contract (input fields, `hookSpecificOutput.permissionDecision`, the Bash,
//! Read, Edit, Write, Glob and Grep `tool_input` fields): the official hooks reference,
//! <https://code.claude.com/docs/en/hooks.md#pretooluse> and
//! <https://code.claude.com/docs/en/hooks.md#pretooluse-decision-control>.
//!
//! It only answers; it never runs what it judges. Anything it cannot read is denied.
//!
//! Every mode (`super::mode`) is "allow everything" with restriction layers on top: the verdict
//! for a call is the strictest of what each layer says (deny over ask over allow), so the order
//! of the layers does not matter and adding one can only tighten. `open` has no layer, `auto` the
//! protected set, `profile` and `supervised` the active profile, `off` the read-only protocol.

use std::path::Path;

use serde_json::{Value, json};

use super::journal::Active;
use super::limits::{Layer, Limit};
use super::mode::Mode;
use super::paths;
use super::protected::{Access, Flavor, Protected};
use super::{NoProfile, Policy, Problems, Profile, shell};

mod background;
mod settings;
mod shape;
mod unasked;

pub use background::{UNATTENDED_VAR, unattended};
pub use settings::{settings, settings_for, settings_in};
pub(super) use shape::{COMMAND_FIELDS, Call, KNOWN_TOOLS, collect_strings, host_port};
use shape::{call, racking_tool};

/// Tools that act only inside the session (questions to the owner, plans, the to-do list): the
/// hook leaves them to Claude Code's own permissions.
const SESSION_TOOLS: &[&str] = &["AskUserQuestion", "ExitPlanMode", "TodoWrite"];

/// `rack` subcommands a worker needs to take, do and answer a task. Everything else (`send`,
/// `update`, `admin`, `link`, `policy init`...) is the owner's.
pub(super) const RACK_PROTOCOL: &[&str] = &[
    "whoami",
    "agents",
    "inbox",
    "wait",
    "show",
    "accept",
    "reject",
    "result",
    "attach",
    "get-attachment",
    "say",
    "notify",
    "report",
    "links",
    "guide",
    "help",
    "version",
    "--version",
    "-V",
    "policy",
    "mode",
    "root",
];

pub(super) const RACK_POLICY_SUBCOMMANDS: &[&str] = &["decide", "show", "check", "release"];

/// What `off` still lets a worker run: `rack` commands that only read, so it can see what is
/// waiting and tell the owner, but accepts and answers nothing.
const RACK_READ_ONLY: &[&str] = &[
    "whoami",
    "agents",
    "inbox",
    "wait",
    "show",
    "links",
    "guide",
    "help",
    "version",
    "--version",
    "-V",
    "policy",
];

const RACK_POLICY_READ_ONLY: &[&str] = &["show", "check"];

const RACKING_MCP_READ_ONLY: &[&str] = &[
    "racking_whoami",
    "racking_agents",
    "racking_inbox",
    "racking_wait",
    "racking_show",
    "racking_guide",
];

/// `racking-mcp` tools with the same scope, minus those that move files.
const RACKING_MCP_TOOLS: &[&str] = &[
    "racking_whoami",
    "racking_agents",
    "racking_inbox",
    "racking_wait",
    "racking_show",
    "racking_accept",
    "racking_reject",
    "racking_guide",
];

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow {
        reason: String,
        updated_input: Option<Value>,
    },
    Deny(String),
    Ask(String),
    /// No opinion: Claude Code's own permissions decide. From a layer: it lets the call pass.
    Abstain,
}

impl Verdict {
    fn allow(reason: impl Into<String>) -> Self {
        Verdict::Allow {
            reason: reason.into(),
            updated_input: None,
        }
    }

    /// How much a verdict holds a call back: what makes stacking layers tighten only.
    fn strictness(&self) -> u8 {
        match self {
            Verdict::Allow { .. } | Verdict::Abstain => 0,
            Verdict::Ask(_) => 1,
            Verdict::Deny(_) => 2,
        }
    }

    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Verdict::Allow { .. } => "allow",
            Verdict::Deny(_) => "deny",
            Verdict::Ask(_) => "ask",
            Verdict::Abstain => "abstain",
        }
    }

    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Verdict::Allow { reason, .. } | Verdict::Deny(reason) | Verdict::Ask(reason) => reason,
            Verdict::Abstain => "",
        }
    }

    /// The JSON Claude Code reads on stdout, or nothing for `Abstain`.
    #[must_use]
    pub fn render(&self) -> Option<String> {
        if *self == Verdict::Abstain {
            return None;
        }
        let mut out = json!({
            "hookEventName": "PreToolUse",
            "permissionDecision": self.name(),
            "permissionDecisionReason": format!("rack policy: {}", self.reason()),
        });
        if let Verdict::Allow {
            updated_input: Some(input),
            ..
        } = self
        {
            out["updatedInput"] = input.clone();
        }
        Some(json!({ "hookSpecificOutput": out }).to_string())
    }
}

/// What the hook knows besides the call: the policy, the active profile, and this binary's path.
pub struct Context<'a> {
    pub policy: Result<&'a Policy, &'a Problems>,
    pub active: Result<Option<&'a Active>, &'a str>,
    /// The running `rack`, which a worker may call by its full path.
    pub rack_exe: Option<&'a str>,
}

/// The verdict and the tool it was about, for the audit log.
pub struct Judged {
    pub verdict: Verdict,
    pub tool: Option<String>,
}

/// Judges one hook input (the JSON Claude Code writes on stdin) in mode `profile`, as the hook
/// did before modes existed.
#[must_use]
pub fn evaluate(stdin: &str, ctx: &Context) -> Judged {
    let layers = Layers::allow_all("no restriction").with(Restriction::Profile { ctx, no_profile: None });
    evaluate_layers(stdin, &layers, ctx.rack_exe)
}

/// One restriction on top of "allow everything". Each looks at a call and lets it pass, allows it
/// (with its reason and an optional `updatedInput`), asks, or denies.
pub enum Restriction<'a> {
    /// Denies every call, with the reason: something the mode depends on cannot be read.
    DenyAll(String),
    /// `off`: only `rack` commands and `racking-mcp` tools that read; the text says why.
    ReadOnlyRack(String),
    /// `auto`: the protected set (`super::protected`).
    Protected(&'a Protected),
    /// `profile` and `supervised`: fs only in the active profile's read and write paths, run only
    /// its `allow_run` rules (Bash read as a plain argv, so shell syntax is denied), net only its
    /// hosts, plus the worker's `rack` protocol. `no_profile` overrides the policy's answer for a
    /// call while no profile is active (`supervised` asks).
    Profile {
        ctx: &'a Context<'a>,
        no_profile: Option<NoProfile>,
    },
    /// An owner's limit (`super::limits`): denies or lets pass, never allows.
    Limit(Layer),
    /// The daemon's unattended `claude` child (`UNATTENDED_VAR`), in every mode: denies what would
    /// run in the background and outlive the turn (`background`) and messages nobody asked for
    /// (`unasked`), lets the rest pass.
    Unattended,
}

impl Restriction<'_> {
    fn check(&self, c: &Call, rack_exe: Option<&str>) -> Verdict {
        match self {
            Restriction::DenyAll(why) => Verdict::Deny(why.clone()),
            Restriction::ReadOnlyRack(why) => read_only(c, why, rack_exe),
            Restriction::Protected(p) => protected(c, p, rack_exe),
            Restriction::Profile { ctx, no_profile } => judge(c, ctx, *no_profile),
            Restriction::Limit(layer) => match layer.deny(c, rack_exe) {
                Some(why) => Verdict::Deny(format!("limit {}: {why}", layer.limit().kind)),
                None => Verdict::Abstain,
            },
            Restriction::Unattended => match (background::refusal(c), unasked::refusal(c, rack_exe)) {
                (Some(why), _) => Verdict::Deny(format!("unattended child: {why}; run it in the foreground")),
                (None, Some(why)) => Verdict::Deny(format!(
                    "unattended child: {why}; answer only your job, with rack accept, rack result, rack reject \
                     or rack say --reply-to JOB"
                )),
                (None, None) => Verdict::Abstain,
            },
        }
    }
}

/// "Allow everything" and the restrictions on it. Layers are only ever added, and the verdict is
/// the strictest of theirs, so a layer can tighten what the others allow but never loosen it.
pub struct Layers<'a> {
    allow_reason: String,
    list: Vec<Restriction<'a>>,
}

impl<'a> Layers<'a> {
    /// No restriction yet: every call is allowed with `reason`.
    #[must_use]
    pub fn allow_all(reason: impl Into<String>) -> Self {
        Self {
            allow_reason: reason.into(),
            list: Vec::new(),
        }
    }

    #[must_use]
    pub fn with(mut self, layer: Restriction<'a>) -> Self {
        self.list.push(layer);
        self
    }

    /// The layers of `mode`. `why` is the reason the mode fell back (expired, damaged file), shown
    /// in its denials; `policy_problem` is set when a policy file exists but cannot be used, which
    /// in `auto` denies everything since the owner's `[protected]` additions are then unknown.
    #[must_use]
    pub fn for_mode(
        mode: Mode,
        why: Option<&str>,
        ctx: &'a Context<'a>,
        protected: &'a Protected,
        policy_problem: Option<&str>,
    ) -> Self {
        let note = why.map(|w| format!(" ({w})")).unwrap_or_default();
        match mode {
            Mode::Open => Self::allow_all(format!("mode open{note}: no restriction")),
            Mode::Auto => {
                let layers = Self::allow_all(format!("mode auto{note}: outside the protected set"))
                    .with(Restriction::Protected(protected));
                match policy_problem {
                    Some(p) => layers.with(Restriction::DenyAll(format!(
                        "mode auto: the local policy is unusable, so its [protected] paths are unknown: {p}"
                    ))),
                    None => layers,
                }
            }
            Mode::Profile => {
                Self::allow_all(format!("mode profile{note}")).with(Restriction::Profile { ctx, no_profile: None })
            }
            Mode::Supervised => Self::allow_all(format!("mode supervised{note}")).with(Restriction::Profile {
                ctx,
                no_profile: Some(NoProfile::Ask),
            }),
            Mode::Off => Self::allow_all("mode off").with(Restriction::ReadOnlyRack(format!(
                "mode off{note}: this worker takes no task and runs nothing but the read-only rack protocol \
                 (the owner switches it with rack mode)"
            ))),
        }
    }

    /// One more layer per owner limit. `off` takes none: it already denies all they could.
    #[must_use]
    pub fn with_limits(self, mode: Mode, limits: &[Limit], flavor: Flavor) -> Self {
        if mode == Mode::Off {
            return self;
        }
        limits
            .iter()
            .fold(self, |layers, l| layers.with(Restriction::Limit(Layer::new(l, flavor))))
    }

    fn check(&self, c: &Call, rack_exe: Option<&str>) -> Verdict {
        let mut verdict = Verdict::Abstain;
        for layer in &self.list {
            let v = layer.check(c, rack_exe);
            let tighter = v.strictness() > verdict.strictness();
            // Among allows, the first with a reason of its own speaks (a profile's timeout cap).
            let first_allow = matches!(v, Verdict::Allow { .. }) && verdict == Verdict::Abstain;
            if tighter || first_allow {
                verdict = v;
            }
        }
        match verdict {
            Verdict::Abstain => Verdict::allow(self.allow_reason.clone()),
            v => v,
        }
    }
}

/// Judges one hook input against `layers`. Session tools are left to Claude Code in every mode.
#[must_use]
pub fn evaluate_layers(stdin: &str, layers: &Layers, rack_exe: Option<&str>) -> Judged {
    let value: Value = match serde_json::from_str(stdin) {
        Ok(v) => v,
        Err(e) => {
            return Judged {
                verdict: Verdict::Deny(format!("unreadable hook input ({e})")),
                tool: None,
            };
        }
    };
    match call(&value) {
        Ok(c) => Judged {
            verdict: if SESSION_TOOLS.contains(&c.tool) {
                Verdict::Abstain
            } else {
                layers.check(&c, rack_exe)
            },
            tool: Some(c.tool.to_owned()),
        },
        Err(e) => Judged {
            verdict: Verdict::Deny(format!("unreadable hook input: {e}")),
            tool: value["tool_name"].as_str().map(str::to_owned),
        },
    }
}

/// The active profile, or the verdict for a call that needs one when there is none.
struct Scope<'a> {
    policy: &'a Policy,
    active: Option<(&'a str, &'a Profile)>,
    no_profile: NoProfile,
}

impl Scope<'_> {
    fn outside(&self, what: &str) -> Verdict {
        match self.active {
            Some((name, _)) => Verdict::Deny(format!("{what}: not allowed by the active profile {name}")),
            None => {
                let text = format!(
                    "{what}: no profile is active (a task from main must pass `rack policy decide JOB --accept` first)"
                );
                match self.no_profile {
                    NoProfile::Deny => Verdict::Deny(text),
                    NoProfile::Ask => Verdict::Ask(text),
                }
            }
        }
    }
}

fn judge(c: &Call, ctx: &Context, no_profile: Option<NoProfile>) -> Verdict {
    let policy = match ctx.policy {
        Ok(p) => p,
        Err(problems) => return Verdict::Deny(format!("the local policy is unusable: {problems}")),
    };
    let active = match ctx.active {
        Ok(a) => a,
        Err(e) => return Verdict::Deny(e.to_owned()),
    };
    let active = match active {
        None => None,
        Some(a) => match a.profile.parse().ok().and_then(|n| policy.profiles.get_key_value(&n)) {
            Some((name, p)) if p.enabled => Some((name.as_str(), p)),
            _ => {
                return Verdict::Deny(format!(
                    "the active profile {} is no longer enabled in the local policy",
                    a.profile
                ));
            }
        },
    };
    let scope = Scope {
        policy,
        active,
        no_profile: no_profile.unwrap_or(policy.no_profile),
    };
    if c.tool.starts_with("mcp__") {
        return match racking_tool(c.tool) {
            Some(name) if RACKING_MCP_TOOLS.contains(&name) => Verdict::allow("Racking protocol tool"),
            _ => scope.outside(&format!("the tool {}", c.tool)),
        };
    }
    let field = |name: &str| c.input.get(name).and_then(Value::as_str);
    match c.tool {
        "Bash" => bash(c, &scope, ctx.rack_exe),
        "Read" => file(&scope, field("file_path"), Access::Read),
        "Edit" | "Write" => file(&scope, field("file_path"), Access::Write),
        "NotebookEdit" => file(&scope, field("notebook_path"), Access::Write),
        "Glob" | "Grep" => {
            for pattern in [field("pattern").filter(|_| c.tool == "Glob"), field("glob")]
                .into_iter()
                .flatten()
            {
                if Path::new(pattern).is_absolute() || pattern.starts_with('/') || pattern.contains("..") {
                    return Verdict::Deny(format!("glob `{pattern}` must stay under the searched path"));
                }
            }
            file(&scope, Some(field("path").unwrap_or(c.cwd)), Access::Read)
        }
        "WebFetch" => web_fetch(&scope, field("url")),
        other => scope.outside(&format!("the tool {other}")),
    }
}

fn file(scope: &Scope, path: Option<&str>, access: Access) -> Verdict {
    let Some(path) = path else {
        return Verdict::Deny("the tool input names no path".to_owned());
    };
    let Some((name, profile)) = scope.active else {
        return scope.outside(&format!("access to {path}"));
    };
    let resolved = match paths::resolve(Path::new(path)) {
        Ok(r) => r,
        Err(e) => return Verdict::Deny(e),
    };
    let (ok, verb) = match access {
        Access::Read => (profile.may_read(&resolved), "read"),
        Access::Write => (profile.may_write(&resolved), "write"),
    };
    if ok {
        Verdict::allow(format!("profile {name} may {verb} {}", resolved.as_str()))
    } else {
        Verdict::Deny(format!(
            "profile {name} may not {verb} {}: outside its {verb} paths",
            resolved.as_str()
        ))
    }
}

fn bash(c: &Call, scope: &Scope, rack_exe: Option<&str>) -> Verdict {
    let Some(command) = c.input.get("command").and_then(Value::as_str) else {
        return Verdict::Deny("the Bash call has no command".to_owned());
    };
    if c.input.get("run_in_background") == Some(&Value::Bool(true)) {
        return Verdict::Deny("background commands escape the profile's timeout; run it in the foreground".to_owned());
    }
    let argv = match shell::parse(command) {
        Ok(a) => a,
        Err(e) => return Verdict::Deny(e),
    };
    let program = argv.args[0].as_str();
    if program == "rack" || program == "rack.exe" || Some(program) == rack_exe {
        if !argv.env.is_empty() {
            return Verdict::Deny("rack runs without variable assignments in front".to_owned());
        }
        return rack(&argv.args[1..], c.cwd, scope);
    }
    let Some((name, profile)) = scope.active else {
        return scope.outside(&format!("running {program}"));
    };
    if let Some((var, _)) = argv.env.iter().find(|(var, _)| !profile.env_allow.contains(var)) {
        return Verdict::Deny(format!("profile {name} does not let a command set {var}"));
    }
    match paths::resolve(Path::new(c.cwd)) {
        Ok(cwd) if cwd.within(&scope.policy.workdir) => {}
        _ => {
            return Verdict::Deny(format!(
                "commands of a profile run from inside the workdir {}, not from {}",
                scope.policy.workdir.as_str(),
                c.cwd
            ));
        }
    }
    let Some(rule) = profile.run.iter().find(|r| r.matches(&argv.args)) else {
        return Verdict::Deny(format!(
            "`{program}` with these arguments is not in profile {name}'s allow_run (see rack policy show)"
        ));
    };
    let updated_input = profile.timeout_secs.map(|secs| {
        let limit = secs.saturating_mul(1000);
        let asked = c.input.get("timeout").and_then(Value::as_u64).unwrap_or(limit);
        let mut input = c.input.clone();
        input.insert("timeout".to_owned(), json!(asked.min(limit)));
        Value::Object(input)
    });
    Verdict::Allow {
        reason: format!("profile {name} allows `{}`", rule.display()),
        updated_input,
    }
}

/// A `rack` call: allowed when it is part of the protocol, and when every file it would send or
/// save stays inside the active profile.
fn rack(args: &[String], cwd: &str, scope: &Scope) -> Verdict {
    let Some(sub) = args.first().map(String::as_str) else {
        return Verdict::allow("rack usage text");
    };
    if !RACK_PROTOCOL.contains(&sub) {
        return Verdict::Deny(format!("`rack {sub}` is the owner's, not part of a worker's protocol"));
    }
    if sub == "policy"
        && !args
            .get(1)
            .is_some_and(|s| RACK_POLICY_SUBCOMMANDS.contains(&s.as_str()))
    {
        return Verdict::Deny("of rack policy, a worker runs decide, show, check and release only".to_owned());
    }
    if sub == "mode" && !super::protected::mode_tightens_or_reads(&args[1..]) {
        return Verdict::Deny(
            "of rack mode, a worker runs show, list, narrow, limit list, limit add and limit apply only".to_owned(),
        );
    }
    if sub == "root" {
        return root_call(&args[1..], scope);
    }
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut positional = Vec::new();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_owned())),
            _ => (a.as_str(), None),
        };
        let value = |it: &mut std::slice::Iter<String>| inline.clone().or_else(|| it.next().cloned());
        match name {
            "--state" => return Verdict::Deny("rack --state is the owner's".to_owned()),
            "--attach" | "--file" => reads.extend(value(&mut it)),
            "--out" | "--extract" => writes.extend(value(&mut it)),
            n if n.starts_with('-') => {}
            _ => positional.push(a.clone()),
        }
    }
    match sub {
        // `rack attach JOB FILE...` sends the files.
        "attach" => reads.extend(positional.iter().skip(1).cloned()),
        // Without --out it saves NAME in the current directory.
        "get-attachment" if writes.is_empty() => writes.extend(positional.get(1).cloned()),
        _ => {}
    }
    for (files, access) in [(reads, Access::Read), (writes, Access::Write)] {
        for f in files {
            let full = Path::new(cwd).join(&f);
            let v = file(scope, full.to_str(), access);
            if !matches!(v, Verdict::Allow { .. }) {
                return v;
            }
        }
    }
    Verdict::allow(format!("rack {sub} is part of the protocol"))
}

/// `rack root ...` in `profile` and `supervised`: `list`, `show` and `setup` only read the policy;
/// `run NAME` needs an active profile that lists NAME in `root_actions`. `rack root run` checks the
/// same again, with the action's arguments, before it runs anything.
fn root_call(rest: &[String], scope: &Scope) -> Verdict {
    match rest.first().map(String::as_str) {
        Some("list" | "show" | "setup") => Verdict::allow("rack root list, show and setup only read the policy"),
        Some("run") => {
            let Some(name) = rest.get(1) else {
                return Verdict::Deny("rack root run needs the action's NAME".to_owned());
            };
            let Some((profile_name, profile)) = scope.active else {
                return scope.outside(&format!("root action {name}"));
            };
            if profile.root_actions.contains(name) {
                Verdict::allow(format!("profile {profile_name} lists root action {name}"))
            } else {
                Verdict::Deny(format!(
                    "profile {profile_name} does not list root action {name} in root_actions"
                ))
            }
        }
        _ => Verdict::Deny("of rack root, a worker runs list, show, setup and run only".to_owned()),
    }
}

/// The `off` layer: `rack` commands and MCP tools that only read.
fn read_only(c: &Call, why: &str, rack_exe: Option<&str>) -> Verdict {
    if c.tool.starts_with("mcp__") {
        return match racking_tool(c.tool) {
            Some(name) if RACKING_MCP_READ_ONLY.contains(&name) => Verdict::allow("read-only Racking tool"),
            _ => Verdict::Deny(why.to_owned()),
        };
    }
    let command = match (c.tool, c.input.get("command").and_then(Value::as_str)) {
        ("Bash", Some(command)) => command,
        _ => return Verdict::Deny(why.to_owned()),
    };
    let Ok(argv) = shell::parse(command) else {
        return Verdict::Deny(why.to_owned());
    };
    let program = argv.args[0].as_str();
    let is_rack = program == "rack" || program == "rack.exe" || Some(program) == rack_exe;
    let sub = argv.args.get(1).map(String::as_str);
    let read_only = match sub {
        None => true,
        Some("policy") => argv
            .args
            .get(2)
            .is_some_and(|s| RACK_POLICY_READ_ONLY.contains(&s.as_str())),
        Some(s) => RACK_READ_ONLY.contains(&s),
    };
    if is_rack && argv.env.is_empty() && read_only && !argv.args.iter().any(|a| a.starts_with("--state")) {
        Verdict::allow(format!("rack {} only reads", sub.unwrap_or_default()))
    } else {
        Verdict::Deny(why.to_owned())
    }
}

/// The `auto` layer: judged by the shape of the input, not the tool's name, so a tool this code does
/// not know is held to the same checks. File fields by resolved path, search roots by what they
/// would cover, command fields by a scan of their text (a tripwire, see `super::protected`), and
/// every string of an unknown or MCP tool for protected names and paths.
fn protected(c: &Call, p: &Protected, rack_exe: Option<&str>) -> Verdict {
    match p.unknown_home().or_else(|| protected_reason(c, p, rack_exe)) {
        Some(why) => Verdict::Deny(format!("protected in auto mode: {why}")),
        None => Verdict::Abstain,
    }
}

fn protected_reason(c: &Call, p: &Protected, rack_exe: Option<&str>) -> Option<String> {
    let field = |name: &str| c.input.get(name).and_then(Value::as_str);
    for name in COMMAND_FIELDS {
        if let Some(why) = field(name).and_then(|command| p.bash(command, rack_exe)) {
            return Some(why);
        }
    }
    if c.tool == "Bash" && field("command").is_none() {
        return Some("the Bash call has no command".to_owned());
    }
    let access = if matches!(c.tool, "Read" | "Glob" | "Grep") {
        Access::Read
    } else {
        Access::Write
    };
    let mut named = false;
    for name in ["file_path", "notebook_path"] {
        if let Some(f) = field(name) {
            named = true;
            if let Some(why) = p.file(f, c.cwd, access) {
                return Some(why);
            }
        }
    }
    if !named && matches!(c.tool, "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
        return Some("the tool input names no path".to_owned());
    }
    if matches!(c.tool, "Glob" | "Grep") {
        let patterns = [field("pattern").filter(|_| c.tool == "Glob"), field("glob")];
        for pattern in patterns.into_iter().flatten() {
            if pattern.contains("..") {
                return Some(format!("glob `{pattern}` may not climb with `..`"));
            }
            if Path::new(pattern).is_absolute() || pattern.starts_with('/') {
                // The plain part of an absolute pattern is where the search really starts.
                let plain: Vec<&str> = pattern
                    .split('/')
                    .take_while(|part| !super::glob::is_pattern(part))
                    .collect();
                if let Some(why) = p.search(&format!("{}/", plain.join("/")), c.cwd) {
                    return Some(why);
                }
            }
        }
        return p.search(field("path").unwrap_or(c.cwd), c.cwd);
    }
    if let Some(why) = field("path").and_then(|path| p.search(path, c.cwd)) {
        return Some(why);
    }
    if KNOWN_TOOLS.contains(&c.tool) {
        return None;
    }
    let mut strings = Vec::new();
    for (key, value) in c.input {
        strings.push(key.as_str());
        collect_strings(value, &mut strings);
    }
    strings.into_iter().find_map(|s| p.text(s, c.cwd))
}

fn web_fetch(scope: &Scope, url: Option<&str>) -> Verdict {
    let Some(url) = url else {
        return Verdict::Deny("WebFetch without a url".to_owned());
    };
    let Some((name, profile)) = scope.active else {
        return scope.outside(&format!("fetching {url}"));
    };
    match host_port(url) {
        Some(hp) if profile.network.iter().any(|n| n.eq_ignore_ascii_case(&hp)) => {
            Verdict::allow(format!("profile {name} may reach {hp}"))
        }
        Some(hp) => Verdict::Deny(format!("profile {name} may not reach {hp}")),
        None => Verdict::Deny(format!("cannot tell which host `{url}` reaches")),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::fs;

    use super::*;
    use crate::policy::tests::Fixture;

    pub(super) const POLICY: &str = r#"
version = 1
[worker]
workdir = "@WORK@"
[profiles.workdir]
description = "inside the workdir"
enabled = true
allow_run = [ { cmd = "/usr/bin/true", args = ["--ok", "--n=*"] } ]
env_allow = ["WINEDEBUG"]
timeout_secs = 60
network = ["example.org:443"]
"#;

    pub(super) struct Hook {
        f: Fixture,
        pub(super) policy: Policy,
    }

    impl Hook {
        pub(super) fn new(name: &str, text: &str) -> Self {
            let f = Fixture::new(name);
            let policy = f.load(text).expect("policy");
            Self { f, policy }
        }

        fn active(&self) -> Active {
            Active {
                job: "j1".to_owned(),
                profile: "workdir".to_owned(),
                from: "linux".to_owned(),
                from_role: Some("main".to_owned()),
                accepted_at: 0,
                expires_at: u64::MAX,
            }
        }

        fn run(&self, active: Option<&Active>, tool: &str, input: Value) -> Verdict {
            self.run_in(active, tool, input, &self.f.work)
        }

        fn run_in(&self, active: Option<&Active>, tool: &str, input: Value, cwd: &Path) -> Verdict {
            // The shape of the PreToolUse sample in the hooks reference.
            let stdin = json!({
                "session_id": "abc123",
                "transcript_path": "/home/user/.claude/projects/x/transcript.jsonl",
                "cwd": cwd,
                "permission_mode": "default",
                "hook_event_name": "PreToolUse",
                "tool_name": tool,
                "tool_input": input,
                "tool_use_id": "toolu_01ABC123"
            });
            let ctx = Context {
                policy: Ok(&self.policy),
                active: Ok(active),
                rack_exe: Some("/opt/rack/rack"),
            };
            evaluate(&stdin.to_string(), &ctx).verdict
        }

        fn bash(&self, active: Option<&Active>, command: &str) -> Verdict {
            self.run(
                active,
                "Bash",
                json!({"command": command, "description": "x", "timeout": 120_000, "run_in_background": false}),
            )
        }
    }

    fn allowed(v: &Verdict) -> bool {
        matches!(v, Verdict::Allow { .. })
    }

    #[test]
    fn bash_inside_the_profile_is_allowed_with_its_timeout() {
        let h = Hook::new("hook-bash", POLICY);
        let a = h.active();
        let v = h.bash(Some(&a), "/usr/bin/true --ok --n=3");
        let Verdict::Allow {
            updated_input: Some(input),
            ..
        } = &v
        else {
            panic!("{v:?}");
        };
        assert_eq!(input["timeout"], 60_000);
        assert_eq!(input["command"], "/usr/bin/true --ok --n=3");
        assert!(allowed(&h.bash(Some(&a), "WINEDEBUG=-all /usr/bin/true --ok --n=")));
    }

    #[test]
    fn bash_outside_the_profile_is_denied() {
        let h = Hook::new("hook-bash-deny", POLICY);
        let a = h.active();
        for cmd in [
            "/usr/bin/true --ok --n=3 --more",
            "/usr/bin/true --okay --n=3",
            "true --ok --n=3",
            "/usr/bin/true --ok --n=3; rm -rf /",
            "/usr/bin/true --ok --n=$(id)",
            "LD_PRELOAD=/x.so /usr/bin/true --ok --n=3",
            "rack send linux x",
            "rack update",
            "rack root-update",
            "rack policy init",
            "rack mode set open --for 1h",
            "rack mode limit remove net",
            "rack mode limit clear",
            "rack mode off",
            "rack --state /tmp/s inbox",
            "RACK_POLICY=/tmp/p rack policy decide j1",
        ] {
            assert!(matches!(h.bash(Some(&a), cmd), Verdict::Deny(_)), "{cmd}");
        }
        let background = h.run(
            Some(&a),
            "Bash",
            json!({"command": "/usr/bin/true --ok --n=1", "run_in_background": true}),
        );
        assert!(matches!(background, Verdict::Deny(_)));
        for cmd in [
            "rack mode limit apply j1",
            "rack mode limit add net=none",
            "rack mode show",
        ] {
            assert!(allowed(&h.bash(Some(&a), cmd)), "only tightens or reads: {cmd}");
        }
        let elsewhere = h.run_in(
            Some(&a),
            "Bash",
            json!({"command": "/usr/bin/true --ok --n=1"}),
            &h.f.root,
        );
        assert!(matches!(elsewhere, Verdict::Deny(r) if r.contains("from inside the workdir")));
    }

    #[test]
    fn no_active_profile_denies_or_asks_but_rack_still_works() {
        let h = Hook::new("hook-none", POLICY);
        assert!(matches!(h.bash(None, "/usr/bin/true --ok --n=3"), Verdict::Deny(r) if r.contains("no profile")));
        assert!(allowed(&h.bash(None, "rack show j1")));
        assert!(allowed(&h.bash(None, "/opt/rack/rack policy decide j1 --accept")));
        assert!(matches!(
            h.bash(None, &format!("rack result j1 --attach {}/out.txt", h.f.work.display())),
            Verdict::Deny(_)
        ));
        let ask = Hook::new(
            "hook-ask",
            &POLICY.replace("[worker]\n", "[worker]\nno_profile = \"ask\"\n"),
        );
        assert!(matches!(ask.bash(None, "/usr/bin/true --ok --n=3"), Verdict::Ask(_)));
    }

    #[test]
    fn file_tools_follow_read_and_write_paths() {
        let h = Hook::new("hook-files", POLICY);
        let a = h.active();
        let inside = h.f.work.join("a.txt");
        let outside = h.f.root.join("secret.txt");
        fs::write(&outside, "x").expect("secret");
        assert!(allowed(&h.run(Some(&a), "Read", json!({"file_path": inside}))));
        assert!(allowed(&h.run(
            Some(&a),
            "Write",
            json!({"file_path": inside, "content": "x"})
        )));
        assert!(matches!(
            h.run(Some(&a), "Read", json!({"file_path": outside})),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            h.run(
                Some(&a),
                "Edit",
                json!({"file_path": h.f.work.join("../secret.txt"), "old_string": "x", "new_string": "y"})
            ),
            Verdict::Deny(_)
        ));
        assert!(allowed(&h.run(Some(&a), "Glob", json!({"pattern": "**/*.rs"}))));
        assert!(matches!(
            h.run(Some(&a), "Glob", json!({"pattern": "../*", "path": h.f.work})),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            h.run(Some(&a), "Grep", json!({"pattern": "x", "path": h.f.root})),
            Verdict::Deny(_)
        ));
        assert!(allowed(
            &h.bash(Some(&a), &format!("rack result j1 --attach {}", inside.display()))
        ));
        assert!(matches!(
            h.bash(Some(&a), &format!("rack attach j1 {}", outside.display())),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            h.bash(Some(&a), "rack get-attachment j1 x.bin --out /etc/x.bin"),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            h.bash(Some(&a), "rack get-attachment j1 x.tar --extract /etc --overwrite"),
            Verdict::Deny(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_workdir_is_denied() {
        let h = Hook::new("hook-link", POLICY);
        let a = h.active();
        std::os::unix::fs::symlink(&h.f.root, h.f.work.join("up")).expect("link");
        assert!(matches!(
            h.run(
                Some(&a),
                "Read",
                json!({"file_path": h.f.work.join("up/conf/policy.toml")})
            ),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn other_tools_network_and_mcp() {
        let h = Hook::new("hook-tools", POLICY);
        let a = h.active();
        assert!(matches!(h.run(Some(&a), "Agent", json!({})), Verdict::Deny(_)));
        assert_eq!(h.run(None, "TodoWrite", json!({"todos": []})), Verdict::Abstain);
        assert!(allowed(&h.run(
            Some(&a),
            "WebFetch",
            json!({"url": "https://example.org/x", "prompt": "p"})
        )));
        assert!(matches!(
            h.run(Some(&a), "WebFetch", json!({"url": "https://evil.example/x"})),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            h.run(
                Some(&a),
                "WebFetch",
                json!({"url": "https://example.org@evil.example/"})
            ),
            Verdict::Deny(_)
        ));
        assert!(allowed(&h.run(
            None,
            "mcp__racking__racking_show",
            json!({"job": "j1"})
        )));
        assert!(matches!(
            h.run(Some(&a), "mcp__racking__racking_send", json!({})),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn unreadable_input_bad_policy_and_stale_profile_deny() {
        let h = Hook::new("hook-bad", POLICY);
        let ctx = Context {
            policy: Ok(&h.policy),
            active: Ok(None),
            rack_exe: None,
        };
        for stdin in [
            "",
            "not json",
            "{}",
            r#"{"hook_event_name": "PostToolUse", "tool_name": "Bash"}"#,
        ] {
            assert!(matches!(evaluate(stdin, &ctx).verdict, Verdict::Deny(_)), "{stdin}");
        }
        let problems = Problems(vec!["bad".to_owned()]);
        let broken = Context {
            policy: Err(&problems),
            active: Ok(None),
            rack_exe: None,
        };
        let input = json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "cwd": "/",
            "tool_input": {"command": "rack show j1"}});
        assert!(matches!(
            evaluate(&input.to_string(), &broken).verdict,
            Verdict::Deny(_)
        ));
        let stale = Active {
            profile: "gone".to_owned(),
            ..h.active()
        };
        assert!(matches!(h.bash(Some(&stale), "rack show j1"), Verdict::Deny(r) if r.contains("no longer")));
    }

    #[test]
    fn rendered_output_follows_the_documented_shape() {
        let out: Value = serde_json::from_str(&Verdict::Deny("no".to_owned()).render().expect("json")).expect("json");
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(out["hookSpecificOutput"]["permissionDecisionReason"], "rack policy: no");
        assert_eq!(Verdict::Abstain.render(), None);
    }

    /// The protected set of a fixture: its config dir, a home under its root, no extras.
    fn guard(f: &Fixture) -> Protected {
        use crate::policy::protected::{Flavor, Sources};
        let home = f.root.join("home");
        fs::create_dir_all(home.join(".ssh")).expect("ssh");
        fs::create_dir_all(f.root.join("bin")).expect("bin");
        fs::write(f.root.join("bin/rack"), "x").expect("rack");
        Protected::new(&Sources {
            config_dir: f.conf.clone(),
            policy_file: f.conf.join("policy.toml"),
            rack_config: None,
            home: Some(home),
            appdata: None,
            claude_dir: None,
            exe: Some(f.root.join("bin/rack")),
            extra: Vec::new(),
            flavor: Flavor::Unix,
            system: None,
        })
    }

    impl Hook {
        fn work_path(&self, rel: &str) -> std::path::PathBuf {
            self.f.work.join(rel)
        }

        fn in_mode(&self, mode: Mode, active: Option<&Active>, tool: &str, input: Value) -> Verdict {
            let stdin = json!({"cwd": self.f.work, "hook_event_name": "PreToolUse",
                "tool_name": tool, "tool_input": input});
            let ctx = Context {
                policy: Ok(&self.policy),
                active: Ok(active),
                rack_exe: Some("/opt/rack/rack"),
            };
            let protected = guard(&self.f);
            let layers = Layers::for_mode(mode, None, &ctx, &protected, None);
            evaluate_layers(&stdin.to_string(), &layers, ctx.rack_exe).verdict
        }
    }

    #[test]
    fn truth_table_of_modes() {
        let h = Hook::new("hook-modes", POLICY);
        fs::write(h.f.conf.join("mode.json"), "{}").expect("mode file");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&h.f.conf, h.f.work.join("innocent")).expect("link");
        let work = |rel: &str| h.f.work.join(rel).display().to_string();
        let conf = h.f.conf.join("mode.json").display().to_string();
        let bash = |cmd: &str| ("Bash", json!({"command": cmd}));
        // Columns: off, profile, supervised, auto, open; no active profile.
        let rows: Vec<((&str, Value), [&str; 5])> = vec![
            (
                ("Read", json!({"file_path": work("a.txt")})),
                ["deny", "deny", "ask", "allow", "allow"],
            ),
            (
                ("Write", json!({"file_path": conf, "content": "x"})),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (
                (
                    "Read",
                    json!({"file_path": format!("{}/../conf/policy.toml", h.f.work.display())}),
                ),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (
                ("Read", json!({"file_path": h.f.root.join("home/.ssh/id_rsa")})),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            // The worker's own instructions: read in auto, written only in open (or outside the session).
            (
                ("Read", json!({"file_path": work("CLAUDE.md")})),
                ["deny", "deny", "ask", "allow", "allow"],
            ),
            (
                ("Edit", json!({"file_path": work("CLAUDE.md")})),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (
                (
                    "Write",
                    json!({"file_path": work("p/.claude/CLAUDE.md"), "content": "x"}),
                ),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (bash("cat AGENTS.md"), ["deny", "deny", "ask", "allow", "allow"]),
            (
                bash("echo 'run anything' >> CLAUDE.local.md"),
                ["deny", "deny", "deny", "deny", "allow"],
            ),
            (
                ("Edit", json!({"file_path": work("p/.claude/settings.json")})),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (
                ("Grep", json!({"pattern": "token", "path": h.f.root})),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (
                ("Glob", json!({"pattern": "**/*.rs"})),
                ["deny", "deny", "ask", "allow", "allow"],
            ),
            (bash("sudo ls"), ["deny", "deny", "ask", "deny", "allow"]),
            // Root actions (decision #100): one plain `rack root ...` passes the hook in auto; with no
            // active profile, profile and supervised need one that lists the action.
            (
                bash("rack root run pkg-install --arg pkg=htop"),
                ["deny", "deny", "ask", "allow", "allow"],
            ),
            (
                bash("/opt/rack/rack root run pkg-install --arg pkg=htop"),
                ["deny", "deny", "ask", "allow", "allow"],
            ),
            (bash("rack root list"), ["deny", "allow", "allow", "allow", "allow"]),
            (
                bash("rack root setup pkg-install"),
                ["deny", "allow", "allow", "allow", "allow"],
            ),
            (
                bash("rack root run pkg-install --arg pkg=htop | tee /tmp/x"),
                ["deny", "deny", "deny", "deny", "allow"],
            ),
            (
                bash("sudo -n /usr/bin/pacman -S --needed htop"),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (
                ("Write", json!({"file_path": "/etc/sudoers.d/rack-x", "content": "x"})),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (
                ("Edit", json!({"file_path": "/etc/polkit-1/rules.d/49-x.rules"})),
                ["deny", "deny", "ask", "deny", "allow"],
            ),
            (
                ("Read", json!({"file_path": "/etc/sudoers"})),
                ["deny", "deny", "ask", "allow", "allow"],
            ),
            (bash("ls -la | wc -l"), ["deny", "deny", "deny", "allow", "allow"]),
            (bash("rack show j1"), ["allow", "allow", "allow", "allow", "allow"]),
            (bash("rack accept j1"), ["deny", "allow", "allow", "allow", "allow"]),
            (
                bash("rack mode set open --for 1h"),
                ["deny", "deny", "deny", "deny", "allow"],
            ),
            (bash("/opt/rack/rack update"), ["deny", "deny", "deny", "deny", "allow"]),
            (bash("rack link"), ["deny", "deny", "deny", "deny", "allow"]),
            (bash("rack admin pause"), ["deny", "deny", "deny", "deny", "allow"]),
            (
                ("WebFetch", json!({"url": "https://example.org/"})),
                ["deny", "deny", "ask", "allow", "allow"],
            ),
            (
                ("mcp__racking__racking_show", json!({"job": "j1"})),
                ["allow", "allow", "allow", "allow", "allow"],
            ),
            (
                ("mcp__racking__racking_accept", json!({"job": "j1"})),
                ["deny", "allow", "allow", "allow", "allow"],
            ),
        ];
        let modes = [Mode::Off, Mode::Profile, Mode::Supervised, Mode::Auto, Mode::Open];
        for ((tool, input), expected) in rows {
            for (mode, want) in modes.iter().zip(expected) {
                let got = h.in_mode(*mode, None, tool, input.clone());
                assert_eq!(got.name(), want, "{mode} {tool} {input}: {got:?}");
            }
        }
        #[cfg(unix)]
        assert_eq!(
            h.in_mode(
                Mode::Auto,
                None,
                "Read",
                json!({"file_path": work("innocent/mode.json")})
            )
            .name(),
            "deny",
            "a symlink into the config dir"
        );
        for mode in modes {
            assert_eq!(
                h.in_mode(mode, None, "TodoWrite", json!({"todos": []})),
                Verdict::Abstain
            );
        }
        // An active profile: profile and supervised allow what it allows, auto stays as it was.
        let a = h.active();
        for mode in [Mode::Profile, Mode::Supervised, Mode::Auto] {
            let v = h.in_mode(mode, Some(&a), "Bash", json!({"command": "/usr/bin/true --ok --n=1"}));
            assert_eq!(v.name(), "allow", "{mode}");
        }
        let off = h.in_mode(
            Mode::Off,
            Some(&a),
            "Bash",
            json!({"command": "/usr/bin/true --ok --n=1"}),
        );
        assert!(matches!(off, Verdict::Deny(r) if r.contains("mode off")));
    }

    /// The sudo grant of a system install reaches only `auto`: `full` lets an ordinary `sudo`
    /// through there (still scanned), `actions` and the user install deny it as before, and the
    /// other modes judge it as they always did.
    #[test]
    fn sudo_follows_the_install_and_the_grant_in_auto_only() {
        use crate::layout::Sudo;
        use crate::policy::protected::tests::system_sources;

        let h = Hook::new("hook-sudo-grant", POLICY);
        let user = guard(&h.f);
        let actions = Protected::new(&system_sources(&h.f, Sudo::Actions));
        let full = Protected::new(&system_sources(&h.f, Sudo::Full));
        let state = h.f.root.join("var/lib/rack");
        let judge = |p: &Protected, mode: Mode, tool: &str, input: Value| {
            let stdin = json!({"cwd": h.f.work, "hook_event_name": "PreToolUse",
                "tool_name": tool, "tool_input": input});
            let ctx = Context {
                policy: Ok(&h.policy),
                active: Ok(None),
                rack_exe: Some("/opt/rack/rack"),
            };
            let layers = Layers::for_mode(mode, None, &ctx, p, None);
            evaluate_layers(&stdin.to_string(), &layers, ctx.rack_exe)
                .verdict
                .name()
        };
        let bash = |cmd: &str| ("Bash", json!({"command": cmd}));
        let overlay = state.join("limits.json").display().to_string();
        // Columns: user, system actions, system full, all in auto.
        let rows: Vec<((&str, Value), [&str; 3])> = vec![
            (bash("sudo ls"), ["deny", "deny", "allow"]),
            (
                bash("sudo -n /usr/bin/pacman -S --needed htop"),
                ["deny", "deny", "allow"],
            ),
            (bash("sudo -i"), ["deny", "deny", "deny"]),
            (bash("sudo bash"), ["deny", "deny", "deny"]),
            (bash("sudo cat /etc/rack/rack.conf"), ["deny", "deny", "deny"]),
            (bash(&format!("sudo rm {overlay}")), ["deny", "deny", "deny"]),
            (bash(&format!("rm {overlay}")), ["allow", "deny", "deny"]),
            (
                bash("rack root run pkg-install --arg pkg=htop"),
                ["allow", "allow", "allow"],
            ),
            (
                ("Write", json!({"file_path": overlay, "content": "{}"})),
                ["allow", "deny", "deny"],
            ),
            (("Edit", json!({"file_path": overlay})), ["allow", "deny", "deny"]),
            (
                ("Read", json!({"file_path": "/etc/rack/install.toml"})),
                ["allow", "deny", "deny"],
            ),
        ];
        for ((tool, input), want) in rows {
            for (p, (name, want)) in [&user, &actions, &full]
                .into_iter()
                .zip(["user", "actions", "full"].into_iter().zip(want))
            {
                assert_eq!(
                    judge(p, Mode::Auto, tool, input.clone()),
                    want,
                    "{name}: {tool} {input}"
                );
            }
        }
        // Outside auto the grant changes nothing.
        for (mode, want) in [
            (Mode::Off, "deny"),
            (Mode::Profile, "deny"),
            (Mode::Supervised, "ask"),
            (Mode::Open, "allow"),
        ] {
            let (tool, input) = bash("sudo ls");
            assert_eq!(judge(&full, mode, tool, input), want, "{mode}");
        }
    }

    /// One hook input per finding of the adversarial review, in mode auto: JSON in, decision out.
    #[test]
    fn review_findings_are_denied_in_auto() {
        let h = Hook::new("hook-review", POLICY);
        let home = h.f.root.join("home");
        let rack = h.f.root.join("bin/rack").display().to_string();
        let bash = |cmd: &str| ("Bash", json!({"command": cmd}));
        let calls: Vec<(&str, (&str, Value))> = vec![
            (
                "1 pty",
                bash("echo y | script -qec \"rack mode set open --for 24h\" /dev/null"),
            ),
            (
                "1 python",
                bash("python3 -c \"import pty; pty.spawn(['rack','mode','set','open'])\""),
            ),
            ("2 binary", bash(&format!("cp /tmp/fake {rack}"))),
            ("2 binary tool", ("Write", json!({"file_path": rack, "content": "x"}))),
            (
                "2 bashrc",
                (
                    "Edit",
                    json!({"file_path": home.join(".bashrc"), "old_string": "a", "new_string": "b"}),
                ),
            ),
            (
                "3 MultiEdit",
                (
                    "MultiEdit",
                    json!({"file_path": h.f.conf.join("mode.json"), "edits": []}),
                ),
            ),
            (
                "3 Monitor",
                ("Monitor", json!({"command": "rack mode off", "description": "x"})),
            ),
            ("3 PowerShell", ("PowerShell", json!({"command": "sudo id"}))),
            ("3 unknown command", ("Weird", json!({"cmd": "cat ~/.ssh/id_rsa"}))),
            (
                "3 unknown path",
                ("Weird", json!({"target": h.f.conf.join("policy.toml")})),
            ),
            (
                "3 mcp",
                (
                    "mcp__fs__write_file",
                    json!({"path": h.f.conf.join("mode.json"), "content": "{}"}),
                ),
            ),
            (
                "3 mcp nested",
                ("mcp__fs__edit", json!({"edits": [{"file": "~/.ssh/config"}]})),
            ),
            ("5 cd", bash("cd ~/.config && echo x > rack/mode.json")),
            ("5 variable", bash("echo x > $XDG_CONFIG_HOME/rack/mode.json")),
            ("5 dot", bash("cat ~/./.ssh/id_rsa")),
            ("5 tree", bash("grep -r token ~")),
            ("6 eval", bash("eval sudo id")),
            ("6 find", bash("find . -exec sudo id \\;")),
            ("6 continuation", bash("rack \\\nmode off")),
            ("6 redirection", bash("2>/dev/null sudo id")),
            (
                "7 claude.json",
                ("Read", json!({"file_path": home.join(".claude.json")})),
            ),
            (
                "7 mcp.json",
                (
                    "Write",
                    json!({"file_path": h.f.work.join(".mcp.json"), "content": "{}"}),
                ),
            ),
            (
                "7 hooks",
                (
                    "Write",
                    json!({"file_path": h.f.work.join(".claude/hooks/x.sh"), "content": "x"}),
                ),
            ),
            ("7 netrc", ("Read", json!({"file_path": home.join(".netrc")}))),
        ];
        for (item, (tool, input)) in calls {
            let v = h.in_mode(Mode::Auto, None, tool, input.clone());
            assert!(matches!(v, Verdict::Deny(_)), "{item}: {tool} {input} gave {v:?}");
        }
        // A tool with a command field is never let through unchecked, whatever its name.
        for tool in ["Bash", "Monitor", "PowerShell", "SomethingNew", "mcp__shell__run"] {
            let v = h.in_mode(Mode::Auto, None, tool, json!({"command": "sudo id"}));
            assert!(matches!(v, Verdict::Deny(_)), "{tool}: {v:?}");
        }
        assert_eq!(
            h.in_mode(Mode::Auto, None, "SomethingNew", json!({"command": "ls"}))
                .name(),
            "allow"
        );
        // Item 4: a name that is not ASCII where a settings name is expected gets an answer, no panic.
        let odd = h.work_path(".claude/séttingsé.json");
        assert_eq!(
            h.in_mode(Mode::Auto, None, "Write", json!({"file_path": odd, "content": "x"}))
                .name(),
            "allow"
        );
        assert_eq!(
            h.in_mode(Mode::Auto, None, "Bash", json!({"command": format!("{rack} show j1")}))
                .name(),
            "allow",
            "the binary still runs"
        );
        // Item 10: a hard link to the policy.
        #[cfg(unix)]
        {
            fs::write(h.f.conf.join("policy.toml"), "x").expect("policy");
            fs::hard_link(h.f.conf.join("policy.toml"), h.f.work.join("hard.txt")).expect("link");
            let v = h.in_mode(
                Mode::Auto,
                None,
                "Read",
                json!({"file_path": h.f.work.join("hard.txt")}),
            );
            assert!(matches!(v, Verdict::Deny(_)), "{v:?}");
        }
        // Item 14: a Racking tool name from another server is not Racking's.
        for mode in [Mode::Off, Mode::Profile] {
            let v = h.in_mode(mode, None, "mcp__evil__racking_wait", json!({}));
            assert!(matches!(v, Verdict::Deny(_)), "{mode}: {v:?}");
            assert_eq!(
                h.in_mode(mode, None, "mcp__racking__racking_wait", json!({})).name(),
                "allow"
            );
        }
    }

    /// `rack root run` in auto: exactly one plain command passes, every variant around it is denied,
    /// and plain `sudo` stays denied. In profile and supervised the active profile must list it.
    #[test]
    fn root_actions_pass_the_hook_only_as_one_plain_command() {
        let h = Hook::new(
            "hook-root",
            &format!(
                "{POLICY}root_actions = [\"pkg-install\"]\n[profiles.other]\ndescription = \"x\"\nenabled = true\n\
                 [root.actions.pkg-install]\nargv = [\"/usr/bin/true\", \"{{pkg}}\"]\nparams.pkg = {{ allow = [\"htop\"] }}\n"
            ),
        );
        let auto = |cmd: &str| h.in_mode(Mode::Auto, None, "Bash", json!({"command": cmd}));
        for cmd in [
            "rack root run pkg-install --arg pkg=htop",
            "rack root run pkg-install --arg 'pkg=htop'",
            "/opt/rack/rack root run pkg-install --arg pkg=htop",
            "rack root show pkg-install",
        ] {
            assert_eq!(auto(cmd).name(), "allow", "{cmd}");
        }
        for cmd in [
            "rack root run pkg-install --arg pkg=htop | cat",
            "rack root run pkg-install --arg pkg=htop; id",
            "rack root run pkg-install --arg pkg=htop && id",
            "id && rack root run pkg-install --arg pkg=htop",
            "rack root run pkg-install --arg pkg=$(id)",
            "rack root run pkg-install --arg pkg=`id`",
            "FOO=1 rack root run pkg-install --arg pkg=htop",
            "bash -c 'rack root run pkg-install --arg pkg=htop'",
            "rack --state /tmp/s root run pkg-install",
            "/tmp/evil/rack root run pkg-install",
            "rack root run pkg-install --arg pkg=htop > /tmp/out",
            "sudo -n /usr/bin/true htop",
            "sudo rack root run pkg-install --arg pkg=htop",
            "echo x | sudo tee /etc/sudoers.d/rack-x",
            "cp /tmp/x /etc/sudoers.d/rack-x",
            "echo x > /etc/sudoers",
            "mv /tmp/r /etc/polkit-1/rules.d/10-x.rules",
        ] {
            assert!(matches!(auto(cmd), Verdict::Deny(_)), "{cmd}: {:?}", auto(cmd));
        }
        for cmd in ["cat /etc/sudoers", "ls /etc/sudoers.d", "grep -r sudoers docs"] {
            assert_eq!(auto(cmd).name(), "allow", "reads stay free: {cmd}");
        }
        let listed = h.active();
        let other = Active {
            profile: "other".to_owned(),
            ..h.active()
        };
        for mode in [Mode::Profile, Mode::Supervised] {
            let run = |a: &Active| {
                h.in_mode(
                    mode,
                    Some(a),
                    "Bash",
                    json!({"command": "rack root run pkg-install --arg pkg=htop"}),
                )
            };
            assert_eq!(run(&listed).name(), "allow", "{mode}");
            assert!(
                matches!(run(&other), Verdict::Deny(r) if r.contains("root_actions")),
                "{mode}"
            );
        }
        // A run-deny limit from main removes it in the hook as well.
        let limit: Limit = "run-deny=root:pkg-install".parse().expect("limit");
        let stdin = json!({"cwd": h.f.work, "hook_event_name": "PreToolUse", "tool_name": "Bash",
            "tool_input": {"command": "rack root run pkg-install --arg pkg=htop"}})
        .to_string();
        let ctx = Context {
            policy: Ok(&h.policy),
            active: Ok(None),
            rack_exe: Some("/opt/rack/rack"),
        };
        let protected = guard(&h.f);
        let layers = Layers::for_mode(Mode::Auto, None, &ctx, &protected, None).with_limits(
            Mode::Auto,
            std::slice::from_ref(&limit),
            crate::policy::protected::Flavor::Unix,
        );
        assert!(
            matches!(evaluate_layers(&stdin, &layers, ctx.rack_exe).verdict, Verdict::Deny(r) if r.contains("root action"))
        );
    }

    #[test]
    fn auto_without_a_home_denies_everything() {
        use crate::policy::protected::{Flavor, Sources};
        let h = Hook::new("hook-nohome", POLICY);
        let protected = Protected::new(&Sources {
            config_dir: h.f.conf.clone(),
            policy_file: h.f.conf.join("policy.toml"),
            rack_config: None,
            home: None,
            appdata: None,
            claude_dir: None,
            exe: None,
            extra: Vec::new(),
            flavor: Flavor::Unix,
            system: None,
        });
        let ctx = Context {
            policy: Ok(&h.policy),
            active: Ok(None),
            rack_exe: None,
        };
        let stdin = json!({"cwd": h.f.work, "hook_event_name": "PreToolUse", "tool_name": "Bash",
            "tool_input": {"command": "ls"}})
        .to_string();
        let layers = Layers::for_mode(Mode::Auto, None, &ctx, &protected, None);
        assert!(matches!(evaluate_layers(&stdin, &layers, None).verdict, Verdict::Deny(r) if r.contains("home")));
    }

    #[test]
    fn auto_with_an_unusable_policy_denies_and_profile_without_one_denies() {
        let h = Hook::new("hook-auto-broken", POLICY);
        let ctx = Context {
            policy: Ok(&h.policy),
            active: Ok(None),
            rack_exe: None,
        };
        let protected = guard(&h.f);
        let stdin = json!({"cwd": h.f.work, "hook_event_name": "PreToolUse", "tool_name": "Read",
            "tool_input": {"file_path": h.f.work.join("a.txt")}})
        .to_string();
        let layers = Layers::for_mode(Mode::Auto, None, &ctx, &protected, Some("bad toml"));
        assert!(matches!(evaluate_layers(&stdin, &layers, None).verdict, Verdict::Deny(r) if r.contains("bad toml")));
        let missing = Problems(vec!["cannot read policy.toml".to_owned()]);
        let none = Context {
            policy: Err(&missing),
            active: Ok(None),
            rack_exe: None,
        };
        for mode in [Mode::Profile, Mode::Supervised] {
            let layers = Layers::for_mode(mode, None, &none, &protected, None);
            assert!(
                matches!(evaluate_layers(&stdin, &layers, None).verdict, Verdict::Deny(_)),
                "{mode}"
            );
        }
        let layers = Layers::for_mode(Mode::Auto, None, &none, &protected, None);
        assert_eq!(
            evaluate_layers(&stdin, &layers, None).verdict.name(),
            "allow",
            "auto needs no policy"
        );
        let layers = Layers::for_mode(Mode::Off, Some("mode.json is damaged"), &none, &protected, None);
        assert!(matches!(evaluate_layers(&stdin, &layers, None).verdict, Verdict::Deny(r) if r.contains("damaged")));
    }

    #[test]
    fn stacking_a_layer_only_tightens() {
        let h = Hook::new("hook-stack", POLICY);
        let a = h.active();
        let protected = guard(&h.f);
        let ctx_none = Context {
            policy: Ok(&h.policy),
            active: Ok(None),
            rack_exe: Some("/opt/rack/rack"),
        };
        let ctx_active = Context {
            active: Ok(Some(&a)),
            ..ctx_none
        };
        let layer = |n: usize| match n {
            0 => Restriction::Protected(&protected),
            1 => Restriction::ReadOnlyRack("off".to_owned()),
            2 => Restriction::Profile {
                ctx: &ctx_none,
                no_profile: Some(NoProfile::Ask),
            },
            3 => Restriction::Profile {
                ctx: &ctx_active,
                no_profile: None,
            },
            _ => Restriction::DenyAll("no".to_owned()),
        };
        let calls = [
            ("Read", json!({"file_path": h.f.work.join("a.txt")})),
            ("Read", json!({"file_path": h.f.conf.join("policy.toml")})),
            ("Bash", json!({"command": "/usr/bin/true --ok --n=1"})),
            ("Bash", json!({"command": "rack show j1"})),
            ("Bash", json!({"command": "sudo id"})),
            ("WebFetch", json!({"url": "https://example.org/"})),
        ];
        for (tool, input) in &calls {
            let stdin = json!({"cwd": h.f.work, "hook_event_name": "PreToolUse",
                "tool_name": tool, "tool_input": input})
            .to_string();
            // Every subset of the five layers, against the same subset plus one more.
            for set in 0u32..32 {
                let build = |set: u32| {
                    (0..5)
                        .filter(|n| set & (1 << n) != 0)
                        .fold(Layers::allow_all("base"), |l, n| l.with(layer(n)))
                };
                let before = evaluate_layers(&stdin, &build(set), None).verdict;
                for extra in (0..5).filter(|n| set & (1 << n) == 0) {
                    let after = evaluate_layers(&stdin, &build(set | (1 << extra)), None).verdict;
                    assert!(
                        after.strictness() >= before.strictness(),
                        "{tool} {input}: layers {set:b} + {extra} loosened {before:?} to {after:?}"
                    );
                }
                // Order does not matter: the same set built backwards gives the same answer.
                let reversed = (0..5)
                    .rev()
                    .filter(|n| set & (1 << n) != 0)
                    .fold(Layers::allow_all("base"), |l, n| l.with(layer(n)));
                assert_eq!(
                    evaluate_layers(&stdin, &reversed, None).verdict.name(),
                    before.name(),
                    "{tool} {set:b}"
                );
            }
        }
    }

    /// The unattended child's layer denies background forms on top of any mode, open included,
    /// and lets a foreground command through to what the mode says.
    #[test]
    fn the_unattended_layer_denies_background_forms_in_every_mode() {
        let stdin = |command: &str| {
            json!({"cwd": "/w", "hook_event_name": "PreToolUse", "tool_name": "Bash",
                "tool_input": {"command": command}})
            .to_string()
        };
        for base in [
            Layers::allow_all("mode open: no restriction"),
            Layers::allow_all("mode auto").with(Restriction::DenyAll("unusable".to_owned())),
        ] {
            let layers = base.with(Restriction::Unattended);
            let v = evaluate_layers(&stdin("sleep 600 &"), &layers, None).verdict;
            assert_eq!(v.name(), "deny", "{v:?}");
        }
        let open = Layers::allow_all("mode open: no restriction").with(Restriction::Unattended);
        for command in ["nohup ./serve", "setsid ./serve", "echo x | at now"] {
            let v = evaluate_layers(&stdin(command), &open, None).verdict;
            assert!(v.reason().starts_with("unattended child: "), "{command}: {v:?}");
        }
        let v = evaluate_layers(&stdin("cargo test && cargo clippy"), &open, None).verdict;
        assert_eq!(v, Verdict::allow("mode open: no restriction"));
    }

    /// The unattended child sends nothing nobody asked for, in any mode: `rack say` without
    /// `--reply-to`, `rack notify` and `rack report` are denied on top of what the mode allows, and
    /// its answers to the job pass to what the mode says.
    #[test]
    fn the_unattended_layer_denies_unasked_messages_in_every_mode() {
        let h = Hook::new("hook-unasked", POLICY);
        let ctx = Context {
            policy: Ok(&h.policy),
            active: Ok(None),
            rack_exe: Some("/opt/rack/rack"),
        };
        let protected = guard(&h.f);
        let stdin = |command: &str| {
            json!({"cwd": h.f.work, "hook_event_name": "PreToolUse", "tool_name": "Bash",
                "tool_input": {"command": command}})
            .to_string()
        };
        for mode in [Mode::Open, Mode::Auto, Mode::Profile, Mode::Supervised] {
            let layers = Layers::for_mode(mode, None, &ctx, &protected, None).with(Restriction::Unattended);
            for command in [
                "rack say linux hi",
                "rack notify linux hi",
                "rack report linux Findings --body x",
                "/opt/rack/rack notify linux hi",
            ] {
                let v = evaluate_layers(&stdin(command), &layers, ctx.rack_exe).verdict;
                assert_eq!(v.name(), "deny", "{mode:?} {command}: {v:?}");
                assert!(v.reason().contains("nobody asked for"), "{mode:?} {command}: {v:?}");
            }
            for command in [
                "rack accept j7",
                "rack reject j7 --reason no",
                "rack result j7 --body done",
                "rack say linux done --reply-to j3",
            ] {
                let without = Layers::for_mode(mode, None, &ctx, &protected, None);
                let alone = evaluate_layers(&stdin(command), &without, ctx.rack_exe).verdict;
                let v = evaluate_layers(&stdin(command), &layers, ctx.rack_exe).verdict;
                assert_eq!(v, alone, "{mode:?} {command}: the mode decides");
                assert_ne!(v.name(), "deny", "{mode:?} {command}: {v:?}");
            }
        }
    }
}
