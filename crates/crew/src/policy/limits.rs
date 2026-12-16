//! Owner limits: restriction layers the owner stacks on top of any mode (`crew mode limit add`,
//! `crew mode set NAME --limit KIND=VALUE`, or a `[modes.NAME]` recipe of `policy.toml`). Every
//! mode is "allow everything" intersected with its layers, and a limit is one more layer, so a
//! limit can only tighten: it denies or lets a call pass, it never allows one. Two limits of the
//! same kind intersect (`fs-write=/a` and `fs-write=/b` leave only what is under both).
//!
//! This module holds the stored form and its validation, and the resolved form the hook checks
//! against. The checks per tool call live in `super::hook`.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::hook::{self, COMMAND_FIELDS, CREW_POLICY_SUBCOMMANDS, CREW_PROTOCOL, Call, KNOWN_TOOLS, collect_strings};
use super::paths::{self, Case};
use super::protected::{self, Flavor};
use super::{glob, shell};

/// Programs that reach the network on their own: denied in Bash while a `net` limit holds (a
/// tripwire; any other program may still connect).
pub const NET_PROGRAMS: &[&str] = &[
    "curl", "wget", "nc", "ncat", "netcat", "ssh", "scp", "sftp", "rsync", "ftp", "telnet", "socat",
];
/// `git` subcommands that talk to a remote.
pub const GIT_NET: &[&str] = &["clone", "fetch", "pull", "push", "ls-remote", "submodule", "remote"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// File tools may write only under these paths (none: no writes).
    FsWrite,
    /// File tools may read and search only under these paths (none: no reads).
    FsRead,
    /// File tools may not touch these paths; commands naming them are refused.
    FsDeny,
    /// Commands must be one plain argv whose program is one of these (none: no commands).
    Run,
    /// Commands may not run these programs, in any word position.
    RunDeny,
    /// Network: `none`, or only these `host:port`.
    Net,
    /// These tools are denied (names, `*` and `?` wildcards).
    ToolsDeny,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::FsWrite,
        Kind::FsRead,
        Kind::FsDeny,
        Kind::Run,
        Kind::RunDeny,
        Kind::Net,
        Kind::ToolsDeny,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::FsWrite => "fs-write",
            Kind::FsRead => "fs-read",
            Kind::FsDeny => "fs-deny",
            Kind::Run => "run",
            Kind::RunDeny => "run-deny",
            Kind::Net => "net",
            Kind::ToolsDeny => "tools-deny",
        }
    }
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s).ok_or_else(|| {
            format!(
                "unknown limit `{}`; kinds: fs-write, fs-read, fs-deny, run, run-deny, net, tools-deny",
                s.escape_debug()
            )
        })
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One limit as `mode.json` and the command line hold it. Only `Limit::new` and the checked
/// deserialisation in `super::mode` make one that is used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    pub kind: Kind,
    pub values: Vec<String>,
}

impl Limit {
    /// # Errors
    ///
    /// Values the kind does not take: a relative path, `..`, a wildcard in a path, a program that
    /// is neither absolute nor a bare name, a bad `host:port`, an empty list where one means nothing.
    pub fn new(kind: Kind, values: Vec<String>) -> Result<Self, String> {
        let limit = Self { kind, values };
        limit.validate()?;
        Ok(limit)
    }

    /// # Errors
    ///
    /// As `new`.
    pub fn validate(&self) -> Result<(), String> {
        let k = self.kind;
        let empty_means_nothing = matches!(k, Kind::FsWrite | Kind::FsRead | Kind::Run);
        if self.values.is_empty() && !empty_means_nothing {
            return Err(format!("{k} needs at least one value"));
        }
        // A control character (newline, ESC, NUL, DEL, C1) would let a value forge lines or escapes
        // where `crew mode show` prints it.
        if let Some(v) = self.values.iter().find(|v| v.chars().any(char::is_control)) {
            return Err(format!("{k}: `{}` holds a control character", v.escape_debug()));
        }
        for v in &self.values {
            let ok = match k {
                Kind::FsWrite | Kind::FsRead | Kind::FsDeny => plain_absolute(v),
                Kind::Run | Kind::RunDeny => plain_absolute(v) || bare_name(v) || super::root::limit_value(v),
                Kind::Net => (v == "none" && self.values.len() == 1) || super::host_port(v),
                Kind::ToolsDeny => {
                    !v.is_empty()
                        && v.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '*' | '?'))
                }
            };
            if !ok {
                return Err(match k {
                    Kind::FsWrite | Kind::FsRead | Kind::FsDeny => {
                        format!("{k}: `{v}` must be an absolute path without `..` or wildcards")
                    }
                    Kind::Run | Kind::RunDeny => {
                        format!("{k}: `{v}` must be an absolute path, a bare program name or root:ACTION")
                    }
                    Kind::Net => format!("net: `{v}` must be `none` alone, or host:port"),
                    Kind::ToolsDeny => format!("tools-deny: `{v}` is not a tool name (letters, digits, _ - * ?)"),
                });
            }
        }
        Ok(())
    }

    /// Whether `other` is the same limit, its values in any order.
    #[must_use]
    pub fn same(&self, other: &Limit) -> bool {
        let sorted = |l: &Limit| {
            let mut v = l.values.clone();
            v.sort();
            v
        };
        self.kind == other.kind && sorted(self) == sorted(other)
    }

    /// What the limit denies, in a line for `crew mode show`.
    #[must_use]
    pub fn describe(&self) -> String {
        let list = if self.values.is_empty() {
            "nothing".to_owned()
        } else {
            self.values.join(", ")
        };
        match self.kind {
            Kind::FsWrite => format!("file tools write only under {list}"),
            Kind::FsRead => format!("file tools read and search only under {list}"),
            Kind::FsDeny => format!("file tools never touch {list}; commands naming them are refused"),
            Kind::Run => format!("commands only as one plain argv running {list} (root:NAME: that root action)"),
            Kind::RunDeny => format!("commands never run {list} (root:NAME: that root action)"),
            Kind::Net if self.values == ["none"] => {
                "no network: WebFetch and WebSearch denied, curl, wget, ssh, git fetch... refused".to_owned()
            }
            Kind::Net => format!("WebFetch only to {list}; WebSearch denied, curl, wget, ssh, git fetch... refused"),
            Kind::ToolsDeny => format!("the tools {list} are denied"),
        }
    }
}

/// `KIND=VALUE[,VALUE...]`; an empty VALUE is the empty list (`fs-write=`: no writes).
impl FromStr for Limit {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let (kind, values) = s.split_once('=').ok_or_else(|| {
            format!(
                "`{}` is not KIND=VALUE (e.g. fs-write=/home/me/proj, net=none)",
                s.escape_debug()
            )
        })?;
        let values = values
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect();
        Limit::new(kind.parse()?, values)
    }
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}={}", self.kind, self.values.join(","))
    }
}

fn plain_absolute(v: &str) -> bool {
    let p = Path::new(v);
    p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir)) && !v.contains(['*', '?', '{', '['])
}

fn bare_name(v: &str) -> bool {
    !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+'))
        && v != "."
        && v != ".."
}

/// Paths resolved once, compared as `protected` compares them (folded where the file system
/// ignores case, Windows suffixes dropped).
pub struct Roots {
    folded: Vec<String>,
    case: Case,
    windows: bool,
}

impl Roots {
    #[must_use]
    pub fn new(values: &[String], flavor: Flavor) -> Self {
        let windows = matches!(flavor, Flavor::Windows);
        let case = if windows || crate::platform::FOLDS_CASE {
            Case::Insensitive
        } else {
            Case::Sensitive
        };
        let folded = values
            .iter()
            .map(|v| {
                let resolved = paths::resolve(Path::new(v)).map_or_else(|_| v.clone(), |r| r.as_str().to_owned());
                protected::clean(&resolved, case, windows)
            })
            .collect();
        Self { folded, case, windows }
    }

    /// The resolved, folded form of a path a tool names (relative to `cwd`).
    ///
    /// # Errors
    ///
    /// A path that cannot be resolved (`..`, a dangling link): where it lands cannot be told.
    pub fn target(&self, path: &str, cwd: &str) -> Result<String, String> {
        let full: PathBuf = Path::new(cwd).join(path);
        let r = paths::resolve(&full)?;
        Ok(protected::clean(r.as_str(), self.case, self.windows))
    }

    /// Whether `target` (from `target`) is one of the roots or under one.
    #[must_use]
    pub fn covers(&self, target: &str) -> bool {
        self.folded.iter().any(|root| protected::under(target, root))
    }

    /// A root that lies under `target`: a search there would reach it.
    #[must_use]
    pub fn inside(&self, target: &str) -> Option<&str> {
        self.folded
            .iter()
            .find(|root| protected::under(root, target))
            .map(String::as_str)
    }

    /// A root a command line names, as a whole path (a tripwire).
    #[must_use]
    pub fn named_in(&self, command: &str) -> Option<&str> {
        let text = protected::normalize_text(command, self.case, self.windows);
        self.folded
            .iter()
            .find(|root| protected::contains_word(&text, root))
            .map(String::as_str)
    }

    #[must_use]
    pub fn list(&self) -> String {
        if self.folded.is_empty() {
            "nothing".to_owned()
        } else {
            self.folded.join(", ")
        }
    }

    /// The case rule of these roots, for program names compared alongside.
    #[must_use]
    pub fn fold(&self, text: &str) -> String {
        protected::clean_text(text, self.case, self.windows)
    }
}

/// Programs named by a `run` or `run-deny` limit.
struct Programs {
    /// Bare names, folded, without `.exe`.
    names: Vec<String>,
    /// `root:NAME` entries: the root actions (`crew root run NAME`) the limit names.
    root_actions: Vec<String>,
    /// Absolute entries, resolved and folded.
    paths: Vec<String>,
    case: Case,
    windows: bool,
}

impl Programs {
    fn new(values: &[String], flavor: Flavor) -> Self {
        let roots = Roots::new(&[], flavor);
        let (case, windows) = (roots.case, roots.windows);
        let root_actions = values
            .iter()
            .filter_map(|v| v.strip_prefix(super::root::LIMIT_PREFIX))
            .map(str::to_owned)
            .collect();
        let values: Vec<&String> = values
            .iter()
            .filter(|v| !v.starts_with(super::root::LIMIT_PREFIX))
            .collect();
        let bare = |v: &&String| !Path::new(v.as_str()).is_absolute();
        let names = values
            .iter()
            .filter(|v| bare(v))
            .map(|v| program_key(v, case, windows))
            .collect();
        let paths = Roots::new(
            &values
                .iter()
                .filter(|v| !bare(v))
                .map(|v| (*v).clone())
                .collect::<Vec<_>>(),
            flavor,
        )
        .folded;
        Self {
            names,
            root_actions,
            paths,
            case,
            windows,
        }
    }

    /// Whether the program a command runs (`argv0`, from `cwd`) is one of these: a bare `argv0` by
    /// its name, or by the file `PATH` finds for it; a path by the file it resolves to.
    fn runs(&self, argv0: &str, cwd: &str) -> bool {
        let has_dir = argv0.contains('/') || (self.windows && argv0.contains('\\'));
        if !has_dir && self.names.contains(&program_key(argv0, self.case, self.windows)) {
            return true;
        }
        if self.paths.is_empty() {
            return false;
        }
        let file = if has_dir {
            Some(Path::new(cwd).join(argv0))
        } else {
            on_path(argv0, self.windows)
        };
        file.and_then(|f| paths::resolve(&f).ok())
            .map(|r| protected::clean(r.as_str(), self.case, self.windows))
            .is_some_and(|r| self.paths.contains(&r))
    }

    /// The names a deny list catches in any word: bare entries and the file names of paths.
    fn deny_names(&self) -> Vec<String> {
        let mut names = self.names.clone();
        names.extend(
            self.paths
                .iter()
                .map(|p| program_key(p.rsplit('/').next().unwrap_or(p), self.case, self.windows)),
        );
        names
    }
}

fn program_key(word: &str, case: Case, windows: bool) -> String {
    let name = protected::clean_text(protected::program_name(word), case, windows);
    name.strip_suffix(".exe").map(str::to_owned).unwrap_or(name)
}

/// The file the shell would run for a bare program name.
fn on_path(name: &str, windows: bool) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .find_map(|dir| {
            let plain = dir.join(name);
            if plain.is_file() {
                return Some(plain);
            }
            let exe = dir.join(format!("{name}.exe"));
            (windows && exe.is_file()).then_some(exe)
        })
}

enum Rule {
    FsWrite(Roots),
    FsRead(Roots),
    FsDeny(Roots),
    Run(Programs),
    RunDeny {
        names: Vec<String>,
        root_actions: Vec<String>,
        case: Case,
        windows: bool,
    },
    /// `allowed` `None`: no network at all. `windows`: a backslash in a command is a separator,
    /// so `C:\Git\cmd\git.exe fetch` names `git` (on Unix it is an escape and dropped).
    Net {
        allowed: Option<Vec<String>>,
        windows: bool,
    },
    ToolsDeny(Vec<String>),
}

/// A limit ready to judge tool calls: one restriction layer of the hook.
pub struct Layer {
    limit: Limit,
    rule: Rule,
}

/// What a call reads or writes through its fields, as the hook sees it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Touch {
    Read,
    Write,
    Both,
}

impl Touch {
    fn reads(self) -> bool {
        self != Touch::Write
    }

    fn writes(self) -> bool {
        self != Touch::Read
    }
}

impl Layer {
    #[must_use]
    pub fn new(limit: &Limit, flavor: Flavor) -> Self {
        let rule = match limit.kind {
            Kind::FsWrite => Rule::FsWrite(Roots::new(&limit.values, flavor)),
            Kind::FsRead => Rule::FsRead(Roots::new(&limit.values, flavor)),
            Kind::FsDeny => Rule::FsDeny(Roots::new(&limit.values, flavor)),
            Kind::Run => Rule::Run(Programs::new(&limit.values, flavor)),
            Kind::RunDeny => {
                let p = Programs::new(&limit.values, flavor);
                Rule::RunDeny {
                    names: p.deny_names(),
                    root_actions: p.root_actions,
                    case: p.case,
                    windows: p.windows,
                }
            }
            Kind::Net => Rule::Net {
                allowed: (limit.values != ["none"])
                    .then(|| limit.values.iter().map(|v| v.to_ascii_lowercase()).collect()),
                windows: matches!(flavor, Flavor::Windows),
            },
            Kind::ToolsDeny => Rule::ToolsDeny(limit.values.clone()),
        };
        Self {
            limit: limit.clone(),
            rule,
        }
    }

    #[must_use]
    pub fn limit(&self) -> &Limit {
        &self.limit
    }

    /// Why this limit denies the call, or `None` when it lets it pass (it never allows).
    pub(super) fn deny(&self, c: &Call, crew_exe: Option<&str>) -> Option<String> {
        let field = |name: &str| c.input.get(name).and_then(Value::as_str);
        let commands: Vec<&str> = COMMAND_FIELDS.iter().filter_map(|f| field(f)).collect();
        let files: Vec<&str> = ["file_path", "notebook_path"].iter().filter_map(|f| field(f)).collect();
        let touch = match c.tool {
            "Read" | "Glob" | "Grep" => Touch::Read,
            "Write" => Touch::Write,
            _ => Touch::Both,
        };
        let search = matches!(c.tool, "Glob" | "Grep");
        let unknown = !KNOWN_TOOLS.contains(&c.tool);
        let strings = || {
            let mut out = Vec::new();
            if unknown {
                for (key, value) in c.input {
                    out.push(key.as_str());
                    collect_strings(value, &mut out);
                }
            }
            out
        };
        let file_tool = matches!(c.tool, "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit");
        match &self.rule {
            Rule::FsWrite(roots) => {
                if touch.writes() {
                    if file_tool && files.is_empty() {
                        return Some("the tool input names no path".to_owned());
                    }
                    for f in &files {
                        if let Some(why) = outside(roots, f, c.cwd, "writes") {
                            return Some(why);
                        }
                    }
                }
                if unknown && let Some(why) = unknown_paths(roots, c, &strings(), "writes") {
                    return Some(why);
                }
                commands.iter().find_map(|cmd| command_writes(roots, cmd, c.cwd))
            }
            Rule::FsRead(roots) => {
                if touch.reads() {
                    if file_tool && files.is_empty() {
                        return Some("the tool input names no path".to_owned());
                    }
                    for f in &files {
                        if let Some(why) = outside(roots, f, c.cwd, "reads") {
                            return Some(why);
                        }
                    }
                }
                if search {
                    let starts = match search_starts(c) {
                        Ok(s) => s,
                        Err(e) => return Some(e),
                    };
                    for start in starts {
                        if let Some(why) = outside(roots, &start, c.cwd, "searches") {
                            return Some(why);
                        }
                    }
                }
                if unknown && let Some(why) = unknown_paths(roots, c, &strings(), "reads") {
                    return Some(why);
                }
                commands.iter().find_map(|cmd| command_reads(roots, cmd, c.cwd))
            }
            Rule::FsDeny(roots) => {
                for f in &files {
                    match roots.target(f, c.cwd) {
                        Ok(t) if roots.covers(&t) => return Some(format!("{t} is denied")),
                        Ok(_) => {}
                        Err(e) => return Some(e),
                    }
                }
                let mut starts = if search {
                    match search_starts(c) {
                        Ok(s) => s,
                        Err(e) => return Some(e),
                    }
                } else {
                    Vec::new()
                };
                if !search && let Some(p) = field("path") {
                    starts.push(p.to_owned());
                }
                for start in &starts {
                    match roots.target(start, c.cwd) {
                        Ok(t) if roots.covers(&t) => return Some(format!("{t} is denied")),
                        Ok(t) => {
                            if let Some(r) = roots.inside(&t) {
                                return Some(format!("searching {t} would reach the denied {r}"));
                            }
                        }
                        Err(e) => return Some(e),
                    }
                }
                for text in commands.iter().copied().chain(strings()) {
                    if let Some(r) = roots.named_in(text) {
                        return Some(format!("the input names the denied {r}"));
                    }
                }
                if !commands.is_empty()
                    && let Ok(t) = roots.target(c.cwd, "/")
                    && roots.covers(&t)
                {
                    return Some(format!("commands may not run from the denied {t}"));
                }
                if unknown {
                    return unknown_paths_inside(roots, c, &strings());
                }
                None
            }
            Rule::Run(programs) => {
                if c.tool == "Bash" && commands.is_empty() {
                    return Some("the Bash call has no command".to_owned());
                }
                commands
                    .iter()
                    .find_map(|cmd| run_allowed(programs, cmd, c.cwd, crew_exe))
            }
            Rule::RunDeny {
                names,
                root_actions,
                case,
                windows,
            } => commands.iter().find_map(|cmd| {
                let text = protected::normalize_text(cmd, *case, *windows);
                let words = protected::words(&text);
                // `crew root run NAME`, in any position: a tripwire; `crew root run` checks it exactly.
                let root = words.windows(3).find_map(|w| {
                    (w[0] == "root" && w[1] == "run" && root_actions.iter().any(|a| a == w[2]))
                        .then(|| format!("the command runs root action {}", w[2]))
                });
                root.or_else(|| {
                    words
                        .into_iter()
                        .map(|w| program_key(w, *case, *windows))
                        .find(|n| names.contains(n))
                        .map(|n| format!("the command runs {n}"))
                })
            }),
            Rule::Net { allowed, windows } => {
                if c.tool == "WebSearch" {
                    return Some("WebSearch reaches hosts no limit can name".to_owned());
                }
                if c.tool == "WebFetch" {
                    return reach(allowed.as_deref(), field("url").unwrap_or_default());
                }
                if let Some(why) = commands.iter().find_map(|cmd| net_command(cmd, *windows)) {
                    return Some(why);
                }
                strings()
                    .into_iter()
                    .filter(|s| s.contains("://"))
                    .find_map(|s| reach(allowed.as_deref(), s.trim()))
            }
            Rule::ToolsDeny(patterns) => patterns
                .iter()
                .find(|p| glob::matches(p, c.tool))
                .map(|p| format!("the tool {} is denied ({p})", c.tool)),
        }
    }
}

/// Why `path` (from `cwd`) is outside `roots`, which a tool `what`.
fn outside(roots: &Roots, path: &str, cwd: &str, what: &str) -> Option<String> {
    match roots.target(path, cwd) {
        Ok(t) if roots.covers(&t) => None,
        Ok(t) => Some(format!("{t} is outside {} where the worker {what}", roots.list())),
        Err(e) => Some(e),
    }
}

/// Where Glob or Grep starts reading: its `path` (or the cwd) and the plain part of an absolute
/// pattern.
///
/// # Errors
///
/// `..` in a pattern: the search may climb anywhere.
fn search_starts(c: &Call) -> Result<Vec<String>, String> {
    let field = |name: &str| c.input.get(name).and_then(Value::as_str);
    let mut out = vec![field("path").unwrap_or(c.cwd).to_owned()];
    let patterns = [field("pattern").filter(|_| c.tool == "Glob"), field("glob")];
    for pattern in patterns.into_iter().flatten() {
        if pattern.contains("..") {
            return Err(format!("glob `{pattern}` may not climb with `..`"));
        }
        if Path::new(pattern).is_absolute() || pattern.starts_with('/') {
            let plain: Vec<&str> = pattern.split('/').take_while(|p| !glob::is_pattern(p)).collect();
            out.push(format!("{}/", plain.join("/")));
        }
    }
    Ok(out)
}

/// An unknown or MCP tool: its `path` field and every absolute path among its strings must lie
/// inside the roots, since what the tool does with them cannot be told.
fn unknown_paths(roots: &Roots, c: &Call, strings: &[&str], what: &str) -> Option<String> {
    let path = c.input.get("path").and_then(Value::as_str);
    path.into_iter()
        .chain(strings.iter().copied().filter(|s| is_absolute_text(s)))
        .find_map(|p| outside(roots, p.trim(), c.cwd, what))
}

fn unknown_paths_inside(roots: &Roots, c: &Call, strings: &[&str]) -> Option<String> {
    strings
        .iter()
        .filter(|s| is_absolute_text(s))
        .find_map(|p| match roots.target(p.trim(), c.cwd) {
            Ok(t) if roots.covers(&t) => Some(format!("{t} is denied")),
            Ok(_) => None,
            Err(e) => Some(e),
        })
}

fn is_absolute_text(s: &str) -> bool {
    !s.contains('\n') && (Path::new(s.trim()).is_absolute() || s.starts_with('/'))
}

/// The words of a command line that are absolute paths, home-relative paths or variables a
/// path may hide behind. `/dev/null` is no file.
fn path_words(text: &str) -> impl Iterator<Item = &str> {
    protected::words(text)
        .into_iter()
        .filter(|w| *w != "/dev/null" && (w.starts_with(['/', '~', '$', '%']) || w.chars().nth(1) == Some(':')))
}

/// The `fs-write` tripwire for a command line: when it looks like it writes (a redirection, `cp`,
/// `rm`, `tee`, `sed -i`...), every path it names and its working directory must lie inside the
/// roots. Best effort on the text, like the protected set's scan.
fn command_writes(roots: &Roots, command: &str, cwd: &str) -> Option<String> {
    let text = protected::normalize_text(command, roots.case, roots.windows);
    let quiet = text
        .replace(">&", " ")
        .replace(">/dev/null", " ")
        .replace("> /dev/null", " ");
    let words = protected::words(&quiet);
    if !protected::writes(&quiet, &words) {
        return None;
    }
    if roots.folded.is_empty() {
        return Some("the command looks like it writes a file, and no writes are allowed".to_owned());
    }
    if let Some(w) = path_words(&quiet).find(|w| !roots_cover_word(roots, w)) {
        return Some(format!("the command writes and names {w}, outside {}", roots.list()));
    }
    outside(roots, cwd, "/", "writes").map(|why| format!("the command looks like it writes from its cwd: {why}"))
}

/// The `fs-read` tripwire: every path a command line names, and its working directory, must lie
/// inside the roots.
fn command_reads(roots: &Roots, command: &str, cwd: &str) -> Option<String> {
    let text = protected::normalize_text(command, roots.case, roots.windows);
    if let Some(w) = path_words(&text).find(|w| !roots_cover_word(roots, w)) {
        return Some(format!(
            "the command names {w}, outside {} where the worker reads",
            roots.list()
        ));
    }
    outside(roots, cwd, "/", "reads").map(|why| format!("the command runs from its cwd: {why}"))
}

fn roots_cover_word(roots: &Roots, word: &str) -> bool {
    Path::new(word).is_absolute() && roots.target(word, "/").is_ok_and(|t| roots.covers(&t))
}

/// The `run` limit for one command line: a plain argv (no shell syntax, no variables in front)
/// whose program is listed; the worker's `crew` protocol always passes.
fn run_allowed(programs: &Programs, command: &str, cwd: &str, crew_exe: Option<&str>) -> Option<String> {
    let argv = match shell::parse(command) {
        Ok(a) => a,
        Err(e) => return Some(format!("only one plain command may run: {e}")),
    };
    if let Some((var, _)) = argv.env.first() {
        return Some(format!(
            "only one plain command may run, without setting {var} in front"
        ));
    }
    let program = argv.args[0].as_str();
    let is_crew = program == "crew" || program == "crew.exe" || Some(program) == crew_exe;
    let sub = argv.args.get(1).map(String::as_str);
    let next = argv.args.get(2).map(String::as_str);
    let protocol = match sub {
        Some("policy") => next.is_some_and(|n| CREW_POLICY_SUBCOMMANDS.contains(&n)),
        Some("mode") => protected::mode_tightens_or_reads(&argv.args[2..]),
        // A root action runs under a `run` limit only when the limit names it, `run=root:NAME`.
        Some("root") if next == Some("run") => argv
            .args
            .get(3)
            .is_some_and(|name| programs.root_actions.contains(name)),
        Some(s) => CREW_PROTOCOL.contains(&s),
        None => true,
    };
    if is_crew && protocol {
        return None;
    }
    (!programs.runs(program, cwd)).then(|| format!("`{program}` is not a program this limit lets run"))
}

/// The `net` tripwire for a command line: programs that connect on their own, and `git`'s remote
/// subcommands.
fn net_command(command: &str, windows: bool) -> Option<String> {
    let text = protected::normalize_text(command, Case::Insensitive, windows);
    let words = protected::words(&text);
    if let Some(w) = words
        .iter()
        .map(|w| program_key(w, Case::Insensitive, windows))
        .find(|n| NET_PROGRAMS.contains(&n.as_str()))
    {
        return Some(format!("the command runs {w}, which reaches the network"));
    }
    let git = words
        .iter()
        .any(|w| program_key(w, Case::Insensitive, windows) == "git");
    words
        .iter()
        .find(|w| git && GIT_NET.contains(w))
        .map(|w| format!("`git {w}` reaches the network"))
}

/// Whether a URL may be reached under the net limit (`None`: no network at all).
fn reach(allowed: Option<&[String]>, url: &str) -> Option<String> {
    let Some(allowed) = allowed else {
        return Some(format!("no network: {url}"));
    };
    match hook::host_port(url) {
        Some(hp) if allowed.contains(&hp.to_ascii_lowercase()) => None,
        Some(hp) => Some(format!("{hp} is not among {}", allowed.join(", "))),
        None => Some(format!("cannot tell which host `{url}` reaches")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_validate() {
        let l: Limit = "fs-write=/home/me/proj, /tmp".parse().expect("fs-write");
        assert_eq!(l.values, ["/home/me/proj", "/tmp"]);
        assert_eq!(l.to_string(), "fs-write=/home/me/proj,/tmp");
        assert_eq!(
            "fs-write=".parse::<Limit>().expect("no writes").values,
            Vec::<String>::new()
        );
        assert!("net=none".parse::<Limit>().is_ok());
        assert!("net=crates.io:443,github.com:443".parse::<Limit>().is_ok());
        assert!("run=cargo,/usr/bin/git".parse::<Limit>().is_ok());
        assert!("tools-deny=WebSearch,mcp__*".parse::<Limit>().is_ok());
        assert!("run-deny=root:pkg-install".parse::<Limit>().is_ok());
        assert!("run=cargo,root:pkg-install".parse::<Limit>().is_ok());
        for bad in [
            "fs-write=relative",
            "fs-read=/a/../b",
            "fs-deny=",
            "fs-deny=/x/*",
            "run=./x",
            "run=../bin/x",
            "run-deny=",
            "net=",
            "net=none,x.org:443",
            "net=example.org",
            "tools-deny=a b",
            "run-deny=root:Bad_Name",
            "run-deny=root:",
            "fs-deny=root:x",
            "nope=x",
            "fs-write",
        ] {
            assert!(bad.parse::<Limit>().is_err(), "{bad}");
        }
        let a: Limit = "net=a.b:1,c.d:2".parse().expect("a");
        let b: Limit = "net=c.d:2,a.b:1".parse().expect("b");
        assert!(a.same(&b));
        assert!(a.describe().contains("a.b:1"));
    }

    use serde_json::json;

    use crate::policy::hook::{Layers, Verdict, evaluate_layers};
    use crate::policy::mode::Mode;

    /// A work tree: `proj/src/a.rs`, `outside/secret`, `proj/link` -> `outside`, `bin/tool` and
    /// `bin/alias` -> `tool`.
    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("crew-limits-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["proj/src", "outside", "bin"] {
                std::fs::create_dir_all(dir.join(d)).expect("dir");
            }
            std::fs::write(dir.join("proj/src/a.rs"), "").expect("a.rs");
            std::fs::write(dir.join("outside/secret"), "").expect("secret");
            std::fs::write(dir.join("bin/tool"), "").expect("tool");
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(dir.join("outside"), dir.join("proj/link")).expect("link");
                std::os::unix::fs::symlink(dir.join("bin/tool"), dir.join("bin/alias")).expect("alias");
            }
            Self(std::fs::canonicalize(&dir).expect("canonical"))
        }

        fn p(&self, rel: &str) -> String {
            self.0.join(rel).to_string_lossy().into_owned()
        }

        fn judge(&self, limits: &[String], flavor: Flavor, tool: &str, input: serde_json::Value) -> Verdict {
            self.judge_in(limits, flavor, tool, input, &self.p("proj"))
        }

        fn judge_in(
            &self,
            limits: &[String],
            flavor: Flavor,
            tool: &str,
            input: serde_json::Value,
            cwd: &str,
        ) -> Verdict {
            let limits: Vec<Limit> = limits.iter().map(|l| l.parse().expect("limit")).collect();
            let layers = Layers::allow_all("ok").with_limits(Mode::Auto, &limits, flavor);
            let stdin = json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input, "cwd": cwd});
            evaluate_layers(&stdin.to_string(), &layers, Some("/opt/crew/crew")).verdict
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn denied(v: &Verdict) -> bool {
        matches!(v, Verdict::Deny(why) if why.starts_with("limit "))
    }

    fn check(t: &Tree, limits: &[String], flavor: Flavor, cases: &[(&str, serde_json::Value, bool)]) {
        for (tool, input, deny) in cases {
            let v = t.judge(limits, flavor, tool, input.clone());
            assert_eq!(denied(&v), *deny, "{limits:?} {tool} {input}: {v:?}");
            if !deny {
                assert!(matches!(v, Verdict::Allow { .. }), "{v:?}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_limits_per_tool() {
        let t = Tree::new("fs");
        let (proj, out) = (t.p("proj"), t.p("outside"));
        let write = vec![format!("fs-write={proj}")];
        check(
            &t,
            &write,
            Flavor::Unix,
            &[
                ("Write", json!({"file_path": t.p("proj/new.rs")}), false),
                ("Edit", json!({"file_path": "src/a.rs"}), false),
                ("Write", json!({"file_path": t.p("outside/x")}), true),
                ("Write", json!({"file_path": t.p("proj/link/x")}), true),
                ("Write", json!({"file_path": format!("{proj}/../outside/x")}), true),
                ("Write", json!({"content": "no path"}), true),
                ("Read", json!({"file_path": t.p("outside/secret")}), false),
                ("Bash", json!({"command": "ls /"}), false),
                ("Bash", json!({"command": format!("cp src/a.rs {proj}/b.rs")}), false),
                ("Bash", json!({"command": format!("echo hi > {out}/x")}), true),
                ("Bash", json!({"command": "cargo test 2>&1 >/dev/null"}), false),
                ("mcp__x__save", json!({"path": t.p("outside/x")}), true),
                ("mcp__x__save", json!({"path": t.p("proj/x")}), false),
            ],
        );
        let v = t.judge_in(&write, Flavor::Unix, "Bash", json!({"command": "rm x"}), &out);
        assert!(denied(&v), "a write from a cwd outside: {v:?}");

        let none = vec!["fs-write=".to_owned()];
        check(
            &t,
            &none,
            Flavor::Unix,
            &[
                ("Write", json!({"file_path": t.p("proj/x")}), true),
                ("Bash", json!({"command": "sed -i s/a/b/ src/a.rs"}), true),
                ("Bash", json!({"command": "grep -r x src"}), false),
                ("Read", json!({"file_path": t.p("proj/src/a.rs")}), false),
            ],
        );

        let read = vec![format!("fs-read={proj}")];
        check(
            &t,
            &read,
            Flavor::Unix,
            &[
                ("Read", json!({"file_path": "src/a.rs"}), false),
                ("Read", json!({"file_path": t.p("outside/secret")}), true),
                ("Read", json!({"file_path": t.p("proj/link/secret")}), true),
                ("Edit", json!({"file_path": t.p("outside/secret")}), true),
                ("Grep", json!({"pattern": "x", "path": t.p("proj/src")}), false),
                ("Grep", json!({"pattern": "x", "path": t.p("")}), true),
                ("Glob", json!({"pattern": "../outside/*"}), true),
                ("Glob", json!({"pattern": format!("{out}/*")}), true),
                ("Glob", json!({"pattern": "**/*.rs"}), false),
                ("Bash", json!({"command": "cat /etc/passwd"}), true),
                ("Bash", json!({"command": "cat ~/.bashrc"}), true),
                ("Bash", json!({"command": "cat src/a.rs"}), false),
                ("WebFetch", json!({"url": "https://example.org/"}), false),
            ],
        );

        let deny = vec![format!("fs-deny={out}")];
        check(
            &t,
            &deny,
            Flavor::Unix,
            &[
                ("Read", json!({"file_path": t.p("outside/secret")}), true),
                ("Read", json!({"file_path": t.p("proj/link/secret")}), true),
                ("Write", json!({"file_path": t.p("proj/x")}), false),
                ("Grep", json!({"pattern": "x", "path": t.p("")}), true),
                ("Grep", json!({"pattern": "x"}), false),
                ("Bash", json!({"command": format!("cat '{out}/secret'")}), true),
                ("Bash", json!({"command": "cargo build"}), false),
                ("mcp__x__y", json!({"file": t.p("outside/secret")}), true),
            ],
        );
        let v = t.judge_in(&deny, Flavor::Unix, "Bash", json!({"command": "ls"}), &out);
        assert!(denied(&v), "a command from inside a denied place: {v:?}");
    }

    #[test]
    fn windows_paths_compare_without_case() {
        let t = Tree::new("win");
        let write = vec![format!("fs-write={}", t.p("proj"))];
        let upper = format!("{}/PROJ/Src/new.rs.", t.p(""));
        let v = t.judge(&write, Flavor::Windows, "Write", json!({"file_path": upper}));
        assert!(matches!(v, Verdict::Allow { .. }), "{v:?}");
        let v = t.judge(&write, Flavor::Unix, "Write", json!({"file_path": upper}));
        assert!(denied(&v), "case counts on Linux: {v:?}");
        let deny = vec![format!("fs-deny={}", t.p("outside"))];
        let v = t.judge(
            &deny,
            Flavor::Windows,
            "Read",
            json!({"file_path": format!("{}/OUTSIDE/secret", t.p(""))}),
        );
        assert!(denied(&v), "{v:?}");
        let v = t.judge(
            &["run-deny=sudo".to_owned()],
            Flavor::Windows,
            "Bash",
            json!({"command": "SUDO.EXE ls"}),
        );
        assert!(denied(&v), "{v:?}");
    }

    #[cfg(unix)]
    #[test]
    fn run_limits() {
        let t = Tree::new("run");
        let run = vec![format!("run=cargo,{}", t.p("bin/tool"))];
        check(
            &t,
            &run,
            Flavor::Unix,
            &[
                ("Bash", json!({"command": "cargo test --workspace"}), false),
                ("Bash", json!({"command": "cargo test; rm -rf /"}), true),
                ("Bash", json!({"command": "cargo test | tee log"}), true),
                ("Bash", json!({"command": "RUSTFLAGS=x cargo build"}), true),
                ("Bash", json!({"command": "/tmp/evil/cargo build"}), true),
                ("Bash", json!({"command": t.p("bin/tool")}), false),
                ("Bash", json!({"command": t.p("bin/alias")}), false),
                ("Bash", json!({"command": "git status"}), true),
                ("Bash", json!({"command": "crew inbox"}), false),
                ("Bash", json!({"command": "/opt/crew/crew result j1 done"}), false),
                ("Bash", json!({"command": "crew policy init"}), true),
                ("Bash", json!({"command": "crew mode set open --for 1h"}), true),
                ("Bash", json!({"command": "crew mode limit apply j7"}), false),
                ("Bash", json!({"command": "crew mode limit remove net"}), true),
                ("Bash", json!({"command": "crew root list"}), false),
                ("Bash", json!({"command": "crew root run pkg --arg pkg=htop"}), true),
                ("Bash", json!({}), true),
                ("Read", json!({"file_path": t.p("proj/src/a.rs")}), false),
            ],
        );
        check(
            &t,
            &["run=".to_owned()],
            Flavor::Unix,
            &[
                ("Bash", json!({"command": "ls"}), true),
                ("Bash", json!({"command": "crew whoami"}), false),
                ("PowerShell", json!({"command": "Get-ChildItem"}), true),
            ],
        );
        check(
            &t,
            &["run-deny=sudo,/usr/bin/docker".to_owned()],
            Flavor::Unix,
            &[
                ("Bash", json!({"command": "sudo ls"}), true),
                ("Bash", json!({"command": "echo x | /usr/local/bin/sudo tee /x"}), true),
                ("Bash", json!({"command": "eval 'docker ps'"}), true),
                ("Bash", json!({"command": "ls -la"}), false),
            ],
        );
        check(
            &t,
            &["run=cargo,root:pkg".to_owned(), "run-deny=root:other".to_owned()],
            Flavor::Unix,
            &[
                ("Bash", json!({"command": "crew root run pkg --arg pkg=htop"}), false),
                ("Bash", json!({"command": "crew root run other"}), true),
                ("Bash", json!({"command": "crew root run third"}), true),
                ("Bash", json!({"command": "root"}), true),
            ],
        );
    }

    #[test]
    fn net_and_tools_limits() {
        let t = Tree::new("net");
        check(
            &t,
            &["net=none".to_owned()],
            Flavor::Unix,
            &[
                ("WebFetch", json!({"url": "https://example.org/"}), true),
                ("WebSearch", json!({"query": "rust"}), true),
                ("Bash", json!({"command": "curl https://example.org"}), true),
                ("Bash", json!({"command": "cd x && git fetch origin"}), true),
                ("Bash", json!({"command": "git status"}), false),
                ("Bash", json!({"command": "cargo build"}), false),
                ("mcp__crewwire__crewwire_inbox", json!({}), false),
            ],
        );
        check(
            &t,
            &["net=example.org:443".to_owned()],
            Flavor::Unix,
            &[
                ("WebFetch", json!({"url": "https://example.org/a"}), false),
                ("WebFetch", json!({"url": "https://EXAMPLE.org/a"}), false),
                ("WebFetch", json!({"url": "http://example.org/a"}), true),
                ("WebFetch", json!({"url": "https://other.org/"}), true),
                ("WebSearch", json!({"query": "rust"}), true),
                ("mcp__web__get", json!({"target": "https://other.org/x"}), true),
                ("mcp__web__get", json!({"target": "https://example.org/x"}), false),
            ],
        );
        check(
            &t,
            &["tools-deny=WebSearch,mcp__github__*".to_owned()],
            Flavor::Unix,
            &[
                ("WebSearch", json!({"query": "rust"}), true),
                ("mcp__github__create_issue", json!({}), true),
                ("mcp__gitlab__x", json!({}), false),
                ("Read", json!({"file_path": t.p("proj/src/a.rs")}), false),
            ],
        );
    }

    #[test]
    fn stacking_order_does_not_matter_and_off_adds_nothing() {
        let t = Tree::new("stack");
        let all = [
            format!("fs-write={}", t.p("proj")),
            "net=none".to_owned(),
            "run-deny=sudo".to_owned(),
            "tools-deny=Agent".to_owned(),
        ];
        let calls = [
            ("Write", json!({"file_path": t.p("proj/x")})),
            ("Write", json!({"file_path": t.p("outside/x")})),
            ("WebFetch", json!({"url": "https://example.org/"})),
            ("Bash", json!({"command": "sudo ls"})),
            ("Bash", json!({"command": "ls"})),
            ("Agent", json!({"prompt": "x"})),
        ];
        let mut reversed = all.clone();
        reversed.reverse();
        for (tool, input) in &calls {
            let a = t.judge(&all, Flavor::Unix, tool, input.clone());
            let b = t.judge(&reversed, Flavor::Unix, tool, input.clone());
            assert_eq!(a.name(), b.name(), "{tool} {input}");
            // Each limit alone denies no more than all of them.
            for one in &all {
                let v = t.judge(std::slice::from_ref(one), Flavor::Unix, tool, input.clone());
                assert!(!denied(&v) || denied(&a), "{one} denies {tool} but the stack does not");
            }
        }
        let limits = vec!["net=none".parse::<Limit>().expect("net")];
        let layers = Layers::allow_all("off would deny itself").with_limits(Mode::Off, &limits, Flavor::Unix);
        let stdin = json!({"hook_event_name": "PreToolUse", "tool_name": "WebSearch", "tool_input": {}, "cwd": "/"});
        let v = evaluate_layers(&stdin.to_string(), &layers, None).verdict;
        assert!(matches!(v, Verdict::Allow { .. }), "off takes no limit layer: {v:?}");
    }

    #[test]
    fn roots_compare_resolved_and_without_case_on_windows() {
        let unix = Roots::new(&["/srv/Proj".to_owned()], Flavor::Unix);
        assert!(unix.covers("/srv/Proj/a"));
        assert!(!unix.covers("/srv/proj/a"));
        assert!(!unix.covers("/srv/Project"));
        let win = Roots::new(&["/srv/Proj".to_owned()], Flavor::Windows);
        assert!(win.covers(&protected::clean("/SRV/proj/A.", Case::Insensitive, true)));
        assert_eq!(win.inside("/srv"), Some("/srv/proj"));
        assert_eq!(unix.named_in("cat /srv/Proj/x"), Some("/srv/Proj"));
    }
}
