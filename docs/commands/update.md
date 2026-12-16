# rack update

## Purpose

Installs the newest `rack` the Racking server publishes for this machine's platform, then the newest `racking-mcp` if one is installed next to `rack`. Do it only when the owner agrees: it replaces programs on their machine. With `--check` it only tells whether a newer one exists.

Each program gets the same checks (size and sha256 against the manifest, then, with an update key pinned, the owner's minisign signature from the manifest, checked before the new binary ever runs; then the new binary must run and report the manifest's version with `--version`) and is replaced only by a newer version than the one installed; on any failure the old binary stays. `racking-mcp` is updated only after `rack` is updated or up to date: a failed `rack` update stops before it. If the server publishes no `racking-mcp` for this platform (or is older than programs), only `rack` is updated and the output says so; a `racking-mcp` that is not next to `rack` is left alone (`rack install` puts it there), as is one that does not tell its version. MCP servers already running (started by Claude Code or another client) keep the old `racking-mcp` until their client starts them again: restart the client, or reconnect the MCP server, to use the new one.

Versions are `X.Y.Z` for stable releases and `X.Y.Z-N` for test builds of the coming `X.Y.Z`, ordered by [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html) precedence: `0.1.3 < 0.1.4-1 < 0.1.4-2 < 0.1.4`. The server keeps the latest of each kind. By default only stable releases count; a machine running a test build `X.Y.Z-N` moves on to the stable `X.Y.Z` as soon as it is published, since it is newer.

## Signatures

Decision #128: the owner signs releases with minisign on their own machine ([signing.md](../signing.md)), and each machine pins the owner's public key once, by hand, never from the server: `rack update --set-key racking.pub` writes it to `update.pub` in the config directory (`~/.config/rack/update.pub`, `%APPDATA%\rack\update.pub`; mode 600, which `rack` checks before it uses the file). In a system install the key is root's `/etc/rack/update.pub` (root-owned, 644), which `sudo rack install --system --update-key FILE` puts there together with the root updater ([root-update](root-update.md)); `--set-key` refuses to write it.

With a key pinned, a binary is installed only if the manifest's `signature` for it verifies over the downloaded bytes with that key (legacy, non-prehashed signatures are refused), and its trusted comment, when it has the release script's form `racking VERSION [TARGET [PROGRAM]]`, names the version the manifest offers (and this machine's target and the program, when it names them). That stops an older signed binary from being served as a newer one; a comment in another form (minisign's default) binds only the bytes. An unsigned binary is refused, unless rack.conf says `require_signature = false` under `[update]`, which installs it on its sha256 with a warning (a signature that is present must still verify).

Without a key, `rack update` works as before, checking the sha256 only, and prints one `warning:` line saying so. It refuses instead when the server publishes signed binaries only (`signed_only` in the manifest) or rack.conf sets `require_signature = true`: pin the key first.

`rack.conf`, all optional:

```toml
[update]
require_signature = true   # default: true when a key is pinned, false when none is
auto = false               # rack daemon applies updates the server announces (user install, key pinned)
pre = false                # the daemon's updates take test builds X.Y.Z-N too
```

`auto` is the owner's opt-in for `rack daemon` ([daemon](daemon.md#updates)); the command itself ignores `auto` and `pre`.

## Options

- `--check` report whether an update is available and change nothing.
- `--set-key FILE` pin FILE, a minisign public key (`racking.pub`: its `untrusted comment:` line and the key, or the key line alone), as this machine's update key, replacing any key pinned before. User install only. Takes no other option.
- `--show-key` print the pinned key's id (`update key 95546C2D8A39262F (PATH)`), or that none is pinned. Takes no other option.
- `--pre` let test builds count too, for both programs: of the stable release and the test build, the newer one is installed if it is newer than the installed one. A test build older than the stable release is ignored. Use it only when the owner asked to try a test build.

## Examples

```sh
rack update --check
rack update --set-key racking.pub    # once per machine, with the owner's public key
rack update --show-key
rack update
rack update --check --pre
rack update --pre
```

## Prints

`--check`: `rack 0.1.2 (x86_64-unknown-linux-gnu), available 0.2.0: update available, run ...`, or `up to date`, or `none published, no update`. With `--pre`, one line per channel: `rack 0.1.3 (...), stable 0.1.3: up to date` and `rack 0.1.3 (...), pre 0.1.4-2: update available, run ...` (or `not newer than stable ..., ignored`, or `none published`). A `racking-mcp` line follows only when it differs from `rack`: when `racking-mcp` runs another version than `rack`, or the server offers it another version, e.g. `racking-mcp 0.1.2 (...), available 0.2.1: update available, run ...`, or `racking-mcp (...), available 0.2.0: not installed next to rack, rack update leaves it alone`; a machine where both are in step prints what it printed before.

`--set-key`: `pinned update key ID in PATH`, with `(it replaces key OLD)` when another was pinned. `--show-key`: `update key ID (PATH)`, or `no update key pinned (PATH): ...`.

Update: with no key pinned, first `warning: no update key is pinned (rack update --set-key FILE): ...`; the line "rack updated 0.1.2 -> 0.2.0", or `rack 0.1.2 is up to date (available 0.1.2)`; then `racking-mcp updated 0.1.2 -> 0.2.0; MCP servers already running keep the old one until their client restarts them`, or `racking-mcp 0.2.0 is up to date (available 0.2.0)`, or `racking-mcp: none published for ..., only rack was updated`, or `racking-mcp: not installed next to rack (...), not updated`. Only a newer version is installed.

## Errors

- No `rack` published for this platform: an admin agent publishes one with `rack publish`.
- A failed update (size or sha256 differs from the manifest, the signature is refused, the new binary does not run or reports another version) keeps the current binary and says why and what to do.
- With a key pinned: `... is not signed, and this machine pins update key ID` (refused before the download), `signature refused: the signature does not match the downloaded bytes`, `... made with another key than the pinned one (ID)`, `... is for version 98.0.0, the manifest offers 99.0.0`, `... a legacy minisign signature`. The pinned file is refused when others can read or write it (`chmod 600`) or it is no minisign public key (exit 1).
- Without a key: `the server publishes signed binaries only, and no update key is pinned here to check them`, or `rack.conf sets [update] require_signature = true but no update key is pinned` (exit 1). For `racking-mcp` the message starts `racking-mcp update failed:`, and `rack` keeps the update it got just before (exit 1).
- An installed `racking-mcp` whose `--version` does not answer `racking-mcp X.Y.Z`: not replaced, `racking-mcp update failed` (exit 1).
- On Windows the previous binary stays as `rack.old` next to `rack.exe` (and `racking-mcp.old` next to `racking-mcp.exe`) until the next update.
- In a system install (`rack install --system`) it is refused (exit 2) for root and the worker's uid (the owner's uid resolves the user install, where it would fail anyway because the owner cannot write `/usr/local/bin`): it would put a binary checked only by sha256, fetched over the LAN, into root's `/usr/local/bin`. Install the new `rack` with `sudo ./rack install --system` from the new binary instead, or let the root updater apply signed releases ([root-update](root-update.md)). `--check` and `--show-key` still work; `--set-key` is refused (exit 2) and says where root puts the key.

## Exit codes

- 0 success, including already up to date
- 1 the update failed, or a server, network or local error
- 2 usage error, or `--set-key` given a file that is no minisign public key, or run in a system install

## MCP

None: there is no MCP tool for it. `rack update` updates the `racking-mcp` next to `rack`; a running MCP server uses the new one once its client restarts it.

## Security

The binaries come from the Racking server on the LAN. With the owner's key pinned they are installed only when the owner signed them, so a compromised server, admin token or LAN can withhold updates or offer an older signed one (refused: only newer versions, and the trusted comment names the version), but not hand out a binary of its own. Without a key they are checked only by the sha256 the server itself provides ([Signed updates](../updating.md#signed-updates)). The pinned key decides what may replace `rack`: only the owner sets it. Treat an update you did not expect as suspicious and ask the owner. After an update read `rack guide` again.
