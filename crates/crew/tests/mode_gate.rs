//! The grep gate of the mode (decision #101, phase 3; `docs/layout.md`): only `crew::layout` and
//! `crew::policy::mode_store` decide where the worker's mode is and who may write it. A source file
//! that names a mode file or reads, writes or locks one on its own fails here, so the system
//! install's root-owned `mode.json` and the worker's narrowing overlay cannot be bypassed by one
//! forgotten `mode::read`.

use std::fs;
use std::path::{Path, PathBuf};

/// The mode files' names and the functions that touch them by path.
const GATED: &[&str] = &[
    "MODE_FILE",
    "MODE_LOCK",
    "MODE_OVERLAY",
    "\"mode.json\"",
    "\"limits.json\"",
    "mode_file(",
    "mode_lock(",
    "mode_path(",
    "mode::read(",
    "mode::load(",
    "mode::write(",
    "mode::write_shared(",
    "mode::lock(",
];

/// (file under `crates/`, gated string, why it may stay there). Keep it short.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "crew/src/policy/protected/command.rs",
        "\"mode.json\"",
        "a file name the protected set refuses in a command line, not a path that is opened",
    ),
    (
        "crew/src/install/system.rs",
        "MODE_FILE",
        "crew install --system sets the owner and mode of root's mode.json (and checks them in --verify); it \
         never reads or writes the mode",
    ),
    (
        "crew/src/install/migration.rs",
        "MODE_FILE",
        "the rename's rewrite of paths from before it (rack to crew) in the string values of the owner's mode.json, \
         bytes in and out, its owner and mode kept; it never decides or reads the mode",
    ),
    (
        "crew/src/install/migration.rs",
        "mode::lock(",
        "that rewrite holds the owner's mode.json lock, as every change of the owner's (ModeStore::lock) does",
    ),
    (
        "crew/src/migrate.rs",
        "MODE_FILE",
        "the same rewrite in the private copy of an old user config directory, before it is renamed into place",
    ),
];

/// `layout.rs` names the files, `mode.rs` reads and writes one file it is given, `mode_store.rs`
/// decides which files and who.
const OWNERS: &[&str] = &[
    "crew/src/layout.rs",
    "crew/src/policy/mode.rs",
    "crew/src/policy/mode_store.rs",
];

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
fn only_the_mode_store_names_the_mode_files() {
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
            // The unit tests sit at the end of each file and may build any file they set up.
            let trimmed = line.trim();
            if trimmed.starts_with("#[cfg(")
                && trimmed.contains("test")
                && lines.get(n + 1).is_some_and(|l| l.contains("mod tests"))
            {
                break;
            }
            if trimmed.starts_with("//") {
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
        "these lines reach the mode files without crew::policy::mode_store::ModeStore (get it from \
         Layout::mode_store and pass it down, or add a justified entry to ALLOWED in this test; see \
         docs/layout.md):\n{}",
        offenders.join("\n")
    );
}
