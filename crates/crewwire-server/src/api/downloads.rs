//! The distribution routes: manifest, download and upload of the `crew` and
//! `crewwire-mcp` builds, and the update notice other answers carry.

use super::*;
use crate::types::{Minisig, Program};

pub(super) fn dist_manifest(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    call.me()?;
    ok(app.dist.manifest()?)
}

/// The program and target of a `/dist/{target}/{file}` path (task #138). `file` names the
/// program: its bare name (`crew`, `crewwire-mcp`) or its file name on the target
/// (`crew.exe`), so the paths clients used before programs still mean `crew`. The optional
/// query `program` must name a known program (else 400) and agree with `file` (else 400).
/// The program comes from the closed list, never from the path text, before it reaches the disk.
pub(super) fn dist_file(call: &Call<'_>) -> ApiResult<(Program, Target)> {
    let asked: Option<Program> = call.query("program")?;
    let target: Target = call.param(0)?;
    let file = call.params.get(1).copied().unwrap_or_default();
    let Some(program) = Program::of_file(file, target) else {
        let program = asked.unwrap_or(Program::Crew);
        return Err(ApiError::new(
            Code::NotFound,
            format!("no file {} for {target}", truncate(file, 40)),
            format!("Use /dist/{target}/{}.", program.file_name(target)),
        ));
    };
    match asked {
        Some(asked) if asked != program => Err(ApiError::new(
            Code::BadRequest,
            format!("program={asked} does not match the file {file}"),
            format!(
                "Use /dist/{target}/{}, or leave out the query parameter.",
                asked.file_name(target)
            ),
        )),
        _ => Ok((program, target)),
    }
}

pub(super) fn get_dist_file(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    download(app, call, Slot::Stable)
}

pub(super) fn get_dist_pre_file(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    download(app, call, Slot::Pre)
}

/// Serves a binary and audits who took which version; a binary not found is not audited.
fn download(app: &App, call: &Call<'_>, slot: Slot) -> ApiResult<Reply> {
    let me = call.me()?;
    let (program, target) = dist_file(call)?;
    let (file, version) = app.dist.download(program, slot, target)?;
    admin::record(
        app,
        me.as_str(),
        "dist.download",
        Some(&format!("{program} {target} {version}")),
        "ok",
    );
    Ok(Reply::File(file))
}

/// `X-Minisig`: the `.minisig` file in hex, since a header cannot carry its newlines.
fn minisig_header(call: &Call<'_>) -> ApiResult<Option<Minisig>> {
    let Some(hex) = call.header("X-Minisig") else {
        return Ok(None);
    };
    let bad = |why: String| {
        ApiError::new(
            Code::BadRequest,
            format!("X-Minisig: {why}"),
            "Send the bytes of the .minisig file minisign wrote, hex-encoded (`crew publish --sig FILE` does it).",
        )
    };
    let hex = hex.trim();
    if hex.len() > Minisig::MAX_BYTES * 2 {
        return Err(bad(format!("the signature is over {} bytes", Minisig::MAX_BYTES)));
    }
    let bytes = decode_hex(hex).ok_or_else(|| bad("not hex".to_owned()))?;
    Minisig::from_bytes(&bytes).map(Some).map_err(bad)
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    hex.as_bytes()
        .chunks(2)
        .map(|pair| {
            let digit = |b: u8| char::from(b).to_digit(16);
            Some((digit(pair[0])? * 16 + digit(pair[1])?) as u8)
        })
        .collect()
}

/// The `update` field of `/whoami` and the long polls (decision #128), present when
/// the server holds a `crew` newer than the one the caller declares in `X-Crew-Version`.
/// The target is `X-Crew-Target` when valid; else the only target of its `X-Crew-Os`
/// (Windows has one); else unknown, and the notice lists the targets that have one.
/// `X-Crew-Pre: 1` (exactly `1`) counts the pre slot for a caller on a stable version too: a
/// daemon whose owner set `[update] pre = true`. Any other value, or none, leaves it out.
/// A missing or invalid header, or a failure to read the slots, means no notice: it
/// must never fail the answer it rides on.
fn update_notice(app: &App, call: &Call<'_>) -> Option<Value> {
    let current: Version = call.header("X-Crew-Version")?.trim().parse().ok()?;
    let target = call
        .header("X-Crew-Target")
        .and_then(|t| t.trim().parse::<Target>().ok())
        .or_else(|| match call.header("X-Crew-Os").map(str::trim) {
            Some("windows") => Some(Target::WindowsX86_64),
            _ => None,
        });
    let program = if legacy_client(call.request) {
        Program::Rack
    } else {
        Program::Crew
    };
    let pre = call.header("X-Crew-Pre").map(str::trim) == Some("1");
    match app.dist.notice(program, &current, target, pre) {
        Ok(notice) => notice,
        Err(e) => {
            tracing::warn!(target: "crewwire::dist", error = %e.message, "could not build the update notice");
            None
        }
    }
}

/// Adds `update` to `body` when there is a notice; absent otherwise, so answers keep their old shape.
pub(super) fn with_update_notice(app: &App, call: &Call<'_>, mut body: Value) -> Value {
    if let Some(notice) = update_notice(app, call) {
        body["update"] = notice;
    }
    body
}

pub(super) fn put_dist_file(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let me = call.caller()?;
    if !me.admin {
        admin::record(app, me.name.as_str(), "dist.publish", None, Code::NotAdmin.as_str());
        return Err(ApiError::new(
            Code::NotAdmin,
            format!("agent {} may not publish binaries", me.name),
            "Publish with the token of an agent marked `admin = true` in the server config.",
        ));
    }
    let (program, target) = dist_file(call)?;
    let claimed: Sha256Hex = call
        .header("X-Sha256")
        .ok_or_else(|| ApiError::bad_request("X-Sha256 header is required"))?
        .parse()
        .map_err(ApiError::bad_request)?;
    let version: Version = call
        .header("X-Version")
        .ok_or_else(|| ApiError::bad_request("X-Version header is required"))?
        .parse()
        .map_err(|e: String| ApiError::bad_request(format!("X-Version: {e}")))?;
    // Build metadata does not count for SemVer precedence, so `1.0.0+a` and `1.0.0+b` would be one version.
    if version.has_build() {
        return Err(ApiError::new(
            Code::BadRequest,
            format!("X-Version `{}` has build metadata", truncate(version.as_str(), 70)),
            "Publish without the `+...` part: `X.Y.Z` for a stable release, `X.Y.Z-N` for a test build.",
        ));
    }
    if call
        .request
        .body_length()
        .is_some_and(|n| n as u64 > limits::DIST_BYTES)
    {
        return Err(dist::too_large());
    }
    let me = me.name.clone();
    let signature = minisig_header(call);
    let what = format!(
        "{program} {target} {} {}",
        version.as_str(),
        if matches!(signature, Ok(Some(_))) {
            "signed"
        } else {
            "unsigned"
        }
    );
    let published = signature.and_then(|sig| {
        app.dist.publish(
            program,
            target,
            &version,
            sig.as_ref(),
            call.request.as_reader(),
            &claimed,
        )
    });
    let outcome = published.as_ref().map_or_else(|e| e.code.as_str(), |_| "ok");
    admin::record(app, me.as_str(), "dist.publish", Some(&what), outcome);
    let published = published?;
    tracing::info!(
        target: "crewwire::dist",
        agent = %me,
        %program,
        %target,
        version = version.as_str(),
        slot = Slot::of(&version).as_str(),
        signed = !published["signature"].is_null(),
        "published a binary"
    );
    ok(published)
}
