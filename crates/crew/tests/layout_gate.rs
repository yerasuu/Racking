//! The grep gate of `docs/layout.md`: only `crew::layout` decides where crew's files are. A source
//! file that finds the config directory or reads a path variable on its own fails here, so a
//! second install mode cannot be bypassed by one forgotten call.

use std::fs;
use std::path::{Path, PathBuf};

/// What may appear only where the allow-list says.
const GATED: &[&str] = &[
    "default_dir(",
    "\"CREW_POLICY\"",
    "\"CREW_STATE\"",
    "\"CREW_CONFIG\"",
    "\"XDG_CONFIG_HOME\"",
    "\"APPDATA\"",
    "\"HOME\"",
    "\"USERPROFILE\"",
    "\"CLAUDE_CONFIG_DIR\"",
];

/// (file under `crates/`, gated string, why it may stay there). Keep it short: each entry is a
/// path `Layout` does not own yet.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "crew/src/policy/mod.rs",
        "\"XDG_CONFIG_HOME\"",
        "a name removed from a job's environment, not read",
    ),
    (
        "crew/src/policy/mod.rs",
        "\"APPDATA\"",
        "a name removed from a job's environment, not read",
    ),
    (
        "crew/src/policy/mod.rs",
        "\"HOME\"",
        "a name removed from a job's environment, not read",
    ),
];

/// Files that own the gated strings: `layout.rs` resolves them, `config.rs` reads `crew.conf`,
/// the platform files name each system's home variable (`platform::HOME_VAR`).
const OWNERS: &[&str] = &[
    "crew/src/layout.rs",
    "crew/src/config.rs",
    "crew/src/platform/unix.rs",
    "crew/src/platform/windows.rs",
];

/// What the protected set (`policy/protected/`) may not do at all: read the environment, find the
/// running binary or the passwd entry. `Layout::protected_sources` does, and hands it `Sources`.
const PROTECTED_READS: &[&str] = &[
    "env::var",
    "var_os(",
    "current_exe(",
    "own_passwd(",
    "HOME_VAR",
    "from_env(",
];

/// Whether line `n` opens the unit tests: `#[cfg(test)]` (or `#[cfg(all(test, unix))]`...) above
/// `mod tests`.
fn test_module_at(lines: &[&str], n: usize) -> bool {
    let line = lines[n].trim();
    line.starts_with("#[cfg(") && line.contains("test") && lines.get(n + 1).is_some_and(|l| l.contains("mod tests"))
}

/// The lines of `file` before its unit tests, without comment lines, numbered from 1.
fn code_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let lines: Vec<&str> = text.lines().collect();
    let end = lines
        .iter()
        .enumerate()
        .position(|(n, _)| test_module_at(&lines, n))
        .unwrap_or(lines.len());
    lines
        .into_iter()
        .take(end)
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with("//"))
        .map(|(n, l)| (n + 1, l))
}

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
    for dir in ["crew/src", "crewwire-mcp/src"] {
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
            if test_module_at(&lines, n) {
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
        "these lines find crew's files without crew::layout::Layout (resolve the Layout once and pass it \
         down, or add a justified entry to ALLOWED in this test; see docs/layout.md):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn the_protected_set_takes_its_places_from_the_layout() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/policy/protected");
    let mut files = Vec::new();
    sources(&dir, &mut files);
    assert!(files.len() >= 3, "scanned only {} files: wrong directory?", files.len());
    let mut offenders = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).expect("read source");
        for (n, line) in code_lines(&text) {
            for gated in PROTECTED_READS.iter().chain(GATED) {
                if line.contains(gated) {
                    offenders.push(format!("{}:{n}: {gated}: {}", file.display(), line.trim()));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "the protected set reads where things are on its own; it must get them from \
         Layout::protected_sources (docs/layout.md):\n{}",
        offenders.join("\n")
    );
}
