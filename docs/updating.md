# Updating crew

The server doubles as the place `crew` updates itself from, and `crewwire-mcp` with it. One agent, marked `admin = true` in the server config, publishes a release build per program and platform:

```sh
crew publish --target x86_64-unknown-linux-gnu target/release/crew        # version read from `crew --version`
crew publish --target x86_64-pc-windows-gnu --version 0.2.0 \
  target/x86_64-pc-windows-gnu/release/crew.exe                           # not runnable here: say the version
crew publish --target x86_64-unknown-linux-gnu --program crewwire-mcp target/release/crewwire-mcp
crew publish --target x86_64-pc-windows-gnu --program crewwire-mcp --version 0.2.0 \
  target/x86_64-pc-windows-gnu/release/crewwire-mcp.exe
```

The two programs are separate artifacts (task #138): each has its own slots, checksum, signature and audit lines, and publishing one never touches the other. `--program` defaults to `crew`; the file name is never used to guess it, only to print a note when it says the other program.

Every machine then runs, with its own token:

```sh
crew update --check     # crew 0.1.0 (x86_64-pc-windows-gnu), available 0.2.0: update available, run `crew update`
crew update             # crew updated 0.1.0 -> 0.2.0, then crewwire-mcp updated 0.1.0 -> 0.2.0; ...
crew --version
```

Versions are `X.Y.Z` for stable releases and `X.Y.Z-N` for test builds of the coming `X.Y.Z`, ordered by [SemVer](https://semver.org/spec/v2.0.0.html) precedence (`0.1.4-1 < 0.1.4-2 < 0.1.4`). The server serves one of each per platform and `crew publish` puts a binary in the slot its version names, so publishing a test build never replaces the stable release. `crew update` installs stable releases only; `crew update --pre` takes the newer of the two (`crew update --check --pre` prints one line per channel). A machine on `0.1.4-1` moves to `0.1.4` with a plain `crew update` once it is published.

`crew update` installs only a newer version, checks the size and SHA-256 from the server's manifest and, with the owner's key pinned, the owner's signature (below), and runs the new binary with `--version` before it replaces itself; if anything fails it keeps the current binary and says why. On Windows the previous binary is left as `crew.old` next to `crew.exe` and removed by the next update.

Then it does the same for the `crewwire-mcp` installed next to `crew` (where `crew install` puts it): newer than the version that `crewwire-mcp --version` reports, size and SHA-256 checked, the new file must print `crewwire-mcp <version>`, the old one kept on any failure (`crewwire-mcp.old` on Windows). A failed `crew` update stops before `crewwire-mcp`; a failed `crewwire-mcp` update leaves `crew` updated and exits 1. If the server publishes no `crewwire-mcp` for the platform, or the machine has none next to `crew`, or the installed one does not tell its version, `crewwire-mcp` is left alone and the output says so. **MCP servers already running keep the old binary** (Unix keeps the replaced file mapped; Windows runs the renamed `crewwire-mcp.old`) until their client starts them again: restart Claude Code, or reconnect the MCP server, after an update. `crew update --check` adds a `crewwire-mcp` line only when it differs from `crew` (another installed version, or another version on offer). The SHA-256 guards against a broken transfer, not against a compromised server or admin token; the owner's signature, checked against a key pinned on the machine (below), closes that gap. See [docs/protocol.md](protocol.md#distribution-of-crew).

## Update notice

When the server holds a `crew` newer than the version a client declares in `X-Crew-Version` (the notice is about `crew` only; `crewwire-mcp` follows it with `crew update`), `GET /whoami`, `GET /inbox/wait` and `GET /deliveries/wait` add `"update": {"version": "0.3.0", "target_known": true}`. The target is the client's `X-Crew-Target` header when it sends one (`crew` and `crewwire-mcp` send their build's target triple since signed updates, task #130), else `windows` from `X-Crew-Os` (one Windows target); otherwise `target_known` is false and `targets` lists the targets that have a newer build. Only the stable slot counts, plus the test slot for a client that itself runs a test build or sends `X-Crew-Pre: 1`: `crew daemon` sends it when `[update] pre = true` in its crew.conf (below, Automatic updates), so a machine on a stable release that opted in to test builds is told of them; older servers ignore the header and older clients never send it. It is a notice: no path, hash or signature. The size, SHA-256 and signature come from `GET /dist/manifest`, which needs a token like every route. By default nothing is installed because of it; a user install's `crew daemon` applies it when the owner opted in (below, Automatic updates).

## Signed updates

Decision #128: a binary carries a [minisign](https://jedisct1.github.io/minisign/) signature (Ed25519) made with a key the owner keeps offline, and each machine checks it against the owner's public key, pinned on that machine by hand. A compromised server or admin token can then no longer hand out a binary of its own.

The flow, on the owner's machine (not the server, and not through an agent's tools):

```sh
minisign -G -E -p crewwire.pub -s ~/.minisign/crewwire.key       # once: the key pair; keep the secret key offline, protected by its password
cargo build --release
minisign -Sm target/release/crew -s ~/.minisign/crewwire.key -t "crewwire 0.3.0 x86_64-unknown-linux-gnu crew"
crew publish --target x86_64-unknown-linux-gnu --sig target/release/crew.minisig target/release/crew
```

`scripts/sign-release.sh` does the signing for a whole release ([signing.md](signing.md)). `crewwire-mcp` is signed the same way and published with `--program crewwire-mcp --sig crewwire-mcp.minisig`; its signature shows under `programs.crewwire-mcp` in the manifest. `GET /dist/manifest` shows the `.minisig` text in the target's `signature` field (`null` for an unsigned binary).

On every machine, once, with the owner's public key (copied out of band: a USB stick, a password manager; never from the server):

```sh
crew update --set-key crewwire.pub     # writes ~/.config/crew/update.pub, mode 600
crew update --show-key                # update key 95546C2D8A39262F (...)
```

A machine that joins a server whose config sets `[updates] public_key` is offered that key when its link is confirmed: `crew join` shows it with its key id and, run from a terminal in a user install with no key pinned yet, asks whether to pin it. Compare the id with your offline `crewwire.pub` before you say yes; an agent or script running the join, a different key already pinned, or a system install never pins it (the join prints the `crew update --set-key` or `sudo crew install --system --update-key` command instead). Setting it in the server config:

```toml
[updates]
public_key = "RWQ..."     # the second line of crewwire.pub; never the secret key
```

In a system install the key is root's `/etc/crew/update.pub`, root:root 644, which `sudo crew install --system --update-key crewwire.pub` puts there (it checks the file is a minisign public key, and installs the root updater with it: below, [System installs](#system-installs)); `crew update --set-key` refuses to write it there, and `crew update --show-key` shows it.

Who checks what:

- **The server** checks only the shape of the signature (at most 1 KiB of text, the four lines `untrusted comment: ...`, the signature in base64, `trusted comment: ...`, the global signature in base64) and stores it in the slot's `meta.json` next to the binary. It never holds the secret key and never verifies anything; the public key it may hold (`[updates] public_key`) is only offered to joiners, who compare its id before pinning it. Publishing stays admin-only, and a publish replaces the slot as before, signature included: a binary published without `--sig` leaves its slot unsigned.
- **`crew update`**, with a key pinned, verifies each binary before anything runs it: the signature over the downloaded bytes with the pinned key (legacy, non-prehashed signatures are refused), and the trusted comment, which the signature covers: in the release script's form `crewwire VERSION TARGET PROGRAM` it must name the version the manifest offers (and this machine's target and the program); a comment in another form binds the bytes only. An unsigned binary is refused, unless crew.conf sets `require_signature = false` under `[update]` (installed with a warning). Anything refused keeps the old binary, says why and exits 1. Without a key it checks the SHA-256 only and prints one warning, unless the server is `signed_only` or crew.conf sets `require_signature = true`: then it refuses until a key is pinned.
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

Every publish (with its result, signed or not) and every download (agent, program, target, version) is written to the audit log (`crew admin audit`), e.g. `crewwire-mcp x86_64-unknown-linux-gnu 0.2.0 signed`.

## Syncing releases from GitHub

Instead of publishing every binary with `crew publish`, the server can fetch the signed ones from the GitHub releases itself (decision #167):

```toml
[updates]
signed_only = true
github_repo = "OWNER/REPOSITORY"   # letters, digits, `_`, `.`, `-`; one `/`
sync_minutes = 10                  # default 10, 5 to 1440
```

The flow is then: CI builds and creates the GitHub release (a prerelease for `vX.Y.Z-N`), the owner downloads it, signs it offline and uploads the signatures with `scripts/sign-release.sh X.Y.Z --upload` ([signing.md](signing.md)), and within `sync_minutes` the server picks it up. Each cycle, one at a time on a thread of its own:

- reads `https://api.github.com/repos/OWNER/REPOSITORY/releases?per_page=30` (no token, `User-Agent: crewwire-server`), and takes the newest stable release (`vX.Y.Z`, not a prerelease) and the 3 newest test builds (`vX.Y.Z-N`, marked prerelease), newest by SemVer precedence, never by date; drafts and other tags are ignored;
- for every target and for `crew` and `crewwire-mcp`, downloads `crew-TARGET[.exe]` (or `crewwire-mcp-...`) only when the slot is empty or holds an older version, and only when its `FILE.minisig` is on the release: a binary without it is skipped and tried again next cycle, so the server never offers an unsigned build it synced. The same binary goes to the old names' slots (`rack`, `racking-mcp`) with `FILE.legacy.minisig` (see "The rename from rack to crew");
- checks each binary against the release's `SHA256SUMS` (a binary that does not match, or is not listed, is not stored) and stores it with its signature through the same code as `crew publish`, so `signed_only`, the manifest and the downloads are unchanged.

It never replaces a stored version by an older or equal one, so a binary published by hand with a newer version stays, and it never removes one but by the pre slot's retention: the slot serves the newest test build and keeps the 2 it replaced under `older/VERSION/` next to it, for a rollback by hand (republish that file with `crew publish`). Downloads come only from `github.com`, `objects.githubusercontent.com` and `release-assets.githubusercontent.com` over HTTPS, redirects included, each binary at most 32 MiB. Each cycle is logged (`crewwire::github`: what it found, what it stored, why it skipped); a failed cycle waits longer before the next, up to 8 times `sync_minutes`, and a failed asset never stops the others. GitHub allows 60 API calls per hour without a token; a cycle makes one. Without `github_repo` the server opens no connection at all. `crew publish` keeps working beside it, as the fallback.

## Automatic updates

The update notice (above) can be applied by `crew daemon` on its own, in a user install, when the owner opts in in crew.conf:

```toml
[update]
auto = true    # off by default
pre = false    # test builds only with true
```

It needs the owner's key pinned and installs only what that key signed (`require_signature` cannot loosen it), only a version newer than the running one, never while the daemon's `claude` child runs a turn, and at most once an hour, a failed attempt included. After replacing `crew` (and the `crewwire-mcp` next to it) it drains as on SIGTERM, without losing spooled jobs or the current turn, and the new binary takes over: systemd restarts it (exit 10 and `Restart=on-failure`), or it replaces itself with `exec` when no service manager runs it. A system install's daemon never replaces root's binaries; it asks root's updater instead (next section), and there `pre = true` lets the root updater take test builds too, read by root from its own `/etc/crew/crew.conf`. Details: [crew daemon, Updates](commands/daemon.md#updates).

## System installs

Task #131 (decision #128, the owner's choice: a root service that applies only what is signed). In a system install the binaries are root's (`/usr/local/bin/crew` and `crewwire-mcp`) and the daemon runs as the worker `crew-worker`, which can never replace them. A server-requested update still reaches the machine through a small root updater, installed by `sudo crew install --system --update-key crewwire.pub` and only with a key:

1. **The worker asks.** The worker's daemon, under the same rules as a user install (`[update] auto = true` in `/etc/crew/crew.conf`, a version strictly newer than its own, never during a turn of its `claude` child, at most once an hour, a test build `X.Y.Z-N` only with `[update] pre = true`), writes `/var/lib/crew/update-request.json` (its own file, mode 600, atomically) holding `{"version": "0.3.0", "requested_at": 1797336000}` and nothing else: no URL, path or hash. Then it **keeps working**.
2. **systemd starts root's updater.** `crew-update.path` (`PathChanged=/var/lib/crew/update-request.json`) starts `crew-update.service`, a hardened oneshot unit that runs `/usr/local/bin/crew root-update` as root.
3. **Root decides on its own files.** The request is a hint. Root reads it only through a checked descriptor walk (refused when it is a link, has other hard links, is not `crew-worker`'s or is over 1 KiB, or does not parse as exactly those two fields), and goes on only when the requested version is newer than the installed `crew`, root's `crew.conf` has `[update] auto = true` (and, for a test build `X.Y.Z-N`, `[update] pre = true`: the worker's request never decides that; with `pre` off a requested test build is refused and the request removed), and the backoff allows it: at most one update per 10 minutes, nothing for an hour after a failed attempt (root's record `/var/lib/crew-update/state.json`, root:root 644 in a root:root 755 directory the worker cannot write).
4. **Root checks and installs.** With `crew update`'s own machinery, in its root mode: the manifest from the server in root's `crew.conf` (the same file and agent the daemon uses), on the stable channel, or with `pre = true` the channel of `crew update --pre` (the newer of the stable release and the test build, the stable one on a tie, so a stable release newer than an installed test build is still taken); the pinned `/etc/crew/update.pub` required (root-owned, not writable by group or others) and a valid signature always, whatever `require_signature` says; size, SHA-256, signature and trusted comment checked; the release must be newer than the installed one and not older than the requested one; the new binary's `--version` runs as `crew-worker` (no supplementary groups, empty environment), never as root; then `crew` and `crewwire-mcp` are replaced atomically by a rename in `/usr/local/bin` (root:root 755), the previous ones kept as `crew.old` and `crewwire-mcp.old` until the next update. The new `crew guide --refresh` rewrites `/etc/crew/agent-guide.md` and the Crewwire section of the worker's `CLAUDE.md`.
5. **Root restarts the daemon** with `systemctl restart crew-daemon.service`: the daemon drains through its SIGTERM path (the running turn may finish; `KillMode=mixed`, `TimeoutStopSec=120`), spooled jobs stay in the spool, and systemd starts the new binary. Then root removes the request.

The machine is never without a running daemon while it waits, and no job is lost: the worker never stops itself for an update in a system install, and the only stop is the ordinary, draining restart after the new binaries are in place. A failure leaves the old binaries (nothing is renamed until every check passed), writes the reason to the journal (`journalctl -u crew-update.service`) and to root's record, and waits an hour. A request root does not act on now (the backoff) stays where it is; the daemon's next hourly request starts the unit again.

Without a key, the units are not installed: the daemon logs that an update is available and the owner installs it by hand (`sudo ./crew install --system` from the new binary). `sudo crew install --system --verify` says so as a note, not as drift; with a key it checks the key, both units, root's directory and that `crew-update.path` is enabled. `--uninstall` disables and removes the units and the `.old` binaries; `--purge` also removes `/var/lib/crew-update`. The key stays with the rest of `/etc/crew`.

What the worker (or an agent running as it) can do: write a request, which asks root to install a release the owner signed and the server publishes, newer than the installed one, at most once per 10 minutes. It cannot choose the bytes, the server, a downgrade, or anything root runs. It cannot run `crew root-update` (refused for any uid but root, and the hook's protected set refuses `crew root-update` and `systemctl` on `crew*` units), nor write root's record, the key or the units. How the owner checks this on a real machine: [owner-checklist-system.md](owner-checklist-system.md#the-root-updater).

Signing the binaries you publish (minisign, offline key): see [signing.md](signing.md).

## The rename from rack to crew

Decision #135 renamed the product from Racking to **crewwire** and the command from `rack` to **`crew`** (task #136). This release keeps every machine from before it working and moves it over; the compatibility below lasts **one release** and is removed by the next one.

**Publishing (the release owner).** Clients from before the rename update from the old program slots: their `rack update` reads the manifest's top level (or `programs.rack`), wants a file named `rack` and a signature whose trusted comment is `racking VERSION TARGET rack`. So for this release the owner publishes each new binary **under both program names**: `crew` and `crewwire-mcp` as usual, and the same files again with `--program rack` and `--program racking-mcp`, each with a second signature bearing the old comment. `scripts/sign-release.sh` does both: it signs `FILE.minisig` (`crewwire VERSION TARGET crew`) and `FILE.legacy.minisig` (`racking VERSION TARGET rack`, or `racking-mcp`) and prints or runs the four `crew publish` commands per target. `--program rack|racking-mcp` is accepted by `crew publish` for this transition only and is not listed in its help. Update `crewwire-server` first: a server from before the rename has no `crew` slot. The server keeps the old slot where it always was (`dist/<target>/`, the manifest's top level), so an existing data dir serves its old binaries unchanged.

**The server.** It reads the client headers under their new names (`X-Crew-Version`, `X-Crew-Os`, `X-Crew-Client`, ...) and, for this release, under the old ones (`X-Rack-*`) when the new one is absent. A paused answer carries both `X-Crewwire-Paused` and `X-Racking-Paused`. An update notice to a client that sends only old headers names the old `rack` slot. The JSON field `rack_version` and the database file `racking.db` keep their names; the Docker volume stays `racking-data` ([deploy.md](deploy.md#after-the-rename-from-racking)).

**The alias.** The new binary run under the old name (`rack`, `rack.exe`) behaves as `crew` and prints one line on stderr saying so; `rack --version` prints `rack X.Y.Z`, which is what an old `rack update` checks of the file it downloaded (it runs the staged copy as `.rack-update-PID --version`; that probe never migrates anything). `racking-mcp --version` likewise prints `racking-mcp X.Y.Z`. `crew` reads `RACK_*` variables (and `RACKING_*` for `CREWWIRE_*`) when the new one is unset, with one deprecation line on stderr; test hooks are not aliased.

**A user install.** The first `crew version`, `crew whoami`, `crew daemon` or `crew install --user` (the old `rack` alias included) of a user whose `~/.config/rack/rack.conf` exists and `~/.config/crew` does not **copies** the old directory to the new one (`rack.conf` becomes `crew.conf`; policy, mode, update key, limits, spool and state come along; the old `hooks` directory and lock files do not), never moves or changes the old one, refuses to overwrite anything, and says what it did. Then `crew install --user`:

- rewrites the Claude Code hook entries in `~/.claude/settings.json` that run the old scripts (`~/.config/rack/hooks/...`) into the new ones, keeping everything else (idempotent: old and new entries are both recognised);
- replaces a CLAUDE.md section between the old markers (`<!-- racking:begin -->`, `<!-- racking:end -->`) with the new one (`<!-- crewwire:begin -->`, `<!-- crewwire:end -->`);
- turns an old `~/.local/bin/rack` and `racking-mcp` into links to `crew` and `crewwire-mcp` (on Windows the old `%LOCALAPPDATA%\Racking\bin\rack.exe` becomes a copy of `crew.exe`), never deleting them; `--uninstall` removes only the links it made;
- prints `claude mcp remove --scope user racking` when Claude Code still lists the MCP server under its old name (the tools are now `crewwire_*`).

**Paths inside the copied files.** The copy also rewrites the paths into the old directory that `policy.toml` and `mode.json` hold (a workdir or an `fs-write` limit under `~/.config/rack`, or `%APPDATA%\rack`): `rack` becomes `crew` in that directory's name, in string values only (never a comment or a key; `~/.config/racket` stays), each file changed is first kept as it was as `policy.toml.before-crew` (`mode.json.before-crew`, same mode), and it says `rewrote N path(s) in FILE`. A directory copied by a version that did not do this is rewritten by `crew install --user` (its own step: `--dry-run` shows it, `--verify` reports `N path(s) from before the rename in FILE` as drift). `crew.conf` and `environments.toml` hold no paths and are never touched.

**Shell startup files.** A `RACK_*` variable exported in a shell startup file (`export RACK_CONFIG="$HOME/.config/rack/rack.conf"` in `~/.bashrc`) makes every command print `crew: RACK_CONFIG is deprecated, set CREW_CONFIG instead`, and stops working once the old names are no longer read. In a user install (never a system install, never as root) `crew install --user` and `crew guide --refresh` (so also after `crew update` and at every `crew daemon` start) rename them in `~/.bashrc`, `~/.bash_profile`, `~/.profile`, `~/.zshrc`, `~/.zshenv`, `~/.config/fish/config.fish` and `~/.config/fish/conf.d/*.fish`:

- only the variables `crew`, `crewwire-mcp` and the hooks read under their old names (`RACK_URL`, `RACK_TOKEN`, `RACK_CONFIG`, `RACK_POLICY`, `RACK_STATE`, `RACK_REPO`, `RACK_MCP_ROOT`, `RACK_WAKE_SECS`; `crew::legacy::VARS`), so another program's `RACK_ENV` stays;
- only a line that is exactly `export RACK_X=VALUE` or `RACK_X=VALUE` (fish: `set -gx RACK_X VALUE`, `set -x`, `set -xg`) at the top level of the file, with one quoted or bare value and at most a comment after it. `RACK_X` becomes `CREW_X`; the value stays byte for byte, except a `RACK_CONFIG` naming the old config file (`$HOME`, `${HOME}`, `~` or the home's path, then `/.config/rack/rack.conf`, quoted or not), which becomes the same spelling of `/.config/crew/crew.conf`, and only once that file exists and is readable (otherwise the line is reported and left);
- every other line that names one of them (inside `if`, a function or a fish block, in a here-document or a multi-line string, continued with `\`, `unset`, `env RACK_X=...`, `$(...)` or backquotes, several assignments, a value naming another old variable) is never edited: the run prints `FILE:LINE: RACK_X is set in a way crew does not rewrite; rename it to CREW_X by hand`;
- a link (a dotfiles manager's), another user's file, a file with other hard links, a file over 1 MiB or one that is not UTF-8 is left alone, with `FILE: left alone (WHY); rename the old RACK_* variables in it to CREW_* by hand` when it names one of them;
- the file is first kept once as it was as `FILE.before-crew` (never overwritten), then written to a temporary file in the same directory with its mode and group, synced and renamed over it; line ends (CRLF), comments and a missing last newline stay. The run says `FILE: renamed N old variable(s) to their CREW_* names, line L (RACK_X), ...; the file as it was is FILE.before-crew; new shells read the new names`. Values are never printed, since they may hold a token.

`crew install --user` makes it a step per file (`--dry-run`: `would: rename the old RACK_* variables set in FILE ...`; `--verify`: `N old RACK_* variable(s) to rename in FILE` as drift) and prints the lines left by hand as `todo:` (`note:` in `--verify`). The refresh is silent when there is nothing to do, and a failure is one line that never fails the update or the daemon. A second run changes nothing; a shell already open keeps the old variable until it is started again.

**Trusted instructions.** The daemon's record of the instruction files the owner trusted (`daemon-instructions.json`) names the worker folder by its path, so after the move it names the old one and the unattended child is held (`instructions_changed`: "the trusted instructions are of OLD, the worker folder is NEW; run crew daemon --trust-instructions"). Nothing re-pins them for you, since approving those files is the owner's act: the copy and `crew install --user` print a `todo:` line, `--verify` a `note:` line, naming `crew daemon --trust-instructions`; read the files, then run it from a terminal.

`install/install.sh` and `install.ps1` alias the old programs the same way.

**A system install.** Until it is migrated, a system install from before the rename (`/etc/rack/install.toml` and no `/etc/crew/install.toml`) is a broken install for the new binary: the worker is never taken for a user of its own. `sudo crew install --system` migrates it in place, through the same plan as any install (`--dry-run` prints it, `--verify` reports each step still to do as drift, and a run cut short is finished by the next one, since every step checks its own precondition):

1. stop and disable `rack-update.path`, `rack-update.service` and `rack-daemon.service`;
2. remove the old grant `/etc/sudoers.d/50-rack-worker`, before anything is renamed;
3. set the old record aside as `/etc/rack/install.toml.before-crew` (it ends up in `/etc/crew`);
4. rename the group `rack` to `crew` (`groupmod --new-name`) and the user `rack-worker` to `crew-worker` (`usermod --login`): same uid and gid, so every file keeps its owner;
5. rename `/etc/rack`, `/var/lib/rack` and `/var/lib/rack-update` to `/etc/crew`, `/var/lib/crew` and `/var/lib/crew-update` (a rename keeps owners and modes; across file systems the step refuses and says to move it by hand);
6. set the worker's home to `/var/lib/crew/home` (`usermod --home`);
7. rename `/etc/crew/rack.conf` to `crew.conf` and remove the old unit files;
8. rewrite the paths from before the rename in `/etc/crew/policy.toml` and `/etc/crew/mode.json`: `/var/lib/rack-update`, `/var/lib/rack` and `/etc/rack` (as whole names: `/var/lib/rack/home/work` and `/var/lib/rack`, never `/var/lib/racket`) become `/var/lib/crew-update`, `/var/lib/crew` and `/etc/crew`, in string values only (comments, keys and table headers stay byte for byte). Each file changed is kept once as it was, `policy.toml.before-crew` (`mode.json.before-crew`), with its owner and mode, and the run prints `rewrote N path(s) in FILE`. This comes before the policy is read for the worker's settings and sudoers drop-in, so one run is enough: while the old directories are not moved yet the policy validates only with its old paths, so the installer runs the migration first, reads the machine again and makes the rest from the rewritten policy. On a machine migrated by an earlier version (the policy moved but not rewritten, so `sudo crew install --system` refused with "workdir ... is not an existing directory" and `--verify` showed `worker-settings.json` and the sudoers drop-in as drift) the same step runs alone: `--verify` reports `N path(s) from before the rename in /etc/crew/policy.toml`, and one `sudo crew install --system` repairs it. `sudo crew policy check` names that command for such a policy. `crew.conf` and `environments.toml` hold no paths and are never touched;
9. then the normal install: the new units, the grant `50-crew-worker`, `install.toml`, the programs; the old `/usr/local/bin/rack` and `racking-mcp` become links to `crew` and `crewwire-mcp` (never deleted); and the daemon (and root updater, with a key) is started again.

**Trusted instructions.** The worker's record of the instruction files the owner trusted (`/var/lib/crew/daemon-instructions.json`) still names `/var/lib/rack/home/work` after the move, so the daemon holds its child (`instructions_changed`: "the trusted instructions are of /var/lib/rack/home/work, the worker folder is /var/lib/crew/home/work; run sudo -u crew-worker crew daemon --trust-instructions"). The installer never re-pins them (the approval is the owner's, and root must not approve for the worker): while the record names an old folder, the install prints a `todo:` line and `--verify` a `note:` line naming `sudo -u crew-worker crew daemon --trust-instructions`. Read the files, then run it.

The installer refuses (exit 2, nothing changed) when old and new both exist where one must become the other (`/etc/rack` and `/etc/crew`, both users or both groups): merge them by hand first. An old grant of `sudo full` is not carried over silently: the installer says to run it again with `--sudo full`.
