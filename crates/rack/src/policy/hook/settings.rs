//! `rack policy settings`: the `--settings` file that registers the hook in a worker's Claude Code
//! session, with or without a policy.

use serde_json::{Value, json};

use crate::layout::Sudo;
use crate::policy::Policy;

/// The `--settings` file for a worker's Claude Code session with a policy: see `settings_for`.
#[must_use]
pub fn settings(policy: &Policy, rack_exe: &str) -> Value {
    settings_for(Some(policy), rack_exe)
}

/// The `--settings` file for a worker's Claude Code session: this hook on every tool call, mode
/// `default`, allow rules for the exact commands of enabled profiles, and the owner's choice to
/// accept messages from their other sessions in this session only. It is the same in every mode:
/// the hook reads the mode on each call, so switching needs no restart. Without a policy there are
/// no allow rules and only `sudo` is denied outright. Keys:
/// <https://code.claude.com/docs/en/settings-reference.md> (`hooks`, `permissions`,
/// `crossSessionInbound`) and <https://code.claude.com/docs/en/permissions.md>.
///
/// Why `default` and not `bypassPermissions`, even in `auto`: per the hooks reference, a command hook
/// that crashes or times out is a non-blocking error and the call goes on as if there were no
/// hook. Under `bypassPermissions` that runs the call unchecked (fail open); under `default` the
/// call falls back to Claude Code's own prompt (fail towards the owner). So the hook answers
/// `allow` itself to keep `auto` free of prompts. Checked on 2026-12-12 against Claude Code 2.1.337 (Linux, `claude -p`): a hook that is missing or exits 1 falls back to Claude Code's own check.
#[must_use]
pub fn settings_for(policy: Option<&Policy>, rack_exe: &str) -> Value {
    settings_in(policy, rack_exe, Sudo::Actions)
}

/// `settings_for` on an install whose grant is `sudo`: with `Sudo::Full` (a system install on a
/// declared machine) the static `Bash(sudo *)` deny is left out, since a deny rule there would
/// outrank the hook for the whole session; the hook still judges every `sudo` call (in `auto` it
/// lets an ordinary `sudo CMD` through, and denies it again once the grant falls back to actions).
#[must_use]
pub fn settings_in(policy: Option<&Policy>, rack_exe: &str, sudo: Sudo) -> Value {
    let enabled = || {
        policy
            .into_iter()
            .flat_map(|p| p.profiles.values())
            .filter(|p| p.enabled)
    };
    let allow: Vec<String> = enabled()
        .flat_map(|p| &p.run)
        // A rule with a wildcard is wider in Claude Code's syntax than in ours; the hook allows those.
        .filter(|r| !r.args.iter().any(|a| crate::policy::glob::is_pattern(a)))
        .map(|r| format!("Bash({})", r.display()))
        .collect();
    let mut deny = match sudo {
        Sudo::Full => Vec::new(),
        Sudo::Actions => vec!["Bash(sudo *)".to_owned()],
    };
    // With a policy, its static denials stay as before; settings are read once, so they hold in every mode.
    if policy.is_some() {
        deny.push("WebSearch".to_owned());
        if enabled().all(|p| p.network.is_empty()) {
            deny.push("WebFetch".to_owned());
        }
    }
    json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": rack_exe,
                    "args": ["policy", "hook"],
                    "timeout": 30
                }]
            }]
        },
        "permissions": { "defaultMode": "default", "allow": allow, "deny": deny },
        "crossSessionInbound": "accept"
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Hook, POLICY};
    use super::*;

    #[test]
    fn settings_register_the_hook_and_exact_rules() {
        let h = Hook::new(
            "hook-settings",
            &POLICY.replace("allow_run = [", "allow_run = [ { cmd = \"/usr/bin/uptime\" }, "),
        );
        let s = settings(&h.policy, "/opt/rack/rack");
        assert_eq!(
            s["hooks"]["PreToolUse"][0]["hooks"][0]["args"],
            json!(["policy", "hook"])
        );
        assert_eq!(s["permissions"]["allow"], json!(["Bash(/usr/bin/uptime)"]));
        assert_eq!(s["crossSessionInbound"], "accept");
        assert!(
            !s["permissions"]["deny"]
                .as_array()
                .expect("deny")
                .contains(&json!("WebFetch"))
        );
    }

    #[test]
    fn settings_need_no_policy() {
        let s = settings_for(None, "/opt/rack/rack");
        assert_eq!(s["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "/opt/rack/rack");
        assert_eq!(s["permissions"]["defaultMode"], "default");
        assert_eq!(s["permissions"]["allow"], json!([]));
        assert_eq!(s["permissions"]["deny"], json!(["Bash(sudo *)"]));
        assert_eq!(s["crossSessionInbound"], "accept");
    }

    #[test]
    fn a_full_grant_leaves_sudo_to_the_hook() {
        let s = settings_in(None, "/usr/local/bin/rack", Sudo::Full);
        assert_eq!(s["permissions"]["deny"], json!([]));
        assert_eq!(
            settings_in(None, "/x/rack", Sudo::Actions),
            settings_for(None, "/x/rack")
        );
    }
}
