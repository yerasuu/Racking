//! The unattended child's extra layer: no command may outlive its turn. `crew daemon` runs its
//! `claude` child with `CREW_UNATTENDED=1` (`UNATTENDED_VAR`), which reaches this hook through
//! `claude`; in every mode the hook then denies the forms that start something in the background:
//! a `&` that is not part of `&&`, `>&`, `&>` or `|&`, `nohup`, `setsid`, `disown`, `coproc`,
//! `systemd-run` as any word, `at` and `batch` as a command, and `run_in_background` in any tool.
//!
//! A tripwire like the protected set: it reads the text, not a shell's parse, so it errs towards
//! denying (`echo "a & b"` is denied; single quotes and a backslash make `&` plain). The variable
//! only ever adds this layer; nothing reads it to allow anything.

use serde_json::Value;

use super::shape::{COMMAND_FIELDS, Call};
use crate::policy::protected::{program_name, words};

/// Set to `1` in the environment of the daemon's `claude` child (`config::child_env`).
pub const UNATTENDED_VAR: &str = "CREW_UNATTENDED";

/// Programs that detach what they run, denied wherever they appear as a word.
const DETACHERS: &[&str] = &["nohup", "setsid", "disown", "coproc", "systemd-run"];
/// Programs that queue a command for later, denied as the command of a segment.
const SCHEDULERS: &[&str] = &["at", "batch"];
/// Words before the command of a segment that run what follows it.
const PREFIXES: &[&str] = &[
    "sudo", "env", "nice", "time", "command", "exec", "builtin", "xargs", "timeout", "stdbuf", "ionice", "then", "do",
    "else", "if", "while", "until", "!",
];

/// Whether `value` (the variable's value) marks the unattended child.
#[must_use]
pub fn unattended(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// Why the call would start something that outlives the turn, if it would.
pub(super) fn refusal(c: &Call) -> Option<String> {
    if c.input.get("run_in_background") == Some(&Value::Bool(true)) {
        return Some("run_in_background starts a command that outlives the turn".to_owned());
    }
    COMMAND_FIELDS
        .iter()
        .filter_map(|name| c.input.get(*name).and_then(Value::as_str))
        .find_map(form)
}

/// The background form in a command line, if any.
fn form(command: &str) -> Option<String> {
    let text = unquoted(command);
    if lone_ampersand(&text) {
        return Some("`&` runs a command in the background".to_owned());
    }
    if let Some(word) = words(&text).into_iter().find(|w| DETACHERS.contains(&program_name(w))) {
        return Some(format!("`{word}` detaches a command from the turn"));
    }
    text.split(['\n', ';', '&', '|', '(', ')', '{', '}', '`'])
        .find_map(|segment| {
            segment
                .split_whitespace()
                .find(|w| !(PREFIXES.contains(w) || w.starts_with('-') || assignment(w) || w.parse::<u64>().is_ok()))
                .filter(|w| SCHEDULERS.contains(&program_name(w)))
        })
        .map(|word| format!("`{word}` queues a command to run later"))
}

/// `NAME=value` before a command.
fn assignment(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// The command line without what a shell takes literally: single-quoted text and a character
/// after a backslash, each replaced by a space. Double-quoted text stays, since `$(...)` inside
/// it still runs.
fn unquoted(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                }
                out.push(' ');
            }
            '\\' => {
                chars.next();
                out.push(' ');
            }
            c => out.push(c),
        }
    }
    out
}

/// A `&` that is not one half of `&&` nor part of `>&`, `<&`, `&>`, `|&` or `;&`.
fn lone_ampersand(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().any(|(i, &b)| {
        let before = i.checked_sub(1).map(|j| bytes[j]);
        let after = bytes.get(i + 1).copied();
        b == b'&' && !matches!(before, Some(b'&' | b'>' | b'<' | b'|' | b';')) && !matches!(after, Some(b'&' | b'>'))
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn bash(command: &str) -> Option<String> {
        let input = json!({"command": command});
        refusal(&Call {
            tool: "Bash",
            input: input.as_object().expect("object"),
            cwd: "/w",
        })
    }

    #[test]
    fn background_forms_are_found() {
        for command in [
            "sleep 100 &",
            "sleep 100 & echo started",
            "(make watch &)",
            "server&",
            "{ sleep 9; } & disown",
            "nohup ./serve",
            "env FOO=1 nohup ./serve > log 2>&1",
            "setsid -f ./serve",
            "/usr/bin/setsid ./serve",
            "disown -a",
            "coproc cat",
            "systemd-run --user ./serve",
            "echo 'make' | at now + 1 minute",
            "at -f job.sh now",
            "cd /w && batch < jobs",
            "sudo at now",
            "echo \"$(sleep 5 &)\"",
            "echo \"a & b\"",
        ] {
            assert!(bash(command).is_some(), "{command}");
        }
    }

    #[test]
    fn foreground_commands_pass() {
        for command in [
            "cargo test && cargo clippy",
            "make || true",
            "cmd 2>&1 | tee log",
            "cmd &> log",
            "cmd >& log",
            "cmd |& tee log",
            "echo 'a & b'",
            "echo a \\& b",
            "grep -r 'nohup' .",
            "look at this",
            "git log --format=batch",
            "cat at.txt batch.txt",
            "crew show j7",
        ] {
            assert_eq!(bash(command), None, "{command}");
        }
    }

    #[test]
    fn run_in_background_is_denied_in_any_tool_and_only_the_value_1_marks_the_child() {
        for (tool, input) in [
            ("Bash", json!({"command": "cargo build", "run_in_background": true})),
            ("Agent", json!({"prompt": "x", "run_in_background": true})),
        ] {
            let call = Call {
                tool,
                input: input.as_object().expect("object"),
                cwd: "/w",
            };
            assert!(refusal(&call).is_some(), "{tool}");
        }
        let input = json!({"command": "cargo build", "run_in_background": false});
        let call = Call {
            tool: "Bash",
            input: input.as_object().expect("object"),
            cwd: "/w",
        };
        assert_eq!(refusal(&call), None);
        assert!(unattended(Some(std::ffi::OsStr::new("1"))));
        for other in [None, Some("0"), Some(""), Some("true")] {
            assert!(!unattended(other.map(std::ffi::OsStr::new)), "{other:?}");
        }
    }
}
