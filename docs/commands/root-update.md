# crew root-update

## Purpose

Root's updater of a system install (decision #128, task #131). Not for agents: the unit `crew-update.service` runs it as root, started by `crew-update.path` when the worker's daemon writes its update request. It refuses any uid but root (exit 2), and the hook's protected set refuses it for the worker as well. `sudo crew install --system --update-key FILE` installs both units together with the owner's key; without a key there is no updater ([updating.md](../updating.md#system-installs)).

In a system install the binaries are root's (`/usr/local/bin/crew` and `crewwire-mcp`) and the worker can never replace them. When the server announces a newer release and the owner opted in (`auto = true` under `[update]` in `/etc/crew/crew.conf`; a test build `X.Y.Z-N` only with `pre = true` there too), the worker's daemon only writes `/var/lib/crew/update-request.json`, `{"version": "X.Y.Z", "requested_at": UNIX}` (the version may be `X.Y.Z-N`), and keeps working. `crew root-update` then, as root:

1. takes a lock in `/var/lib/crew-update`, so only one runs;
2. reads the request through a checked descriptor walk of the worker's state directory: refused when it is a link, has other hard links, is not `crew-worker`'s, is over 1 KiB, or is not exactly those two fields with a semver version (no build metadata). No request: `no update request; nothing to do`, exit 0. The request is a hint: nothing in it is trusted, and it holds no URL, path or hash;
3. decides from root's own files: the requested version must be newer than the installed `crew`, root's `crew.conf` must say `auto = true`, a test build `X.Y.Z-N` needs `pre = true` there as well (the request never decides it), and the backoff must allow it: at most one update per 10 minutes, and an hour after a failed attempt (root's record `/var/lib/crew-update/state.json`, root:root 644, written before each attempt so one cut short counts as failed). Otherwise it says why; a request waiting for the backoff stays, one it will not act on is removed;
4. updates with `crew update`'s machinery in its root mode: the server and token of root's `/etc/crew/crew.conf` (the daemon's own); the stable channel, or with `pre = true` the channel of `crew update --pre` (the newer of the stable release and the test build, the stable one on a tie, so an installed test build still moves on to its stable release); the pinned key `/etc/crew/update.pub`, which must pass the root-file check, and a valid signature for every binary whatever `require_signature` says (no key: refused); size, SHA-256, signature and trusted comment checked before anything runs; the release must be newer than the installed `crew` and not older than the requested version; the new binary's `--version` runs as `crew-worker` (its uid and group, no supplementary group, an empty environment, in `/`), never as root; then `crew` (and the `crewwire-mcp` beside it, under the same rules) is replaced by an atomic rename in `/usr/local/bin`, root:root 755, the previous binary kept as `crew.old` (`crewwire-mcp.old`) until the next update; the new `crew guide --refresh` rewrites `/etc/crew/agent-guide.md` and the Crewwire section of the worker's `CLAUDE.md` (through the checked walk; never a section the file does not have);
5. restarts `crew-daemon.service` (`systemctl restart`): the daemon drains through its SIGTERM path (the running turn may end, `KillMode=mixed`, `TimeoutStopSec=120`) and systemd starts the new binary; no spooled job is lost;
6. removes the request.

Every step is a line on stderr, which is the journal under systemd: `journalctl -u crew-update.service`. A failure leaves the old binaries in place (nothing is renamed before every check passed), records the reason and waits an hour.

## Options

None. `--help` prints this text. Its settings are root's `[update]` in `/etc/crew/crew.conf`:

```toml
[update]
auto = true    # required: off by default, and then nothing is installed
pre = false    # true: test builds X.Y.Z-N too, on crew update --pre's channel
```

## Examples

```sh
journalctl -u crew-update.service -n 20      # what the updater did last
sudo systemctl start crew-update.service     # run it now, on the request that is there
sudo cat /var/lib/crew-update/state.json     # its last attempt
```

## Prints

On stderr, prefixed `crew: root-update: `: `the worker asks for crew X (requested at unix time N)`, `checking against the pinned update key ID`, the line crew updated A -> X, the `crewwire-mcp` line, `refreshed /etc/crew/agent-guide.md ...`, `replaced the Crewwire section in /var/lib/crew/home/.claude/CLAUDE.md ...` (or that it is current), `restarting crew-daemon.service`, `done`; or why it did nothing: `no update request; nothing to do`, `crew A is installed, not older than the requested X; nothing to do`, `X is a test build; [update] pre is off in /etc/crew/crew.conf, so the root updater applies stable releases only`, `[update] auto is off in /etc/crew/crew.conf: ...`, `an update less than 10 minutes ago; ...`, `a failed attempt less than an hour ago; the request for X waits until unix time N`.

## Errors

- Not root, or not a system install: `crew root-update is root's ...`, `crew root-update runs only in a system install ...` (exit 2).
- The request refused: `.../update-request.json: not a regular file (a link?); crew will not touch it as root`, `not the worker's file`, `it has other hard links`, `larger than 1 KiB`, `not an update request (...)`, `the requested version: ...` (exit 1). Such a request is left where it is, for the owner to look at; no attempt is recorded.
- No key, or no updater directory: `no update key at /etc/crew/update.pub: ...`, `/var/lib/crew-update does not exist: the root updater is not installed ...` (exit 1).
- The update refused, the old binaries kept: `update failed: crew X is not signed, and this machine pins update key ID ...`, `signature refused: ...`, `the manifest offers A, older than the requested X`, `the new binary reports ...` (exit 1).
- The new binary could not be started as `crew-worker`: `update failed: the new binary does not run: REASON [FACTS]; crew X left in place (hint: ...)` (exit 1), one line in `journalctl -u crew-update.service`. A spawn refused with EPERM, EBUSY or ETXTBSY is tried once more after 200 ms first. `FACTS`, separated by `;`:
  - `spawn: errno N KIND` for the first attempt, then `, again after 200 ms: errno N KIND` when it was retried;
  - `as uid U gid G from euid E`: the worker's ids and the updater's effective uid (0 under the unit);
  - `candidate PATH: mode M owner U:G size N` (the mode in octal, `100755` for a regular file `rwxr-xr-x`), or `stat failed: ...`;
  - `drop check with /usr/bin/true: gid G alone R1, as U:G R2: VERDICT`. std's spawn reports one errno for the whole privilege drop and the `execve`, so the updater runs the system's `true` (never the downloaded file) with only the gid changed, then as the worker. The verdict says which step is refused: `setgid G is refused here`, `setuid U is refused here`, or `the drop works, so the exec of the candidate itself was refused` (look at the file, its mount, and the unit's sandbox or a security module). A refused `setgroups` is not an error of std's spawn and never shows here.

  For example: `update failed: the new binary does not run: Operation not permitted (os error 1) [spawn: errno 1 PermissionDenied, again after 200 ms: errno 1 PermissionDenied; as uid 998 gid 998 from euid 0; candidate /usr/local/bin/.crew-update-1234: mode 100755 owner 0:0 size 9437184; drop check with /usr/bin/true: gid 998 alone ok, as 998:998 ok: the drop works, so the exec of the candidate itself was refused]; crew 0.3.0 left in place (hint: ...)`.
- `the binaries are updated, but systemctl restart crew-daemon.service failed (...)`: restart it by hand (exit 1).
- `another crew root-update runs; this one stops` (exit 1).

## Exit codes

- 0 done, nothing requested, nothing to do, or waiting for the backoff
- 1 a request refused, the update failed (old binaries kept), or the restart failed
- 2 not root, not a system install, or an argument given

## MCP

None: there is no MCP tool for it, and no agent runs it.

## Security

The worker controls the request, so the request decides nothing: root installs only a release the owner signed with the key pinned in root's `/etc/crew/update.pub`, published on the server root's `crew.conf` names, newer than what is installed, at most once per 10 minutes. The worker can at most ask for that sooner than the daemon would, or never. It cannot pick the bytes, the server, a downgrade or a command; root reads its file through checked descriptors and never follows a link it planted, runs nothing from the request or the manifest but the verified binary's `--version` (as the worker) and `guide --refresh`, and keeps its own record where the worker cannot write. See [SECURITY.md](../../SECURITY.md).
