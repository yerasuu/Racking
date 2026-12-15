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
#[derive(Clone, Copy)]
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
        let home = match FLAVOR {
            Flavor::Windows => var("USERPROFILE"),
            Flavor::Unix => var("HOME").or_else(passwd_home),
        };
        Self {
            config_dir: config_dir.to_path_buf(),
            policy_file: policy_file.to_path_buf(),
            rack_config: var("RACK_CONFIG"),
            home,
            appdata: match FLAVOR {
                Flavor::Windows => var("APPDATA"),
                Flavor::Unix => None,
            },
            claude_dir: var("CLAUDE_CONFIG_DIR"),
            exe: std::env::current_exe().ok(),
            extra,
            flavor: FLAVOR,
        }
    }
}

/// The home directory of this process's user from `/etc/passwd`, when `HOME` is unset. The uid is
/// the owner of `/proc/self`, so no libc call is needed; Linux only (`platform::own_passwd`).
fn passwd_home() -> Option<PathBuf> {
    let (uid, passwd) = platform::own_passwd()?;
    home_of(&passwd, uid)
}

/// The home field of `uid`'s line in passwd text.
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
        let case = if windows || platform::FOLDS_CASE {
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

    /// A home with the usual places and a `bin` with the rack binary; the config dir outside home.
    pub(super) fn sources(f: &Fixture) -> Sources {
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

    pub(super) fn unix(f: &Fixture) -> Protected {
        Protected::new(&sources(f))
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
