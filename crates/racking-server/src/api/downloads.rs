//! The distribution routes: manifest, download and upload of `rack` builds.

use super::*;

pub(super) fn dist_manifest(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    call.me()?;
    ok(app.dist.manifest()?)
}

/// The target of a `/dist/{target}/{file}` path; `file` may be `rack` or the target's own file name.
pub(super) fn dist_target(call: &Call<'_>) -> ApiResult<Target> {
    let target: Target = call.param(0)?;
    let file = call.params.get(1).copied().unwrap_or_default();
    if file == "rack" || file == target.exe_name() {
        Ok(target)
    } else {
        Err(ApiError::new(
            Code::NotFound,
            format!("no file {} for {target}", truncate(file, 40)),
            format!("Use /dist/{target}/{}.", target.exe_name()),
        ))
    }
}

pub(super) fn get_dist_file(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    call.me()?;
    let target = dist_target(call)?;
    Ok(Reply::File(app.dist.download(Slot::Stable, target)?))
}

pub(super) fn get_dist_pre_file(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    call.me()?;
    let target = dist_target(call)?;
    Ok(Reply::File(app.dist.download(Slot::Pre, target)?))
}

pub(super) fn put_dist_file(app: &App, call: &mut Call<'_>) -> ApiResult<Reply> {
    let me = call.caller()?;
    if !me.admin {
        return Err(ApiError::new(
            Code::NotAdmin,
            format!("agent {} may not publish rack binaries", me.name),
            "Publish with the token of an agent marked `admin = true` in the server config.",
        ));
    }
    let target = dist_target(call)?;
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
    let published = app.dist.publish(target, &version, call.request.as_reader(), &claimed)?;
    tracing::info!(
        target: "racking::dist",
        agent = %me,
        %target,
        version = version.as_str(),
        slot = Slot::of(&version).as_str(),
        "published rack"
    );
    ok(published)
}
