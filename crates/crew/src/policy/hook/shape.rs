//! The shape of a hook input: the fields Claude Code writes for a `PreToolUse` call, and the
//! helpers that read a tool's input by its fields (command lines, file paths, URLs, every string)
//! rather than by the tool's name, shared with `crate::policy::limits`.

use serde_json::Value;

/// The tool call as the hooks reference documents it.
pub(in crate::policy) struct Call<'a> {
    pub(in crate::policy) tool: &'a str,
    pub(in crate::policy) input: &'a serde_json::Map<String, Value>,
    pub(in crate::policy) cwd: &'a str,
}

pub(super) fn call(input: &Value) -> Result<Call<'_>, String> {
    if input["hook_event_name"] != "PreToolUse" {
        return Err("the input is not a PreToolUse event".to_owned());
    }
    let tool = input["tool_name"].as_str().ok_or("tool_name is missing")?;
    let tool_input = input["tool_input"].as_object().ok_or("tool_input is missing")?;
    let cwd = input["cwd"].as_str().ok_or("cwd is missing")?;
    Ok(Call {
        tool,
        input: tool_input,
        cwd,
    })
}

/// The tool name of the `crewwire` MCP server (`mcp__crewwire__NAME`), so another server cannot
/// borrow a Crewwire tool's name.
pub(in crate::policy) fn crewwire_tool(tool: &str) -> Option<&str> {
    tool.strip_prefix("mcp__crewwire__")
}

/// Input fields that hold a command line, in any tool (Bash, PowerShell, Monitor, an MCP shell...).
pub(in crate::policy) const COMMAND_FIELDS: &[&str] = &["command", "script", "cmd"];

/// Tools whose input is judged by its fields alone; any other tool also has every string scanned.
pub(in crate::policy) const KNOWN_TOOLS: &[&str] = &[
    "Bash",
    "Read",
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "Glob",
    "Grep",
    "WebFetch",
    "WebSearch",
    "Agent",
    "Task",
];

/// Every string in a JSON value, keys included, depth first.
pub(in crate::policy) fn collect_strings<'v>(value: &'v Value, out: &mut Vec<&'v str>) {
    match value {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|v| collect_strings(v, out)),
        Value::Object(map) => map.iter().for_each(|(k, v)| {
            out.push(k);
            collect_strings(v, out);
        }),
        _ => {}
    }
}

/// `host:port` of an http(s) URL, the port filled in from the scheme.
pub(in crate::policy) fn host_port(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let default = match scheme.to_ascii_lowercase().as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some(format!("{host}:{}", port.parse::<u16>().ok()?)),
        None => Some(format!("{authority}:{default}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_port_of_urls() {
        assert_eq!(host_port("https://a.b/x").as_deref(), Some("a.b:443"));
        assert_eq!(host_port("http://a.b:8080?x").as_deref(), Some("a.b:8080"));
        assert_eq!(host_port("ftp://a.b/"), None);
        assert_eq!(host_port("https://u@a.b/"), None);
    }
}
