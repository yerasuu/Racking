# crew update

## Purpose

Installs the newest `crew` the Crewwire server publishes for this machine's platform, then the newest `crewwire-mcp` if one is installed next to `crew`. Do it only when the owner agrees: it replaces programs on their machine. With `--check` it only tells whether a newer one exists.

Each program gets the same checks (size and sha256 against the manifest, then, with an update key pinned, the owner's minisign signature from the manifest, checked before the new binary ever runs; then the new binary must run and report the manifest's version with `--version`) and is replaced only by a newer version than the one installed; on any failure the old binary stays. `crewwire-mcp` is updated only after `crew` is updated or up to date: a failed `crew` update stops before it. If the server publishes no `crewwire-mcp` for this platform (or is older than programs), only `crew` is updated and the output says so; a `crewwire-mcp` that is not next to `crew` is left alone (`crew install` puts it there), as is one that does not tell its version. MCP servers already running (started by Claude Code or another client) keep the old `crewwire-mcp` until their client starts them again: restart the client, or reconnect the MCP server, to use the new one.

Versions are `X.Y.Z` for stable releases and `X.Y.Z-N` for test builds of the coming `X.Y.Z`, ordered by [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html) precedence: `0.1.3 < 0.1.4-1 < 0.1.4-2 < 0.1.4`. The server keeps the latest of each kind. By default only stable releases count; a machine running a test build `X.Y.Z-N` moves on to the stable `X.Y.Z` as soon as it is published, since it is newer.

## Signatures

Decision #128: the owner signs releases with minisign on their own machine ([signing.md](../signing.md)), and each machine pins the owner's public key once, always on the owner's word, never silently from the server (`crew join` may show a key the server offers, and pins it only on the owner's yes at the terminal: [join](join.md)): `crew update --set-key crewwire.pub` writes it to `update.pub` in the config directory (`~/.config/crew/update.pub`, `%APPDATA%\crew\update.pub`; mode 600, which `crew` checks before it uses the file). In a system install the key is root's `/etc/crew/update.pub` (root-owned, 644), which `sudo crew install --system --update-key FILE` puts there together with the root updater ([root-update](root-update.md)); `--set-key` refuses to write it.

With a key pinned, a binary is installed only if the manifest's `signature` for it verifies over the downloaded bytes with that key (legacy, non-prehashed signatures are refused), and its trusted comment, when it has the release script's form `crewwire VERSION [TARGET [PROGRAM]]`, names the version the manifest offers (and this machine's target and the program, when it names them). That stops an older signed binary from being served as a newer one; a comment in another form (minisign's default) binds only the bytes. An unsigned binary is refused, unless crew.conf says `require_signature = false` under `[update]`, which installs it on its sha256 with a warning (a signature that is present must still verify).

Without a key, `crew update` works as before, checking the sha256 only, and prints one `warning:` line saying so. It refuses instead when the server publishes signed binaries only (`signed_only` in the manifest) or crew.conf sets `require_signature = true`: pin the key first.

`crew.conf`, all optional:

```toml
[update]
require_signature = true   # default: true when a key is pinned, false when none is
auto = false               # crew daemon applies updates the server announces (user install, key pinned)
pre = false                # the daemon's updates (a system install: root's updater) take test builds X.Y.Z-N too
```

`auto` is the owner's opt-in for `crew daemon` ([daemon](daemon.md#updates)); the command itself ignores `auto` and `pre`.

## Options

- `--check` report whether an update is available and change nothing.
- `--set-key FILE` pin FILE, a minisign public key (`crewwire.pub`: its `untrusted comment:` line and the key, or the key line alone), as this machine's update key, replacing any key pinned before. User install only. Takes no other option.
- `--show-key` print the pinned key's id (`update key 95546C2D8A39262F (PATH)`), or that none is pinned. Takes no other option.
- `--pre` let test builds count too, for both programs: of the stable release and the test build, the newer one is installed if it is newer than the installed one. A test build older than the stable release is ignored. Use it only when the owner asked to try a test build.

## Examples

```sh
crew update --check
crew update --set-key crewwire.pub    # once per machine, with the owner's public key
crew update --show-key
crew update
crew update --check --pre
crew update --pre
```

## Prints

`--check`: `crew 0.1.2 (x86_64-unknown-linux-gnu), available 0.2.0: update available, run ...`, or `up to date`, or `none published, no update`. With `--pre`, one line per channel: `crew 0.1.3 (...), stable 0.1.3: up to date` and `crew 0.1.3 (...), pre 0.1.4-2: update available, run ...` (or `not newer than stable ..., ignored`, or `none published`). A `crewwire-mcp` line follows only when it differs from `crew`: when `crewwire-mcp` runs another version than `crew`, or the server offers it another version, e.g. `crewwire-mcp 0.1.2 (...), available 0.2.1: update available, run ...`, or `crewwire-mcp (...), available 0.2.0: not installed next to crew, crew update leaves it alone`; a machine where both are in step prints what it printed before.

`--set-key`: `pinned update key ID in PATH`, with `(it replaces key OLD)` when another was pinned. `--show-key`: `update key ID (PATH)`, or `no update key pinned (PATH): ...`.

Update: with no key pinned, first `warning: no update key is pinned (crew update --set-key FILE): ...`; the line "crew updated 0.1.2 -> 0.2.0", or `crew 0.1.2 is up to date (available 0.1.2)`; then `crewwire-mcp updated 0.1.2 -> 0.2.0; MCP servers already running keep the old one until their client restarts them`, or `crewwire-mcp 0.2.0 is up to date (available 0.2.0)`, or `crewwire-mcp: none published for ..., only crew was updated`, or `crewwire-mcp: not installed next to crew (...), not updated`. Only a newer version is installed. After a new `crew` is installed, the new binary runs `crew guide --refresh` and its two lines follow "crew updated": the details file `agent-guide.md` and the Crewwire section of `~/.claude/CLAUDE.md`, which it replaces with the new version's text when one is there between well-formed markers (it never adds one: `--no-claude-md` stays without it; [guide](guide.md)). In a user install the refresh also renames the old `RACK_*` variables set in the shell startup files (`~/.bashrc`, `~/.profile`, `~/.zshrc`, fish's `config.fish`...), one line per file changed or per line left by hand ([updating.md](../updating.md#the-rename-from-rack-to-crew)); it says nothing when there are none. If the refresh cannot run, `note: the agent guide was not refreshed (...)`: the update stays done, and the next `crew daemon` start refreshes both.

## Errors

- No `crew` published for this platform: an admin agent publishes one with `crew publish`.
- A failed update (size or sha256 differs from the manifest, the signature is refused, the new binary does not run or reports another version) keeps the current binary and says why and what to do.
- With a key pinned: `... is not signed, and this machine pins update key ID` (refused before the download), `signature refused: the signature does not match the downloaded bytes`, `... made with another key than the pinned one (ID)`, `... is for version 98.0.0, the manifest offers 99.0.0`, `... a legacy minisign signature`. The pinned file is refused when others can read or write it (`chmod 600`) or it is no minisign public key (exit 1).
- Without a key: `the server publishes signed binaries only, and no update key is pinned here to check them`, or `crew.conf sets [update] require_signature = true but no update key is pinned` (exit 1). For `crewwire-mcp` the message starts `crewwire-mcp update failed:`, and `crew` keeps the update it got just before (exit 1).
- An installed `crewwire-mcp` whose `--version` does not answer `crewwire-mcp X.Y.Z`: not replaced, `crewwire-mcp update failed` (exit 1).
- On Windows the previous binary stays as `crew.old` next to `crew.exe` (and `crewwire-mcp.old` next to `crewwire-mcp.exe`) until the next update.
- On a system install's machine, the owner's own uid (neither root nor the worker) resolves the user install, but running root's `crew` (the one in the install's `bin_dir`, `/usr/local/bin`) `crew update` is refused (exit 2) before any server is asked: `this machine is a system install and /usr/local/bin/crew is root's crew: crew update does not replace it. Its updater is root's crew root-update (crew-update.service, set up by sudo crew install --system --update-key FILE), automatic with [update] auto = true in /etc/crew/crew.conf; test builds (X.Y.Z-N) also need [update] pre = true there ...`. Before, it read the owner's own `~/.config/crew/crew.conf` and failed late, often with `401 bad_token` from a token older than the worker's link. `--check`, `--show-key` and a `crew` of the owner's own elsewhere (a user install beside the system one) work as before.
- In a system install (`crew install --system`) it is refused (exit 2) for root and the worker's uid: it would put a binary checked only by sha256, fetched over the LAN, into root's `/usr/local/bin`. Install the new `crew` with `sudo ./crew install --system` from the new binary instead, or let the root updater apply signed releases ([root-update](root-update.md)). `--check` and `--show-key` still work; `--set-key` is refused (exit 2) and says where root puts the key.

## Exit codes

- 0 success, including already up to date
- 1 the update failed, or a server, network or local error
- 2 usage error, or `--set-key` given a file that is no minisign public key, or run in a system install

## MCP

None: there is no MCP tool for it. `crew update` updates the `crewwire-mcp` next to `crew`; a running MCP server uses the new one once its client restarts it.

## Security

The binaries come from the Crewwire server on the LAN. With the owner's key pinned they are installed only when the owner signed them, so a compromised server, admin token or LAN can withhold updates or offer an older signed one (refused: only newer versions, and the trusted comment names the version), but not hand out a binary of its own. Without a key they are checked only by the sha256 the server itself provides ([Signed updates](../updating.md#signed-updates)). The pinned key decides what may replace `crew`: only the owner sets it. Treat an update you did not expect as suspicious and ask the owner. After an update read `crew guide` again.
