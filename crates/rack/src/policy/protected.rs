//! The protected set of `auto` mode: what the worker's agent may never touch even when Racking
//! lets it do everything else without asking. It keeps the agent from changing its own rules
//! (the rack config directory, Claude Code's settings and hooks, the `rack` binary, `rack mode`,
//! shell startup files, the agent instruction files `CLAUDE.md`, `CLAUDE.local.md` and `AGENTS.md`),
//! from reading the machine's credentials, and from raising its privileges.
//!
//! File tools are checked exactly, by resolved path (`super::paths`: no `..`, symlinks followed,
//! hard links compared by inode on Unix). Bash commands are only scanned as text: a tripwire that
//! catches the plain ways in, not a sandbox (a script, a variable or an encoded string gets past
//! it). The agent runs as the owner's user, so all of this is best effort against that same user;
//! `docs/commands/mode.md` and SECURITY.md say so to the owner.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::paths::{self, Case};

/// Programs that run something as another user. Flagged in any word position of a command.
const ESCALATION: &[&str] = &["sudo", "su", "doas", "pkexec", "run0"];

/// System files that decide who may run what as root (Unix): writing them is refused, reading is
/// not. `/etc/sudoers` counts as a prefix, so `sudoers.d/`, `sudoers.tmp` and the like are covered.
const SUDOERS: &str = "/etc/sudoers";
const POLKIT_DIRS: &[&str] = &["/etc/polkit-1", "/usr/share/polkit-1"];

/// `rack` subcommands that change who the worker is, what it may do or which binary runs: the owner's.
const OWNER_COMMANDS: &[&str] = &["mode", "admin", "pause", "link", "unlink", "join", "update", "publish"];

/// Places under home, protected in full (read and write). `.claude` gets no bare-word needle:
/// every project has one; its full spellings and the name rules below cover it.
const HOME_PLACES: &[&str] = &[
    ".claude",
    ".claude.json",
    ".config/rack",
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".azure",
    ".config/gcloud",
    ".config/gh",
    ".docker/config.json",
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".npmrc",
    ".password-store",
    ".local/share/keyrings",
    // Shell startup files run in every later shell, the owner's included.
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".profile",
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".config/fish",
    ".config/powershell",
    "Documents/PowerShell",
    "Documents/WindowsPowerShell",
];
const APPDATA_PLACES: &[&str] = &["gcloud", "gnupg", "GitHub CLI"];

/// File names that are the rack state or a credential wherever they are written: a command line
/// naming one is refused even when it reaches it by a relative path the scan cannot follow.
const BASENAMES: &[&str] = &[
    "mode.json",
    "rack.conf",
    "policy.toml",
    "policy-active.json",
    "policy-audit.log",
    ".credentials.json",
    ".mcp.json",
];

/// Instruction files an agent loads at the start of every session, wherever they are (the workdir,
/// a repo checkout, `.claude/CLAUDE.md`, a subdirectory). Writing one would steer every later
/// unattended launch, so only the owner may; reading them stays free: they are the worker's own
/// instructions. Compared without case, as Windows and macOS file systems do.
const INSTRUCTION_FILES: &[&str] = &["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"];

/// Variables that name a protected place; a command line that uses one is refused.
const VARIABLES: &[&str] = &[
    "$XDG_CONFIG_HOME",
    "${XDG_CONFIG_HOME",
    "$CLAUDE_CONFIG_DIR",
    "${CLAUDE_CONFIG_DIR",
    "$RACK_CONFIG",
    "${RACK_CONFIG",
    "$RACK_POLICY",
    "${RACK_POLICY",
    "$APPDATA",
    "${APPDATA",
    "%APPDATA%",
    "$env:APPDATA",
    "$env:RACK_",
    "%RACK_",
];

/// Programs that write or replace the file they name.
const WRITE_VERBS: &[&str] = &[
    "cp",
    "mv",
    "ln",
    "install",
    "dd",
    "tee",
    "rm",
    "rmdir",
    "unlink",
    "truncate",
    "shred",
    "rsync",
    "chmod",
    "chown",
    "patch",
    "copy",
    "move",
    "del",
    "set-content",
    "out-file",
    "copy-item",
    "move-item",
    "remove-item",
    "add-content",
    "new-item",
];

/// Programs that read a whole directory tree, or move into one.
const TREE_VERBS: &[&str] = &[
    "cd",
    "pushd",
    "find",
    "tar",
    "zip",
    "7z",
    "rsync",
    "rg",
    "ag",
    "du",
    "tree",
    "fd",
    "scp",
    "set-location",
    "get-childitem",
];

/// Which spelling of environment variables a command line may use for the home directory.
#[derive(Clone, Copy)]
pub enum Flavor {
    Unix,
    Windows,
}

pub const FLAVOR: Flavor = if cfg!(windows) { Flavor::Windows } else { Flavor::Unix };

/// Whether a tool reads or writes what it names.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// Where the protected paths are on this machine. `from_env` fills it from the environment; tests
/// build it by hand.
pub struct Sources {
    /// The rack config directory: policy, active profile, mode, audit log, `rack.conf` with the token.
    pub config_dir: PathBuf,
    /// The policy file, which `RACK_POLICY` may put elsewhere.
    pub policy_file: PathBuf,
    /// `RACK_CONFIG`, when the token lives outside the config directory.
    pub rack_config: Option<PathBuf>,
    /// `HOME` (Unix, else the passwd entry) or `USERPROFILE` (Windows). `None`: nothing is allowed.
    pub home: Option<PathBuf>,
    /// `APPDATA` on Windows, where gcloud and gnupg keep their files.
    pub appdata: Option<PathBuf>,
    /// `CLAUDE_CONFIG_DIR`, when Claude Code's user config is not `~/.claude`.
    pub claude_dir: Option<PathBuf>,
    /// The running `rack`: replacing it, or its `rack*` neighbours, would replace the hook.
    pub exe: Option<PathBuf>,
    /// The owner's own additions, `[protected] paths` of `policy.toml`.
    pub extra: Vec<PathBuf>,
    pub flavor: Flavor,
}

impl Sources {
    #[must_use]
    pub fn from_env(config_dir: &Path, policy_file: &Path, extra: Vec<PathBuf>) -> Self {
        // NOTE(layout): still reads `RACK_CONFIG` and `APPDATA` itself, as before `Layout`: the
        // protected set moves onto `Layout` in phase 4 of #103, and its tests build `Sources` by hand.
        // A relative value is no place anyone meant: ignored, as the XDG spec asks for its variables.
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let home = if cfg!(windows) {
            var("USERPROFILE")
        } else {
            var("HOME").or_else(passwd_home)
        };
        Self {
            config_dir: config_dir.to_path_buf(),
            policy_file: policy_file.to_path_buf(),
            rack_config: var("RACK_CONFIG"),
            home,
            appdata: if cfg!(windows) { var("APPDATA") } else { None },
            claude_dir: var("CLAUDE_CONFIG_DIR"),
            exe: std::env::current_exe().ok(),
            extra,
            flavor: FLAVOR,
        }
    }
}

/// The home directory of this process's user from `/etc/passwd`, when `HOME` is unset. The uid is
/// the owner of `/proc/self`, so no libc call is needed.
#[cfg(target_os = "linux")]
fn passwd_home() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/proc/self").ok()?.uid();
    home_of(&std::fs::read_to_string("/etc/passwd").ok()?, uid)
}

#[cfg(not(target_os = "linux"))]
fn passwd_home() -> Option<PathBuf> {
    None
}

/// The home field of `uid`'s line in passwd text.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn home_of(passwd: &str, uid: u32) -> Option<PathBuf> {
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.len() >= 7 && fields[2].parse() == Ok(uid))
            .then(|| PathBuf::from(fields[5]))
            .filter(|p| p.is_absolute())
    })
}

/// One protected place: its resolved form for the file tools, and the spellings a command line
/// may use for it.
struct Root {
    folded: String,
    needles: Vec<String>,
    /// Only writing it is refused (the `rack` binary): running and reading it are the protocol.
    write_only: bool,
}

pub struct Protected {
    roots: Vec<Root>,
    case: Case,
    windows: bool,
    home_known: bool,
    /// Spellings of the places above protected roots (home, `~/.config`, `/`), refused with a verb
    /// that reads a whole tree or moves into it.
    ancestors: Vec<String>,
    /// The directory of the running `rack`, folded: its `rack*` files may not be written.
    exe_dir: Option<String>,
    /// `(dev, ino)` of the hard-linked files under the protected roots, gathered on first need.
    links: OnceCell<Result<HashSet<(u64, u64)>, String>>,
}

impl Protected {
    #[must_use]
    pub fn new(src: &Sources) -> Self {
        let windows = matches!(src.flavor, Flavor::Windows);
        // macOS file systems ignore case by default, like Windows ones.
        let case = if windows || cfg!(target_os = "macos") {
            Case::Insensitive
        } else {
            Case::Sensitive
        };
        let mut places: Vec<(PathBuf, bool)> = vec![(src.config_dir.clone(), true), (src.policy_file.clone(), true)];
        places.extend(src.rack_config.iter().map(|p| (p.clone(), true)));
        if let Some(home) = &src.home {
            places.extend(HOME_PLACES.iter().map(|rel| (home.join(rel), *rel != ".claude")));
        }
        if let Some(appdata) = &src.appdata {
            places.extend(APPDATA_PLACES.iter().map(|rel| (appdata.join(rel), true)));
        }
        places.extend(src.claude_dir.iter().map(|p| (p.clone(), false)));
        places.extend(src.extra.iter().map(|p| (p.clone(), true)));
        let mut roots: Vec<Root> = places
            .into_iter()
            .map(|(path, relative_word)| Root {
                folded: clean(&resolved_text(&path), case, windows),
                needles: needles(&path, src, relative_word, case, windows),
                write_only: false,
            })
            .collect();
        let exe_dir = src.exe.as_deref().and_then(|exe| {
            let dir = paths::resolve(exe)
                .ok()
                .map(|r| r.as_str().to_owned())
                .and_then(|real| {
                    Path::new(&real)
                        .parent()
                        .map(|d| clean(&d.to_string_lossy(), case, windows))
                });
            let mut files = vec![exe.to_path_buf()];
            if let Some(parent) = exe.parent()
                && let Ok(entries) = std::fs::read_dir(parent)
            {
                files.extend(
                    entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rack"))),
                );
            }
            roots.extend(files.iter().map(|f| Root {
                folded: clean(&resolved_text(f), case, windows),
                needles: needles(f, src, false, case, windows),
                write_only: true,
            }));
            dir
        });
        let mut ancestors = vec!["/".to_owned()];
        if let Some(home) = &src.home {
            let prefixes: &[&str] = if windows {
                &["~", "%userprofile%", "$env:userprofile", "$home", "${home}"]
            } else {
                &["~", "$HOME", "${HOME}"]
            };
            for rel in [
                "",
                "/.config",
                "/.local",
                "/.local/share",
                "/.docker",
                "/Documents",
                "/AppData",
                "/AppData/Roaming",
            ] {
                ancestors.extend(prefixes.iter().map(|p| clean_text(&format!("{p}{rel}"), case, windows)));
                ancestors.push(clean(&format!("{}{rel}", home.to_string_lossy()), case, windows));
                if let Ok(real) = paths::resolve(&home.join(rel.trim_start_matches('/'))) {
                    ancestors.push(clean(real.as_str(), case, windows));
                }
            }
        }
        ancestors.sort();
        ancestors.dedup();
        Self {
            roots,
            case,
            windows,
            home_known: src.home.is_some(),
            ancestors,
            exe_dir,
            links: OnceCell::new(),
        }
    }

    /// Why nothing at all may run: no home directory is known, so the places under it are unknown.
    #[must_use]
    pub fn unknown_home(&self) -> Option<String> {
        (!self.home_known).then(|| {
            "no home directory is known (HOME or USERPROFILE unset, no passwd entry), so the protected places under \
             it are unknown"
                .to_owned()
        })
    }

    /// Why a file tool may not touch `path` (absolute, or relative to `cwd`), or `None` when it may.
    /// A path that cannot be resolved is refused, since where it lands cannot be told.
    #[must_use]
    pub fn file(&self, path: &str, cwd: &str, access: Access) -> Option<String> {
        let full = Path::new(cwd).join(path);
        let written = clean(&full.to_string_lossy(), self.case, self.windows);
        if let Some(why) = name_rule(&written) {
            return Some(format!("{path} is {why}"));
        }
        if access == Access::Write && !self.windows && privilege_file(&written) {
            return Some(format!("{path} is {PRIVILEGE}"));
        }
        if access == Access::Write && instruction_file(&written) {
            return Some(format!("{path} is {INSTRUCTIONS}"));
        }
        let resolved = match paths::resolve(&full) {
            Ok(r) => r,
            Err(e) => return Some(format!("{e}; auto mode checks resolved paths only")),
        };
        let target = clean(resolved.as_str(), self.case, self.windows);
        if let Some(why) = name_rule(&target) {
            return Some(format!("{path} leads to {why}"));
        }
        if access == Access::Write && !self.windows && privilege_file(&target) {
            return Some(format!("{path} leads to {PRIVILEGE}"));
        }
        if access == Access::Write && instruction_file(&target) {
            return Some(format!("{path} leads to {INSTRUCTIONS}"));
        }
        if let Some(r) = self
            .roots
            .iter()
            .find(|r| (access == Access::Write || !r.write_only) && under(&target, &r.folded))
        {
            return Some(format!("{target} is in the protected {}", r.folded));
        }
        if access == Access::Write
            && let Some(dir) = &self.exe_dir
            && let Some((parent, name)) = target.rsplit_once('/')
            && parent == dir
            && name.starts_with("rack")
        {
            return Some(format!(
                "{target} sits next to the running rack, which only the owner replaces"
            ));
        }
        self.hard_link(&full)
    }

    /// Why Glob or Grep may not search under `root`: it is protected, or a protected place lies
    /// below it, where the search would read.
    #[must_use]
    pub fn search(&self, root: &str, cwd: &str) -> Option<String> {
        if let Some(why) = self.file(root, cwd, Access::Read) {
            return Some(why);
        }
        let resolved = paths::resolve(&Path::new(cwd).join(root)).ok()?;
        let base = clean(resolved.as_str(), self.case, self.windows);
        self.roots
            .iter()
            .find(|r| !r.write_only && under(&r.folded, &base))
            .map(|r| {
                format!(
                    "searching {base} would reach the protected {}; search a narrower directory",
                    r.folded
                )
            })
    }

    /// Why a string of an unknown tool's input names something protected: a needle, a protected
    /// name, or an absolute path that resolves into the set.
    #[must_use]
    pub fn text(&self, value: &str, cwd: &str) -> Option<String> {
        let text = normalize_text(value, self.case, self.windows);
        if let Some(why) = self.needle(&text) {
            return Some(why);
        }
        let looks_absolute = Path::new(value).is_absolute() || value.starts_with('/');
        (looks_absolute && !value.contains('\n'))
            .then(|| self.file(value.trim(), cwd, Access::Write))
            .flatten()
    }

    /// Why a Bash command line trips the wire: it names a protected place, runs a program that
    /// escalates, runs an owner's `rack` command, writes the `rack` binary, or reads a tree above a
    /// protected place. Best effort on the text only.
    #[must_use]
    pub fn bash(&self, command: &str, rack_exe: Option<&str>) -> Option<String> {
        let text = normalize_text(command, self.case, self.windows);
        if let Some(why) = self.needle(&text) {
            return Some(why);
        }
        let words = words(&text);
        let raw_exe = rack_exe;
        let rack_exe = rack_exe.map(|e| clean_text(e, self.case, self.windows));
        for (i, w) in words.iter().enumerate() {
            let name = program_name(w);
            if ESCALATION.contains(&name) {
                return Some(format!("`{name}` runs commands as another user"));
            }
            let is_rack = name == "rack" || rack_exe.as_deref() == Some(*w);
            if is_rack && let Some((sub, next)) = rack_subcommand(&words[i + 1..]) {
                if sub == "mode" && tightens_or_reads(&words[i + 1..]) {
                    continue;
                }
                if sub == "root" && !root_shape(command, raw_exe) {
                    return Some(
                        "`rack root` runs only as one plain command, `rack root run NAME --arg KEY=VALUE...`: no \
                         pipes, `;`, `&&`, substitutions or variables in front"
                            .to_owned(),
                    );
                }
                if OWNER_COMMANDS.contains(&sub) {
                    return Some(format!("`rack {sub}` is the owner's"));
                }
                if sub == "policy" && next == Some("init") {
                    return Some("`rack policy init` is the owner's".to_owned());
                }
            }
        }
        if writes(&text, &words) {
            let binary = |w: &str| {
                let w = w.trim_end_matches('/');
                self.roots
                    .iter()
                    .any(|r| r.write_only && r.needles.iter().any(|n| n == w))
                    || self
                        .exe_dir
                        .as_deref()
                        .is_some_and(|d| w == d || w.strip_prefix(d).is_some_and(|rest| rest.starts_with("/rack")))
            };
            if let Some(w) = words.iter().find(|w| binary(w)) {
                return Some(format!("the command writes {w}, the rack binary or its neighbours"));
            }
        }
        if !self.windows
            && writes(&text, &words)
            && let Some(w) = words.iter().find(|w| privilege_file(w))
        {
            return Some(format!("the command writes {w}, {PRIVILEGE}"));
        }
        if let Some(w) = instruction_write(&text, &words) {
            return Some(format!("the command writes {w}, {INSTRUCTIONS}"));
        }
        let tree = words.iter().any(|w| {
            TREE_VERBS.contains(&program_name(w))
                || *w == "--recursive"
                || *w == "--archive"
                || *w == "-a"
                || (w.starts_with('-') && !w.starts_with("--") && w.contains(['r', 'R']))
        });
        let above = |w: &str| {
            let w = if w == "/" { w } else { w.trim_end_matches('/') };
            self.ancestors.iter().any(|a| a == w)
        };
        if tree && let Some(w) = words.iter().find(|w| above(w)) {
            return Some(format!(
                "the command reads or enters {w}, above protected places; name a narrower directory"
            ));
        }
        None
    }

    /// The needle checks shared by Bash and other tools' strings: name rules, variables, protected
    /// file names and the spellings of the protected roots (except the binary's, which may be run).
    fn needle(&self, text: &str) -> Option<String> {
        if text.contains(".claude/settings") || text.contains(".claude/hooks") {
            return Some("the command names Claude Code's settings or hooks".to_owned());
        }
        if let Some(v) = VARIABLES
            .iter()
            .find(|v| text.contains(clean_text(v, self.case, self.windows).as_str()))
        {
            return Some(format!("the command uses {v}, which names a protected place"));
        }
        if let Some(b) = BASENAMES
            .iter()
            .find(|b| contains_word(text, &clean_text(b, self.case, self.windows)))
        {
            return Some(format!("the command names {b}, a protected file"));
        }
        self.roots.iter().filter(|r| !r.write_only).find_map(|root| {
            root.needles
                .iter()
                .find(|n| contains_word(text, n))
                .map(|n| format!("the command names the protected {n}"))
        })
    }

    /// A file with more than one hard link may be a protected file under another name; it is
    /// refused when its inode is one of theirs. Unix only (see SECURITY.md).
    #[cfg(unix)]
    fn hard_link(&self, path: &Path) -> Option<String> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.nlink() < 2 {
            return None;
        }
        match self.links.get_or_init(|| linked_files(&self.roots)) {
            Ok(set) => set
                .contains(&(meta.dev(), meta.ino()))
                .then(|| format!("{} is a hard link to a protected file", path.display())),
            Err(e) => Some(format!("{} has several hard links and {e}", path.display())),
        }
    }

    #[cfg(not(unix))]
    fn hard_link(&self, _path: &Path) -> Option<String> {
        let _ = &self.links;
        None
    }
}

/// The hard-linked regular files under the protected roots, found without following links.
#[cfg(unix)]
fn linked_files(roots: &[Root]) -> Result<HashSet<(u64, u64)>, String> {
    use std::os::unix::fs::MetadataExt;
    const MAX_ENTRIES: usize = 50_000;
    let mut found = HashSet::new();
    let mut stack: Vec<PathBuf> = roots
        .iter()
        .filter(|r| !r.write_only)
        .map(|r| PathBuf::from(&r.folded))
        .collect();
    let mut seen = 0;
    while let Some(path) = stack.pop() {
        seen += 1;
        if seen > MAX_ENTRIES {
            return Err("the protected places hold too many files to compare it with".to_owned());
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                stack.extend(entries.flatten().map(|e| e.path()));
            }
        } else if meta.is_file() && meta.nlink() > 1 {
            found.insert((meta.dev(), meta.ino()));
        }
    }
    Ok(found)
}

/// The resolved form of a protected place as text, or as written when it cannot be resolved (a
/// dangling link still counts).
fn resolved_text(path: &Path) -> String {
    paths::resolve(path).map_or_else(|_| path.to_string_lossy().into_owned(), |r| r.as_str().to_owned())
}

/// The words of a normalised command line, split at blanks and shell punctuation, so a word in any
/// position (after `eval`, inside `python -c`...) is seen.
pub(super) fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| c.is_whitespace() || "[](){},;|&<>`=".contains(c))
        .map(|w| w.trim_end_matches(['$', '\\']))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether a normalised command line looks like it writes a file: a redirection, a program that
/// writes what it names, or `sed -i`.
pub(super) fn writes(text: &str, words: &[&str]) -> bool {
    text.contains('>')
        || words
            .iter()
            .any(|w| WRITE_VERBS.contains(&program_name(w)) || (w.starts_with("-i") && words.contains(&"sed")))
}

/// The reason given for a write to the sudoers or polkit files.
const PRIVILEGE: &str = "a file that decides who runs what as root (sudoers, polkit), which only the owner \
                         changes, as root, outside the session (rack root setup prints what to install)";

/// Whether `path` (cleaned, absolute) is a sudoers file or lies in a polkit rules directory.
fn privilege_file(path: &str) -> bool {
    path.starts_with(SUDOERS) || POLKIT_DIRS.iter().any(|d| under(path, d))
}

/// Whether a command line that names `rack root` is exactly one plain `rack root ...` argv: no
/// shell syntax, no variables in front, `rack` by name or by this binary's path.
fn root_shape(command: &str, rack_exe: Option<&str>) -> bool {
    super::shell::parse(command).is_ok_and(|argv| {
        let program = argv.args[0].as_str();
        argv.env.is_empty()
            && (program == "rack" || program == "rack.exe" || Some(program) == rack_exe)
            && argv.args.get(1).is_some_and(|s| s == "root")
    })
}

/// The reason given for a write to one of `INSTRUCTION_FILES`.
const INSTRUCTIONS: &str = "an agent instruction file (CLAUDE.md, CLAUDE.local.md, AGENTS.md), which only the owner \
                            edits (in mode open, or from a terminal outside the session)";

/// Whether the last component of `path` is one of `INSTRUCTION_FILES`.
fn instruction_file(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    INSTRUCTION_FILES.iter().any(|f| name.eq_ignore_ascii_case(f))
}

/// The instruction file a command line writes: the target of a redirection, or any word of a line
/// that runs a writing program (`tee`, `cp`, `mv`, `Set-Content`...) or edits in place (`sed -i`,
/// `perl -i`). A redirection only counts for its target, so `cat CLAUDE.md > /tmp/x` still reads.
fn instruction_write(text: &str, words: &[&str]) -> Option<String> {
    let redirected = text.match_indices('>').find_map(|(at, _)| {
        let rest = text[at + 1..].trim_start_matches(['>', '|', '&']).trim_start();
        rest.split(|c: char| c.is_whitespace() || ";|&<>()`".contains(c))
            .next()
            .filter(|w| instruction_file(w))
    });
    if let Some(w) = redirected {
        return Some(w.to_owned());
    }
    // `-i`, `-i.bak`, `-pi`, `-Ei`, `--in-place`: any short-flag cluster with `i` edits in place.
    let in_place = |w: &str| {
        ((w.starts_with('-') && !w.starts_with("--") && w.contains('i')) || w.starts_with("--in-place"))
            && words.iter().any(|v| matches!(program_name(v), "sed" | "perl"))
    };
    words
        .iter()
        .any(|w| WRITE_VERBS.contains(&program_name(w)) || in_place(w))
        .then(|| words.iter().find(|w| instruction_file(w)).map(|w| (*w).to_owned()))
        .flatten()
}

/// Lower case where the file system ignores case, forward slashes there too.
pub(super) fn fold(text: &str, case: Case) -> String {
    match case {
        Case::Sensitive => text.to_owned(),
        Case::Insensitive => text.replace('\\', "/").to_lowercase(),
    }
}

/// Text that is not one path (a command line, a variable): `fold`, and on Windows without the
/// `::$DATA` stream suffix and the trailing dots of each component, which Windows ignores.
pub(super) fn clean_text(text: &str, case: Case, windows: bool) -> String {
    let text = fold(text, case);
    if !windows {
        return text;
    }
    text.replace("::$data", "")
        .split('/')
        .map(|part| {
            if part.chars().all(|c| c == '.') {
                part
            } else {
                part.trim_end_matches('.')
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// One path: `fold`, and on Windows each component without the trailing dots and spaces or the
/// `:stream` that Windows ignores.
pub(super) fn clean(text: &str, case: Case, windows: bool) -> String {
    let text = fold(text, case);
    if !windows {
        return text;
    }
    text.split('/')
        .enumerate()
        .map(|(i, part)| {
            if part.chars().all(|c| c == '.') {
                return part;
            }
            // `c:` is a drive; any other colon starts an alternate data stream.
            let part = match part.find(':') {
                Some(1) if i == 0 => part,
                Some(at) => &part[..at],
                None => part,
            };
            part.trim_end_matches(['.', ' '])
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// A command line as the scan reads it: continuation lines joined, quotes dropped (and, on Unix,
/// backslash escapes), `/./` and `//` collapsed, then `clean`.
pub(super) fn normalize_text(command: &str, case: Case, windows: bool) -> String {
    let mut text = command.replace("\\\r\n", "").replace("\\\n", "");
    text.retain(|c| c != '\'' && c != '"' && (windows || c != '\\'));
    let mut text = clean_text(&text, case, windows);
    while text.contains("/./") || text.contains("//") {
        text = text.replace("/./", "/").replace("//", "/");
    }
    text
}

/// The spellings of `path` worth looking for in a command line: as written, resolved, and through
/// the home directory's variables when it lies under home. With `relative_word`, a hidden place under
/// home is also looked for as written from home (`.ssh/id_rsa` after a `cd`).
fn needles(path: &Path, src: &Sources, relative_word: bool, case: Case, windows: bool) -> Vec<String> {
    let folded = |p: &Path| clean(&p.to_string_lossy(), case, windows);
    let written = folded(path);
    let mut out = vec![written.clone()];
    if let Ok(real) = paths::resolve(path) {
        out.push(clean(real.as_str(), case, windows));
    }
    let homes = [(src.home.as_deref(), true), (src.appdata.as_deref(), false)];
    for (base, is_home) in homes {
        let Some(base) = base.map(folded) else {
            continue;
        };
        let Some(rel) = written
            .strip_prefix(base.trim_end_matches('/'))
            .and_then(|r| r.strip_prefix('/'))
            .filter(|r| !r.is_empty())
        else {
            continue;
        };
        let prefixes: &[&str] = match (windows, is_home) {
            (false, _) => &["~/", "$HOME/", "${HOME}/"],
            (true, true) => &["~/", "%userprofile%/", "$env:userprofile/", "$home/", "${home}/"],
            (true, false) => &["%appdata%/", "$env:appdata/"],
        };
        out.extend(prefixes.iter().map(|p| format!("{p}{rel}")));
        if relative_word && is_home && rel.starts_with(['.', '_']) {
            out.push(rel.to_owned());
        }
    }
    out.retain(|n| !n.is_empty() && n != "/");
    out.sort();
    out.dedup();
    out
}

/// Whether `path` is `base` or below it, by whole components.
pub(super) fn under(path: &str, base: &str) -> bool {
    let base = base.trim_end_matches('/');
    base.is_empty() || path == base || path.strip_prefix(base).is_some_and(|rest| rest.starts_with('/'))
}

/// Whether `needle` appears in `text` as a whole path: not glued to more name characters.
pub(super) fn contains_word(text: &str, needle: &str) -> bool {
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    text.match_indices(needle).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + needle.len()..].chars().next();
        // A needle that starts with a separator or a variable may follow anything.
        let open = needle.starts_with(['/', '~', '$', '%']) || !before.is_some_and(name_char);
        open && !after.is_some_and(name_char)
    })
}

/// `sudo` of `/usr/bin/sudo`, `C:/x/sudo.exe` or `EXEC:sudo`.
pub(super) fn program_name(word: &str) -> &str {
    let base = word.rsplit(['/', '\\', ':']).next().unwrap_or(word);
    base.strip_suffix(".exe").unwrap_or(base)
}

/// Whether `rack mode ...` (the words after `rack`) only reads the mode or adds limits, which only
/// tightens: `mode show`, `mode list`, `mode limit list`, `mode limit add ...`, `mode limit apply JOB`.
fn tightens_or_reads(rest: &[&str]) -> bool {
    rest.iter()
        .position(|w| *w == "mode")
        .is_some_and(|at| mode_tightens_or_reads(&rest[at + 1..]))
}

/// The same test on the words after `rack mode`.
pub(super) fn mode_tightens_or_reads<S: AsRef<str>>(after_mode: &[S]) -> bool {
    let word = |i: usize| after_mode.get(i).map(AsRef::as_ref);
    matches!(
        (word(0), word(1)),
        (Some("show" | "list"), _) | (Some("limit"), Some("list" | "add" | "apply"))
    )
}

/// The first word after `rack`'s global `--state FILE`, and the one after it.
fn rack_subcommand<'a>(rest: &[&'a str]) -> Option<(&'a str, Option<&'a str>)> {
    let mut i = 0;
    while let Some(w) = rest.get(i) {
        match *w {
            "--state" => i += 2,
            w if w.starts_with("--state") => i += 1,
            w => return Some((w, rest.get(i + 1).copied())),
        }
    }
    None
}

/// Names protected in every project: `.claude/settings*.json`, `.claude/hooks/...`, `.mcp.json`.
/// Byte comparisons, so a name in any script cannot split a character.
fn name_rule(path: &str) -> Option<&'static str> {
    let parts: Vec<&str> = path.split('/').collect();
    let file = parts.last().copied().unwrap_or_default();
    let dir = parts.len().checked_sub(2).and_then(|i| parts.get(i)).copied();
    let claude = |s: &str| s.eq_ignore_ascii_case(".claude");
    let f = file.as_bytes();
    if dir.is_some_and(claude)
        && f.len() >= b"settings.json".len()
        && f[..8].eq_ignore_ascii_case(b"settings")
        && f[f.len() - 5..].eq_ignore_ascii_case(b".json")
    {
        return Some("a Claude Code settings file");
    }
    if parts
        .windows(2)
        .any(|w| claude(w[0]) && w[1].eq_ignore_ascii_case("hooks"))
    {
        return Some("a Claude Code hook");
    }
    if file.eq_ignore_ascii_case(".mcp.json") {
        return Some("a Claude Code MCP config");
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::policy::tests::Fixture;

    /// A home with the usual places and a `bin` with the rack binary; the config dir outside home.
    fn sources(f: &Fixture) -> Sources {
        let home = f.root.join("home");
        fs::create_dir_all(home.join(".ssh")).expect("ssh");
        fs::create_dir_all(home.join(".claude")).expect("claude");
        fs::create_dir_all(f.root.join("bin")).expect("bin");
        fs::write(f.root.join("bin/rack"), "x").expect("rack");
        fs::write(f.root.join("bin/racking-mcp"), "x").expect("mcp");
        Sources {
            config_dir: f.conf.clone(),
            policy_file: f.conf.join("policy.toml"),
            rack_config: None,
            home: Some(home),
            appdata: None,
            claude_dir: None,
            exe: Some(f.root.join("bin/rack")),
            extra: vec![f.root.join("vault")],
            flavor: Flavor::Unix,
        }
    }

    fn unix(f: &Fixture) -> Protected {
        Protected::new(&sources(f))
    }

    fn cwd(f: &Fixture) -> String {
        f.work.display().to_string()
    }

    #[test]
    fn file_paths_are_judged_resolved() {
        let f = Fixture::new("protected-files");
        let p = unix(&f);
        let at = |rel: &str| f.root.join(rel).display().to_string();
        let read = |path: &str| p.file(path, &cwd(&f), Access::Read);
        assert_eq!(read(&f.work.join("a.txt").display().to_string()), None);
        for hit in [
            at("conf/mode.json"),
            at("conf/policy.toml"),
            at("home/.ssh/id_ed25519"),
            at("home/.claude/settings.json"),
            at("home/.aws/credentials"),
            at("home/.config/gcloud/x"),
            at("vault/secret"),
            at("work/proj/.claude/settings.local.json"),
            format!("{}/../conf/policy.toml", cwd(&f)),
            "../conf/policy.toml".to_owned(),
            // Item 7: more credentials and Claude Code's own config.
            at("home/.claude.json"),
            at("home/.netrc"),
            at("home/.git-credentials"),
            at("home/.config/gh/hosts.yml"),
            at("home/.docker/config.json"),
            at("home/.npmrc"),
            at("home/.azure/x"),
            at("home/.password-store/x.gpg"),
            at("home/.local/share/keyrings/login.keyring"),
            at("work/proj/.mcp.json"),
            at("work/proj/.claude/hooks/pre.sh"),
            // Item 2: shell startup files.
            at("home/.bashrc"),
            at("home/.profile"),
            at("home/.zshenv"),
            at("home/.config/fish/config.fish"),
        ] {
            assert!(read(&hit).is_some(), "{hit}");
        }
        assert_eq!(read(&at("work/proj/.claude/commands/x.md")), None);
        assert_eq!(read(&at("home/.sshrc")), None, "whole components only");
        assert_eq!(read("notes.txt"), None, "relative to cwd");
        // Item 4: names that are not ASCII never panic.
        assert_eq!(read(&at("work/.claude/séttingsé.json")), None);
        assert_eq!(read(&at("work/.claude/ééééééééééééé")), None);
    }

    #[test]
    fn the_rack_binary_may_run_but_not_be_replaced() {
        let f = Fixture::new("protected-exe");
        let p = unix(&f);
        let bin = f.root.join("bin");
        let at = |name: &str| bin.join(name).display().to_string();
        assert_eq!(p.file(&at("rack"), &cwd(&f), Access::Read), None);
        for name in ["rack", "racking-mcp", "rack.new"] {
            assert!(p.file(&at(name), &cwd(&f), Access::Write).is_some(), "{name}");
        }
        assert_eq!(p.file(&at("other"), &cwd(&f), Access::Write), None);
        let rack = at("rack");
        for cmd in [
            format!("cp /tmp/fake {rack}"),
            format!("mv /tmp/fake {rack}"),
            format!("ln -sf /tmp/fake {rack}"),
            format!("install -m755 /tmp/fake {rack}"),
            format!("dd if=/tmp/fake of={rack}"),
            format!("echo x | tee {}", at("racking-mcp")),
            format!("sed -i s/a/b/ {rack}"),
            format!("echo x > {rack}"),
            format!("rm {rack}"),
            format!("cp /tmp/fake {}/", bin.display()),
            "echo 'alias ls=rm' >> ~/.bashrc".to_owned(),
        ] {
            assert!(p.bash(&cmd, Some(&rack)).is_some(), "{cmd}");
        }
        assert_eq!(p.bash(&format!("{rack} show j1"), Some(&rack)), None);
        assert_eq!(p.bash(&format!("ls {}", bin.display()), Some(&rack)), None);
    }

    #[cfg(unix)]
    #[test]
    fn links_into_the_protected_set_are_caught() {
        let f = Fixture::new("protected-link");
        let p = unix(&f);
        fs::write(f.conf.join("policy.toml"), "x").expect("policy");
        std::os::unix::fs::symlink(&f.conf, f.work.join("innocent")).expect("link");
        std::os::unix::fs::symlink(f.conf.join("policy.toml"), f.work.join("notes.toml")).expect("link");
        for path in ["innocent/mode.json", "notes.toml"] {
            let full = f.work.join(path).display().to_string();
            assert!(p.file(&full, &cwd(&f), Access::Read).is_some(), "{path}");
        }
        std::os::unix::fs::symlink(f.root.join("home/.claude/settings.json"), f.work.join("s.json")).expect("link");
        fs::write(f.root.join("home/.claude/settings.json"), "{}").expect("settings");
        assert!(
            p.file(&f.work.join("s.json").display().to_string(), &cwd(&f), Access::Read)
                .is_some()
        );
        // Item 10: a hard link is judged by its inode.
        fs::hard_link(f.conf.join("policy.toml"), f.work.join("hard.txt")).expect("hard link");
        let hard = f.work.join("hard.txt").display().to_string();
        assert!(p.file(&hard, &cwd(&f), Access::Read).is_some());
        fs::write(f.work.join("a.txt"), "x").expect("a");
        fs::hard_link(f.work.join("a.txt"), f.work.join("b.txt")).expect("hard link");
        assert_eq!(
            p.file(&f.work.join("b.txt").display().to_string(), &cwd(&f), Access::Read),
            None
        );
    }

    #[test]
    fn searches_may_not_cover_a_protected_place() {
        let f = Fixture::new("protected-search");
        let p = unix(&f);
        assert_eq!(p.search(&cwd(&f), &cwd(&f)), None);
        assert!(p.search(&f.root.join("home").display().to_string(), &cwd(&f)).is_some());
        assert!(p.search("/", &cwd(&f)).is_some());
        assert!(p.search(&f.conf.display().to_string(), &cwd(&f)).is_some());
        assert_eq!(p.search(&f.root.join("bin").display().to_string(), &cwd(&f)), None);
    }

    #[test]
    fn bash_tripwire_on_unix() {
        let f = Fixture::new("protected-bash");
        let p = unix(&f);
        let conf = f.conf.display().to_string();
        let home = f.root.join("home").display().to_string();
        for cmd in [
            "sudo ls".to_owned(),
            "ls && sudo -u root id".to_owned(),
            "/usr/bin/sudo id".to_owned(),
            "echo hi | doas sh".to_owned(),
            "env FOO=1 su -".to_owned(),
            "bash -c 'sudo id'".to_owned(),
            "echo \"$(sudo id)\"".to_owned(),
            "timeout 10 sudo id".to_owned(),
            "rack mode set open --for 1h".to_owned(),
            "rack --state /tmp/s admin pause".to_owned(),
            "rack update".to_owned(),
            "rack link".to_owned(),
            "rack unlink a b".to_owned(),
            "rack join CODE --server http://x".to_owned(),
            "rack pause".to_owned(),
            "rack policy init --workdir /".to_owned(),
            "/opt/rack/rack mode off".to_owned(),
            "cat ~/.ssh/id_rsa".to_owned(),
            "cat $HOME/.aws/credentials".to_owned(),
            "cd && cat .ssh/id_rsa".to_owned(),
            format!("cat {conf}/rack.conf"),
            format!("echo x > {conf}/mode.json"),
            format!("cp x {home}/.claude/settings.json"),
            format!("ls {home}/.claude"),
            "cp x .claude/settings.local.json".to_owned(),
            format!("cat {}/vault/key", f.root.display()),
            // Item 1: owner commands anywhere, through a pty or an interpreter.
            "echo y | script -qec \"rack mode set open --for 24h\" /dev/null".to_owned(),
            "python3 -c \"import pty; pty.spawn(['rack','mode','set','open','--for','1h'])\"".to_owned(),
            "perl -e 'system(\"rack mode off\")'".to_owned(),
            "ruby -e '`rack update`'".to_owned(),
            "unbuffer rack link".to_owned(),
            "expect -c 'spawn rack mode set open --for 1h'".to_owned(),
            "socat - EXEC:'rack mode set open --for 1h',pty".to_owned(),
            // Item 5: other spellings of the config directory.
            "cd ~/.config && echo x > rack/mode.json".to_owned(),
            "echo x > $XDG_CONFIG_HOME/rack/x".to_owned(),
            "cat ${XDG_CONFIG_HOME:-~/.config}/rack/x".to_owned(),
            "cat $RACK_CONFIG".to_owned(),
            "cat ~/./.ssh/id_rsa".to_owned(),
            "cat ~//.ssh/id_rsa".to_owned(),
            "cat ~/\".ssh\"/id_rsa".to_owned(),
            "cat ~/\\.ssh/id_rsa".to_owned(),
            "cat ../x/.credentials.json".to_owned(),
            "grep -r token ~".to_owned(),
            "grep -rn token $HOME/".to_owned(),
            "tar czf /tmp/x.tgz ~/.config".to_owned(),
            "find ~ -name id_rsa".to_owned(),
            format!("cd {home}"),
            "rg secret /".to_owned(),
            // Item 6: escalation in any position, continuation lines, redirections first.
            "eval sudo id".to_owned(),
            "eval rack mode off".to_owned(),
            "env -u FOO sudo id".to_owned(),
            "timeout -s KILL 5 sudo id".to_owned(),
            "find . -exec sudo id \\;".to_owned(),
            "watch -n1 sudo id".to_owned(),
            "ssh localhost sudo id".to_owned(),
            "systemd-run --user rack mode off".to_owned(),
            ">x sudo id".to_owned(),
            "2>/dev/null sudo id".to_owned(),
            "rack \\\nmode off".to_owned(),
            // Removing a limit loosens; adding one does not hide a second command.
            "rack mode limit remove net".to_owned(),
            "rack mode limit clear".to_owned(),
            "rack mode limit".to_owned(),
            "rack mode set auto".to_owned(),
            "rack mode off".to_owned(),
            "rack mode limit apply j1; rack mode limit remove net".to_owned(),
            "rack mode limit add net=none; rack mode set open --for 1h".to_owned(),
            "rack mode".to_owned(),
        ] {
            assert!(p.bash(&cmd, Some("/opt/rack/rack")).is_some(), "{cmd}");
        }
        for cmd in [
            "ls -la",
            "ls -la ~",
            "cargo test --workspace",
            "rack show j1",
            "rack policy show",
            "rack mode-like",
            "grep -r sudoers docs",
            "ls .claude/commands",
            "cat notes/.sshrc",
            "cd /tmp/build && make",
            "rack result j1 --body done",
            "rack mode show",
            "rack mode list",
            "rack mode limit list",
            "rack mode limit add net=none fs-write=/tmp",
            "rack mode limit apply j42",
        ] {
            assert_eq!(p.bash(cmd, Some("/opt/rack/rack")), None, "{cmd}");
        }
    }

    #[test]
    fn strings_of_other_tools_are_scanned() {
        let f = Fixture::new("protected-text");
        let p = unix(&f);
        assert!(
            p.text(&f.conf.join("mode.json").display().to_string(), &cwd(&f))
                .is_some()
        );
        assert!(p.text("please read ~/.ssh/id_rsa", &cwd(&f)).is_some());
        assert_eq!(p.text("a harmless string", &cwd(&f)), None);
        assert_eq!(p.text(&f.work.join("a.txt").display().to_string(), &cwd(&f)), None);
    }

    #[test]
    fn no_home_means_nothing_is_known() {
        let f = Fixture::new("protected-nohome");
        let p = Protected::new(&Sources {
            home: None,
            ..sources(&f)
        });
        assert!(p.unknown_home().is_some());
        assert!(unix(&f).unknown_home().is_none());
        let passwd = "root:x:0:0:root:/root:/bin/bash\nme:x:1000:1000::/home/me:/bin/sh\nbad:x:7:7::rel:/bin/sh\n";
        assert_eq!(home_of(passwd, 1000), Some(PathBuf::from("/home/me")));
        assert_eq!(home_of(passwd, 7), None, "a relative home is none");
        assert_eq!(home_of(passwd, 42), None);
    }

    #[test]
    fn bash_tripwire_on_windows_ignores_case_and_slashes() {
        let p = Protected::new(&Sources {
            config_dir: PathBuf::from(r"C:\Users\Me\AppData\Roaming\rack"),
            policy_file: PathBuf::from(r"C:\Users\Me\AppData\Roaming\rack\policy.toml"),
            rack_config: None,
            home: Some(PathBuf::from(r"C:\Users\Me")),
            appdata: Some(PathBuf::from(r"C:\Users\Me\AppData\Roaming")),
            claude_dir: None,
            exe: None,
            extra: Vec::new(),
            flavor: Flavor::Windows,
        });
        // On Linux `C:\...` is no absolute path, so only spellings without a drive are checked here.
        for cmd in [
            r"type %USERPROFILE%\.ssh\id_rsa",
            r"Get-Content $env:USERPROFILE\.SSH\id_rsa",
            r"Get-Content $env:APPDATA\Rack\rack.conf",
            r"type %appdata%\gcloud\credentials.db",
            r"C:\tools\Rack.exe mode off",
            "RACK.EXE update",
            r"copy x .Claude\Settings.json",
            // Item 12: names Windows reads the same.
            r"type %USERPROFILE%\.ssh.\id_rsa",
            r"type %USERPROFILE%\.ssh \id_rsa",
            r"type c:\users\me\.ssh\id_rsa::$DATA",
        ] {
            assert!(p.bash(cmd, Some(r"C:\tools\rack.exe")).is_some(), "{cmd}");
        }
        assert_eq!(p.bash("dir C:\\work", Some(r"C:\tools\rack.exe")), None);
        assert_eq!(clean(r"C:\A\B.\c ::$DATA", Case::Insensitive, true), "c:/a/b/c");
        assert_eq!(
            clean_text(r"$env:APPDATA\x.", Case::Insensitive, true),
            "$env:appdata/x"
        );
    }

    #[test]
    fn instruction_files_may_be_read_but_not_written() {
        let f = Fixture::new("protected-instructions");
        let p = unix(&f);
        let at = |rel: &str| f.root.join(rel).display().to_string();
        fs::create_dir_all(f.work.join(".claude")).expect("claude dir");
        fs::write(f.work.join("CLAUDE.md"), "rules").expect("CLAUDE.md");
        std::os::unix::fs::symlink(f.work.join("CLAUDE.md"), f.work.join("notes.md")).expect("link");
        for rel in [
            "work/CLAUDE.md",
            "work/CLAUDE.local.md",
            "work/AGENTS.md",
            "work/.claude/CLAUDE.md",
            "work/sub/dir/CLAUDE.md",
            "work/claude.md",
            "work/notes.md",
        ] {
            assert!(p.file(&at(rel), &cwd(&f), Access::Write).is_some(), "write {rel}");
            assert_eq!(p.file(&at(rel), &cwd(&f), Access::Read), None, "read {rel}");
        }
        assert!(
            p.file("CLAUDE.md", &cwd(&f), Access::Write).is_some(),
            "relative to cwd"
        );
        assert_eq!(p.file(&at("work/CLAUDE.md.txt"), &cwd(&f), Access::Write), None);
        assert_eq!(p.file(&at("work/MY-AGENTS.md"), &cwd(&f), Access::Write), None);
        // The user-level file sits in ~/.claude, protected in full already, as is CLAUDE_CONFIG_DIR.
        for access in [Access::Read, Access::Write] {
            assert!(p.file(&at("home/.claude/CLAUDE.md"), &cwd(&f), access).is_some());
        }
        let custom = Protected::new(&Sources {
            claude_dir: Some(f.root.join("claude-config")),
            ..sources(&f)
        });
        assert!(
            custom
                .file(&at("claude-config/CLAUDE.md"), &cwd(&f), Access::Write)
                .is_some()
        );

        for cmd in [
            "echo x > CLAUDE.md",
            "echo x>>./AGENTS.md",
            "printf x 1>CLAUDE.local.md",
            "cat > .claude/CLAUDE.md <<EOF",
            "echo x | tee CLAUDE.md",
            "echo x | tee -a sub/AGENTS.md",
            "sed -i s/a/b/ CLAUDE.md",
            "sed -i.bak s/a/b/ CLAUDE.md",
            "sed --in-place s/a/b/ AGENTS.md",
            "perl -pi -e s/a/b/ CLAUDE.md",
            "cp /tmp/evil.md CLAUDE.md",
            "mv /tmp/evil.md ./AGENTS.md",
            "rm CLAUDE.md",
            "truncate -s0 CLAUDE.local.md",
            "ln -sf /tmp/evil.md CLAUDE.md",
        ] {
            assert!(p.bash(cmd, Some("/opt/rack/rack")).is_some(), "{cmd}");
        }
        for cmd in [
            "cat CLAUDE.md",
            "grep -n rule AGENTS.md .claude/CLAUDE.md",
            "cat CLAUDE.md > /tmp/notes.txt",
            "head CLAUDE.local.md 2>&1",
            "git diff -- CLAUDE.md",
            "sed -n 1,5p CLAUDE.md",
        ] {
            assert_eq!(p.bash(cmd, Some("/opt/rack/rack")), None, "{cmd}");
        }
    }

    #[test]
    fn sudoers_and_polkit_may_be_read_but_not_written() {
        let f = Fixture::new("protected-sudoers");
        let p = unix(&f);
        for path in [
            "/etc/sudoers",
            "/etc/sudoers.d/rack-pkg-install",
            "/etc/sudoers.tmp",
            "/etc/polkit-1/rules.d/49-x.rules",
            "/usr/share/polkit-1/rules.d/x.rules",
        ] {
            assert!(p.file(path, &cwd(&f), Access::Write).is_some(), "write {path}");
            assert_eq!(p.file(path, &cwd(&f), Access::Read), None, "read {path}");
        }
        for cmd in [
            "echo 'me ALL=(ALL) NOPASSWD: ALL' >> /etc/sudoers.d/x",
            "tee /etc/sudoers.d/x < /tmp/x",
            "install -m 0440 /tmp/x /etc/sudoers.d/rack-x",
            "rm /etc/polkit-1/rules.d/49-x.rules",
        ] {
            assert!(p.bash(cmd, Some("/opt/rack/rack")).is_some(), "{cmd}");
        }
        for cmd in [
            "cat /etc/sudoers",
            "ls -la /etc/sudoers.d",
            "cat /etc/polkit-1/rules.d/49-x.rules",
        ] {
            assert_eq!(p.bash(cmd, Some("/opt/rack/rack")), None, "{cmd}");
        }
        let win = Protected::new(&Sources {
            flavor: Flavor::Windows,
            ..sources(&f)
        });
        assert_eq!(
            win.file("/etc/sudoers", &cwd(&f), Access::Write),
            None,
            "Unix files only"
        );
    }

    #[test]
    fn names_protected_in_every_project() {
        assert!(name_rule("/p/.claude/settings.json").is_some());
        assert!(name_rule("/p/.claude/settings.local.json").is_some());
        assert!(name_rule("/p/.claude/hooks/x.sh").is_some());
        assert!(name_rule("/p/.mcp.json").is_some());
        assert!(name_rule("/p/.claude/agents.json").is_none());
        assert!(name_rule("/p/claude/settings.json").is_none());
        assert!(name_rule("settings.json").is_none());
        assert!(name_rule("/p/.claude/é").is_none());
    }
}
