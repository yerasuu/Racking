//! Merging hook entries into, and out of, a Claude Code `settings.json` document. Pure: it works
//! on a `serde_json::Value`, touches nothing but the entries it was given, and says whether it
//! changed anything. Foreign keys, hooks and their order are kept.

use serde_json::{Map, Value, json};

/// One command hook this installer owns, identified by its `command` text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HookEntry {
    /// `SessionStart`, `Stop`...
    pub(crate) event: &'static str,
    pub(crate) command: String,
    /// `Some("powershell")` where the command is a PowerShell line.
    pub(crate) shell: Option<&'static str>,
    pub(crate) async_rewake: bool,
    pub(crate) timeout: u32,
}

impl HookEntry {
    fn to_json(&self) -> Value {
        let mut hook = Map::new();
        hook.insert("type".to_owned(), json!("command"));
        if let Some(shell) = self.shell {
            hook.insert("shell".to_owned(), json!(shell));
        }
        hook.insert("command".to_owned(), json!(self.command));
        if self.async_rewake {
            hook.insert("asyncRewake".to_owned(), json!(true));
        }
        hook.insert("timeout".to_owned(), json!(self.timeout));
        Value::Object(hook)
    }
}

fn is_ours(hook: &Value, entry: &HookEntry) -> bool {
    hook.get("command").and_then(Value::as_str) == Some(entry.command.as_str())
}

/// Whether `doc` already has `entry` under its event.
pub(crate) fn has(doc: &Value, entry: &HookEntry) -> bool {
    doc.get("hooks")
        .and_then(|h| h.get(entry.event))
        .and_then(Value::as_array)
        .is_some_and(|groups| {
            groups.iter().any(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .is_some_and(|hooks| hooks.iter().any(|h| is_ours(h, entry)))
            })
        })
}

/// Adds every entry `doc` lacks, each in a group of its own at the end of its event's list.
/// Returns whether anything was added.
///
/// # Errors
///
/// `doc`, its `hooks` or an event's list has an unexpected type: the file is not touched.
pub(crate) fn add(doc: &mut Value, entries: &[HookEntry]) -> Result<bool, String> {
    let mut changed = false;
    for entry in entries {
        if has(doc, entry) {
            continue;
        }
        let root = doc.as_object_mut().ok_or("the settings file is not a JSON object")?;
        let hooks = root
            .entry("hooks")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or("\"hooks\" in the settings file is not an object")?;
        hooks
            .entry(entry.event)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| format!("\"hooks.{}\" in the settings file is not a list", entry.event))?
            .push(json!({ "hooks": [entry.to_json()] }));
        changed = true;
    }
    Ok(changed)
}

/// Removes the entries (matched by command) and only what that empties: their group, then the
/// event's list, then `hooks`. Returns whether anything was removed.
///
/// # Errors
///
/// As [`add`].
pub(crate) fn remove(doc: &mut Value, entries: &[HookEntry]) -> Result<bool, String> {
    if doc.get("hooks").is_none() {
        return Ok(false);
    }
    let root = doc.as_object_mut().ok_or("the settings file is not a JSON object")?;
    let hooks = root
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .ok_or("\"hooks\" in the settings file is not an object")?;
    let mut removed = false;
    for entry in entries {
        let Some(list) = hooks.get_mut(entry.event) else {
            continue;
        };
        let groups = list
            .as_array_mut()
            .ok_or_else(|| format!("\"hooks.{}\" in the settings file is not a list", entry.event))?;
        let mut emptied = false;
        for group in groups.iter_mut() {
            let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                continue;
            };
            let before = inner.len();
            inner.retain(|h| !is_ours(h, entry));
            if inner.len() != before {
                removed = true;
                emptied |= inner.is_empty();
            }
        }
        if emptied {
            groups.retain(|g| g.get("hooks").and_then(Value::as_array).is_none_or(|h| !h.is_empty()));
        }
        if emptied && groups.is_empty() {
            hooks.remove(entry.event);
        }
    }
    if removed && hooks.is_empty() {
        root.remove("hooks");
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(event: &'static str, command: &str) -> HookEntry {
        HookEntry {
            event,
            command: command.to_owned(),
            shell: None,
            async_rewake: true,
            timeout: 3600,
        }
    }

    #[test]
    fn add_keeps_foreign_keys_and_hooks() {
        let mut doc = json!({
            "theme": "dark",
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "mine"}]}], "PreToolUse": []}
        });
        let ours = [entry("Stop", "/a/wake.sh"), entry("SessionStart", "/a/wake.sh")];
        assert!(add(&mut doc, &ours).expect("add"));
        assert_eq!(doc["theme"], "dark");
        assert_eq!(doc["hooks"]["PreToolUse"], json!([]));
        assert_eq!(doc["hooks"]["Stop"][0]["hooks"][0]["command"], "mine");
        assert_eq!(doc["hooks"]["Stop"][1]["hooks"][0]["command"], "/a/wake.sh");
        assert_eq!(doc["hooks"]["SessionStart"][0]["hooks"][0]["asyncRewake"], true);
        let again = doc.clone();
        assert!(!add(&mut doc, &ours).expect("again"));
        assert_eq!(doc, again);
    }

    #[test]
    fn remove_takes_only_ours_and_what_that_empties() {
        let mut doc = json!({"keep": 1, "hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": "mine"}, {"type": "command", "command": "/a/wake.sh"}]}]}});
        let ours = [entry("Stop", "/a/wake.sh")];
        assert!(remove(&mut doc, &ours).expect("remove"));
        assert_eq!(doc["hooks"]["Stop"][0]["hooks"].as_array().map(Vec::len), Some(1));
        assert!(!remove(&mut doc, &ours).expect("again"));

        let mut only = json!({"keep": 1});
        add(&mut only, &ours).expect("add");
        assert!(remove(&mut only, &ours).expect("remove"));
        assert_eq!(only, json!({"keep": 1}));
    }

    #[test]
    fn odd_shapes_are_errors_not_overwrites() {
        let ours = [entry("Stop", "x")];
        assert!(add(&mut json!([]), &ours).is_err());
        assert!(add(&mut json!({"hooks": 3}), &ours).is_err());
        assert!(add(&mut json!({"hooks": {"Stop": {}}}), &ours).is_err());
        assert!(remove(&mut json!({"hooks": []}), &ours).is_err());
    }
}
