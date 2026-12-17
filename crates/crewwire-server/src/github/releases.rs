//! What the sync reads from GitHub: the release list of `GET /repos/OWNER/NAME/releases`, the
//! asset names the release workflow uploads and its `SHA256SUMS`. All of it is data from the
//! network, checked here once: a tag becomes a `Version`, an asset name one of a closed set built
//! from `Program` and `Target`, a download URL one the allow-list accepts. Anything else is dropped.

use std::collections::HashMap;

use serde::Deserialize;

use super::fetch::Origins;
use crate::types::{Program, Sha256Hex, Target, Version};

/// Test builds the sync takes from GitHub, as many as a pre slot keeps.
pub const PRE_TAKEN: usize = crate::dist::PRE_KEPT;

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Binary,
    /// `FILE.minisig`: the signature for the program's own slot.
    Sig,
    /// `FILE.legacy.minisig`: the signature for the slot of the program's old name (decision #135).
    LegacySig,
}

/// The assets the sync uses, by their exact names: `SHA256SUMS`, and for `crew` and
/// `crewwire-mcp` on each target `NAME-TARGET[.exe]` with its `.minisig` and `.legacy.minisig`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetName {
    Sums,
    File {
        program: Program,
        target: Target,
        kind: Kind,
    },
}

impl AssetName {
    /// The programs the release workflow uploads a binary of; `rack` and `racking-mcp` are their old
    /// names and get the same binary with the legacy signature.
    pub const PROGRAMS: [Program; 2] = [Program::Crew, Program::CrewwireMcp];

    pub fn parse(name: &str) -> Option<Self> {
        if name == "SHA256SUMS" {
            return Some(Self::Sums);
        }
        Self::PROGRAMS
            .into_iter()
            .flat_map(|program| Target::ALL.map(|target| (program, target)))
            .find_map(|(program, target)| {
                let binary = binary_name(program, target);
                let kind = match name.strip_prefix(binary.as_str())? {
                    "" => Kind::Binary,
                    ".minisig" => Kind::Sig,
                    ".legacy.minisig" => Kind::LegacySig,
                    _ => return None,
                };
                Some(Self::File { program, target, kind })
            })
    }
}

/// `crew-x86_64-unknown-linux-gnu`, `crewwire-mcp-x86_64-pc-windows-gnu.exe`: the names
/// `.github/workflows/release.yml` gives the binaries.
pub fn binary_name(program: Program, target: Target) -> String {
    let exe = if target == Target::WindowsX86_64 { ".exe" } else { "" };
    format!("{program}-{target}{exe}")
}

pub struct Asset {
    pub name: AssetName,
    /// The asset's name as GitHub lists it, the key of its `SHA256SUMS` line.
    pub file: String,
    pub url: String,
}

pub struct Release {
    pub version: Version,
    pub assets: Vec<Asset>,
}

impl Release {
    pub fn asset(&self, name: AssetName) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

/// The releases of the list that may be synced: not drafts, a `vX.Y.Z` tag on a release and a
/// `vX.Y.Z-N` tag on a prerelease (one that says the other is skipped), with the assets the sync
/// knows whose download URL `downloads` allows.
///
/// # Errors
///
/// When the body is not a JSON list of releases.
pub fn parse_releases(body: &[u8], downloads: &Origins) -> Result<Vec<Release>, String> {
    let raw: Vec<RawRelease> =
        serde_json::from_slice(body).map_err(|e| format!("the release list is not what GitHub sends: {e}"))?;
    Ok(raw
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let version = version_of(&r.tag_name, r.prerelease)?;
            let assets = r
                .assets
                .into_iter()
                .filter_map(|a| {
                    let name = AssetName::parse(&a.name)?;
                    if !downloads.allows(&a.browser_download_url) {
                        tracing::warn!(
                            target: "crewwire::github",
                            version = version.as_str(),
                            asset = a.name,
                            "refused an asset whose download URL is not on an allowed host"
                        );
                        return None;
                    }
                    Some(Asset {
                        name,
                        file: a.name,
                        url: a.browser_download_url,
                    })
                })
                .collect();
            Some(Release { version, assets })
        })
        .collect())
}

/// The version of a release tag: `vX.Y.Z` when `prerelease` is off, `vX.Y.Z-N` when it is on.
fn version_of(tag: &str, prerelease: bool) -> Option<Version> {
    let version: Version = tag.strip_prefix('v')?.parse().ok()?;
    if version.has_build() {
        return None;
    }
    let numbered = version
        .as_str()
        .split_once('-')
        .is_some_and(|(_, n)| n.bytes().all(|b| b.is_ascii_digit()));
    match (prerelease, version.is_prerelease()) {
        (false, false) => Some(version),
        (true, true) if numbered => Some(version),
        _ => None,
    }
}

/// What a cycle syncs, in the order it does: the newest stable release, then the `PRE_TAKEN`
/// newest test builds from the oldest up, so a pre slot that starts empty ends with the newest one
/// served and the others kept behind it. Newest is by SemVer precedence, never by date.
pub fn select(releases: Vec<Release>) -> Vec<Release> {
    let (mut pre, stable): (Vec<Release>, Vec<Release>) = releases.into_iter().partition(|r| r.version.is_prerelease());
    let newest_stable = stable.into_iter().max_by(|a, b| a.version.precedence(&b.version));
    pre.sort_by(|a, b| b.version.precedence(&a.version));
    pre.dedup_by(|a, b| a.version.precedence(&b.version).is_eq());
    pre.truncate(PRE_TAKEN);
    pre.reverse();
    newest_stable.into_iter().chain(pre).collect()
}

/// `sha256sum` output: `HEX  NAME` (or `HEX *NAME`) per line.
///
/// # Errors
///
/// When a line is something else.
pub fn parse_sums(body: &[u8]) -> Result<HashMap<String, Sha256Hex>, String> {
    let text = std::str::from_utf8(body).map_err(|_| "SHA256SUMS is not UTF-8 text".to_owned())?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let (hex, name) = line
                .split_once(' ')
                .ok_or_else(|| "SHA256SUMS has a line that is not `HEX  NAME`".to_owned())?;
            let name = name.strip_prefix([' ', '*']).unwrap_or(name);
            let hex: Sha256Hex = hex
                .parse()
                .map_err(|_| "SHA256SUMS has a line without a SHA-256".to_owned())?;
            Ok((name.to_owned(), hex))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins() -> Origins {
        Origins::github_downloads()
    }

    fn release(tag: &str, prerelease: bool, draft: bool) -> serde_json::Value {
        let url = |name: &str| format!("https://github.com/o/r/releases/download/{tag}/{name}");
        serde_json::json!({
            "tag_name": tag, "draft": draft, "prerelease": prerelease, "name": tag,
            "assets": [
                {"name": "crew-x86_64-unknown-linux-gnu", "browser_download_url": url("crew-x86_64-unknown-linux-gnu"), "size": 3},
                {"name": "crew-x86_64-unknown-linux-gnu.minisig", "browser_download_url": url("crew-x86_64-unknown-linux-gnu.minisig")},
                {"name": "crew-x86_64-unknown-linux-gnu.tar.gz", "browser_download_url": url("crew-x86_64-unknown-linux-gnu.tar.gz")},
                {"name": "SHA256SUMS", "browser_download_url": url("SHA256SUMS")},
                {"name": "crewwire-mcp-x86_64-pc-windows-gnu.exe", "browser_download_url": "https://evil.example/crewwire-mcp-x86_64-pc-windows-gnu.exe"},
            ],
        })
    }

    fn versions(list: &[Release]) -> Vec<&str> {
        list.iter().map(|r| r.version.as_str()).collect()
    }

    fn parse(list: &serde_json::Value) -> Vec<Release> {
        parse_releases(list.to_string().as_bytes(), &origins()).expect("parse")
    }

    #[test]
    fn asset_names_are_exact() {
        let linux = Target::LinuxX86_64;
        let windows = Target::WindowsX86_64;
        let file = |program, target, kind| Some(AssetName::File { program, target, kind });
        assert_eq!(AssetName::parse("SHA256SUMS"), Some(AssetName::Sums));
        assert_eq!(
            AssetName::parse("crew-x86_64-unknown-linux-gnu"),
            file(Program::Crew, linux, Kind::Binary)
        );
        assert_eq!(
            AssetName::parse("crew-x86_64-pc-windows-gnu.exe.minisig"),
            file(Program::Crew, windows, Kind::Sig)
        );
        assert_eq!(
            AssetName::parse("crewwire-mcp-aarch64-unknown-linux-gnu.legacy.minisig"),
            file(Program::CrewwireMcp, Target::LinuxAarch64, Kind::LegacySig)
        );
        for bad in [
            "crew-x86_64-pc-windows-gnu",
            "crew-x86_64-unknown-linux-gnu.exe",
            "crew-x86_64-unknown-linux-gnu.tar.gz",
            "crew-x86_64-pc-windows-msvc.zip",
            "crewwire-server-x86_64-unknown-linux-gnu",
            "rack-x86_64-unknown-linux-gnu",
            "../crew-x86_64-unknown-linux-gnu",
            "crew-x86_64-unknown-linux-gnu/../x",
            "crew-x86_64-unknown-linux-gnu.minisig.minisig",
            " crew-x86_64-unknown-linux-gnu",
            "sha256sums",
            "",
        ] {
            assert_eq!(AssetName::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn tags_and_flags_pick_the_channel() {
        let list = serde_json::json!([
            release("v0.3.2", false, false),
            release("v0.4.0", false, true),
            release("v0.3.4", true, false),
            release("v0.3.3-1", false, false),
            release("v0.3.3-3", true, false),
            release("v0.3.3-rc.1", true, false),
            release("v0.3.3-03", true, false),
            release("0.3.5", false, false),
            release("v0.3.5+b", false, false),
            release("v1", false, false),
        ]);
        let parsed = parse(&list);
        assert_eq!(
            versions(&parsed),
            ["0.3.2", "0.3.3-3"],
            "drafts, a stable tag on a prerelease, a test tag on a release and other tags are skipped"
        );
        let assets: Vec<&str> = parsed[0].assets.iter().map(|a| a.file.as_str()).collect();
        assert_eq!(
            assets,
            [
                "crew-x86_64-unknown-linux-gnu",
                "crew-x86_64-unknown-linux-gnu.minisig",
                "SHA256SUMS"
            ],
            "archives and assets on another host are dropped"
        );
        assert!(parse_releases(b"{\"message\": \"Not Found\"}", &origins()).is_err());
        assert!(parse_releases(b"[{\"draft\": false}]", &origins()).is_err());
    }

    #[test]
    fn selection_orders_by_precedence_not_by_date() {
        // GitHub lists newest first by date; a re-run or a late tag breaks that order.
        let list = serde_json::json!([
            release("v0.3.3-3", true, false),
            release("v0.3.3-10", true, false),
            release("v0.3.1", false, false),
            release("v0.3.3-2", true, false),
            release("v0.3.3-9", true, false),
            release("v0.3.2", false, false),
            release("v0.3.4-1", true, true),
        ]);
        assert_eq!(
            versions(&select(parse(&list))),
            ["0.3.2", "0.3.3-3", "0.3.3-9", "0.3.3-10"],
            "the newest stable, then the 3 newest test builds oldest first; 0.3.3-10 beats 0.3.3-3"
        );
        let only_pre = serde_json::json!([release("v1.0.0-1", true, false)]);
        assert_eq!(versions(&select(parse(&only_pre))), ["1.0.0-1"]);
        assert!(select(Vec::new()).is_empty());
    }

    #[test]
    fn sums() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let text = format!("{a}  crew-x86_64-unknown-linux-gnu\n{b} *crew-x86_64-pc-windows-gnu.exe\n\n");
        let sums = parse_sums(text.as_bytes()).expect("sums");
        assert_eq!(
            sums.get("crew-x86_64-unknown-linux-gnu").map(Sha256Hex::as_str),
            Some(a.as_str())
        );
        assert_eq!(
            sums.get("crew-x86_64-pc-windows-gnu.exe").map(Sha256Hex::as_str),
            Some("b".repeat(64).as_str())
        );
        assert!(parse_sums(b"not a sum\n").is_err());
        assert!(parse_sums(b"abc  file\n").is_err());
        assert!(parse_sums(&[0xff, 0xfe]).is_err());
    }
}
