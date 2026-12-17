# Releasing

`X.Y.Z` is tagged `vX.Y.Z` on `main` and pushed. `X.Y.Z-N` prereleases (decision #41) are tagged `vX.Y.Z-N` on `develop` itself and are pushed too: bump the version in its own commit, tag it on `develop`, and push `develop` and the tag. GitHub shows each one as a prerelease (never "latest") with the notes of its `X.Y.Z`, and the pipeline keeps only the 3 newest by SemVer precedence, deleting older prereleases and their tags. You still sign the binaries for `crew update --pre` yourself: `scripts/sign-release.sh X.Y.Z-N --upload` puts the signatures on the GitHub prerelease, and a server with `[updates] github_repo` takes them within `sync_minutes` (or publish them with `--publish`). `main` is touched only for a stable release, so it holds stable versions only.

Test build: steps 2, 3 and 6 below, then `git tag -s vX.Y.Z-N -m vX.Y.Z-N && git push origin develop vX.Y.Z-N` (the notes and `CHANGELOG.md` section of `X.Y.Z` must already exist).

## Steps (the owner pushes)

1. On `develop`, write `tag-changelog/vX.Y.Z.md` (technical bullets) and the `## X.Y.Z` section of `CHANGELOG.md`; update `docs/agent-guide.md` and `docs/commands/*.md` if a command changed.
2. Bump `[workspace.package] version` in `Cargo.toml` and refresh `Cargo.lock` (`cargo build`), as its own commit.
3. `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
4. Fast-forward `main` to `develop` and push it.
5. Create the signed, annotated tag on `main` and push it: `git tag -s vX.Y.Z -m vX.Y.Z && git push origin vX.Y.Z`.
6. Run `scripts/release-gate.sh vX.Y.Z` locally first if you want the same answer the pipeline will give.

## What the pipeline does

| Workflow | When | What |
|---|---|---|
| `ci.yml` | push to `main`/`develop`, pull requests | fmt, clippy, tests, the no-model part of `scripts/modes/run.sh`, shellcheck, the release gate rejecting an unprepared version, `docker build`, and the Windows client build |
| `audit.yml` | weekly, and when `Cargo.lock` changes | `cargo audit` |
| `release.yml` | push of a stable tag `vX.Y.Z` or a test build tag `vX.Y.Z-N` | `gate` (`scripts/release-gate.sh` plus fmt, clippy and tests), then the Linux and Windows builds, which check that `crew --version` equals the tag, then a GitHub release with the archives, `SHA256SUMS` and `tag-changelog/vX.Y.Z.md` as notes; for `vX.Y.Z-N` the release is marked prerelease, and a final `prune` job keeps the 3 newest prereleases (`scripts/prune-prereleases.sh`, SemVer order) and deletes the others with their tags |

`scripts/release-gate.sh` refuses a tag that is not annotated, does not match the workspace version or the `Cargo.lock` entries of `crew`, `crewwire-server` and `crewwire-mcp`, has no `tag-changelog/vX.Y.Z.md` or no `CHANGELOG.md` section, or is not on `origin/main` (a `vX.Y.Z-N` tag uses the notes and changelog section of `X.Y.Z` and must be on `origin/develop` instead). A failed gate stops the release before anything is built or published.

## Local build

`scripts/build.sh` builds everything a deployment needs into `dist/` (git-ignored): the Linux (built through zig for glibc 2.28 and the system loader, so they run on other distributions; a plain `cargo build` on a Nix toolchain links a `/nix/store` loader) `crew`, `crewwire-mcp` and `crewwire-server`, the Windows `crew.exe` and `crewwire-mcp.exe` (cross-built with zig, see [building-windows.md](building-windows.md); `--no-windows` skips them), the tracked tree at `HEAD` as `crewwire-deploy-VERSION.tar.gz` (Dockerfile, `compose.yaml`, config example, `scripts/lan`; copy it to the Pi and follow [setup-lan.md](setup-lan.md)), and `SHA256SUMS`. The server image is built on the machine that runs it (`docker compose up -d --build`), so an arm64 Pi builds natively. To install the new clients on this machine: `install/install.sh --from dist/linux`.

## Not automated

- The server image is not published to a registry; `docs/deploy.md` builds it on the host. The `crew` and `crewwire-mcp` binaries reach clients through the server: it syncs the signed ones from the GitHub release when `[updates] github_repo` is set, or takes them from `crew publish` (`docs/updating.md`).
- Signing: the tag is signed by you; the pipeline checks that it is annotated, not the signature. The binaries CI attaches are unsigned: sign them offline with minisign and upload the signatures to the release (`scripts/sign-release.sh X.Y.Z --upload`), or publish them, as described in [signing.md](signing.md).
- The live part of the modes harness (real Claude Code sessions) costs money and needs a login, so CI does not run it; run `scripts/modes/run.sh` by hand before a release that touches the policy or the hook.
- Nothing here was run on GitHub yet: the workflows were validated as YAML and the gate script against local tags only.
