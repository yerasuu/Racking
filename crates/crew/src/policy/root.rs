//! Root actions (decision #100): named commands the owner lets the worker run as root through
//! `sudo -n`, each a fixed argv whose only variable parts are parameters checked against a closed
//! list (or the one built-in pattern `token`). The owner defines them in `[root.actions.NAME]` of
//! `policy.toml` and installs the matching `sudoers.d` lines by hand; `crew root setup` only prints
//! them. Nothing here writes outside the config directory or runs anything.
//!
//! The worker and the owner share a uid, so what the sudoers lines allow, a fooled worker can call
//! with `sudo -n` directly. The lines therefore name the exact argv only: one line per allowed
//! combination, never a wildcard, and an action with a free-form `token` parameter gets no line.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::Deserialize;

use super::journal::Active;
use super::limits::{Kind, Limit};
use super::mode::Mode;
use super::{Policy, shell_name};
use crate::layout::facts::program_walk_root;
use crate::layout::{SystemRoot, Trust};
use crate::platform;

pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
pub const MAX_TIMEOUT_SECS: u64 = 3600;
pub const DEFAULT_OUTPUT_BYTES: u64 = 65536;
pub const MAX_OUTPUT_BYTES: u64 = 16 << 20;
/// Above this many argument combinations an action is refused: a sudoers file that long is one
/// nobody reviews.
pub const MAX_COMBINATIONS: usize = 256;
/// The prefix that names a root action in a `run` or `run-deny` limit: `run-deny=root:NAME`.
pub const LIMIT_PREFIX: &str = "root:";
/// The one built-in pattern, `[a-z0-9][a-z0-9._+-]{0,63}`.
pub const TOKEN: &str = "token";
const TOKEN_MAX: usize = 64;
const ALLOW_MAX: usize = 128;

/// Programs that run whatever they are told: as an action's program they would turn a closed
/// argv into an open one.
const REFUSED_PROGRAMS: &[&str] = &[
    "sh", "bash", "dash", "zsh", "fish", "ksh", "mksh", "csh", "tcsh", "busybox", "env", "xargs", "su", "sudo", "doas",
    "pkexec", "run0",
];
/// The same, matched by prefix, since they come versioned (`python3.12`, `perl5.36`).
const REFUSED_PREFIXES: &[&str] = &["python", "perl", "ruby", "node"];
/// Characters a literal argv element may not hold: shell syntax, and sudoers wildcards and quoting,
/// which would widen the sudoers line beyond the exact argv.
const META: &str = ";|&<>()$`\\\"'*?[]{}~#!";

/// An action name, checked: `[a-z0-9-]{1,32}`, so it fits a `sudoers.d` file name (no dot).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActionName(String);

impl ActionName {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ActionName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let ok = (1..=32).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(format!(
                "`{}` is not a root action name ([a-z0-9-], 1 to 32)",
                s.escape_debug()
            ))
        }
    }
}

impl fmt::Display for ActionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One element of an action's argv: fixed text, or a whole `{param}`.
#[derive(Debug, PartialEq, Eq)]
pub enum Element {
    Literal(String),
    Param(String),
}

/// What a parameter accepts.
#[derive(Debug, PartialEq, Eq)]
pub enum Param {
    /// Exactly one of these values.
    Allow(Vec<String>),
    /// Any `token`: `[a-z0-9][a-z0-9._+-]{0,63}`. sudoers cannot hold it, so no line is printed.
    Token,
}

/// A validated `[root.actions.NAME]`.
#[derive(Debug)]
pub struct Action {
    pub description: String,
    pub enabled: bool,
    /// Never empty; the first element is a literal absolute path.
    pub argv: Vec<Element>,
    pub params: BTreeMap<String, Param>,
    pub timeout_secs: u64,
    pub max_output_bytes: u64,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct RawRoot {
    #[serde(default)]
    actions: BTreeMap<String, RawAction>,
}

impl RawRoot {
    /// The action names as written, valid or not.
    pub(super) fn names(&self) -> Vec<String> {
        self.actions.keys().cloned().collect()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAction {
    argv: Vec<String>,
    #[serde(default)]
    params: BTreeMap<String, RawParam>,
    timeout_secs: Option<u64>,
    max_output_bytes: Option<u64>,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawParam {
    pattern: Option<String>,
    allow: Option<Vec<String>>,
}

/// Validates `[root.actions]`, adding one line to `problems` per fault. Only actions without a
/// fault are returned; with any fault the whole policy is refused anyway (fail closed).
pub(super) fn validate(raw: RawRoot, problems: &mut Vec<String>) -> BTreeMap<ActionName, Action> {
    let mut out = BTreeMap::new();
    for (name, a) in raw.actions {
        let label = format!("[root.actions.{name}]");
        let before = problems.len();
        let mut problem = |text: String| problems.push(format!("{label}: {text}"));
        let parsed = name.parse::<ActionName>();
        if let Err(e) = &parsed {
            problem(e.clone());
        }
        if a.description.chars().any(char::is_control) {
            problem("description holds a control character".to_owned());
        }
        let mut argv = Vec::with_capacity(a.argv.len());
        for (i, text) in a.argv.iter().enumerate() {
            match element(text) {
                Ok(Element::Param(p)) if i == 0 => problem(format!(
                    "argv[0] `{{{p}}}` must be the program's absolute path, never a parameter"
                )),
                Ok(e) => argv.push(e),
                Err(why) => problem(format!("argv[{i}] `{}` {why}", text.escape_debug())),
            }
        }
        match argv.first() {
            None if a.argv.is_empty() => problem("argv is empty".to_owned()),
            Some(Element::Literal(program)) => {
                if let Some(why) = program_problem(Path::new(program), a.enabled) {
                    problem(format!("argv[0] `{program}` {why}"));
                }
            }
            _ => {}
        }
        let mut params = BTreeMap::new();
        for (pname, p) in a.params {
            if !shell_name(&pname) {
                problem(format!("params: `{}` must be [a-z_][a-z0-9_]*", pname.escape_debug()));
                continue;
            }
            match (p.pattern, p.allow) {
                (Some(_), Some(_)) => problem(format!("params.{pname}: give `allow` or `pattern`, not both")),
                (None, None) => problem(format!(
                    "params.{pname}: needs `allow = [...]` (preferred) or `pattern = \"{TOKEN}\"`"
                )),
                (Some(pat), None) if pat == TOKEN => {
                    params.insert(pname, Param::Token);
                }
                (Some(pat), None) => problem(format!(
                    "params.{pname}: pattern `{}` is not supported: the only pattern is the built-in `{TOKEN}` \
                     ([a-z0-9][a-z0-9._+-]{{0,63}}); prefer an allow list",
                    pat.escape_debug()
                )),
                (None, Some(list)) if list.is_empty() => problem(format!("params.{pname}: allow is empty")),
                (None, Some(list)) => {
                    if let Some(bad) = list.iter().find(|v| !allowed_value(v)) {
                        problem(format!(
                            "params.{pname}: allow value `{}` must be 1 to {ALLOW_MAX} of A-Z a-z 0-9 . _ + : - \
                             and start with a letter or digit",
                            bad.escape_debug()
                        ));
                    }
                    params.insert(pname, Param::Allow(list));
                }
            }
        }
        for e in &argv {
            if let Element::Param(p) = e
                && !params.contains_key(p)
                && !problems[before..].iter().any(|l| l.contains(&format!("params.{p}:")))
            {
                problems.push(format!("{label}: argv uses `{{{p}}}`, which params does not define"));
            }
        }
        for p in params.keys() {
            if !argv.contains(&Element::Param(p.clone())) {
                problems.push(format!("{label}: params.{p} is not used in argv"));
            }
        }
        let combinations = params.values().try_fold(1usize, |n, p| match p {
            Param::Allow(list) => Some(n.saturating_mul(list.len())),
            Param::Token => None,
        });
        if combinations.is_some_and(|n| n > MAX_COMBINATIONS) {
            problems.push(format!(
                "{label}: the allow lists make more than {MAX_COMBINATIONS} argument combinations; split the action"
            ));
        }
        let timeout_secs = a.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if !(1..=MAX_TIMEOUT_SECS).contains(&timeout_secs) {
            problems.push(format!("{label}: timeout_secs must be 1 to {MAX_TIMEOUT_SECS}"));
        }
        let max_output_bytes = a.max_output_bytes.unwrap_or(DEFAULT_OUTPUT_BYTES);
        if !(1..=MAX_OUTPUT_BYTES).contains(&max_output_bytes) {
            problems.push(format!("{label}: max_output_bytes must be 1 to {MAX_OUTPUT_BYTES}"));
        }
        if let (Ok(name), true) = (parsed, problems.len() == before) {
            out.insert(
                name,
                Action {
                    description: a.description,
                    enabled: a.enabled,
                    argv,
                    params,
                    timeout_secs,
                    max_output_bytes,
                },
            );
        }
    }
    out
}

/// One argv element as written: a whole `{param}`, or a literal free of shell and sudoers syntax.
fn element(text: &str) -> Result<Element, String> {
    if let Some(inner) = text.strip_prefix('{').and_then(|t| t.strip_suffix('}'))
        && shell_name(inner)
    {
        return Ok(Element::Param(inner.to_owned()));
    }
    if text.contains(['{', '}']) {
        return Err("has a `{param}` that is not the whole element (write it as its own element)".to_owned());
    }
    if text.is_empty() {
        return Err("is empty".to_owned());
    }
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("holds a blank or a control character".to_owned());
    }
    if let Some(c) = text.chars().find(|c| META.contains(*c)) {
        return Err(format!("holds `{c}`, shell or sudoers syntax"));
    }
    Ok(Element::Literal(text.to_owned()))
}

/// Why `program` may not be an action's program: not absolute, an interpreter or another way to
/// run anything, or (on Unix) a file the worker's user could replace.
fn program_problem(program: &Path, enabled: bool) -> Option<String> {
    if !program.is_absolute()
        || program
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Some("must be an absolute path without `..`, so no PATH lookup decides what runs".to_owned());
    }
    let refused = |p: &Path| {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        (REFUSED_PROGRAMS.contains(&name.as_str()) || REFUSED_PREFIXES.iter().any(|pre| name.starts_with(pre)))
            .then_some(name)
    };
    if let Some(name) = refused(program) {
        return Some(format!(
            "is `{name}`, which runs whatever it is given: name the real program instead"
        ));
    }
    // A link to an interpreter (`/usr/bin/sh` -> `dash`) is the interpreter.
    if let Ok(real) = std::fs::canonicalize(program)
        && let Some(name) = refused(&real)
    {
        return Some(format!("leads to `{name}`, which runs whatever it is given"));
    }
    owned_by_root(program, enabled)
}

/// On Unix the program, after every link is resolved, must be a root file: a regular file owned by
/// root that group and others cannot write, in directories that are root's and that group and
/// others cannot write, all the way up to `/`. Otherwise someone else (the worker, as the owner's
/// user) could replace it, or a directory above it, and run anything as root. Not checked where
/// files have no owner (`platform::FILE_MODES`, Windows).
fn owned_by_root(program: &Path, enabled: bool) -> Option<String> {
    owned_by_root_in(program, enabled, |real| {
        program_walk_root(real, &|k| std::env::var_os(k))
    })
}

/// `owned_by_root` with `walk` naming, for the canonical program, the top the walk stops at and
/// the uid that stands for root there (tests).
fn owned_by_root_in(program: &Path, enabled: bool, walk: impl Fn(&Path) -> SystemRoot) -> Option<String> {
    if !platform::FILE_MODES {
        return None;
    }
    let real = match std::fs::canonicalize(program) {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return enabled.then(|| "does not exist (an enabled action needs its program installed)".to_owned());
        }
        Err(e) => return Some(format!("cannot be read: {e}")),
    };
    Trust::Root(walk(&real)).check(&real).map(|why| {
        format!(
            "is not safe: {why}; the program and every directory above it must be root's and writable by root \
             only, or someone else could replace it"
        )
    })
}

fn allowed_value(v: &str) -> bool {
    (1..=ALLOW_MAX).contains(&v.len())
        && v.starts_with(|c: char| c.is_ascii_alphanumeric())
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | ':' | '-'))
}

fn token(v: &str) -> bool {
    (1..=TOKEN_MAX).contains(&v.len())
        && v.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && v.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '+' | '-'))
}

/// sudoers gives `,`, `:`, `=` and `\` a meaning inside command arguments; the first three may
/// appear in a literal or an allow value and are escaped. `\` never reaches here.
fn sudoers_word(word: &str) -> String {
    word.chars().fold(String::with_capacity(word.len()), |mut out, c| {
        if matches!(c, ',' | ':' | '=') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

impl Action {
    /// The argv as written in the policy, `{param}`s included.
    #[must_use]
    pub fn display(&self) -> String {
        self.argv
            .iter()
            .map(|e| match e {
                Element::Literal(s) => s.clone(),
                Element::Param(p) => format!("{{{p}}}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The argv to run for `args` (`KEY=VALUE` pairs from `--arg`), each checked against its
    /// parameter. This is the one validation point for a worker's arguments.
    ///
    /// # Errors
    ///
    /// An unknown, repeated or missing parameter, or a value its parameter does not accept (one
    /// that starts with `-` never is).
    pub fn bind(&self, args: &[(String, String)]) -> Result<Vec<String>, String> {
        let mut given: BTreeMap<&str, &str> = BTreeMap::new();
        for (k, v) in args {
            let Some(param) = self.params.get(k) else {
                return Err(format!("unknown parameter `{}`", k.escape_debug()));
            };
            if given.insert(k, v).is_some() {
                return Err(format!("parameter `{k}` given twice"));
            }
            if v.starts_with('-') {
                return Err(format!(
                    "`{k}`: a value may not start with `-` (it would be read as an option)"
                ));
            }
            let ok = match param {
                Param::Allow(list) => list.iter().any(|a| a == v),
                Param::Token => token(v),
            };
            if !ok {
                return Err(match param {
                    Param::Allow(list) => format!("`{k}`: `{}` is not one of {}", v.escape_debug(), list.join(", ")),
                    Param::Token => format!(
                        "`{k}`: `{}` is not a token ([a-z0-9][a-z0-9._+-], 1 to {TOKEN_MAX})",
                        v.escape_debug()
                    ),
                });
            }
        }
        if let Some(missing) = self.params.keys().find(|p| !given.contains_key(p.as_str())) {
            return Err(format!("missing parameter `{missing}` (--arg {missing}=VALUE)"));
        }
        Ok(self
            .argv
            .iter()
            .map(|e| match e {
                Element::Literal(s) => s.clone(),
                Element::Param(p) => given[p.as_str()].to_owned(),
            })
            .collect())
    }

    /// The `sudoers.d` lines for `user`: one per combination of the allow lists, the exact argv.
    ///
    /// # Errors
    ///
    /// The action has a `token` parameter: sudoers can only match it with a wildcard, which would
    /// let `sudo -n` take any argument there, options included.
    pub fn sudoers_lines(&self, user: &str) -> Result<Vec<String>, String> {
        let mut lists: Vec<(&str, &[String])> = Vec::with_capacity(self.params.len());
        for (name, p) in &self.params {
            match p {
                Param::Allow(list) => lists.push((name, list)),
                Param::Token => {
                    return Err(format!(
                        "parameter `{name}` takes a pattern, and sudoers cannot express a pattern safely (a `*` \
                         there matches any text, options and spaces included); only `allow` lists produce \
                         sudoers lines"
                    ));
                }
            }
        }
        let total = lists.iter().map(|(_, l)| l.len()).product::<usize>();
        let mut lines = Vec::with_capacity(total);
        for n in 0..total {
            // Mixed-radix counting over the allow lists picks one value of each.
            let mut rest = n;
            let mut pick = BTreeMap::new();
            for (name, list) in lists.iter().rev() {
                pick.insert(*name, list[rest % list.len()].as_str());
                rest /= list.len();
            }
            let words: Vec<String> = self
                .argv
                .iter()
                .map(|e| match e {
                    Element::Literal(s) => sudoers_word(s),
                    Element::Param(p) => sudoers_word(pick[p.as_str()]),
                })
                .collect();
            // A command with no arguments in sudoers allows any arguments; `""` allows none.
            let command = if words.len() == 1 {
                format!("{} \"\"", words[0])
            } else {
                words.join(" ")
            };
            lines.push(format!("{user} ALL=(root) NOPASSWD: {command}"));
        }
        Ok(lines)
    }
}

/// Accepts `root:NAME` in a `run` or `run-deny` limit.
#[must_use]
pub fn limit_value(v: &str) -> bool {
    v.strip_prefix(LIMIT_PREFIX)
        .is_some_and(|n| n.parse::<ActionName>().is_ok())
}

/// Why the root action `name` may not run now, or `None` when it may: it must exist and be
/// enabled; `off` refuses; `profile` and `supervised` need an active profile that lists it in
/// `root_actions`; `auto` and `open` allow it. Then the owner's limits: `run-deny=root:NAME` removes
/// it, and a `run` limit that does not list `root:NAME` keeps it from running. Nothing here can make
/// an action run that the policy does not enable.
#[must_use]
pub fn refusal(
    policy: &Policy,
    name: &ActionName,
    mode: Mode,
    active: Option<&Active>,
    limits: &[Limit],
) -> Option<String> {
    let Some(action) = policy.root_actions.get(name) else {
        return Some(format!("there is no root action {name} in {}", policy.path.display()));
    };
    if !action.enabled {
        return Some(format!("root action {name} is disabled (enabled = false)"));
    }
    match mode {
        Mode::Off => return Some("mode off: no root action runs".to_owned()),
        Mode::Profile | Mode::Supervised => {
            let Some(a) = active else {
                return Some(format!(
                    "mode {mode}: no profile is active, and only an active profile's root_actions may run"
                ));
            };
            let listed = a
                .profile
                .parse()
                .ok()
                .and_then(|p| policy.profiles.get(&p))
                .is_some_and(|p| p.enabled && p.root_actions.iter().any(|r| r == name.as_str()));
            if !listed {
                return Some(format!(
                    "mode {mode}: the active profile {} does not list {name} in root_actions",
                    a.profile
                ));
            }
        }
        Mode::Auto | Mode::Open => {}
    }
    let value = format!("{LIMIT_PREFIX}{name}");
    limits.iter().find_map(|l| match l.kind {
        Kind::RunDeny if l.values.contains(&value) => Some(format!("limit {l} removes root action {name}")),
        Kind::Run if !l.values.contains(&value) => Some(format!("limit {l} does not list {value}")),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::tests::{BASIC, Fixture};

    fn with(f: &Fixture, actions: &str) -> Result<Policy, String> {
        f.load(&format!("{BASIC}\n{actions}")).map_err(|p| p.to_string())
    }

    const INSTALL: &str = r#"
[root.actions.pkg-install]
description = "install a package from the list"
enabled = true
argv = ["/usr/bin/true", "-S", "--needed", "--noconfirm", "{pkg}"]
params.pkg = { allow = ["htop", "git"] }
timeout_secs = 900
"#;

    /// The walk goes to `/` and through links: a root-owned program in a root-owned directory is
    /// still unsafe below a directory someone else may write, and a link in a safe directory is
    /// judged by where it leads. This test's uid stands for root.
    #[cfg(unix)]
    #[test]
    fn a_program_is_root_owned_all_the_way_up_and_through_links() {
        use std::os::unix::fs::MetadataExt;
        let f = Fixture::new("root-walk");
        let top = std::fs::canonicalize(&f.root).expect("canonical");
        let chmod = |p: &Path, m: u32| platform::set_mode(p, m).expect("chmod");
        let me = std::fs::metadata(&top).expect("top").uid();
        let root = SystemRoot::under(&top, me);
        let bin = top.join("opt/x/bin");
        std::fs::create_dir_all(&bin).expect("bin");
        let tool = bin.join("tool");
        std::fs::write(&tool, "#!/bin/sh\n").expect("tool");
        chmod(&tool, 0o755);
        for d in [top.as_path(), &top.join("opt"), &top.join("opt/x"), &bin] {
            chmod(d, 0o755);
        }
        assert_eq!(owned_by_root_in(&tool, true, |_| root.clone()), None);
        chmod(&top.join("opt"), 0o777);
        let why = owned_by_root_in(&tool, true, |_| root.clone()).expect("a writable directory two levels up");
        assert!(why.contains("is not safe") && why.contains("opt, above"), "{why}");
        chmod(&top.join("opt"), 0o755);
        let open = top.join("open");
        std::fs::create_dir_all(&open).expect("open");
        chmod(&open, 0o777);
        let real = open.join("real");
        std::fs::write(&real, "#!/bin/sh\n").expect("real");
        chmod(&real, 0o755);
        let link = bin.join("linked");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        let why = owned_by_root_in(&link, true, |_| root.clone()).expect("a link into a writable directory");
        assert!(why.contains("open, above"), "{why}");
        assert_eq!(
            owned_by_root_in(&bin.join("absent"), false, |_| root.clone()),
            None,
            "a disabled action's missing program"
        );
    }

    #[test]
    fn a_good_action_loads_with_defaults() {
        let f = Fixture::new("root-good");
        let p = with(
            &f,
            &format!(
                "{INSTALL}\n[root.actions.echo]\nargv = [\"/usr/bin/true\", \"{{word}}\"]\nparams.word = {{ pattern = \"token\" }}\n"
            ),
        )
        .expect("valid");
        let a = &p.root_actions[&"pkg-install".parse().expect("name")];
        assert!(a.enabled);
        assert_eq!(a.timeout_secs, 900);
        assert_eq!(a.max_output_bytes, DEFAULT_OUTPUT_BYTES);
        assert_eq!(a.display(), "/usr/bin/true -S --needed --noconfirm {pkg}");
        let e = &p.root_actions[&"echo".parse().expect("name")];
        assert!(!e.enabled, "disabled unless the owner says so");
        assert_eq!(e.timeout_secs, DEFAULT_TIMEOUT_SECS);
        assert_eq!(e.params["word"], Param::Token);
    }

    #[test]
    fn bad_actions_list_every_problem() {
        let f = Fixture::new("root-bad");
        let err = with(
            &f,
            r#"
[root.actions.Bad_Name]
argv = ["/usr/bin/true"]
[root.actions.shell]
argv = ["/bin/sh", "-c", "id"]
[root.actions.py]
argv = ["/usr/bin/python3.12", "x"]
[root.actions.rel]
argv = ["true"]
[root.actions.tmpl0]
argv = ["{prog}"]
params.prog = { allow = ["x"] }
[root.actions.partial]
argv = ["/usr/bin/true", "--pkg={pkg}"]
params.pkg = { allow = ["x"] }
[root.actions.undefined]
argv = ["/usr/bin/true", "{pkg}"]
[root.actions.unused]
argv = ["/usr/bin/true"]
params.pkg = { allow = ["x"] }
[root.actions.noparamkind]
argv = ["/usr/bin/true", "{pkg}"]
params.pkg = {}
[root.actions.both]
argv = ["/usr/bin/true", "{pkg}"]
params.pkg = { allow = ["x"], pattern = "token" }
[root.actions.regex]
argv = ["/usr/bin/true", "{pkg}"]
params.pkg = { pattern = "^[a-z]+$" }
[root.actions.meta]
argv = ["/usr/bin/true", "a;b", "x y", "*", "$HOME"]
[root.actions.badallow]
argv = ["/usr/bin/true", "{pkg}"]
params.pkg = { allow = ["-rf", "a b", ""] }
[root.actions.slow]
argv = ["/usr/bin/true"]
timeout_secs = 3601
max_output_bytes = 0
[root.actions.empty]
argv = []
[root.actions.envy]
argv = ["/usr/bin/env", "id"]
[root.actions.sudoer]
argv = ["/usr/bin/sudo", "id"]
"#,
        )
        .expect_err("invalid");
        for needle in [
            "[root.actions.Bad_Name]: `Bad_Name` is not a root action name",
            "[root.actions.shell]: argv[0] `/bin/sh` is `sh`",
            "[root.actions.py]: argv[0] `/usr/bin/python3.12` is `python3.12`",
            "[root.actions.rel]: argv[0] `true` must be an absolute path",
            "[root.actions.tmpl0]: argv[0] `{prog}` must be the program's absolute path",
            "[root.actions.partial]: argv[1] `--pkg={pkg}` has a `{param}` that is not the whole element",
            "[root.actions.undefined]: argv uses `{pkg}`, which params does not define",
            "[root.actions.unused]: params.pkg is not used in argv",
            "[root.actions.noparamkind]: params.pkg: needs `allow",
            "[root.actions.both]: params.pkg: give `allow` or `pattern`, not both",
            "[root.actions.regex]: params.pkg: pattern `^[a-z]+$` is not supported",
            "[root.actions.meta]: argv[1] `a;b` holds `;`",
            "[root.actions.meta]: argv[2] `x y` holds a blank",
            "[root.actions.meta]: argv[3] `*` holds `*`",
            "[root.actions.meta]: argv[4] `$HOME` holds `$`",
            "[root.actions.badallow]: params.pkg: allow value `-rf`",
            "[root.actions.slow]: timeout_secs must be 1 to 3600",
            "[root.actions.slow]: max_output_bytes must be 1 to",
            "[root.actions.empty]: argv is empty",
            "[root.actions.envy]: argv[0] `/usr/bin/env` is `env`",
            "[root.actions.sudoer]: argv[0] `/usr/bin/sudo` is `sudo`",
        ] {
            assert!(err.contains(needle), "missing {needle:?} in {err}");
        }
        assert!(
            !err.contains("[root.actions.shell]: argv[1]"),
            "`-c` is a plain literal: {err}"
        );
        assert!(
            with(&f, "[root.actions.x]\nargv = [\"/usr/bin/true\"]\nshell = true\n").is_err(),
            "unknown keys fail"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_program_the_worker_can_replace_is_refused() {
        let f = Fixture::new("root-owned");
        let mine = f.root.join("tool");
        std::fs::write(&mine, "#!/bin/sh\n").expect("tool");
        let err = with(&f, &format!("[root.actions.mine]\nargv = [\"{}\"]\n", mine.display()))
            .expect_err("user-owned program");
        assert!(err.contains("is not safe") && err.contains("not root (uid 0)"), "{err}");
        let missing = format!("[root.actions.gone]\nargv = [\"{}\"]\n", f.root.join("nope").display());
        assert!(
            with(&f, &missing).is_ok(),
            "a disabled action may name a program not installed yet"
        );
        let err = with(&f, &missing.replace("argv", "enabled = true\nargv")).expect_err("enabled");
        assert!(err.contains("does not exist"), "{err}");
    }

    #[test]
    fn profiles_may_only_list_defined_actions() {
        let f = Fixture::new("root-profile");
        let p = with(
            &f,
            &format!(
                "{INSTALL}\n[profiles.root]\ndescription = \"x\"\nenabled = true\nroot_actions = [\"pkg-install\"]\n"
            ),
        )
        .expect("valid");
        assert_eq!(p.profiles[&"root".parse().expect("name")].root_actions, ["pkg-install"]);
        let err = with(&f, "[profiles.root]\ndescription = \"x\"\nroot_actions = [\"ghost\"]\n").expect_err("ghost");
        assert!(
            err.contains("root_actions: `ghost` is not a [root.actions] name"),
            "{err}"
        );
    }

    fn action(f: &Fixture, text: &str) -> Policy {
        with(f, text).expect("valid")
    }

    #[test]
    fn bind_checks_every_argument() {
        let f = Fixture::new("root-bind");
        let p = action(
            &f,
            &format!(
                "{INSTALL}\n[root.actions.tok]\nargv = [\"/usr/bin/true\", \"{{name}}\"]\nparams.name = {{ pattern = \"token\" }}\n"
            ),
        );
        let a = &p.root_actions[&"pkg-install".parse().expect("name")];
        let arg = |k: &str, v: &str| vec![(k.to_owned(), v.to_owned())];
        assert_eq!(
            a.bind(&arg("pkg", "htop")).expect("htop"),
            ["/usr/bin/true", "-S", "--needed", "--noconfirm", "htop"]
        );
        for (args, needle) in [
            (arg("pkg", "vim"), "not one of htop, git"),
            (arg("pkg", "-rf"), "may not start with `-`"),
            (arg("pkg", "htop;id"), "not one of"),
            (arg("other", "x"), "unknown parameter `other`"),
            (Vec::new(), "missing parameter `pkg`"),
            (
                vec![
                    ("pkg".to_owned(), "htop".to_owned()),
                    ("pkg".to_owned(), "git".to_owned()),
                ],
                "given twice",
            ),
        ] {
            let err = a.bind(&args).expect_err("refused");
            assert!(err.contains(needle), "{args:?}: {err}");
        }
        let t = &p.root_actions[&"tok".parse().expect("name")];
        assert!(t.bind(&arg("name", "lib32-mesa_1.2+x")).is_ok());
        for bad in [
            "-x", "--help", "Upper", "a b", "a;b", "$(id)", "a/b", "../x", ".hidden", "", "a\nb",
        ] {
            assert!(t.bind(&arg("name", bad)).is_err(), "{bad:?}");
        }
        assert!(t.bind(&arg("name", &"a".repeat(65))).is_err(), "too long");
    }

    #[test]
    fn sudoers_lines_are_exact_and_patterns_get_none() {
        let f = Fixture::new("root-sudoers");
        let p = action(
            &f,
            &format!(
                "{INSTALL}\n[root.actions.bare]\nargv = [\"/usr/bin/true\"]\n\
                 [root.actions.eq]\nargv = [\"/usr/bin/true\", \"--color=never\", \"{{arch}}\", \"{{pkg}}\"]\n\
                 params.pkg = {{ allow = [\"a\", \"b\"] }}\nparams.arch = {{ allow = [\"x:i386\"] }}\n\
                 [root.actions.tok]\nargv = [\"/usr/bin/true\", \"{{name}}\"]\nparams.name = {{ pattern = \"token\" }}\n"
            ),
        );
        let lines = |n: &str| p.root_actions[&n.parse().expect("name")].sudoers_lines("me");
        assert_eq!(
            lines("pkg-install").expect("lines"),
            [
                "me ALL=(root) NOPASSWD: /usr/bin/true -S --needed --noconfirm htop",
                "me ALL=(root) NOPASSWD: /usr/bin/true -S --needed --noconfirm git",
            ]
        );
        assert_eq!(
            lines("bare").expect("bare"),
            ["me ALL=(root) NOPASSWD: /usr/bin/true \"\""],
            "no arguments allows none, not any"
        );
        assert_eq!(
            lines("eq").expect("eq"),
            [
                "me ALL=(root) NOPASSWD: /usr/bin/true --color\\=never x\\:i386 a",
                "me ALL=(root) NOPASSWD: /usr/bin/true --color\\=never x\\:i386 b",
            ]
        );
        assert!(lines("tok").expect_err("pattern").contains("cannot express a pattern"));
        let big: String = (0..17).map(|i| format!("\"v{i}\",")).collect();
        let err = with(
            &f,
            &format!(
                "[root.actions.big]\nargv = [\"/usr/bin/true\", \"{{a}}\", \"{{b}}\"]\nparams.a = {{ allow = [{big}] }}\nparams.b = {{ allow = [{big}] }}\n"
            ),
        )
        .expect_err("289 combinations");
        assert!(err.contains("more than 256"), "{err}");
    }

    fn active(profile: &str) -> Active {
        Active {
            job: "j1".to_owned(),
            profile: profile.to_owned(),
            from: "linux".to_owned(),
            from_role: Some("main".to_owned()),
            accepted_at: 0,
            expires_at: u64::MAX,
        }
    }

    #[test]
    fn modes_profiles_and_limits_gate_a_run() {
        let f = Fixture::new("root-gate");
        let p = action(
            &f,
            &format!(
                "{INSTALL}\n[profiles.root]\ndescription = \"x\"\nenabled = true\nroot_actions = [\"pkg-install\"]\n\
                 [root.actions.off]\nargv = [\"/usr/bin/true\"]\n"
            ),
        );
        let name: ActionName = "pkg-install".parse().expect("name");
        let listed = active("root");
        let other = active("workdir");
        // Columns: off, profile, supervised, auto, open.
        let modes = [Mode::Off, Mode::Profile, Mode::Supervised, Mode::Auto, Mode::Open];
        for (who, expected) in [
            (None, [false, false, false, true, true]),
            (Some(&listed), [false, true, true, true, true]),
            (Some(&other), [false, false, false, true, true]),
        ] {
            for (mode, want) in modes.iter().zip(expected) {
                let got = refusal(&p, &name, *mode, who, &[]);
                assert_eq!(got.is_none(), want, "{mode} {:?}: {got:?}", who.map(|a| &a.profile));
            }
        }
        let disabled: ActionName = "off".parse().expect("name");
        assert!(refusal(&p, &disabled, Mode::Open, None, &[]).is_some_and(|r| r.contains("disabled")));
        let ghost: ActionName = "ghost".parse().expect("name");
        assert!(refusal(&p, &ghost, Mode::Open, None, &[]).is_some());
        let limit = |s: &str| vec![s.parse::<Limit>().expect("limit")];
        assert!(
            refusal(&p, &name, Mode::Auto, None, &limit("run-deny=root:pkg-install"))
                .is_some_and(|r| r.contains("removes"))
        );
        assert!(refusal(&p, &name, Mode::Auto, None, &limit("run-deny=root:other")).is_none());
        assert!(refusal(&p, &name, Mode::Auto, None, &limit("run=cargo")).is_some());
        assert!(refusal(&p, &name, Mode::Auto, None, &limit("run=cargo,root:pkg-install")).is_none());
        // A limit never adds: a disabled action listed in `run` stays refused, and off stays off.
        assert!(refusal(&p, &disabled, Mode::Auto, None, &limit("run=root:off")).is_some());
        assert!(refusal(&p, &name, Mode::Off, None, &limit("run=root:pkg-install")).is_some());
        assert!(limit_value("root:pkg-install") && !limit_value("root:Bad") && !limit_value("root:"));
    }

    /// The commented action of `docs/policy-example.toml` validates once uncommented.
    #[test]
    fn the_commented_root_action_of_the_template_validates() {
        let f = Fixture::new("root-template");
        let text = super::super::TEMPLATE;
        let start = text.find("# [root.actions.pkg-install]").expect("example action");
        let block: String = text[start..]
            .lines()
            .take_while(|l| l.starts_with('#') && !l.trim_end().eq("#"))
            .map(|l| format!("{}\n", l.trim_start_matches('#').trim_start()))
            .collect();
        // The example names pacman, which this machine may lack: check it with a program every Linux has.
        let block = block.replace("/usr/bin/pacman", "/usr/bin/true");
        let p = with(&f, &block).expect("example validates");
        let a = &p.root_actions[&"pkg-install".parse().expect("name")];
        assert!(a.enabled);
        assert!(matches!(&a.params["pkg"], Param::Allow(l) if l.len() >= 2));
    }
}
