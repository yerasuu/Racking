# Updating rack

The server doubles as the place `rack` updates itself from, and `racking-mcp` with it. One agent, marked `admin = true` in the server config, publishes a release build per program and platform:

```sh
rack publish --target x86_64-unknown-linux-gnu target/release/rack        # version read from `rack --version`
rack publish --target x86_64-pc-windows-gnu --version 0.2.0 \
  target/x86_64-pc-windows-gnu/release/rack.exe                           # not runnable here: say the version
rack publish --target x86_64-unknown-linux-gnu --program racking-mcp target/release/racking-mcp
rack publish --target x86_64-pc-windows-gnu --program racking-mcp --version 0.2.0 \
  target/x86_64-pc-windows-gnu/release/racking-mcp.exe
```

The two programs are separate artifacts (task #138): each has its own slots, checksum, signature and audit lines, and publishing one never touches the other. `--program` defaults to `rack`; the file name is never used to guess it, only to print a note when it says the other program.

Every machine then runs, with its own token:

```sh
rack update --check     # rack 0.1.0 (x86_64-pc-windows-gnu), available 0.2.0: update available, run `rack update`
rack update             # rack updated 0.1.0 -> 0.2.0, then racking-mcp updated 0.1.0 -> 0.2.0; ...
rack --version
```

Versions are `X.Y.Z` for stable releases and `X.Y.Z-N` for test builds of the coming `X.Y.Z`, ordered by [SemVer](https://semver.org/spec/v2.0.0.html) precedence (`0.1.4-1 < 0.1.4-2 < 0.1.4`). The server keeps one of each per platform and `rack publish` puts a binary in the slot its version names, so publishing a test build never replaces the stable release. `rack update` installs stable releases only; `rack update --pre` takes the newer of the two (`rack update --check --pre` prints one line per channel). A machine on `0.1.4-1` moves to `0.1.4` with a plain `rack update` once it is published.

`rack update` installs only a newer version, checks the size and SHA-256 from the server's manifest and, with the owner's key pinned, the owner's signature (below), and runs the new binary with `--version` before it replaces itself; if anything fails it keeps the current binary and says why. On Windows the previous binary is left as `rack.old` next to `rack.exe` and removed by the next update.

Then it does the same for the `racking-mcp` installed next to `rack` (where `rack install` puts it): newer than the version that `racking-mcp --version` reports, size and SHA-256 checked, the new file must print `racking-mcp <version>`, the old one kept on any failure (`racking-mcp.old` on Windows). A failed `rack` update stops before `racking-mcp`; a failed `racking-mcp` update leaves `rack` updated and exits 1. If the server publishes no `racking-mcp` for the platform, or the machine has none next to `rack`, or the installed one does not tell its version, `racking-mcp` is left alone and the output says so. **MCP servers already running keep the old binary** (Unix keeps the replaced file mapped; Windows runs the renamed `racking-mcp.old`) until their client starts them again: restart Claude Code, or reconnect the MCP server, after an update. `rack update --check` adds a `racking-mcp` line only when it differs from `rack` (another installed version, or another version on offer). The SHA-256 guards against a broken transfer, not against a compromised server or admin token; the owner's signature, checked against a key pinned on the machine (below), closes that gap. See [docs/protocol.md](protocol.md#distribution-of-rack).

## Update notice

When the server holds a `rack` newer than the version a client declares in `X-Rack-Version` (the notice is about `rack` only; `racking-mcp` follows it with `rack update`), `GET /whoami`, `GET /inbox/wait` and `GET /deliveries/wait` add `"update": {"version": "0.3.0", "target_known": true}`. The target is the client's `X-Rack-Target` header when it sends one (`rack` and `racking-mcp` send their build's target triple since signed updates, task #130), else `windows` from `X-Rack-Os` (one Windows target); otherwise `target_known` is false and `targets` lists the targets that have a newer build. Only the stable slot counts, plus the test slot for a client that itself runs a test build. It is a notice: no path, hash or signature. The size, SHA-256 and signature come from `GET /dist/manifest`, which needs a token like every route. By default nothing is installed because of it; a user install's `rack daemon` applies it when the owner opted in (below, Automatic updates).

## Signed updates

Decision #128: a binary carries a [minisign](https://jedisct1.github.io/minisign/) signature (Ed25519) made with a key the owner keeps offline, and each machine checks it against the owner's public key, pinned on that machine by hand. A compromised server or admin token can then no longer hand out a binary of its own.

The flow, on the owner's machine (not the server, and not through an agent's tools):

```sh
minisign -G -p racking.pub -s ~/.minisign/racking.key       # once: the key pair; keep the secret key offline, protected by its password
cargo build --release
minisign -Sm target/release/rack -s ~/.minisign/racking.key -t "racking 0.3.0 x86_64-unknown-linux-gnu rack"
rack publish --target x86_64-unknown-linux-gnu --sig target/release/rack.minisig target/release/rack
```

`scripts/sign-release.sh` does the signing for a whole release ([signing.md](signing.md)). `racking-mcp` is signed the same way and published with `--program racking-mcp --sig racking-mcp.minisig`; its signature shows under `programs.racking-mcp` in the manifest. `GET /dist/manifest` shows the `.minisig` text in the target's `signature` field (`null` for an unsigned binary).

On every machine, once, with the owner's public key (copied out of band: a USB stick, a password manager; never from the server):

```sh
rack update --set-key racking.pub     # writes ~/.config/rack/update.pub, mode 600
rack update --show-key                # update key 95546C2D8A39262F (...)
```

In a system install the key is root's `/etc/rack/update.pub`, root:root 644, which `sudo rack install --system --update-key racking.pub` puts there (it checks the file is a minisign public key, and installs the root updater with it: below, [System installs](#system-installs)); `rack update --set-key` refuses to write it there, and `rack update --show-key` shows it.

Who checks what:

- **The server** checks only the shape of the signature (at most 1 KiB of text, the four lines `untrusted comment: ...`, the signature in base64, `trusted comment: ...`, the global signature in base64) and stores it in the slot's `meta.json` next to the binary. It never holds the public or the secret key and never verifies anything. Publishing stays admin-only, and a publish replaces the slot as before, signature included: a binary published without `--sig` leaves its slot unsigned.
- **`rack update`**, with a key pinned, verifies each binary before anything runs it: the signature over the downloaded bytes with the pinned key (legacy, non-prehashed signatures are refused), and the trusted comment, which the signature covers: in the release script's form `racking VERSION TARGET PROGRAM` it must name the version the manifest offers (and this machine's target and the program); a comment in another form binds the bytes only. An unsigned binary is refused, unless rack.conf sets `require_signature = false` under `[update]` (installed with a warning). Anything refused keeps the old binary, says why and exits 1. Without a key it checks the SHA-256 only and prints one warning, unless the server is `signed_only` or rack.conf sets `require_signature = true`: then it refuses until a key is pinned.
- **The owner** keeps the secret key, is the only one who can sign, and pins the public key on each machine.

What a compromised server, admin token or LAN can and cannot do to a machine that pins the key:

- It **can** withhold updates, delete or replace published binaries (which are then refused), serve the signed binaries the owner published, and announce versions that do not exist (an announcement installs nothing by itself).
- It **cannot** make the machine install a binary the owner did not sign, nor an older signed release in place of a newer one: only strictly newer versions are installed, and the signed trusted comment names the version (a signature made without that comment does not bind it; the new binary must still report the manifest's version when run). It can keep a machine on an old version by withholding the new one.
- A machine without a pinned key trusts the server's SHA-256, as before.

To refuse unsigned binaries altogether, set in the server config:

```toml
[updates]
signed_only = true
```

Then a publish without `--sig` gets `400`, for both programs, and the manifest lists (and the server serves) only signed binaries, so an unsigned binary published earlier disappears from it until it is published again with a signature. It is off by default so existing setups keep working. Clients see it as `signed_only` in the manifest and refuse to update without a pinned key.

Every publish (with its result, signed or not) and every download (agent, program, target, version) is written to the audit log (`rack admin audit`), e.g. `racking-mcp x86_64-unknown-linux-gnu 0.2.0 signed`.

## Automatic updates

The update notice (above) can be applied by `rack daemon` on its own, in a user install, when the owner opts in in rack.conf:

```toml
[update]
auto = true    # off by default
pre = false    # test builds only with true
```

It needs the owner's key pinned and installs only what that key signed (`require_signature` cannot loosen it), only a version newer than the running one, never while the daemon's `claude` child runs a turn, and at most once an hour, a failed attempt included. After replacing `rack` (and the `racking-mcp` next to it) it drains as on SIGTERM, without losing spooled jobs or the current turn, and the new binary takes over: systemd restarts it (exit 10 and `Restart=on-failure`), or it replaces itself with `exec` when no service manager runs it. A system install's daemon never replaces root's binaries; it asks root's updater instead (next section). Details: [rack daemon, Updates](commands/daemon.md#updates).

## System installs

Task #131 (decision #128, the owner's choice: a root service that applies only what is signed). In a system install the binaries are root's (`/usr/local/bin/rack` and `racking-mcp`) and the daemon runs as the worker `rack-worker`, which can never replace them. A server-requested update still reaches the machine through a small root updater, installed by `sudo rack install --system --update-key racking.pub` and only with a key:

1. **The worker asks.** The worker's daemon, under the same rules as a user install (`[update] auto = true` in `/etc/rack/rack.conf`, a version strictly newer than its own, never during a turn of its `claude` child, at most once an hour) and only for a stable release, writes `/var/lib/rack/update-request.json` (its own file, mode 600, atomically) holding `{"version": "0.3.0", "requested_at": 1797336000}` and nothing else: no URL, path or hash. Then it **keeps working**.
2. **systemd starts root's updater.** `rack-update.path` (`PathChanged=/var/lib/rack/update-request.json`) starts `rack-update.service`, a hardened oneshot unit that runs `/usr/local/bin/rack root-update` as root.
3. **Root decides on its own files.** The request is a hint. Root reads it only through a checked descriptor walk (refused when it is a link, has other hard links, is not `rack-worker`'s or is over 1 KiB, or does not parse as exactly those two fields), and goes on only when the requested version is newer than the installed `rack`, is a stable release, root's `rack.conf` has `[update] auto = true`, and the backoff allows it: at most one update per 10 minutes, nothing for an hour after a failed attempt (root's record `/var/lib/rack-update/state.json`, root:root 644 in a root:root 755 directory the worker cannot write).
4. **Root checks and installs.** With `rack update`'s own machinery, in its root mode: the manifest from the server in root's `rack.conf` (the same file and agent the daemon uses); the pinned `/etc/rack/update.pub` required (root-owned, not writable by group or others) and a valid signature always, whatever `require_signature` says; size, SHA-256, signature and trusted comment checked; the release must be newer than the installed one and not older than the requested one; the new binary's `--version` runs as `rack-worker` (no supplementary groups, empty environment), never as root; then `rack` and `racking-mcp` are replaced atomically by a rename in `/usr/local/bin` (root:root 755), the previous ones kept as `rack.old` and `racking-mcp.old` until the next update. The new `rack guide --refresh` rewrites `/etc/rack/agent-guide.md`.
5. **Root restarts the daemon** with `systemctl restart rack-daemon.service`: the daemon drains through its SIGTERM path (the running turn may finish; `KillMode=mixed`, `TimeoutStopSec=120`), spooled jobs stay in the spool, and systemd starts the new binary. Then root removes the request.

The machine is never without a running daemon while it waits, and no job is lost: the worker never stops itself for an update in a system install, and the only stop is the ordinary, draining restart after the new binaries are in place. A failure leaves the old binaries (nothing is renamed until every check passed), writes the reason to the journal (`journalctl -u rack-update.service`) and to root's record, and waits an hour. A request root does not act on now (the backoff) stays where it is; the daemon's next hourly request starts the unit again.

Without a key, the units are not installed: the daemon logs that an update is available and the owner installs it by hand (`sudo ./rack install --system` from the new binary). `sudo rack install --system --verify` says so as a note, not as drift; with a key it checks the key, both units, root's directory and that `rack-update.path` is enabled. `--uninstall` disables and removes the units and the `.old` binaries; `--purge` also removes `/var/lib/rack-update`. The key stays with the rest of `/etc/rack`.

What the worker (or an agent running as it) can do: write a request, which asks root to install a release the owner signed and the server publishes, newer than the installed one, at most once per 10 minutes. It cannot choose the bytes, the server, a downgrade, or anything root runs. It cannot run `rack root-update` (refused for any uid but root, and the hook's protected set refuses `rack root-update` and `systemctl` on `rack*` units), nor write root's record, the key or the units. How the owner checks this on a real machine: [owner-checklist-system.md](owner-checklist-system.md#the-root-updater).

Signing the binaries you publish (minisign, offline key): see [signing.md](signing.md).
