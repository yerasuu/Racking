//! Files protected by what they are rather than where: the agent instruction files (`CLAUDE.md`,
//! `CLAUDE.local.md`, `AGENTS.md`) anywhere, Claude Code's per-project settings and hooks, and the
//! sudoers and polkit files. Reading stays allowed; writing is the owner's.

use super::command::{WRITE_VERBS, program_name};
use super::under;

/// System files that decide who may run what as root (Unix): writing them is refused, reading is
/// not. `/etc/sudoers` counts as a prefix, so `sudoers.d/`, `sudoers.tmp` and the like are covered.
pub(super) const SUDOERS: &str = "/etc/sudoers";

pub(super) const POLKIT_DIRS: &[&str] = &["/etc/polkit-1", "/usr/share/polkit-1"];

/// Instruction files an agent loads at the start of every session, wherever they are (the workdir,
/// a repo checkout, `.claude/CLAUDE.md`, a subdirectory). Writing one would steer every later
/// unattended launch, so only the owner may; reading them stays free: they are the worker's own
/// instructions. Compared without case, as Windows and macOS file systems do.
pub(super) const INSTRUCTION_FILES: &[&str] = &["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"];

/// The reason given for a write to the sudoers or polkit files.
pub(super) const PRIVILEGE: &str = "a file that decides who runs what as root (sudoers, polkit), which only the owner \
                         changes, as root, outside the session (rack root setup prints what to install)";

/// Whether `path` (cleaned, absolute) is a sudoers file or lies in a polkit rules directory.
pub(super) fn privilege_file(path: &str) -> bool {
    path.starts_with(SUDOERS) || POLKIT_DIRS.iter().any(|d| under(path, d))
}

/// The reason given for a write to one of `INSTRUCTION_FILES`.
pub(super) const INSTRUCTIONS: &str = "an agent instruction file (CLAUDE.md, CLAUDE.local.md, AGENTS.md), which only the owner \
                            edits (in mode open, or from a terminal outside the session)";

/// Whether the last component of `path` is one of `INSTRUCTION_FILES`.
pub(super) fn instruction_file(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    INSTRUCTION_FILES.iter().any(|f| name.eq_ignore_ascii_case(f))
}

/// The instruction file a command line writes: the target of a redirection, or any word of a line
/// that runs a writing program (`tee`, `cp`, `mv`, `Set-Content`...) or edits in place (`sed -i`,
/// `perl -i`). A redirection only counts for its target, so `cat CLAUDE.md > /tmp/x` still reads.
pub(super) fn instruction_write(text: &str, words: &[&str]) -> Option<String> {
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

/// Names protected in every project: `.claude/settings*.json`, `.claude/hooks/...`, `.mcp.json`.
/// Byte comparisons, so a name in any script cannot split a character.
pub(super) fn name_rule(path: &str) -> Option<&'static str> {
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

    use super::super::tests::{cwd, sources, unix};
    use super::super::*;
    use super::*;
    use crate::policy::tests::Fixture;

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
