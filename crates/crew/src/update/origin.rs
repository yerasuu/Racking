//! Where `crew update` gets releases: today the Crewwire service (`/dist`,
//! decision #21). Moving to another origin (e.g. release assets on a git host)
//! means rewriting this module behind the same functions, `manifest`,
//! `available` and `fetch`; the checks and the replacement in `update` stay as
//! they are. The origin distributes two programs (task #138): `crew` and
//! `crewwire-mcp`, each with its own releases.
//!
//! What comes from the origin is untrusted until checked: the manifest is
//! validated here, and the caller verifies the bytes against it.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::Deserialize;

use super::version::Version;
use crate::client::{Client, CrewError, Result};

/// Larger than any release build of `crew`; the service refuses bigger uploads too.
pub const MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Which published builds count (decision #41): `Stable` only the releases
/// `X.Y.Z`, `Pre` the test builds `X.Y.Z-N` as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Pre,
}

/// A program the origin distributes. The list is closed: the name goes into
/// download paths and the file name next to the running `crew`. `Rack` and
/// `RackingMcp` are the old names (decision #135): slots of their own on the
/// origin for one release, which clients from before the rename update from;
/// `crew` only publishes to them (`crew publish --program rack`, docs/updating.md).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Program {
    Crew,
    CrewwireMcp,
    Rack,
    RackingMcp,
}

impl Program {
    pub fn name(self) -> &'static str {
        match self {
            Program::Crew => "crew",
            Program::CrewwireMcp => "crewwire-mcp",
            Program::Rack => crew::legacy::PROGRAM,
            Program::RackingMcp => crew::legacy::MCP_PROGRAM,
        }
    }

    /// The program under its current name: an old name stands for the program it became.
    pub fn current(self) -> Self {
        match self {
            Program::Crew | Program::Rack => Program::Crew,
            Program::CrewwireMcp | Program::RackingMcp => Program::CrewwireMcp,
        }
    }

    /// The old name of a current program.
    pub fn old(self) -> Option<Self> {
        match self {
            Program::Crew => Some(Program::Rack),
            Program::CrewwireMcp => Some(Program::RackingMcp),
            Program::Rack | Program::RackingMcp => None,
        }
    }

    /// Both names of the program, current first: a binary of either answers `--version` with one.
    pub fn names(self) -> [&'static str; 2] {
        let current = self.current();
        [current.name(), current.old().map_or(current.name(), Program::name)]
    }

    /// Its file name on this machine's platform, as installed next to `crew`.
    pub fn exe_name(self) -> String {
        format!("{}{}", self.name(), std::env::consts::EXE_SUFFIX)
    }

    /// The program a file name such as `crewwire-mcp.exe` names, if any.
    pub fn of_file_name(name: &str) -> Option<Self> {
        let stem = name.strip_suffix(".exe").unwrap_or(name);
        [Program::Crew, Program::CrewwireMcp, Program::Rack, Program::RackingMcp]
            .into_iter()
            .find(|p| p.name() == stem)
    }
}

impl FromStr for Program {
    type Err = String;

    /// The old names are accepted for the transition release but not offered (docs/updating.md).
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Self::of_file_name(s)
            .filter(|_| !s.ends_with(".exe"))
            .ok_or_else(|| format!("`{s}` is not one of crew, crewwire-mcp"))
    }
}

impl fmt::Display for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One published binary, as the origin describes it.
pub struct Release {
    pub version: Version,
    /// The slot it was published in, which is also where it downloads from.
    pub channel: Channel,
    /// File name on the origin: the program's name, with `.exe` on Windows.
    pub file: String,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: String,
    /// The `.minisig` text published with the binary (decision #128), as the origin shows it;
    /// checked against the pinned key before the binary runs (`verify`).
    pub signature: Option<String>,
}

/// What the origin offers one target. `pre` is read only for `Channel::Pre`, so
/// the stable channel works whatever the test slot holds.
pub struct Available {
    pub stable: Option<Release>,
    pub pre: Option<Release>,
}

/// The manifest's top level is the stable slot of the main client (the shape clients
/// 0.1.0 to 0.1.2 read): `rack`, its old name, on every server so far; test builds sit in
/// `prerelease`, a manifest of the same shape. Since task #138 `programs` holds the
/// same shape for each program; `crew` reads its own there, else its old name's, else
/// (a server from before programs) the top level.
#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    targets: HashMap<String, Entry>,
    #[serde(default)]
    prerelease: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Slot {
    #[serde(default)]
    targets: HashMap<String, Entry>,
}

#[derive(Deserialize)]
struct Entry {
    version: String,
    file: String,
    size: u64,
    sha256: String,
    #[serde(default)]
    signature: Option<String>,
}

/// The origin's manifest, read once per command and handed to `available` per program.
pub fn manifest(client: &Client) -> Result<serde_json::Value> {
    client.get("/dist/manifest")
}

/// The releases of `program` published for `target` in the slots `channel` reads: under its
/// name in `programs`, else under its old name there (a server from before the rename), else for
/// `crew` the top level (a server from before programs). `crewwire-mcp` on a server from before
/// programs has none.
pub fn available(manifest: &serde_json::Value, program: Program, target: &str, channel: Channel) -> Result<Available> {
    let programs = manifest.get("programs");
    let named = [Some(program), program.old()]
        .into_iter()
        .flatten()
        .find_map(|p| programs.and_then(|ps| ps.get(p.name())).map(|section| (p, section)));
    let (name, section) = match named {
        Some(found) => found,
        None if program == Program::Crew => (Program::Rack, manifest),
        None => {
            return Ok(Available {
                stable: None,
                pre: None,
            });
        }
    };
    parse_manifest(section.clone(), name, target, channel).map_err(|e| {
        if named.is_some() {
            bad(format!("programs.{name}: {e}"))
        } else {
            e
        }
    })
}

/// What the origin can do with a publish, read from the keys its manifest has.
pub struct Support {
    /// It keeps test builds apart. A service from before the slots would store a
    /// test build over the stable release.
    pub test_slot: bool,
    /// It stores a minisign signature (`X-Minisig`). A service from before
    /// signatures would ignore the header and publish the binary unsigned.
    pub signatures: bool,
    /// It distributes programs other than `crew` (task #138). A service from
    /// before them has no `crewwire-mcp` file to publish to.
    pub programs: bool,
}

pub fn support(client: &Client) -> Result<Support> {
    let manifest: serde_json::Value = client.get("/dist/manifest")?;
    Ok(Support {
        test_slot: manifest.get("prerelease").is_some_and(serde_json::Value::is_object),
        signatures: manifest.get("signed_only").is_some_and(serde_json::Value::is_boolean),
        programs: manifest.get("programs").is_some_and(serde_json::Value::is_object),
    })
}

/// Whether the origin serves signed binaries only (`[updates] signed_only` of the server): then
/// no client should install without checking a signature.
pub fn signed_only(manifest: &serde_json::Value) -> bool {
    manifest.get("signed_only").and_then(serde_json::Value::as_bool) == Some(true)
}

/// Downloads `release` for `target` into `dest`. The caller checks size and
/// SHA-256 against `release`; this only stops an answer past its declared size.
pub fn fetch(client: &Client, target: &str, release: &Release, dest: &Path) -> Result<()> {
    let path = match release.channel {
        Channel::Stable => format!("/dist/{target}/{}", release.file),
        Channel::Pre => format!("/dist/pre/{target}/{}", release.file),
    };
    client.download_path(&path, dest, Some(release.size))?;
    Ok(())
}

fn bad(what: impl std::fmt::Display) -> CrewError {
    CrewError::Transport(format!("the update manifest is invalid: {what}"))
}

fn parse_manifest(manifest: serde_json::Value, program: Program, target: &str, channel: Channel) -> Result<Available> {
    let manifest: Manifest = serde_json::from_value(manifest).map_err(bad)?;
    let stable = manifest
        .targets
        .get(target)
        .map(|e| release(e, program, Channel::Stable))
        .transpose()?;
    let pre = match (channel, manifest.prerelease) {
        (Channel::Pre, Some(slot)) => {
            let slot: Slot = serde_json::from_value(slot).map_err(|e| bad(format!("prerelease: {e}")))?;
            slot.targets
                .get(target)
                .map(|e| release(e, program, Channel::Pre))
                .transpose()?
        }
        _ => None,
    };
    Ok(Available { stable, pre })
}

fn release(entry: &Entry, program: Program, channel: Channel) -> Result<Release> {
    let version = entry.version.parse().map_err(bad)?;
    // `file` goes into the download URL, so only the two names the service uses for the program are taken.
    if Program::of_file_name(&entry.file) != Some(program) {
        return Err(bad(format!(
            "file `{}` is neither {program} nor {program}.exe",
            entry.file
        )));
    }
    if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("sha256 is not 64 hex characters"));
    }
    if entry.size == 0 || entry.size > MAX_BYTES {
        return Err(bad(format!("size {} is outside 1 to {MAX_BYTES} bytes", entry.size)));
    }
    Ok(Release {
        version,
        channel,
        file: entry.file.clone(),
        size: entry.size,
        sha256: entry.sha256.to_ascii_lowercase(),
        signature: entry.signature.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const LINUX: &str = "x86_64-unknown-linux-gnu";

    fn manifest(entry: serde_json::Value) -> serde_json::Value {
        json!({"version": "0.2.0", "targets": {LINUX: entry}})
    }

    fn entry(version: &str) -> serde_json::Value {
        json!({"version": version, "file": "crew", "size": 10, "sha256": "ab".repeat(32)})
    }

    #[test]
    fn reads_the_own_target() {
        let sha = "AB".repeat(32);
        let got = parse_manifest(
            manifest(json!({"version": "0.2.0", "file": "crew", "size": 10, "sha256": sha})),
            Program::Crew,
            LINUX,
            Channel::Stable,
        )
        .expect("valid");
        let release = got.stable.expect("published");
        assert_eq!(release.version.to_string(), "0.2.0");
        assert_eq!((release.file.as_str(), release.size), ("crew", 10));
        assert_eq!(release.sha256, "ab".repeat(32));
        assert!(release.channel == Channel::Stable);
        assert_eq!(release.signature, None);
        let signed = parse_manifest(
            manifest(json!({"version": "0.2.0", "file": "crew", "size": 10, "sha256": sha, "signature": "SIG"})),
            Program::Crew,
            LINUX,
            Channel::Stable,
        )
        .expect("valid");
        assert_eq!(signed.stable.and_then(|r| r.signature).as_deref(), Some("SIG"));
        assert!(signed_only(&json!({"signed_only": true})));
        assert!(!signed_only(&json!({"signed_only": false})) && !signed_only(&json!({})));

        let none = parse_manifest(
            json!({"version": null, "targets": {}}),
            Program::Crew,
            LINUX,
            Channel::Pre,
        )
        .expect("valid");
        assert!(none.stable.is_none() && none.pre.is_none());
        let other = parse_manifest(
            manifest(entry("0.2.0")),
            Program::Crew,
            "aarch64-unknown-linux-gnu",
            Channel::Stable,
        )
        .expect("valid");
        assert!(other.stable.is_none());
    }

    #[test]
    fn reads_the_test_slot_only_on_the_pre_channel() {
        let m = json!({
            "version": "0.1.3",
            "targets": {LINUX: entry("0.1.3")},
            "prerelease": {"version": "0.1.4-2", "targets": {LINUX: entry("0.1.4-2")}},
        });
        let stable = parse_manifest(m.clone(), Program::Crew, LINUX, Channel::Stable).expect("valid");
        assert!(stable.pre.is_none());
        let both = parse_manifest(m, Program::Crew, LINUX, Channel::Pre).expect("valid");
        let pre = both.pre.expect("test build");
        assert_eq!(pre.version.to_string(), "0.1.4-2");
        assert!(pre.channel == Channel::Pre);
        assert_eq!(both.stable.map(|r| r.version.to_string()).as_deref(), Some("0.1.3"));

        // A broken test slot never stops a stable update.
        let broken = json!({"targets": {LINUX: entry("0.1.3")}, "prerelease": {"targets": {LINUX: entry("latest")}}});
        assert!(parse_manifest(broken.clone(), Program::Crew, LINUX, Channel::Stable).is_ok());
        assert!(parse_manifest(broken, Program::Crew, LINUX, Channel::Pre).is_err());
    }

    #[test]
    fn refuses_bad_entries() {
        let sha = "a".repeat(64);
        for entry in [
            json!({"version": "latest", "file": "crew", "size": 10, "sha256": sha}),
            json!({"version": "0.2.0", "file": "../crew", "size": 10, "sha256": sha}),
            json!({"version": "0.2.0", "file": "crew", "size": 10, "sha256": "abc"}),
            json!({"version": "0.2.0", "file": "crew", "size": 0, "sha256": sha}),
            json!({"version": "0.2.0", "file": "crew", "size": MAX_BYTES + 1, "sha256": sha}),
            json!({"version": "0.2.0", "file": "crew", "sha256": sha}),
        ] {
            assert!(
                parse_manifest(manifest(entry.clone()), Program::Crew, LINUX, Channel::Stable).is_err(),
                "{entry}"
            );
        }
    }

    fn mcp_entry(version: &str, file: &str) -> serde_json::Value {
        json!({"version": version, "file": file, "size": 10, "sha256": "ab".repeat(32)})
    }

    #[test]
    fn reads_each_program_from_its_section() {
        let m = json!({
            "version": "0.3.0",
            "targets": {LINUX: entry("0.3.0")},
            "prerelease": {"version": null, "targets": {}},
            "programs": {
                "crew": {"version": "0.3.0", "targets": {LINUX: entry("0.3.0")}},
                "crewwire-mcp": {
                    "version": "0.3.1",
                    "targets": {LINUX: mcp_entry("0.3.1", "crewwire-mcp")},
                    "prerelease": {"targets": {LINUX: mcp_entry("0.3.2-1", "crewwire-mcp")}},
                },
            },
        });
        let crew = available(&m, Program::Crew, LINUX, Channel::Pre).expect("crew");
        assert_eq!(crew.stable.map(|r| r.version.to_string()).as_deref(), Some("0.3.0"));
        let mcp = available(&m, Program::CrewwireMcp, LINUX, Channel::Pre).expect("mcp");
        let stable = mcp.stable.expect("mcp stable");
        assert_eq!(
            (stable.version.to_string(), stable.file.as_str()),
            ("0.3.1".to_owned(), "crewwire-mcp")
        );
        assert_eq!(mcp.pre.map(|r| r.version.to_string()).as_deref(), Some("0.3.2-1"));

        // A server from before programs has no crewwire-mcp, and that is not an error.
        let old = json!({"version": "0.3.0", "targets": {LINUX: entry("0.3.0")}});
        let none = available(&old, Program::CrewwireMcp, LINUX, Channel::Pre).expect("old server");
        assert!(none.stable.is_none() && none.pre.is_none());

        // Each program takes only its own file names, so one cannot pass for the other.
        let swapped = json!({"programs": {"crewwire-mcp": {"targets": {LINUX: entry("0.3.1")}}}});
        assert!(available(&swapped, Program::CrewwireMcp, LINUX, Channel::Stable).is_err());
        let mcp_as_crew = json!({"targets": {LINUX: mcp_entry("0.3.1", "crewwire-mcp")}});
        assert!(available(&mcp_as_crew, Program::Crew, LINUX, Channel::Stable).is_err());
        let exe = json!({"programs": {"crewwire-mcp": {"targets": {LINUX: mcp_entry("0.3.1", "crewwire-mcp.exe")}}}});
        assert!(available(&exe, Program::CrewwireMcp, LINUX, Channel::Stable).is_ok());
    }

    #[test]
    fn program_names() {
        assert_eq!("crewwire-mcp".parse::<Program>(), Ok(Program::CrewwireMcp));
        assert_eq!("crew".parse::<Program>(), Ok(Program::Crew));
        assert!("crewwire-server".parse::<Program>().is_err());
        assert_eq!(Program::of_file_name("crewwire-mcp.exe"), Some(Program::CrewwireMcp));
        assert_eq!(Program::of_file_name("crew"), Some(Program::Crew));
        assert_eq!(Program::of_file_name("../crew"), None);
        assert!(Program::CrewwireMcp.exe_name().starts_with("crewwire-mcp"));
    }
}
