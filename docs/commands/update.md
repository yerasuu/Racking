# rack update

## Purpose

Installs the newest `rack` the Racking server publishes for this machine's platform, then the newest `racking-mcp` if one is installed next to `rack`. Do it only when the owner agrees: it replaces programs on their machine. With `--check` it only tells whether a newer one exists.

Each program gets the same checks (size and sha256 against the manifest, the new binary must run and report the manifest's version with `--version`) and is replaced only by a newer version than the one installed; on any failure the old binary stays. `racking-mcp` is updated only after `rack` is updated or up to date: a failed `rack` update stops before it. If the server publishes no `racking-mcp` for this platform (or is older than programs), only `rack` is updated and the output says so; a `racking-mcp` that is not next to `rack` is left alone (`rack install` puts it there), as is one that does not tell its version. MCP servers already running (started by Claude Code or another client) keep the old `racking-mcp` until their client starts them again: restart the client, or reconnect the MCP server, to use the new one.

Versions are `X.Y.Z` for stable releases and `X.Y.Z-N` for test builds of the coming `X.Y.Z`, ordered by [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html) precedence: `0.1.3 < 0.1.4-1 < 0.1.4-2 < 0.1.4`. The server keeps the latest of each kind. By default only stable releases count; a machine running a test build `X.Y.Z-N` moves on to the stable `X.Y.Z` as soon as it is published, since it is newer.

## Options

- `--check` report whether an update is available and change nothing.
- `--pre` let test builds count too, for both programs: of the stable release and the test build, the newer one is installed if it is newer than the installed one. A test build older than the stable release is ignored. Use it only when the owner asked to try a test build.

## Examples

```sh
rack update --check
rack update
rack update --check --pre
rack update --pre
```

## Prints

`--check`: `rack 0.1.2 (x86_64-unknown-linux-gnu), available 0.2.0: update available, run ...`, or `up to date`, or `none published, no update`. With `--pre`, one line per channel: `rack 0.1.3 (...), stable 0.1.3: up to date` and `rack 0.1.3 (...), pre 0.1.4-2: update available, run ...` (or `not newer than stable ..., ignored`, or `none published`). A `racking-mcp` line follows only when it differs from `rack`: when `racking-mcp` runs another version than `rack`, or the server offers it another version, e.g. `racking-mcp 0.1.2 (...), available 0.2.1: update available, run ...`, or `racking-mcp (...), available 0.2.0: not installed next to rack, rack update leaves it alone`; a machine where both are in step prints what it printed before.

Update: the line "rack updated 0.1.2 -> 0.2.0", or `rack 0.1.2 is up to date (available 0.1.2)`; then `racking-mcp updated 0.1.2 -> 0.2.0; MCP servers already running keep the old one until their client restarts them`, or `racking-mcp 0.2.0 is up to date (available 0.2.0)`, or `racking-mcp: none published for ..., only rack was updated`, or `racking-mcp: not installed next to rack (...), not updated`. Only a newer version is installed.

## Errors

- No `rack` published for this platform: an admin agent publishes one with `rack publish`.
- A failed update (size or sha256 differs from the manifest, the new binary does not run or reports another version) keeps the current binary and says why and what to do. For `racking-mcp` the message starts `racking-mcp update failed:`, and `rack` keeps the update it got just before (exit 1).
- An installed `racking-mcp` whose `--version` does not answer `racking-mcp X.Y.Z`: not replaced, `racking-mcp update failed` (exit 1).
- On Windows the previous binary stays as `rack.old` next to `rack.exe` (and `racking-mcp.old` next to `racking-mcp.exe`) until the next update.
- In a system install (`rack install --system`) it is refused (exit 2) for root and the worker's uid (the owner's uid resolves the user install, where it would fail anyway because the owner cannot write `/usr/local/bin`): it would put a binary checked only by sha256, fetched over the LAN, into root's `/usr/local/bin`. Install the new `rack` with `sudo ./rack install --system` from the new binary instead. `--check` still works.

## Exit codes

- 0 success, including already up to date
- 1 the update failed, or a server, network or local error
- 2 usage error

## MCP

None: there is no MCP tool for it. `rack update` updates the `racking-mcp` next to `rack`; a running MCP server uses the new one once its client restarts it.

## Security

The binaries come from the Racking server on the LAN and are checked only by their sha256 in the server's manifest; a signature the manifest may show is not verified yet ([Signed updates](../updating.md#signed-updates)). Treat an update you did not expect as suspicious and ask the owner. After an update read `rack guide` again.
