//! The binaries served for `crew update` (decision #21): the service is the
//! update origin on the LAN. It distributes the programs (task #138) `crew` and
//! `crewwire-mcp`, each on its own, and for one release after the rename to
//! crewwire (decision #135) their old names `rack` and `racking-mcp`, which
//! clients from before the rename update from: the release owner publishes the
//! same bytes under both names (docs/updating.md). Each program and target has two slots
//! (decision #41): the stable release and the latest test build (a SemVer
//! pre-release, `X.Y.Z-N`). `rack` keeps the layout it had before programs,
//! `<data_dir>/dist/<target>/` and `<data_dir>/dist/pre/<target>/`, so a data
//! dir written by an older service opens unchanged with its binaries counted as
//! `rack`; every other program lives under `<data_dir>/dist/<program>/<target>/` and
//! `<data_dir>/dist/<program>/pre/<target>/` (`racking-mcp` where it always was). Each slot is one file next to a
//! `meta.json` with its version, size and SHA-256. The
//! version of an upload picks its slot, so a test build never replaces the
//! stable release nor the other way round. A stable publish leaves the pre slot
//! alone: clients ignore it once it is older than the stable one, and the
//! service does not order versions to serve them. A publish may carry a
//! minisign detached signature (decision #128), kept in the slot's `meta.json`
//! next to the binary and shown in the manifest; the service checks its shape
//! only and never verifies it. With `[updates] signed_only` an unsigned
//! publish is refused and unsigned binaries are neither listed nor served.
//! The only order the service applies is for the update notice (`notice`) and for the
//! older test builds the pre slot keeps (decision #167): a pre publish moves the build it
//! replaces to `older/<version>/` beside it, with its meta, and keeps the `PRE_KEPT - 1`
//! newest there by precedence, so the owner can roll back by hand; the manifest still shows
//! the slot's own build only. The GitHub sync (`github`) publishes through `publish` too.

use std::cmp::Ordering as Precedence;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::clock;
use crate::config::Updates;
use crate::error::{ApiError, ApiResult, Code};
use crate::store::{Download, limits, receive_file};
use crate::types::{Minisig, Program, Sha256Hex, Target, Version};

const META: &str = "meta.json";
/// The folder of a pre slot that keeps the test builds it held before, one folder per version.
const OLDER: &str = "older";
/// Test builds a pre slot keeps per program and target: the one it serves and the older ones.
pub const PRE_KEPT: usize = 3;

#[derive(Clone, Copy)]
pub enum Slot {
    Stable,
    Pre,
}

impl Slot {
    pub fn of(version: &Version) -> Self {
        if version.is_prerelease() {
            Slot::Pre
        } else {
            Slot::Stable
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Slot::Stable => "stable",
            Slot::Pre => "pre",
        }
    }

    /// Download path of `program` for `target` in this slot, as clients call it.
    pub fn url_path(self, program: Program, target: Target) -> String {
        let file = program.file_name(target);
        match self {
            Slot::Stable => format!("/dist/{target}/{file}"),
            Slot::Pre => format!("/dist/pre/{target}/{file}"),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Meta {
    version: String,
    size: u64,
    sha256: String,
    published_at: i64,
    /// The `.minisig` text; absent in metas written before signatures and for unsigned publishes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

pub struct Dist {
    dir: PathBuf,
    /// Readers take the meta and open the file under the read lock, and a
    /// publish swaps both under the write lock, so nobody sees one without the other.
    lock: RwLock<()>,
    tmp_counter: AtomicU64,
    signed_only: bool,
}

impl Dist {
    pub fn open(data_dir: &Path, updates: Updates) -> Result<Self, String> {
        let dir = data_dir.join("dist");
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Ok(Self {
            dir,
            lock: RwLock::new(()),
            tmp_counter: AtomicU64::new(0),
            signed_only: updates.signed_only,
        })
    }

    /// `{"version", "targets": {<triple>: {"version", "file", "size", "sha256", "signature"}},
    /// "prerelease": {same}, "signed_only", "programs": {<program>: {"version", "targets",
    /// "prerelease"}}}`. The top level is the stable slot of `rack`, the old name of `crew`, in
    /// the shape clients 0.1.0 to 0.2.2 read (a `crew` reads `programs.crew`); `prerelease`, `signature`, `signed_only` and `programs` are
    /// added beside it so those clients, which ignore unknown keys, read it as before and
    /// never see a test build nor another program. `programs` holds every program, `crew`
    /// included, in the same shape. Each `version` is the one published last in its slot,
    /// null while nothing is. `signature` is the `.minisig` text, null for an unsigned binary.
    pub fn manifest(&self) -> ApiResult<Value> {
        let _read = self.lock.read().unwrap_or_else(PoisonError::into_inner);
        let mut programs = Map::new();
        for program in Program::ALL {
            let mut entry = self.slot_manifest(program, Slot::Stable)?;
            entry["prerelease"] = self.slot_manifest(program, Slot::Pre)?;
            programs.insert(program.as_str().to_owned(), entry);
        }
        let mut manifest = programs.get(Program::Rack.as_str()).cloned().unwrap_or_default();
        manifest["signed_only"] = self.signed_only.into();
        manifest["programs"] = programs.into();
        Ok(manifest)
    }

    fn slot_manifest(&self, program: Program, slot: Slot) -> ApiResult<Value> {
        let mut targets = Map::new();
        let mut newest: Option<(i64, String)> = None;
        for target in Target::ALL {
            let Some(meta) = self.listed_meta(program, slot, target)? else {
                continue;
            };
            if newest.as_ref().is_none_or(|(at, _)| meta.published_at >= *at) {
                newest = Some((meta.published_at, meta.version.clone()));
            }
            targets.insert(
                target.as_str().to_owned(),
                json!({
                    "version": meta.version,
                    "file": program.file_name(target),
                    "size": meta.size,
                    "sha256": meta.sha256,
                    "signature": meta.signature,
                }),
            );
        }
        Ok(json!({"version": newest.map(|(_, v)| v), "targets": targets}))
    }

    /// The binary of `program` for `target` in `slot` and its version, for the audit log.
    pub fn download(&self, program: Program, slot: Slot, target: Target) -> ApiResult<(Download, String)> {
        let _read = self.lock.read().unwrap_or_else(PoisonError::into_inner);
        let meta = self.listed_meta(program, slot, target)?.ok_or_else(|| {
            let what = match slot {
                Slot::Stable => "",
                Slot::Pre => " test build",
            };
            ApiError::new(
                Code::NotFound,
                format!("no {program}{what} published for {target}"),
                "GET /dist/manifest lists the published targets; an admin agent publishes with `crew publish`.",
            )
        })?;
        let file = File::open(self.slot_dir(program, slot, target).join(program.file_name(target)))
            .map_err(|e| ApiError::internal("open the published binary", &e))?;
        Ok((
            Download {
                file,
                sha256: meta.sha256,
            },
            meta.version,
        ))
    }

    /// The update notice for a caller running `current` (decision #128): the newest
    /// `crew` listed for its target that is newer than `current`, or with no known
    /// target, the newest over every target and the targets that have one. Only the
    /// stable slot counts, plus the pre slot when the caller itself runs a test build or
    /// asks for test builds (`pre`, its `X-Crew-Pre: 1`), as `crew update` and
    /// `crew update --pre` would pick. A notice only: no path,
    /// hash or signature, which the client reads from the manifest. None when nothing is newer.
    /// Only `program` counts, `crew` or for a client from before the rename `rack`: `crew update`
    /// installs `crewwire-mcp` along with it, from the manifest.
    pub fn notice(
        &self,
        program: Program,
        current: &Version,
        target: Option<Target>,
        pre: bool,
    ) -> ApiResult<Option<Value>> {
        let _read = self.lock.read().unwrap_or_else(PoisonError::into_inner);
        let slots: &[Slot] = if pre || current.is_prerelease() {
            &[Slot::Stable, Slot::Pre]
        } else {
            &[Slot::Stable]
        };
        let mut newest: Option<Version> = None;
        let mut targets = Vec::new();
        for t in target.as_ref().map_or(&Target::ALL[..], std::slice::from_ref) {
            let mut has_newer = false;
            for &slot in slots {
                let Some(meta) = self.listed_meta(program, slot, *t)? else {
                    continue;
                };
                // A meta holds a version the publish route parsed; one that no longer parses is skipped.
                let Ok(v) = meta.version.parse::<Version>() else {
                    continue;
                };
                if v.precedence(current) != Precedence::Greater {
                    continue;
                }
                has_newer = true;
                if newest.as_ref().is_none_or(|n| v.precedence(n) == Precedence::Greater) {
                    newest = Some(v);
                }
            }
            if has_newer {
                targets.push(t.as_str());
            }
        }
        Ok(newest.map(|v| match target {
            Some(_) => json!({"version": v.as_str(), "target_known": true}),
            None => json!({"version": v.as_str(), "target_known": false, "targets": targets}),
        }))
    }

    /// Streams the upload next to its final place, checks size and hash, then
    /// replaces the binary and meta of the slot the version picks, for `program`
    /// only. The caller has checked the agent may publish and that the version has
    /// no build metadata.
    pub fn publish(
        &self,
        program: Program,
        target: Target,
        version: &Version,
        signature: Option<&Minisig>,
        body: &mut dyn Read,
        claimed: &Sha256Hex,
    ) -> ApiResult<Value> {
        // Before the body is read, so a refused upload costs nothing.
        if self.signed_only && signature.is_none() {
            return Err(ApiError::new(
                Code::BadRequest,
                format!("this server publishes signed binaries only, {program} included"),
                "Sign the binary with `minisign -Sm FILE` and publish with `crew publish --sig FILE.minisig` \
                 (header X-Minisig); see docs/updating.md, Signed updates.",
            ));
        }
        let slot = Slot::of(version);
        let dir = self.slot_dir(program, slot, target);
        fs::create_dir_all(&dir).map_err(|e| ApiError::internal("create the dist directory", &e))?;
        // Same directory as the final file, so the rename stays on one file system and is atomic.
        let n = self.tmp_counter.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".upload-{}-{n}", std::process::id()));
        let tmp_meta = dir.join(format!(".meta-{}-{n}", std::process::id()));
        let result = receive_file(&tmp, body, limits::DIST_BYTES, too_large, claimed).and_then(|size| {
            let meta = Meta {
                version: version.as_str().to_owned(),
                size,
                sha256: claimed.as_str().to_owned(),
                published_at: clock::now(),
                signature: signature.map(|s| s.as_str().to_owned()),
            };
            let text = serde_json::to_vec(&meta).map_err(|e| ApiError::internal("encode the dist meta", &e))?;
            fs::write(&tmp_meta, text).map_err(|e| ApiError::internal("write the dist meta", &e))?;
            let _write = self.lock.write().unwrap_or_else(PoisonError::into_inner);
            if let Slot::Pre = slot {
                self.keep_older(program, &dir, target, version);
            }
            fs::rename(&tmp, dir.join(program.file_name(target)))
                .map_err(|e| ApiError::internal("store the published binary", &e))?;
            // A crash between the two renames leaves a meta whose sha256 no longer matches the
            // file; clients verify it, refuse the download, and the next publish repairs it.
            fs::rename(&tmp_meta, dir.join(META)).map_err(|e| ApiError::internal("store the dist meta", &e))?;
            Ok(json!({
                "program": program.as_str(),
                "target": target.as_str(),
                "slot": slot.as_str(),
                "path": slot.url_path(program, target),
                "version": meta.version,
                "file": program.file_name(target),
                "size": meta.size,
                "sha256": meta.sha256,
                "signature": meta.signature,
            }))
        });
        if result.is_err() {
            for path in [&tmp, &tmp_meta] {
                if let Err(e) = fs::remove_file(path)
                    && e.kind() != io::ErrorKind::NotFound
                {
                    tracing::warn!(target: "crewwire::dist", path = %path.display(), error = %e, "could not remove temp file");
                }
            }
        }
        result
    }

    /// The version stored in `program`'s `slot` for `target`, signed or not, for the GitHub sync,
    /// which never replaces it by an older or equal one. `None` while the slot is empty or its meta
    /// holds a version that no longer parses.
    pub fn stored_version(&self, program: Program, slot: Slot, target: Target) -> ApiResult<Option<Version>> {
        let _read = self.lock.read().unwrap_or_else(PoisonError::into_inner);
        Ok(self.meta(program, slot, target)?.and_then(|m| m.version.parse().ok()))
    }

    /// Before a pre publish of `incoming` replaces the build in `dir`: moves that build and its
    /// meta to `older/<its version>/` and prunes `older` to the `PRE_KEPT - 1` newest. Called under
    /// the write lock. A failure here costs the rollback copy only, never the publish, so it is
    /// logged and the publish goes on.
    fn keep_older(&self, program: Program, dir: &Path, target: Target, incoming: &Version) {
        let older = dir.join(OLDER);
        let file = program.file_name(target);
        let current = match self.meta(program, Slot::Pre, target) {
            Ok(meta) => meta.and_then(|m| m.version.parse::<Version>().ok()),
            Err(e) => {
                tracing::warn!(target: "crewwire::dist", %program, %target, error = %e.message, "cannot read the pre slot's meta; its build is not kept");
                None
            }
        };
        // The incoming version becomes the slot's own: a copy of it under `older` would be a duplicate.
        remove_dir_logged(&older.join(incoming.as_str()));
        if let Some(current) = current.filter(|c| c.as_str() != incoming.as_str()) {
            // The text passed `Version::from_str`: one path component, never `.` nor `..`.
            let keep = older.join(current.as_str());
            let moved = fs::create_dir_all(&keep)
                .and_then(|()| fs::rename(dir.join(file), keep.join(file)))
                .and_then(|()| fs::rename(dir.join(META), keep.join(META)));
            if let Err(e) = moved {
                tracing::warn!(target: "crewwire::dist", %program, %target, version = current.as_str(), error = %e, "could not keep the replaced test build");
            }
        }
        let Ok(entries) = fs::read_dir(&older) else {
            return;
        };
        // Only folders whose name is a version: anything else under `older` is left alone.
        let mut kept: Vec<(Version, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|e| Some((e.file_name().to_str()?.parse::<Version>().ok()?, e.path())))
            .collect();
        kept.sort_by(|(a, _), (b, _)| b.precedence(a));
        for (version, path) in kept.into_iter().skip(PRE_KEPT - 1) {
            tracing::info!(target: "crewwire::dist", %program, %target, version = version.as_str(), "pruned an old test build");
            remove_dir_logged(&path);
        }
    }

    /// `dist/<target>` predates the slots and stays the stable one of `rack`, and
    /// `dist/pre/<target>` its test build, so data dirs written before slots,
    /// programs or the rename open unchanged. Other programs get a directory of their own, whose
    /// name no target nor `pre` can take.
    fn slot_dir(&self, program: Program, slot: Slot, target: Target) -> PathBuf {
        let base = match program {
            Program::Rack => self.dir.clone(),
            Program::Crew | Program::CrewwireMcp | Program::RackingMcp => self.dir.join(program.as_str()),
        };
        match slot {
            Slot::Stable => base.join(target.as_str()),
            Slot::Pre => base.join("pre").join(target.as_str()),
        }
    }

    /// The meta of a binary the service lists and serves: under `signed_only`, signed ones only.
    fn listed_meta(&self, program: Program, slot: Slot, target: Target) -> ApiResult<Option<Meta>> {
        Ok(self
            .meta(program, slot, target)?
            .filter(|m| !self.signed_only || m.signature.is_some()))
    }

    fn meta(&self, program: Program, slot: Slot, target: Target) -> ApiResult<Option<Meta>> {
        let path = self.slot_dir(program, slot, target).join(META);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| ApiError::internal("read the dist meta", &e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(ApiError::internal("read the dist meta", &e)),
        }
    }
}

fn remove_dir_logged(path: &Path) {
    if let Err(e) = fs::remove_dir_all(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(target: "crewwire::dist", path = %path.display(), error = %e, "could not remove an old test build");
    }
}

pub fn too_large() -> ApiError {
    ApiError::new(
        Code::TooLarge,
        "the binary is over the limit",
        format!(
            "At most {} MiB per binary: build with --release.",
            limits::DIST_BYTES >> 20
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("crewwire-dist-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sha(bytes: &[u8]) -> Sha256Hex {
        Sha256Hex::of_digest(&Sha256::digest(bytes))
    }

    fn version(v: &str) -> Version {
        v.parse().unwrap_or_else(|e: String| panic!("{e}"))
    }

    fn read(dist: &Dist, slot: Slot, target: Target) -> Vec<u8> {
        let (mut dl, _) = dist.download(Program::Rack, slot, target).expect("download");
        let mut bytes = Vec::new();
        dl.file.read_to_end(&mut bytes).expect("read");
        bytes
    }

    fn files_in(dir: &Path) -> usize {
        fs::read_dir(dir).expect("dir").count()
    }

    #[test]
    fn publish_replaces_and_manifest_lists() {
        let dir = TempDir::new("replace");
        let dist = Dist::open(&dir.0, Updates::default()).expect("open");
        let empty = json!({"version": null, "targets": {}});
        let program = json!({"version": null, "targets": {}, "prerelease": empty});
        assert_eq!(
            dist.manifest().ok(),
            Some(json!({
                "version": null, "targets": {}, "prerelease": empty, "signed_only": false,
                "programs": {"crew": program, "crewwire-mcp": program, "rack": program, "racking-mcp": program},
            }))
        );
        assert_eq!(
            dist.download(Program::Rack, Slot::Stable, Target::LinuxX86_64)
                .err()
                .map(|e| e.code),
            Some(Code::NotFound)
        );

        let err = dist
            .publish(
                Program::Rack,
                Target::LinuxX86_64,
                &version("0.2.0"),
                None,
                &mut &b"v2"[..],
                &sha(b"other"),
            )
            .err()
            .map(|e| e.code);
        assert_eq!(err, Some(Code::ChecksumMismatch));

        dist.publish(
            Program::Rack,
            Target::LinuxX86_64,
            &version("0.2.0"),
            None,
            &mut &b"v2"[..],
            &sha(b"v2"),
        )
        .expect("publish");
        let published = dist
            .publish(
                Program::Rack,
                Target::LinuxX86_64,
                &version("0.3.0"),
                None,
                &mut &b"v3!"[..],
                &sha(b"v3!"),
            )
            .expect("publish again");
        assert_eq!(
            (published["slot"].as_str(), published["path"].as_str()),
            (Some("stable"), Some("/dist/x86_64-unknown-linux-gnu/rack"))
        );
        let m = dist.manifest().expect("manifest");
        assert_eq!(m["version"], "0.3.0");
        assert_eq!(
            m["targets"]["x86_64-unknown-linux-gnu"],
            json!({"version": "0.3.0", "file": "rack", "size": 3, "sha256": sha(b"v3!").as_str(), "signature": null})
        );
        assert_eq!(m["prerelease"], empty);
        assert_eq!(
            files_in(&dir.0.join("dist/x86_64-unknown-linux-gnu")),
            2,
            "only the binary and its meta, no temp files"
        );
        assert_eq!(read(&dist, Slot::Stable, Target::LinuxX86_64), b"v3!");
    }

    #[test]
    fn slots_are_kept_apart() {
        let dir = TempDir::new("slots");
        let dist = Dist::open(&dir.0, Updates::default()).expect("open");
        let linux = Target::LinuxX86_64;
        dist.publish(
            Program::Rack,
            linux,
            &version("0.1.3"),
            None,
            &mut &b"stable"[..],
            &sha(b"stable"),
        )
        .expect("stable");
        let published = dist
            .publish(
                Program::Rack,
                linux,
                &version("0.1.4-1"),
                None,
                &mut &b"test1"[..],
                &sha(b"test1"),
            )
            .expect("pre");
        assert_eq!(
            (published["slot"].as_str(), published["path"].as_str()),
            (Some("pre"), Some("/dist/pre/x86_64-unknown-linux-gnu/rack"))
        );
        dist.publish(
            Program::Rack,
            linux,
            &version("0.1.4-2"),
            None,
            &mut &b"test2"[..],
            &sha(b"test2"),
        )
        .expect("pre again");

        let m = dist.manifest().expect("manifest");
        assert_eq!(
            (m["version"].as_str(), m["targets"][linux.as_str()]["version"].as_str()),
            (Some("0.1.3"), Some("0.1.3")),
            "a test build does not replace the stable release"
        );
        assert_eq!(
            m["prerelease"]["targets"][linux.as_str()],
            json!({"version": "0.1.4-2", "file": "rack", "size": 5, "sha256": sha(b"test2").as_str(), "signature": null})
        );
        assert_eq!(m["prerelease"]["version"], "0.1.4-2");
        assert_eq!(read(&dist, Slot::Stable, linux), b"stable");
        assert_eq!(read(&dist, Slot::Pre, linux), b"test2");
        let pre_dir = dir.0.join("dist/pre/x86_64-unknown-linux-gnu");
        assert_eq!(files_in(&pre_dir), 3, "the binary, its meta and `older`");
        assert_eq!(
            fs::read(pre_dir.join("older/0.1.4-1/rack")).ok(),
            Some(b"test1".to_vec()),
            "the replaced test build is kept for a rollback"
        );

        // A stable publish leaves the pre slot as it was; clients skip it once it is older.
        dist.publish(
            Program::Rack,
            linux,
            &version("0.1.4"),
            None,
            &mut &b"final"[..],
            &sha(b"final"),
        )
        .expect("stable 0.1.4");
        let m = dist.manifest().expect("manifest");
        assert_eq!(m["targets"][linux.as_str()]["version"], "0.1.4");
        assert_eq!(m["prerelease"]["targets"][linux.as_str()]["version"], "0.1.4-2");
        assert_eq!(read(&dist, Slot::Pre, linux), b"test2");
        assert_eq!(
            dist.download(Program::Rack, Slot::Pre, Target::WindowsX86_64)
                .err()
                .map(|e| e.code),
            Some(Code::NotFound)
        );
    }

    #[test]
    fn the_pre_slot_keeps_the_three_newest_test_builds() {
        let dir = TempDir::new("keep3");
        let dist = Dist::open(&dir.0, Updates::default()).expect("open");
        let linux = Target::LinuxX86_64;
        let publish = |v: &str| {
            dist.publish(
                Program::Crew,
                linux,
                &version(v),
                None,
                &mut v.as_bytes(),
                &sha(v.as_bytes()),
            )
            .unwrap_or_else(|e| panic!("{v}: {}", e.message));
        };
        let older = dir.0.join("dist/crew/pre/x86_64-unknown-linux-gnu/older");
        let kept = || {
            let mut names: Vec<String> = fs::read_dir(&older)
                .map(|d| d.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
                .unwrap_or_default();
            names.sort();
            names
        };
        // Published out of order: the order that counts is precedence, so 0.3.3-10 beats 0.3.3-9.
        for v in ["0.3.3-9", "0.3.3-2", "0.3.3-10", "0.3.3-3"] {
            publish(v);
        }
        assert_eq!(
            dist.stored_version(Program::Crew, Slot::Pre, linux)
                .ok()
                .flatten()
                .map(|v| v.as_str().to_owned()),
            Some("0.3.3-3".to_owned())
        );
        assert_eq!(
            kept(),
            ["0.3.3-10", "0.3.3-9"],
            "two older ones beside the slot's own, 0.3.3-2 pruned"
        );
        assert_eq!(fs::read(older.join("0.3.3-10/crew")).ok(), Some(b"0.3.3-10".to_vec()));
        let meta: Meta =
            serde_json::from_slice(&fs::read(older.join("0.3.3-10/meta.json")).expect("meta")).expect("json");
        assert_eq!(meta.version, "0.3.3-10");
        // Republishing a kept version makes it the slot's own and drops its copy.
        publish("0.3.3-10");
        assert_eq!(kept(), ["0.3.3-3", "0.3.3-9"]);
        // The same version again replaces the slot only.
        publish("0.3.3-10");
        assert_eq!(kept(), ["0.3.3-3", "0.3.3-9"]);
        let m = dist.manifest().expect("manifest");
        assert_eq!(
            m["programs"]["crew"]["prerelease"]["version"], "0.3.3-10",
            "the manifest keeps its shape"
        );
        assert_eq!(m["programs"]["crew"]["prerelease"].as_object().map(Map::len), Some(2));
        // The stable slot keeps nothing older.
        publish("0.3.2");
        publish("0.3.3");
        assert!(!dir.0.join("dist/crew/x86_64-unknown-linux-gnu/older").exists());
    }

    #[test]
    fn opens_a_data_dir_from_before_the_slots() {
        // The layout and meta.json the 0.1.2 service writes.
        let dir = TempDir::new("old");
        let old = dir.0.join("dist/x86_64-pc-windows-gnu");
        fs::create_dir_all(&old).expect("old dir");
        fs::write(old.join("rack.exe"), b"MZ old").expect("old binary");
        let meta = json!({"version": "0.1.2", "size": 6, "sha256": sha(b"MZ old").as_str(), "published_at": 1});
        fs::write(old.join(META), meta.to_string()).expect("old meta");

        let dist = Dist::open(&dir.0, Updates::default()).expect("open");
        let m = dist.manifest().expect("manifest");
        assert_eq!(m["version"], "0.1.2");
        assert_eq!(
            m["targets"]["x86_64-pc-windows-gnu"],
            json!({"version": "0.1.2", "file": "rack.exe", "size": 6, "sha256": sha(b"MZ old").as_str(), "signature": null})
        );
        assert_eq!(m["prerelease"], json!({"version": null, "targets": {}}));
        assert_eq!(read(&dist, Slot::Stable, Target::WindowsX86_64), b"MZ old");
        // A binary from before programs counts as rack, the old name of crew (decision #135).
        assert_eq!(m["programs"]["rack"]["targets"], m["targets"]);
        assert_eq!(m["programs"]["crew"]["targets"], json!({}));
        assert_eq!(m["programs"]["crewwire-mcp"]["targets"], json!({}));
    }

    #[test]
    fn programs_are_kept_apart() {
        let dir = TempDir::new("programs");
        let dist = Dist::open(&dir.0, Updates::default()).expect("open");
        let (linux, windows) = (Target::LinuxX86_64, Target::WindowsX86_64);
        dist.publish(
            Program::Crew,
            linux,
            &version("0.3.0"),
            None,
            &mut &b"crew"[..],
            &sha(b"crew"),
        )
        .expect("crew");
        let published = dist
            .publish(
                Program::CrewwireMcp,
                windows,
                &version("0.3.0"),
                None,
                &mut &b"MZ mcp"[..],
                &sha(b"MZ mcp"),
            )
            .expect("mcp");
        assert_eq!(
            (
                published["program"].as_str(),
                published["path"].as_str(),
                published["file"].as_str()
            ),
            (
                Some("crewwire-mcp"),
                Some("/dist/x86_64-pc-windows-gnu/crewwire-mcp.exe"),
                Some("crewwire-mcp.exe")
            )
        );
        dist.publish(
            Program::CrewwireMcp,
            linux,
            &version("0.3.1-1"),
            None,
            &mut &b"mcp pre"[..],
            &sha(b"mcp pre"),
        )
        .expect("mcp pre");

        let m = dist.manifest().expect("manifest");
        // The top level stays `rack`'s, for clients from before the rename: a crew or crewwire-mcp
        // publish never shows there; crew has its own entry and directory.
        assert_eq!(m["version"], Value::Null);
        assert_eq!(m["targets"], json!({}));
        assert_eq!(m["prerelease"]["targets"], json!({}));
        let crew = &m["programs"]["crew"];
        assert_eq!(crew["version"], "0.3.0");
        assert_eq!(crew["targets"].as_object().map(|t| t.len()), Some(1));
        assert_eq!(crew["targets"][linux.as_str()]["file"], "crew");
        assert_eq!(m["programs"]["rack"]["targets"], json!({}));
        assert!(dir.0.join("dist/crew/x86_64-unknown-linux-gnu/crew").exists());
        let mcp = &m["programs"]["crewwire-mcp"];
        assert_eq!(
            mcp["targets"][windows.as_str()],
            json!({"version": "0.3.0", "file": "crewwire-mcp.exe", "size": 6, "sha256": sha(b"MZ mcp").as_str(), "signature": null})
        );
        assert_eq!(mcp["prerelease"]["targets"][linux.as_str()]["file"], "crewwire-mcp");
        assert_eq!(mcp["prerelease"]["version"], "0.3.1-1");
        assert_eq!(mcp["targets"].get(linux.as_str()), None);

        let read_program = |program, slot, target| {
            let (mut dl, v) = dist.download(program, slot, target).expect("download");
            let mut bytes = Vec::new();
            dl.file.read_to_end(&mut bytes).expect("read");
            (bytes, v)
        };
        assert_eq!(
            read_program(Program::Crew, Slot::Stable, linux),
            (b"crew".to_vec(), "0.3.0".to_owned())
        );
        assert_eq!(
            read_program(Program::CrewwireMcp, Slot::Pre, linux),
            (b"mcp pre".to_vec(), "0.3.1-1".to_owned())
        );
        assert_eq!(
            dist.download(Program::CrewwireMcp, Slot::Stable, linux)
                .err()
                .map(|e| e.message),
            Some("no crewwire-mcp published for x86_64-unknown-linux-gnu".to_owned())
        );
        assert_eq!(
            dist.download(Program::Crew, Slot::Stable, windows)
                .err()
                .map(|e| e.code),
            Some(Code::NotFound),
            "a crewwire-mcp for a target is no crew for it"
        );
        assert!(
            dir.0
                .join("dist/crewwire-mcp/x86_64-pc-windows-gnu/crewwire-mcp.exe")
                .exists()
        );
        assert!(
            dir.0
                .join("dist/crewwire-mcp/pre/x86_64-unknown-linux-gnu/crewwire-mcp")
                .exists()
        );
        // The notice stays about crew.
        assert_eq!(
            dist.notice(Program::Crew, &version("0.1.0"), Some(windows), false)
                .expect("notice"),
            None
        );
    }

    #[test]
    fn signed_only_applies_to_every_program() {
        let dir = TempDir::new("signed-only-programs");
        let linux = Target::LinuxX86_64;
        Dist::open(&dir.0, Updates::default())
            .expect("open")
            .publish(
                Program::CrewwireMcp,
                linux,
                &version("0.1.0"),
                None,
                &mut &b"old"[..],
                &sha(b"old"),
            )
            .expect("unsigned");
        let dist = Dist::open(&dir.0, Updates { signed_only: true }).expect("open");
        let m = dist.manifest().expect("manifest");
        assert_eq!(m["programs"]["crewwire-mcp"]["targets"], json!({}));
        assert_eq!(
            dist.download(Program::CrewwireMcp, Slot::Stable, linux)
                .err()
                .map(|e| e.code),
            Some(Code::NotFound)
        );
        let refused = dist
            .publish(
                Program::CrewwireMcp,
                linux,
                &version("0.2.0"),
                None,
                &mut &b"v2"[..],
                &sha(b"v2"),
            )
            .err()
            .map(|e| (e.code, e.message));
        assert_eq!(
            refused,
            Some((
                Code::BadRequest,
                "this server publishes signed binaries only, crewwire-mcp included".to_owned()
            ))
        );
        dist.publish(
            Program::CrewwireMcp,
            linux,
            &version("0.2.0"),
            Some(&minisig()),
            &mut &b"v2"[..],
            &sha(b"v2"),
        )
        .expect("signed");
        let m = dist.manifest().expect("manifest");
        assert_eq!(
            m["programs"]["crewwire-mcp"]["targets"][linux.as_str()]["signature"],
            minisig().as_str()
        );
        assert_eq!(m["targets"], json!({}), "crew has none still");
    }

    #[test]
    fn size_limit() {
        let dir = TempDir::new("big");
        let dist = Dist::open(&dir.0, Updates::default()).expect("open");
        for v in ["1.0.0", "1.0.0-1"] {
            let mut big = io::repeat(0).take(limits::DIST_BYTES + 1);
            let err = dist
                .publish(
                    Program::Crew,
                    Target::WindowsX86_64,
                    &version(v),
                    None,
                    &mut big,
                    &sha(b""),
                )
                .err()
                .map(|e| e.code);
            assert_eq!(err, Some(Code::TooLarge), "{v}");
        }
        assert!(!dir.0.join("dist/x86_64-pc-windows-gnu/crew.exe").exists());
        assert!(!dir.0.join("dist/pre/x86_64-pc-windows-gnu/crew.exe").exists());
    }

    fn minisig() -> Minisig {
        Minisig::from_bytes(include_bytes!("../../../testdata/test.minisig")).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn signatures_are_stored_and_shown() {
        let dir = TempDir::new("signed");
        let dist = Dist::open(&dir.0, Updates::default()).expect("open");
        let linux = Target::LinuxX86_64;
        let sig = minisig();
        let published = dist
            .publish(
                Program::Rack,
                linux,
                &version("0.2.0"),
                Some(&sig),
                &mut &b"v2"[..],
                &sha(b"v2"),
            )
            .expect("signed publish");
        assert_eq!(published["signature"], sig.as_str());
        let m = dist.manifest().expect("manifest");
        assert_eq!(m["targets"][linux.as_str()]["signature"], sig.as_str());
        assert_eq!(m["signed_only"], false);
        assert_eq!(
            files_in(&dir.0.join("dist/x86_64-unknown-linux-gnu")),
            2,
            "the signature lives in the meta"
        );

        // Republishing without a signature replaces the slot, signature included: no stale signature stays.
        dist.publish(
            Program::Rack,
            linux,
            &version("0.2.1"),
            None,
            &mut &b"v21"[..],
            &sha(b"v21"),
        )
        .expect("unsigned publish");
        let m = dist.manifest().expect("manifest");
        assert_eq!(m["targets"][linux.as_str()]["signature"], Value::Null);
    }

    #[test]
    fn signed_only_refuses_and_hides_unsigned() {
        let dir = TempDir::new("signed-only");
        let linux = Target::LinuxX86_64;
        // An unsigned binary published while the switch was off.
        Dist::open(&dir.0, Updates::default())
            .expect("open")
            .publish(
                Program::Rack,
                linux,
                &version("0.1.0"),
                None,
                &mut &b"old"[..],
                &sha(b"old"),
            )
            .expect("unsigned");
        let dist = Dist::open(&dir.0, Updates { signed_only: true }).expect("open");
        let m = dist.manifest().expect("manifest");
        assert_eq!((m["targets"].clone(), m["version"].clone()), (json!({}), Value::Null));
        assert_eq!(m["signed_only"], true);
        assert_eq!(
            dist.download(Program::Rack, Slot::Stable, linux).err().map(|e| e.code),
            Some(Code::NotFound)
        );
        assert!(
            dist.notice(Program::Rack, &version("0.0.1"), Some(linux), false)
                .expect("notice")
                .is_none()
        );

        let refused = dist
            .publish(
                Program::Rack,
                linux,
                &version("0.2.0"),
                None,
                &mut &b"v2"[..],
                &sha(b"v2"),
            )
            .err()
            .map(|e| (e.code, e.hint));
        assert!(
            refused
                .as_ref()
                .is_some_and(|(code, hint)| *code == Code::BadRequest && hint.contains("--sig")),
            "{:?}",
            refused.map(|(c, _)| c)
        );
    }

    #[test]
    fn notice_only_when_newer() {
        let dir = TempDir::new("notice");
        let dist = Dist::open(&dir.0, Updates::default()).expect("open");
        let (linux, windows) = (Target::LinuxX86_64, Target::WindowsX86_64);
        assert!(
            dist.notice(Program::Crew, &version("0.1.0"), Some(linux), false)
                .expect("notice")
                .is_none()
        );
        dist.publish(
            Program::Crew,
            linux,
            &version("0.2.0"),
            None,
            &mut &b"l"[..],
            &sha(b"l"),
        )
        .expect("linux");
        dist.publish(
            Program::Crew,
            windows,
            &version("0.3.0"),
            None,
            &mut &b"w"[..],
            &sha(b"w"),
        )
        .expect("windows");
        dist.publish(
            Program::Crew,
            linux,
            &version("0.4.0-1"),
            None,
            &mut &b"p"[..],
            &sha(b"p"),
        )
        .expect("linux test build");

        let notice = |v: &str, t| dist.notice(Program::Crew, &version(v), t, false).expect("notice");
        let notice_pre = |v: &str, t| dist.notice(Program::Crew, &version(v), t, true).expect("notice");
        assert_eq!(
            notice("0.1.0", Some(linux)),
            Some(json!({"version": "0.2.0", "target_known": true}))
        );
        assert_eq!(notice("0.2.0", Some(linux)), None, "equal is not newer");
        assert_eq!(
            notice("0.2.0+other", Some(linux)),
            None,
            "build metadata does not count"
        );
        assert_eq!(notice("0.2.1", Some(linux)), None, "older is not newer");
        assert_eq!(
            notice("0.2.0", Some(windows)),
            Some(json!({"version": "0.3.0", "target_known": true}))
        );
        assert_eq!(notice("0.1.0", Some(Target::LinuxAarch64)), None);
        // A caller on a test build also hears of newer test builds; a stable caller does not.
        assert_eq!(
            notice("0.4.0-0", Some(linux)),
            Some(json!({"version": "0.4.0-1", "target_known": true}))
        );
        assert_eq!(
            notice("0.1.9-1", Some(linux)),
            Some(json!({"version": "0.4.0-1", "target_known": true}))
        );
        // A stable caller that asks for test builds (`X-Crew-Pre: 1`) hears of them too.
        assert_eq!(
            notice_pre("0.1.0", Some(linux)),
            Some(json!({"version": "0.4.0-1", "target_known": true}))
        );
        assert_eq!(
            notice_pre("0.2.0", Some(windows)),
            Some(json!({"version": "0.3.0", "target_known": true})),
            "with no test build for its target, the stable slot still counts"
        );
        assert_eq!(
            notice_pre("0.1.0", None),
            Some(json!({"version": "0.4.0-1", "target_known": false, "targets": [linux.as_str(), windows.as_str()]}))
        );
        assert_eq!(notice_pre("0.4.0-1", Some(linux)), None, "equal is not newer");
        assert_eq!(
            notice_pre("0.4.0", Some(linux)),
            None,
            "the release is newer than its test build"
        );
        assert_eq!(
            notice("0.1.0", None),
            Some(json!({"version": "0.3.0", "target_known": false, "targets": [linux.as_str(), windows.as_str()]}))
        );
        assert_eq!(
            notice("0.2.0", None),
            Some(json!({"version": "0.3.0", "target_known": false, "targets": [windows.as_str()]}))
        );
        assert_eq!(notice("0.3.0", None), None);
        // A client from before the rename hears of its own program's slot, `rack`, only.
        assert_eq!(
            dist.notice(Program::Rack, &version("0.1.0"), Some(linux), false)
                .expect("notice"),
            None
        );
        dist.publish(
            Program::Rack,
            linux,
            &version("0.2.5"),
            None,
            &mut &b"r"[..],
            &sha(b"r"),
        )
        .expect("rack");
        assert_eq!(
            dist.notice(Program::Rack, &version("0.1.0"), Some(linux), false)
                .expect("notice"),
            Some(json!({"version": "0.2.5", "target_known": true}))
        );
    }
}
