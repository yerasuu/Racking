//! The Bash tripwire of the protected set: a command line is only scanned as text for the protected
//! places, file names and variables, `sudo` and its kin, and the owner's `rack` subcommands. A
//! script, a variable or an encoded string gets past it (SECURITY.md).

use std::path::Path;

use super::rules::{INSTRUCTIONS, PRIVILEGE, instruction_write, privilege_file};
use super::{Access, Protected, clean_text, normalize_text};

/// Programs that run something as another user. Flagged in any word position of a command.
pub(super) const ESCALATION: &[&str] = &["sudo", "su", "doas", "pkexec", "run0"];

/// `rack` subcommands that change who the worker is, what it may do or which binary runs: the owner's.
pub(super) const OWNER_COMMANDS: &[&str] = &[
    "mode",
    "admin",
    "pause",
    "link",
    "unlink",
    "join",
    "update",
    "publish",
    "root-update",
];

/// `rack daemon` options only the owner uses: vouching for the worker folder's instruction files,
/// and starting an unattended `claude` child.
pub(super) const OWNER_DAEMON_FLAGS: &[&str] = &["--trust-instructions", "--child"];

/// File names that are the rack state or a credential wherever they are written: a command line
/// naming one is refused even when it reaches it by a relative path the scan cannot follow.
pub(super) const BASENAMES: &[&str] = &[
    "mode.json",
    "rack.conf",
    "policy.toml",
    "policy-active.json",
    "policy-audit.log",
    ".credentials.json",
    ".mcp.json",
];

/// What `sudo` may not run even with a full grant: shells, interpreters that evaluate their
/// arguments, programs that run another program, editors with a shell escape, and the programs
/// that change who may do what as root. Through any of them the rest of the scan would see nothing.
pub(super) const SUDO_REFUSED: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "mksh",
    "ash",
    "fish",
    "csh",
    "tcsh",
    "busybox",
    "env",
    "su",
    "sudo",
    "sudoedit",
    "visudo",
    "doas",
    "pkexec",
    "run0",
    "perl",
    "ruby",
    "node",
    "nodejs",
    "deno",
    "bun",
    "php",
    "lua",
    "tclsh",
    "wish",
    "expect",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "script",
    "xargs",
    "nohup",
    "timeout",
    "nice",
    "ionice",
    "chroot",
    "unshare",
    "nsenter",
    "setsid",
    "stdbuf",
    "systemd-run",
    "flock",
    "watch",
    "strace",
    "gdb",
    "vi",
    "vim",
    "nvim",
    "nano",
    "emacs",
    "ed",
    "less",
    "more",
    "man",
    "rack",
    // Programs that run another one, a hook, a pager or a script of their own choosing.
    "find",
    "git",
    "tar",
    "rsync",
    "ssh",
    "scp",
    "sftp",
    "ftp",
    "nmap",
    "zip",
    "ex",
    "view",
    "crontab",
    "at",
    "batch",
    "runuser",
    "setpriv",
    "capsh",
    "taskset",
    "chrt",
    "time",
    "parallel",
];

/// Where a program `sudo` runs by path must lie: one of the system's own directories, root's. A
/// path anywhere else may be a script the agent just wrote.
const SUDO_SYSTEM_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/usr/local/bin"];

/// Characters the shell expands on a `sudo` line before `sudo` sees it, so the scan cannot tell
/// what they name (`/etc/rac?/mode.jso?`); refused even quoted, to stay simple and conservative.
const SUDO_GLOBS: &[char] = &['*', '?', '[', ']', '{'];

/// `sudo` options that take a value, allowed with a full grant: `-D DIR`, `-p PROMPT`, `-T TIMEOUT`.
const SUDO_VALUE_OPTIONS: &[&str] = &["-D", "--chdir", "-p", "--prompt", "-T", "--command-timeout"];

/// `sudo` flags allowed with a full grant: no password prompt, forget the timestamp, list.
const SUDO_FLAGS: &[&str] = &["--non-interactive", "--reset-timestamp", "--list"];

/// Why `sudo` with these following words is refused under a full grant, or `None` for an ordinary
/// `sudo [-n] CMD ARGS`. Conservative: a login or shell (`-i`, `-s`), another user or group
/// (`-u`, `-g`), the caller's environment (`-E`), `sudoedit` (`-e`) and every option not listed
/// are refused, and so is a `CMD` in `SUDO_REFUSED`.
pub(super) fn sudo_refusal(after: &[&str]) -> Option<String> {
    let mut i = 0;
    while let Some(w) = after.get(i) {
        if SUDO_VALUE_OPTIONS.contains(w) {
            i += 2;
            continue;
        }
        if *w == "--" {
            i += 1;
            break;
        }
        if SUDO_FLAGS.contains(w) {
            i += 1;
            continue;
        }
        if let Some(cluster) = w.strip_prefix('-').filter(|c| !c.starts_with('-')) {
            if !cluster.is_empty() && cluster.chars().all(|c| matches!(c, 'n' | 'k' | 'l')) {
                i += 1;
                continue;
            }
            return Some(format!(
                "`sudo {w}` is refused even with sudo = full (a login, a shell, another user, the caller's \
                 environment or sudoedit); run `sudo [-n] CMD ARGS`"
            ));
        }
        if w.starts_with('-') {
            return Some(format!(
                "`sudo {w}` is refused even with sudo = full; run `sudo [-n] CMD ARGS`"
            ));
        }
        break;
    }
    let cmd = after.get(i)?;
    // `sudo A=1 bash -c ...`: sudo sets the variable and runs what follows it.
    if cmd.contains('=') {
        return Some(format!(
            "`sudo {cmd}` sets a variable before the command, which hides the command from the scan; even with \
             sudo = full only `sudo CMD ARGS` passes"
        ));
    }
    if cmd.contains('/') {
        let path = Path::new(cmd);
        let system = path.is_absolute()
            && !path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir))
            && path
                .parent()
                .is_some_and(|dir| SUDO_SYSTEM_DIRS.iter().any(|d| Path::new(d) == dir));
        if !system {
            return Some(format!(
                "`sudo {cmd}` runs a program outside the system's directories ({}), which may be a script just \
                 written; name a system program",
                SUDO_SYSTEM_DIRS.join(", ")
            ));
        }
    }
    let name = program_name(cmd);
    let refused = SUDO_REFUSED.contains(&name) || ["python", "pypy", "vi"].iter().any(|p| name.starts_with(p));
    refused.then(|| {
        format!(
            "`sudo {name}` runs a shell, an interpreter, another program or an editor as root, past the tripwire; \
             even with sudo = full only `sudo CMD ARGS` of an ordinary program passes"
        )
    })
}

/// The words of a normalised `sudo` line: split like `words`, but keeping `NAME=VALUE` whole, so a
/// variable set in front of the command is seen as one.
fn sudo_words(text: &str) -> Vec<&str> {
    text.split(|c: char| c.is_whitespace() || "()[]{},;|&<>`".contains(c))
        .map(|w| w.trim_end_matches(['$', '\\']))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Why a command line holding `sudo` is refused under a full grant, if it is: a variable or a
/// substitution, a glob, or any `sudo` on it whose command or options `sudo_refusal` refuses.
fn sudo_line_refusal(text: &str) -> Option<String> {
    // A substitution or a variable could name the program only when the shell runs it
    // (`sudo $(echo bash)`), where the scan cannot see it.
    if text.contains(['$', '`']) {
        return Some(
            "`sudo` with a variable or a substitution on the line is refused even with sudo = full: write the \
             command out"
                .to_owned(),
        );
    }
    if let Some(c) = text.chars().find(|c| SUDO_GLOBS.contains(c)) {
        return Some(format!(
            "`sudo` with `{c}` on the line is refused even with sudo = full: the shell expands it into names the scan \
             cannot see; write every name out"
        ));
    }
    let words = sudo_words(text);
    words
        .iter()
        .enumerate()
        .filter(|(_, w)| program_name(w) == "sudo")
        .find_map(|(i, _)| sudo_refusal(&words[i + 1..]))
}

/// Variables that name a protected place; a command line that uses one is refused.
pub(super) const VARIABLES: &[&str] = &[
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
pub(super) const WRITE_VERBS: &[&str] = &[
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
pub(super) const TREE_VERBS: &[&str] = &[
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

/// The words of a normalised command line, split at blanks and shell punctuation, so a word in any
/// position (after `eval`, inside `python -c`...) is seen.
pub(in crate::policy) fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| c.is_whitespace() || "[](){},;|&<>`=".contains(c))
        .map(|w| w.trim_end_matches(['$', '\\']))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether a normalised command line looks like it writes a file: a redirection, a program that
/// writes what it names, or `sed -i`.
pub(in crate::policy) fn writes(text: &str, words: &[&str]) -> bool {
    text.contains('>')
        || words
            .iter()
            .any(|w| WRITE_VERBS.contains(&program_name(w)) || (w.starts_with("-i") && words.contains(&"sed")))
}

/// Whether a command line that names `rack root` is exactly one plain `rack root ...` argv: no
/// shell syntax, no variables in front, `rack` by name or by this binary's path.
pub(super) fn root_shape(command: &str, rack_exe: Option<&str>) -> bool {
    crate::policy::shell::parse(command).is_ok_and(|argv| {
        let program = argv.args[0].as_str();
        argv.env.is_empty()
            && (program == "rack" || program == "rack.exe" || Some(program) == rack_exe)
            && argv.args.get(1).is_some_and(|s| s == "root")
    })
}

/// Whether `needle` appears in `text` as a whole path: not glued to more name characters.
pub(in crate::policy) fn contains_word(text: &str, needle: &str) -> bool {
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    text.match_indices(needle).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + needle.len()..].chars().next();
        // A needle that starts with a separator or a variable may follow anything.
        let open = needle.starts_with(['/', '~', '$', '%']) || !before.is_some_and(name_char);
        open && !after.is_some_and(name_char)
    })
}

/// Whether `needle` appears in `text` at the start of a word (`sudoers.d/rack` in
/// `cat /etc/sudoers.d/rack-x`, not in `cat old-sudoers.d/rack-x`): what follows may be anything.
pub(super) fn starts_word(text: &str, needle: &str) -> bool {
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    text.match_indices(needle)
        .any(|(at, _)| needle.starts_with('/') || !text[..at].chars().next_back().is_some_and(name_char))
}

/// `sudo` of `/usr/bin/sudo`, `C:/x/sudo.exe` or `EXEC:sudo`.
pub(in crate::policy) fn program_name(word: &str) -> &str {
    let base = word.rsplit(['/', '\\', ':']).next().unwrap_or(word);
    base.strip_suffix(".exe").unwrap_or(base)
}

/// Whether `rack mode ...` (the words after `rack`) only reads the mode or adds limits, which only
/// tightens: `mode show`, `mode list`, `mode narrow MODE`, `mode limit list`, `mode limit add ...`,
/// `mode limit apply JOB`.
pub(super) fn tightens_or_reads(rest: &[&str]) -> bool {
    rest.iter()
        .position(|w| *w == "mode")
        .is_some_and(|at| mode_tightens_or_reads(&rest[at + 1..]))
}

/// The same test on the words after `rack mode`.
pub(in crate::policy) fn mode_tightens_or_reads<S: AsRef<str>>(after_mode: &[S]) -> bool {
    let word = |i: usize| after_mode.get(i).map(AsRef::as_ref);
    matches!(
        (word(0), word(1)),
        (Some("show" | "list" | "narrow"), _) | (Some("limit"), Some("list" | "add" | "apply"))
    )
}

/// The first word after `rack`'s global `--state FILE`, and the one after it.
pub(super) fn rack_subcommand<'a>(rest: &[&'a str]) -> Option<(&'a str, Option<&'a str>)> {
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

impl Protected {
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
                // Only a system install with a declared full grant lets `sudo` through; the rest of
                // the scan still runs on the whole line, so a protected place stays refused.
                if name == "sudo" && self.system.sudo_full {
                    if let Some(why) = sudo_line_refusal(&text) {
                        return Some(why);
                    }
                    continue;
                }
                return Some(format!("`{name}` runs commands as another user"));
            }
            if self.system.on
                && name == "systemctl"
                && words[i + 1..].iter().any(|w| program_name(w).starts_with("rack"))
            {
                return Some("`systemctl` on a rack unit is the owner's, as root".to_owned());
            }
            let is_rack = name == "rack" || rack_exe.as_deref() == Some(*w);
            if is_rack && let Some((sub, next)) = rack_subcommand(&words[i + 1..]) {
                if self.system.on && sub == "install" {
                    return Some("`rack install` is the owner's, as root".to_owned());
                }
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
                if sub == "daemon"
                    && let Some(flag) = words[i + 1..].iter().find(|w| OWNER_DAEMON_FLAGS.contains(w))
                {
                    return Some(format!(
                        "`rack daemon {flag}` is the owner's: it vouches for the worker folder or starts an unattended \
                         child"
                    ));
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
        if let Some(b) = self.system.names.iter().find(|b| contains_word(text, b)) {
            return Some(format!("the command names {b}, a protected file of the system install"));
        }
        if let Some(n) = self.system.rack_named_needles.iter().find(|n| starts_word(text, n)) {
            return Some(format!(
                "the command names {n}..., a sudoers drop-in or service unit of the rack system install"
            ));
        }
        self.roots.iter().filter(|r| !r.write_only).find_map(|root| {
            root.needles
                .iter()
                .find(|n| contains_word(text, n))
                .map(|n| format!("the command names the protected {n}"))
        })
    }
}

#[cfg(test)]
mod tests {

    use super::super::tests::{cwd, unix};
    use super::super::*;
    use super::*;
    use crate::policy::tests::Fixture;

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
            "rack root-update".to_owned(),
            "/usr/local/bin/rack root-update".to_owned(),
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
            // The owner vouches for the worker folder and starts the unattended child.
            "rack daemon --trust-instructions".to_owned(),
            "rack daemon --child".to_owned(),
            "/opt/rack/rack daemon --once --child".to_owned(),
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
            "rack daemon --once",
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
            system: None,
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
}
