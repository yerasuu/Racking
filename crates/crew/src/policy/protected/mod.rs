//! The protected set of `auto` mode: what the worker's agent may never touch even when Crewwire
//! lets it do everything else without asking. It keeps the agent from changing its own rules
//! (the crew config directory, Claude Code's settings and hooks, the `crew` binary, `crew mode`,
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
use crate::layout::Sudo;
use crate::legacy;
use crate::platform;

mod command;
mod rules;

pub(super) use command::{contains_word, mode_tightens_or_reads, program_name, words, writes};
use rules::{INSTRUCTIONS, PRIVILEGE, instruction_file, name_rule, privilege_file};

/// Places under home, protected in full (read and write). `.claude` gets no bare-word needle:
/// every project has one; its full spellings and the name rules below cover it.
const HOME_PLACES: &[&str] = &[
    ".claude",
    ".claude.json",
    ".config/crew",
    // The old config directory, which the move to crew copies and keeps (`crate::migrate`): its
    // `rack.conf` still holds the token.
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

/// Which spelling of environment variables a command line may use for the home directory.
#[derive(Clone, Copy, Debug)]
pub enum Flavor {
    Unix,
    Windows,
}

pub const FLAVOR: Flavor = if platform::WINDOWS_PATHS {
    Flavor::Windows
} else {
    Flavor::Unix
};

/// Whether a tool reads or writes what it names.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// Where the protected paths are on this machine. `Layout::protected_sources` fills it from the
/// install (the only place that reads the environment for it); tests build it by hand.
#[derive(Clone, Debug)]
pub struct Sources {
    /// The crew config directory: policy, active profile, mode, audit log, `crew.conf` with the token.
    /// In a system install, the owner's root directory (`/etc/crew`).
    pub config_dir: PathBuf,
    /// The policy file, which `CREW_POLICY` may put elsewhere.
    pub policy_file: PathBuf,
    /// `CREW_CONFIG`, when the token lives outside the config directory.
    pub crew_config: Option<PathBuf>,
    /// `HOME` (Unix, else the passwd entry) or `USERPROFILE` (Windows); the worker's home in a
    /// system install. `None`: nothing is allowed.
    pub home: Option<PathBuf>,
    /// `APPDATA` on Windows, where gcloud and gnupg keep their files.
    pub appdata: Option<PathBuf>,
    /// `CLAUDE_CONFIG_DIR`, when Claude Code's user config is not `~/.claude`.
    pub claude_dir: Option<PathBuf>,
    /// The running `crew`: replacing it, or its `crew*` neighbours, would replace the hook.
    pub exe: Option<PathBuf>,
    /// The owner's own additions, `[protected] paths` of `policy.toml`.
    pub extra: Vec<PathBuf>,
    pub flavor: Flavor,
    /// What a system install adds; `None` in the user install, whose set stays as it was.
    pub system: Option<SystemPlaces>,
}

/// The places of a system install (decision #101) the worker's agent may never touch, and its
/// sudo grant. Built by `Layout::protected_sources`.
#[derive(Clone, Debug)]
pub struct SystemPlaces {
    /// Protected in full, read and write: the owner's directory (`/etc/crew`, whole tree) and the
    /// worker's own files in its state directory that only `crew` itself writes (the mode overlay,
    /// the audit log, the active profile, the spool, the sessions...).
    pub places: Vec<PathBuf>,
    /// Directories in which every entry whose name starts with `crew` is protected in full: the
    /// sudoers drop-ins and the systemd unit directories.
    pub crew_named_in: Vec<PathBuf>,
    /// File names refused in any command line wherever they are, like `BASENAMES` (the overlay).
    pub names: Vec<String>,
    /// `Sudo::Full` lets ordinary `sudo CMD` through the tripwire; `Actions` keeps it denied.
    pub sudo: Sudo,
}

/// The home field of `uid`'s line in passwd text: where `Layout` finds the user's home when `HOME`
/// is unset. A relative one is none.
#[must_use]
pub fn home_of(passwd: &str, uid: u32) -> Option<PathBuf> {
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
    /// Only writing it is refused (the `crew` binary): running and reading it are the protocol.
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
    /// The directory of the running `crew`, folded: its `crew*` files may not be written.
    exe_dir: Option<String>,
    /// `(dev, ino)` of the hard-linked files under the protected roots, gathered on first need.
    links: OnceCell<Result<HashSet<(u64, u64)>, String>>,
    /// The system install's additions; empty, `false` in the user install.
    system: SystemRules,
}

/// `SystemPlaces` as the checks read them.
#[derive(Default)]
struct SystemRules {
    on: bool,
    /// Folded directories whose `crew*` entries are protected.
    crew_named_in: Vec<String>,
    /// Their spellings in a command line, full and from their parent (`sudoers.d/crew`), matched as
    /// the start of a word.
    crew_named_needles: Vec<String>,
    names: Vec<String>,
    sudo_full: bool,
}

impl Protected {
    #[must_use]
    pub fn new(src: &Sources) -> Self {
        let windows = matches!(src.flavor, Flavor::Windows);
        // macOS file systems ignore case by default, like Windows ones.
        let case = if windows || platform::FOLDS_CASE {
            Case::Insensitive
        } else {
            Case::Sensitive
        };
        let mut places: Vec<(PathBuf, bool)> = vec![(src.config_dir.clone(), true), (src.policy_file.clone(), true)];
        places.extend(src.crew_config.iter().map(|p| (p.clone(), true)));
        if let Some(home) = &src.home {
            places.extend(HOME_PLACES.iter().map(|rel| (home.join(rel), *rel != ".claude")));
        }
        if let Some(appdata) = &src.appdata {
            places.extend(APPDATA_PLACES.iter().map(|rel| (appdata.join(rel), true)));
        }
        places.extend(src.claude_dir.iter().map(|p| (p.clone(), false)));
        places.extend(src.extra.iter().map(|p| (p.clone(), true)));
        if let Some(sys) = &src.system {
            places.extend(sys.places.iter().map(|p| (p.clone(), false)));
        }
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
                        .filter(|p| p.file_name().is_some_and(|n| crew_name(&n.to_string_lossy()))),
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
        let system = src.system.as_ref().map_or_else(SystemRules::default, |sys| {
            let spellings = |p: &Path| {
                let mut out = vec![clean(&p.to_string_lossy(), case, windows)];
                if let Ok(real) = paths::resolve(p) {
                    out.push(clean(real.as_str(), case, windows));
                }
                out
            };
            // Reading a tree that holds a system place reads the place: `/etc`, `/var/lib/crew`,
            // `/etc/sudoers.d`.
            for p in &sys.places {
                ancestors.extend(p.parent().into_iter().flat_map(spellings));
            }
            ancestors.extend(sys.crew_named_in.iter().flat_map(|d| spellings(d)));
            let crew_named_in: Vec<String> = sys.crew_named_in.iter().flat_map(|d| spellings(d)).collect();
            let crew_named_needles = crew_named_in
                .iter()
                .flat_map(|d| {
                    let d = d.trim_end_matches('/');
                    let last = d.rsplit('/').next().unwrap_or(d);
                    [
                        format!("{d}/crew"),
                        format!("{last}/crew"),
                        format!("{d}/{}", legacy::PROGRAM),
                        format!("{last}/{}", legacy::PROGRAM),
                    ]
                })
                .collect();
            SystemRules {
                on: true,
                crew_named_in,
                crew_named_needles,
                names: sys.names.iter().map(|n| clean_text(n, case, windows)).collect(),
                sudo_full: sys.sudo == Sudo::Full,
            }
        });
        ancestors.retain(|a| !a.is_empty());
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
            system,
        }
    }

    /// The system directory whose `crew*` entry `path` (cleaned, absolute) is, if any.
    fn crew_named(&self, path: &str) -> Option<&str> {
        self.system.crew_named_in.iter().map(String::as_str).find(|dir| {
            path.strip_prefix(dir.trim_end_matches('/'))
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(crew_name)
        })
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
        if let Some(dir) = self.crew_named(&written) {
            return Some(format!("{path} is {}", crew_file(dir)));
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
        if let Some(dir) = self.crew_named(&target) {
            return Some(format!("{path} leads to {}", crew_file(dir)));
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
            && crew_name(name)
        {
            return Some(format!(
                "{target} sits next to the running crew, which only the owner replaces"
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
            .filter(|r| !r.write_only)
            .map(|r| r.folded.as_str())
            .chain(self.system.crew_named_in.iter().map(String::as_str))
            .find(|place| under(place, &base))
            .map(|place| format!("searching {base} would reach the protected {place}; search a narrower directory"))
    }

    /// A file with more than one hard link may be a protected file under another name; it is
    /// refused when its inode is one of theirs. Unix only: `platform::hard_link_id` is always
    /// `None` on Windows (see SECURITY.md).
    fn hard_link(&self, path: &Path) -> Option<String> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let id = platform::hard_link_id(&meta)?;
        match self.links.get_or_init(|| linked_files(&self.roots)) {
            Ok(set) => set
                .contains(&id)
                .then(|| format!("{} is a hard link to a protected file", path.display())),
            Err(e) => Some(format!("{} has several hard links and {e}", path.display())),
        }
    }
}

/// Whether a file name is one of crew's (`crew*`), or of its old name (`rack*`, `racking-mcp`),
/// which stays an alias for one release (`crate::legacy`).
pub(super) fn crew_name(name: &str) -> bool {
    name.starts_with("crew") || name.starts_with(legacy::PROGRAM)
}

/// The reason given for a `crew*` entry of a system directory.
fn crew_file(dir: &str) -> String {
    format!(
        "a file of the crew system install in {dir} (sudoers drop-in or service unit), which only the owner changes, as root"
    )
}

/// The hard-linked regular files under the protected roots, found without following links.
fn linked_files(roots: &[Root]) -> Result<HashSet<(u64, u64)>, String> {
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
        } else if meta.is_file()
            && let Some(id) = platform::hard_link_id(&meta)
        {
            found.insert(id);
        }
    }
    Ok(found)
}

/// The resolved form of a protected place as text, or as written when it cannot be resolved (a
/// dangling link still counts).
fn resolved_text(path: &Path) -> String {
    paths::resolve(path).map_or_else(|_| path.to_string_lossy().into_owned(), |r| r.as_str().to_owned())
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

#[cfg(test)]
pub(super) mod tests {
    use std::fs;

    use super::*;
    use crate::policy::tests::Fixture;

    /// A home with the usual places and a `bin` with the crew binary; the config dir outside home.
    pub(super) fn sources(f: &Fixture) -> Sources {
        let home = f.root.join("home");
        fs::create_dir_all(home.join(".ssh")).expect("ssh");
        fs::create_dir_all(home.join(".claude")).expect("claude");
        fs::create_dir_all(f.root.join("bin")).expect("bin");
        fs::write(f.root.join("bin/crew"), "x").expect("crew");
        fs::write(f.root.join("bin/crewwire-mcp"), "x").expect("mcp");
        Sources {
            config_dir: f.conf.clone(),
            policy_file: f.conf.join("policy.toml"),
            crew_config: None,
            home: Some(home),
            appdata: None,
            claude_dir: None,
            exe: Some(f.root.join("bin/crew")),
            extra: vec![f.root.join("vault")],
            flavor: Flavor::Unix,
            system: None,
        }
    }

    pub(super) fn unix(f: &Fixture) -> Protected {
        Protected::new(&sources(f))
    }

    /// A system install inside the fixture, laid out as `Layout::protected_sources` lays it out:
    /// the owner's `etc/crew`, the worker's `var/lib/crew` with its home, and the real sudoers and
    /// unit directories (only named, never touched).
    pub(crate) fn system_sources(f: &Fixture, sudo: Sudo) -> Sources {
        let etc = f.root.join("etc/crew");
        let state = f.root.join("var/lib/crew");
        let home = state.join("home");
        fs::create_dir_all(&etc).expect("etc");
        fs::create_dir_all(home.join(".claude/hooks")).expect("home");
        fs::create_dir_all(home.join("proj")).expect("project");
        fs::create_dir_all(state.join("spool")).expect("spool");
        fs::write(state.join("limits.json"), "{}").expect("overlay");
        fs::write(state.join("policy-audit.log"), "").expect("log");
        Sources {
            config_dir: etc.clone(),
            policy_file: etc.join("policy.toml"),
            home: Some(home),
            system: Some(SystemPlaces {
                places: [
                    "limits.json",
                    "policy-audit.log",
                    "policy-audit.log.1",
                    "policy-active.json",
                    "spool",
                    "sessions",
                ]
                .iter()
                .map(|n| state.join(n))
                .chain([etc, PathBuf::from("/etc/crew")])
                .collect(),
                crew_named_in: vec![
                    PathBuf::from("/etc/sudoers.d"),
                    PathBuf::from("/etc/systemd/system"),
                    PathBuf::from("/usr/lib/systemd/system"),
                ],
                names: vec!["limits.json".to_owned()],
                sudo,
            }),
            ..sources(f)
        }
    }

    /// The daemon's evidence of its child (task #126) lies in the config directory of the user
    /// install, which the protected set covers whole: the child's tools can neither read nor edit
    /// the turn records, the raw streams or the current-turn file.
    #[test]
    fn the_turn_records_are_protected_in_the_user_install() {
        let f = Fixture::new("protected-turns");
        let p = unix(&f);
        let conf = f.conf.display().to_string();
        for name in [
            "turns/t3.jsonl",
            "turns.jsonl",
            "turns.jsonl.2",
            "daemon-turn.json",
            "daemon-status.json",
        ] {
            let path = format!("{conf}/{name}");
            assert!(p.file(&path, &cwd(&f), Access::Read).is_some(), "read {path}");
            assert!(p.file(&path, &cwd(&f), Access::Write).is_some(), "write {path}");
            assert!(p.bash(&format!("cat {path}"), None).is_some(), "cat {path}");
        }
        assert!(p.search(&format!("{conf}/turns"), &cwd(&f)).is_some());
    }

    /// The same calls on a user install and on a system install with each grant: the user set
    /// stays as it was, the system adds its places, and only `full` lets an ordinary `sudo` pass.
    #[test]
    fn system_places_truth_table() {
        let f = Fixture::new("protected-system");
        let user = unix(&f);
        let actions = Protected::new(&system_sources(&f, Sudo::Actions));
        let full = Protected::new(&system_sources(&f, Sudo::Full));
        let state = f.root.join("var/lib/crew").display().to_string();
        let etc = f.root.join("etc/crew").display().to_string();
        let exe = Some("/opt/crew/crew");
        // (command, user, system actions, system full): true when denied.
        let rows: &[(String, bool, bool, bool)] = &[
            ("ls -la".to_owned(), false, false, false),
            ("cargo build --release".to_owned(), false, false, false),
            // sudo: denied everywhere but full, and in full still scanned.
            ("sudo ls /root".to_owned(), true, true, false),
            ("sudo -n pacman -S --needed htop".to_owned(), true, true, false),
            ("sudo -- id".to_owned(), true, true, false),
            ("cd /tmp && sudo make install".to_owned(), true, true, false),
            ("sudo -i".to_owned(), true, true, true),
            ("sudo -s".to_owned(), true, true, true),
            ("sudo --login".to_owned(), true, true, true),
            ("sudo -u nobody id".to_owned(), true, true, true),
            ("sudo -E make".to_owned(), true, true, true),
            ("sudo bash -c id".to_owned(), true, true, true),
            ("sudo sh".to_owned(), true, true, true),
            ("sudo /usr/bin/python3 -c 1".to_owned(), true, true, true),
            ("sudo su".to_owned(), true, true, true),
            ("sudo $(echo bash)".to_owned(), true, true, true),
            ("sudo `echo sh`".to_owned(), true, true, true),
            ("sudo $SHELL".to_owned(), true, true, true),
            ("sudo \"b\"ash".to_owned(), true, true, true),
            ("sudo visudo".to_owned(), true, true, true),
            ("sudo sudoedit /etc/hosts".to_owned(), true, true, true),
            ("sudo env PATH=/x id".to_owned(), true, true, true),
            ("sudo crew mode set open --for 1h".to_owned(), true, true, true),
            ("sudo crew root run x".to_owned(), true, true, true),
            ("su -".to_owned(), true, true, true),
            ("doas id".to_owned(), true, true, true),
            ("pkexec id".to_owned(), true, true, true),
            ("sudo cat /etc/crew/crew.conf".to_owned(), true, true, true),
            ("echo x | sudo tee /etc/sudoers.d/x".to_owned(), true, true, true),
            ("sudo cp /tmp/x /etc/sudoers".to_owned(), true, true, true),
            (format!("sudo rm {state}/limits.json"), true, true, true),
            // A variable before the command, globs, programs that run others, a script's path.
            ("sudo A=1 bash -c id".to_owned(), true, true, true),
            ("sudo LD_PRELOAD=/tmp/x.so id".to_owned(), true, true, true),
            ("sudo cp /tmp/m /etc/rac?/mode.jso?".to_owned(), true, true, true),
            ("sudo cat /etc/crew/*".to_owned(), true, true, true),
            ("sudo ls /etc/[r]ack".to_owned(), true, true, true),
            ("sudo find /var -name x -exec id ;".to_owned(), true, true, true),
            ("sudo git -c core.pager=id log".to_owned(), true, true, true),
            ("sudo tar --to-command=id -xf /tmp/x.tar".to_owned(), true, true, true),
            ("sudo rsync -e id a b:".to_owned(), true, true, true),
            ("sudo ssh localhost".to_owned(), true, true, true),
            ("sudo nmap --script x".to_owned(), true, true, true),
            ("sudo vimdiff a b".to_owned(), true, true, true),
            ("sudo ex /etc/hosts".to_owned(), true, true, true),
            ("sudo /tmp/run.sh".to_owned(), true, true, true),
            ("sudo ./run.sh".to_owned(), true, true, true),
            ("sudo /usr/bin/../../tmp/x".to_owned(), true, true, true),
            ("sudo /opt/tool/bin/x".to_owned(), true, true, true),
            ("sudo /usr/bin/apt-get update".to_owned(), true, true, false),
            ("sudo /usr/local/bin/htop".to_owned(), true, true, false),
            // The system's places, which the user install does not know.
            ("cat /etc/crew/install.toml".to_owned(), false, true, true),
            ("ls /etc/crew".to_owned(), false, true, true),
            (format!("cat {etc}/policy.toml"), true, true, true),
            (format!("rm {state}/limits.json"), false, true, true),
            ("rm limits.json".to_owned(), false, true, true),
            (format!("cd {state} && rm limits.json"), false, true, true),
            (format!("cat {state}/policy-audit.log.1"), false, true, true),
            (format!("ls {state}/spool"), false, true, true),
            (format!("tar czf /tmp/x.tgz {state}"), false, true, true),
            ("cat /etc/sudoers.d/crew-pkg-install".to_owned(), false, true, true),
            ("cd /etc && cat sudoers.d/crew-x".to_owned(), false, true, true),
            (
                "cat /etc/systemd/system/crew-worker.service".to_owned(),
                false,
                true,
                true,
            ),
            ("systemctl stop crew-worker".to_owned(), false, true, true),
            (
                "systemctl --user restart crew-daemon.service".to_owned(),
                false,
                true,
                true,
            ),
            ("crew install --system".to_owned(), false, true, true),
            ("crew mode set auto".to_owned(), true, true, true),
            // Still allowed: other units, other sudoers names, the worker's own home.
            ("systemctl status nginx".to_owned(), false, false, false),
            ("cat /etc/sudoers.d/README".to_owned(), false, false, false),
            (format!("ls {state}/home"), false, false, false),
            ("crew show j1".to_owned(), false, false, false),
        ];
        for (cmd, u, a, fl) in rows {
            assert_eq!(user.bash(cmd, exe).is_some(), *u, "user: {cmd}");
            assert_eq!(actions.bash(cmd, exe).is_some(), *a, "actions: {cmd}");
            assert_eq!(full.bash(cmd, exe).is_some(), *fl, "full: {cmd}");
        }
        // The file tools: the worker may not delete, edit or read its overlay, log or the owner's
        // tree; its home stays its own, but its Claude Code settings and hooks are protected.
        let at = |rel: &str| f.root.join(rel).display().to_string();
        for p in [&actions, &full] {
            for (path, access) in [
                (at("var/lib/crew/limits.json"), Access::Write),
                (at("var/lib/crew/limits.json"), Access::Read),
                (at("var/lib/crew/policy-audit.log"), Access::Write),
                (at("var/lib/crew/spool/s1/j1.json"), Access::Read),
                (at("etc/crew/install.toml"), Access::Read),
                (at("var/lib/crew/home/.claude/settings.json"), Access::Write),
                (at("var/lib/crew/home/.claude/hooks/x.sh"), Access::Write),
                ("/etc/crew/policy.toml".to_owned(), Access::Read),
                ("/etc/sudoers.d/crew-pkg-install".to_owned(), Access::Read),
                ("/etc/systemd/system/crew-worker.service".to_owned(), Access::Write),
                (
                    "/usr/lib/systemd/system/crew-worker.service.d/x.conf".to_owned(),
                    Access::Write,
                ),
            ] {
                assert!(p.file(&path, &cwd(&f), access).is_some(), "{path}");
            }
            assert_eq!(
                p.file(&at("var/lib/crew/home/notes.txt"), &cwd(&f), Access::Write),
                None
            );
            assert!(p.search(&at("var/lib/crew"), &cwd(&f)).is_some());
            // As in any home, searching the whole of it would reach `.claude`; a project in it is free.
            assert!(p.search(&at("var/lib/crew/home"), &cwd(&f)).is_some());
            assert_eq!(p.search(&at("var/lib/crew/home/proj"), &cwd(&f)), None);
        }
        assert_eq!(
            user.file(&at("var/lib/crew/limits.json"), &cwd(&f), Access::Write),
            None,
            "no overlay in the user install"
        );
        assert_eq!(
            user.file("/etc/systemd/system/crew-worker.service", &cwd(&f), Access::Write),
            None
        );
    }

    pub(super) fn cwd(f: &Fixture) -> String {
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
    fn the_crew_binary_may_run_but_not_be_replaced() {
        let f = Fixture::new("protected-exe");
        let p = unix(&f);
        let bin = f.root.join("bin");
        let at = |name: &str| bin.join(name).display().to_string();
        assert_eq!(p.file(&at("crew"), &cwd(&f), Access::Read), None);
        for name in ["crew", "crewwire-mcp", "crew.new"] {
            assert!(p.file(&at(name), &cwd(&f), Access::Write).is_some(), "{name}");
        }
        assert_eq!(p.file(&at("other"), &cwd(&f), Access::Write), None);
        let crew = at("crew");
        for cmd in [
            format!("cp /tmp/fake {crew}"),
            format!("mv /tmp/fake {crew}"),
            format!("ln -sf /tmp/fake {crew}"),
            format!("install -m755 /tmp/fake {crew}"),
            format!("dd if=/tmp/fake of={crew}"),
            format!("echo x | tee {}", at("crewwire-mcp")),
            format!("sed -i s/a/b/ {crew}"),
            format!("echo x > {crew}"),
            format!("rm {crew}"),
            format!("cp /tmp/fake {}/", bin.display()),
            "echo 'alias ls=rm' >> ~/.bashrc".to_owned(),
        ] {
            assert!(p.bash(&cmd, Some(&crew)).is_some(), "{cmd}");
        }
        assert_eq!(p.bash(&format!("{crew} show j1"), Some(&crew)), None);
        assert_eq!(p.bash(&format!("ls {}", bin.display()), Some(&crew)), None);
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
}
