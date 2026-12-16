//! The grep gate of the platform layer (`docs/architecture.md`): only `crates/crew/src/platform/`
//! may ask which operating system it is built for. A source file elsewhere that tests the OS with
//! `cfg` or reaches for `std::os::unix` / `std::os::windows` fails here, so Windows and Unix code
//! cannot drift apart again in the callers.
//!
//! Each file's unit tests (its `#[cfg(test)] mod tests` at the end) are not scanned: a test that
//! needs a symlink or a mode bit may stay next to the code it tests with its own `cfg`.

use std::fs;
use std::path::{Path, PathBuf};

/// Words that, on a line with `cfg`, test the target system.
const OS_WORDS: &[&str] = &["unix", "windows", "target_os", "target_family", "target_vendor"];
/// Paths that only exist on one system.
const OS_MODULES: &[&str] = &["std::os::unix", "std::os::windows"];

/// (file under `crates/crew/src`, why it may test the OS). Keep it empty: a new need goes into
/// `platform/` as a function with the same signature on every system.
const ALLOWED: &[(&str, &str)] = &[];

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

/// Where a file's unit tests begin: a `cfg` naming `test` right above `mod tests`.
fn tests_start(lines: &[&str]) -> usize {
    lines
        .iter()
        .enumerate()
        .find(|(n, l)| {
            let l = l.trim();
            l.starts_with("#[cfg(")
                && l.contains("test")
                && lines.get(n + 1).is_some_and(|next| next.contains("mod tests"))
        })
        .map_or(lines.len(), |(n, _)| n)
}

fn offending(line: &str) -> bool {
    let code = line.trim_start();
    if code.starts_with("//") {
        return false;
    }
    (code.contains("cfg") && OS_WORDS.iter().any(|w| code.contains(w))) || OS_MODULES.iter().any(|m| code.contains(m))
}

#[test]
fn only_the_platform_layer_tests_the_operating_system() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    assert!(files.len() > 40, "scanned only {} files: wrong directory?", files.len());
    let mut offenders = Vec::new();
    for file in &files {
        let name = file
            .strip_prefix(&src)
            .expect("under src/")
            .to_string_lossy()
            .replace('\\', "/");
        if name.starts_with("platform/") || ALLOWED.iter().any(|(f, _)| *f == name) {
            continue;
        }
        let text = fs::read_to_string(file).expect("read source");
        let lines: Vec<&str> = text.lines().collect();
        for (n, line) in lines[..tests_start(&lines)].iter().enumerate() {
            if offending(line) {
                offenders.push(format!("crates/crew/src/{name}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these lines test the operating system outside crates/crew/src/platform/ (add a function with the same \
         signature to platform/mod.rs, unix.rs and windows.rs and call it, or add a justified entry to ALLOWED in \
         this test; see docs/architecture.md):\n{}",
        offenders.join("\n")
    );
}

/// `platform/mod.rs` picks each implementation with exactly one `cfg`, so a third system is a new
/// file and one more line, not a hunt through the callers.
#[test]
fn the_platform_layer_selects_one_implementation_per_system() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/platform");
    let module = fs::read_to_string(dir.join("mod.rs")).expect("platform/mod.rs");
    for (cfg, file) in [("#[cfg(unix)]", "unix.rs"), ("#[cfg(windows)]", "windows.rs")] {
        assert_eq!(module.matches(cfg).count(), 1, "{cfg} in platform/mod.rs");
        assert!(module.contains(&format!("#[path = \"{file}\"]")), "{file} not selected");
        assert!(dir.join(file).is_file(), "{file} missing");
    }
    let os_cfgs = module.lines().filter(|l| offending(l)).count();
    assert_eq!(
        os_cfgs, 2,
        "platform/mod.rs tests the OS only to pick its implementation"
    );
}

#[test]
fn the_gate_sees_what_it_must_refuse() {
    for line in [
        "#[cfg(unix)]",
        "    #[cfg(not(windows))]",
        "#[cfg_attr(not(unix), allow(dead_code))]",
        "    if cfg!(windows) {",
        "    let case = if windows || cfg!(target_os = \"macos\") {",
        "    use std::os::unix::fs::PermissionsExt;",
        "#[cfg(all(unix, not(target_os = \"linux\")))]",
    ] {
        assert!(offending(line), "{line}");
    }
    for line in [
        "#[cfg(test)]",
        "// on Windows, cfg(windows) would pick it",
        "    let windows = matches!(flavor, Flavor::Windows);",
        "        test_root::<{ cfg!(debug_assertions) }>(env)",
    ] {
        assert!(!offending(line), "{line}");
    }
    let lines = ["fn f() {}", "#[cfg(all(test, unix))]", "mod tests {", "#[cfg(unix)]"];
    assert_eq!(tests_start(&lines), 1);
}
