//! The unattended child's second layer (decision #124): it answers the job it was given and sends
//! nothing nobody asked for. With `RACK_UNATTENDED=1`, in every mode, the hook denies `rack
//! notify`, `rack report` and `rack say` without `--reply-to` (and `racking_notify`,
//! `racking_report`, `racking_say` without `reply_to`), wherever `rack` appears as the command of a
//! segment's words. `rack accept`, `rack reject`, `rack result` and `rack say ... --reply-to JOB`
//! pass to what the mode says.
//!
//! A tripwire like `background`: it reads the text with every quote and backslash taken as a
//! space, so `sh -c 'rack notify ...'` is caught and `grep 'rack report' docs` is denied too. It
//! does not follow a `rack` reached through a variable or another name.

use serde_json::Value;

use super::shape::{COMMAND_FIELDS, Call, racking_tool};
use crate::policy::protected::program_name;

/// `rack` commands that send a new message, report or notice.
const SENDERS: &[&str] = &["say", "notify", "report"];

/// Why the call would send something nobody asked for, if it would.
pub(super) fn refusal(c: &Call, rack_exe: Option<&str>) -> Option<String> {
    if let Some(tool) = racking_tool(c.tool) {
        let replies = c.input.get("reply_to").is_some_and(|v| !v.is_null());
        return match tool {
            "racking_notify" | "racking_report" => Some(format!("{tool} sends something nobody asked for")),
            "racking_say" if !replies => {
                Some("racking_say without reply_to sends a message nobody asked for".to_owned())
            }
            _ => None,
        };
    }
    COMMAND_FIELDS
        .iter()
        .filter_map(|name| c.input.get(*name).and_then(Value::as_str))
        .find_map(|command| sender(command, rack_exe))
}

/// The first `rack say|notify|report` in a command line that is not a reply. The command is
/// found with quotes read as spaces (towards denying); `--reply-to` counts only outside quotes, so
/// a quoted text cannot pass for it.
fn sender(command: &str, rack_exe: Option<&str>) -> Option<String> {
    let loose: Vec<char> = command
        .chars()
        .map(|c| if matches!(c, '\'' | '"' | '\\') { ' ' } else { c })
        .collect();
    let strict = unquoted(command);
    let mut start = 0;
    for end in (0..=loose.len()).filter(|i| loose.get(*i).is_none_or(|c| "\n;&|(){}`".contains(*c))) {
        let segment: String = loose[start..end].iter().collect();
        let words: Vec<&str> = segment.split_whitespace().collect();
        if let Some(at) = words
            .iter()
            .position(|w| program_name(w) == "rack" || Some(*w) == rack_exe)
            && let Some(sub) = words.get(at + 1).filter(|s| SENDERS.contains(*s))
        {
            let plain: String = strict[start..end].iter().collect();
            let reply = plain
                .split_whitespace()
                .any(|w| w == "--reply-to" || w.starts_with("--reply-to="));
            if !(*sub == "say" && reply) {
                return Some(format!("`rack {sub}` sends something nobody asked for"));
            }
        }
        start = end + 1;
    }
    None
}

/// The command line, one char per char, with quoted text, the quotes and escaped characters as
/// spaces.
fn unquoted(command: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(command.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in command.chars() {
        let plain = match (quote, c) {
            _ if escaped => {
                escaped = false;
                false
            }
            (Some('\''), '\'') | (Some('"'), '"') => {
                quote = None;
                false
            }
            (Some('"') | None, '\\') => {
                escaped = true;
                false
            }
            (Some(_), _) => false,
            (None, '\'' | '"') => {
                quote = Some(c);
                false
            }
            (None, _) => true,
        };
        out.push(if plain { c } else { ' ' });
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn check(tool: &str, input: &Value) -> Option<String> {
        refusal(
            &Call {
                tool,
                input: input.as_object().expect("object"),
                cwd: "/w",
            },
            Some("/opt/rack/rack"),
        )
    }

    #[test]
    fn unasked_messages_are_found_in_any_command_form() {
        for command in [
            "rack say linux done",
            "rack say '*' hello",
            "rack notify linux 'CI is red'",
            "rack report linux Findings --body x",
            "rack report linux Findings --body x --reply-to j3",
            "/opt/rack/rack notify linux hi",
            "/usr/local/bin/rack say linux hi",
            "rack.exe report linux T",
            "cd /w && rack say linux hi",
            "rack say linux ok --reply-to j3; rack say linux more",
            "sh -c 'rack notify linux x'",
            "echo hi | xargs rack say linux",
            "RACK_URL=x rack say linux hi",
            "rack say linux 'not --reply-to'",
            "rack say linux \"--reply-to j3\"",
            "rack say linux \\--reply-to j3",
        ] {
            assert!(check("Bash", &json!({"command": command})).is_some(), "{command}");
        }
        for (tool, input) in [
            ("mcp__racking__racking_notify", json!({"to": "linux", "text": "x"})),
            ("mcp__racking__racking_report", json!({"to": "linux", "title": "x"})),
            ("mcp__racking__racking_say", json!({"to": "linux", "text": "x"})),
            (
                "mcp__racking__racking_say",
                json!({"to": "linux", "text": "x", "reply_to": null}),
            ),
            ("PowerShell", json!({"command": "rack notify linux x"})),
        ] {
            assert!(check(tool, &input).is_some(), "{tool} {input}");
        }
    }

    #[test]
    fn answers_to_the_job_pass() {
        for command in [
            "rack accept j7",
            "rack reject j7 --reason 'not mine'",
            "rack result j7 --body 'report ready, say hi'",
            "rack result j7 --failed --body 'notify failed'",
            "rack say linux fix/vulkan-probe --reply-to j3",
            "rack say linux done --reply-to=j3",
            "rack show j7",
            "rack",
            "echo report",
            "cargo test && rack result j7 --body ok",
        ] {
            assert_eq!(check("Bash", &json!({"command": command})), None, "{command}");
        }
        for (tool, input) in [
            (
                "mcp__racking__racking_say",
                json!({"to": "linux", "text": "x", "reply_to": "j3"}),
            ),
            ("mcp__racking__racking_result", json!({"job": "j7"})),
            ("mcp__racking__racking_accept", json!({"job": "j7"})),
            ("Read", json!({"file_path": "/w/report.md"})),
        ] {
            assert_eq!(check(tool, &input), None, "{tool}");
        }
    }
}
