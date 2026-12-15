//! The grep gate of `docs/layout.md`: only `rack::layout` decides where rack's files are. A source
//! file that finds the config directory or reads a path variable on its own fails here, so a
//! second install mode cannot be bypassed by one forgotten call.

use std::fs;
use std::path::{Path, PathBuf};

/// What may appear only where the allow-list says.
const GATED: &[&str] = &[
    "default_dir(",
    "\"RACK_POLICY\"",
    "\"RACK_STATE\"",
    "\"RACK_CONFIG\"",
    "\"XDG_CONFIG_HOME\"",
    "\"APPDATA\"",
];

/// (file under `crates/`, gated string, why it may stay there). Keep it short: each entry is a
/// path `Layout` does not own yet.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "rack/src/policy/mod.rs",
        "\"XDG_CONFIG_HOME\"",
        "a name removed from a job's environment, not read",
    ),
    (
        "rack/src/policy/mod.rs",
        "\"APPDATA\"",
        "a name removed from a job's environment, not read",
    ),
    (
        "rack/src/policy/protected/mod.rs",
        "\"RACK_CONFIG\"",
        "protected set, moves to Layout in phase 4",
    ),
    (
        "rack/src/policy/protected/mod.rs",
        "\"APPDATA\"",
        "protected set, moves to Layout in phase 4",
    ),
];

/// Files that own the gated strings: `layout.rs` resolves them, `config.rs` reads `rack.conf`.
const OWNERS: &[&str] = &["rack/src/layout.rs", "rack/src/config.rs"];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn only_layout_finds_the_config_directory_and_reads_path_variables() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for dir in ["rack/src", "racking-mcp/src"] {
        sources(&crates.join(dir), &mut files);
    }
    assert!(files.len() > 20, "scanned only {} files: wrong directory?", files.len());
    let mut offenders = Vec::new();
    for file in &files {
        let name = file
            .strip_prefix(&crates)
            .expect("under crates/")
            .to_string_lossy()
            .replace('\\', "/");
        if OWNERS.contains(&name.as_str()) {
            continue;
        }
        let text = fs::read_to_string(file).expect("read source");
        let lines: Vec<&str> = text.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            // The unit tests sit at the end of each file and may name any variable they set up.
            if line.trim() == "#[cfg(test)]" && lines.get(n + 1).is_some_and(|l| l.contains("mod tests")) {
                break;
            }
            if line.trim_start().starts_with("//") {
                continue;
            }
            for gated in GATED {
                let allowed = ALLOWED.iter().any(|(f, g, _)| *f == name && g == gated);
                if line.contains(gated) && !allowed {
                    offenders.push(format!("crates/{name}:{}: {gated}: {}", n + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these lines find rack's files without rack::layout::Layout (resolve the Layout once and pass it \
         down, or add a justified entry to ALLOWED in this test; see docs/layout.md):\n{}",
        offenders.join("\n")
    );
}
