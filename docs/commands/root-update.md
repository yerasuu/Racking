# rack root-update

## Purpose

Root's updater of a system install (decision #128, task #131). Not for agents: the unit `rack-update.service` runs it as root, started by `rack-update.path` when the worker's daemon writes its update request. It refuses any uid but root (exit 2), and the hook's protected set refuses it for the worker as well. `sudo rack install --system --update-key FILE` installs both units together with the owner's key; without a key there is no updater ([updating.md](../updating.md#system-installs)).

In a system install the binaries are root's (`/usr/local/bin/rack` and `racking-mcp`) and the worker can never replace them. When the server announces a newer stable release and the owner opted in (`auto = true` under `[update]` in `/etc/rack/rack.conf`), the worker's daemon only writes `/var/lib/rack/update-request.json`, `{"version": "X.Y.Z", "requested_at": UNIX}`, and keeps working. `rack root-update` then, as root:

1. takes a lock in `/var/lib/rack-update`, so only one runs;
2. reads the request through a checked descriptor walk of the worker's state directory: refused when it is a link, has other hard links, is not `rack-worker`'s, is over 1 KiB, or is not exactly those two fields with a semver version (no build metadata). No request: `no update request; nothing to do`, exit 0. The request is a hint: nothing in it is trusted, and it holds no URL, path or hash;
3. decides from root's own files: the requested version must be newer than the installed `rack` and a stable release, root's `rack.conf` must say `auto = true`, and the backoff must allow it: at most one update per 10 minutes, and an hour after a failed attempt (root's record `/var/lib/rack-update/state.json`, root:root 644, written before each attempt so one cut short counts as failed). Otherwise it says why; a request waiting for the backoff stays, one it will not act on is removed;
4. updates with `rack update`'s machinery in its root mode: the server and token of root's `/etc/rack/rack.conf` (the daemon's own); the pinned key `/etc/rack/update.pub`, which must pass the root-file check, and a valid signature for every binary whatever `require_signature` says (no key: refused); size, SHA-256, signature and trusted comment checked before anything runs; the release must be newer than the installed `rack` and not older than the requested version; the new binary's `--version` runs as `rack-worker` (its uid and group, no supplementary group, an empty environment, in `/`), never as root; then `rack` (and the `racking-mcp` beside it, under the same rules) is replaced by an atomic rename in `/usr/local/bin`, root:root 755, the previous binary kept as `rack.old` (`racking-mcp.old`) until the next update; the new `rack guide --refresh` rewrites `/etc/rack/agent-guide.md`;
5. restarts `rack-daemon.service` (`systemctl restart`): the daemon drains through its SIGTERM path (the running turn may end, `KillMode=mixed`, `TimeoutStopSec=120`) and systemd starts the new binary; no spooled job is lost;
6. removes the request.

Every step is a line on stderr, which is the journal under systemd: `journalctl -u rack-update.service`. A failure leaves the old binaries in place (nothing is renamed before every check passed), records the reason and waits an hour.

## Options

None. `--help` prints this text.

## Examples

```sh
journalctl -u rack-update.service -n 20      # what the updater did last
sudo systemctl start rack-update.service     # run it now, on the request that is there
sudo cat /var/lib/rack-update/state.json     # its last attempt
```

## Prints

On stderr, prefixed `rack: root-update: `: `the worker asks for rack X (requested at unix time N)`, `checking against the pinned update key ID`, the line rack updated A -> X, the `racking-mcp` line, `refreshed /etc/rack/agent-guide.md ...`, `restarting rack-daemon.service`, `done`; or why it did nothing: `no update request; nothing to do`, `rack A is installed, not older than the requested X; nothing to do`, `X is a test build; the root updater applies stable releases only`, `[update] auto is off in /etc/rack/rack.conf: ...`, `an update less than 10 minutes ago; ...`, `a failed attempt less than an hour ago; the request for X waits until unix time N`.

## Errors

- Not root, or not a system install: `rack root-update is root's ...`, `rack root-update runs only in a system install ...` (exit 2).
- The request refused: `.../update-request.json: not a regular file (a link?); rack will not touch it as root`, `not the worker's file`, `it has other hard links`, `larger than 1 KiB`, `not an update request (...)`, `the requested version: ...` (exit 1). Such a request is left where it is, for the owner to look at; no attempt is recorded.
- No key, or no updater directory: `no update key at /etc/rack/update.pub: ...`, `/var/lib/rack-update does not exist: the root updater is not installed ...` (exit 1).
- The update refused, the old binaries kept: `update failed: rack X is not signed, and this machine pins update key ID ...`, `signature refused: ...`, `the manifest offers A, older than the requested X`, `the new binary reports ...` (exit 1).
- `the binaries are updated, but systemctl restart rack-daemon.service failed (...)`: restart it by hand (exit 1).
- `another rack root-update runs; this one stops` (exit 1).

## Exit codes

- 0 done, nothing requested, nothing to do, or waiting for the backoff
- 1 a request refused, the update failed (old binaries kept), or the restart failed
- 2 not root, not a system install, or an argument given

## MCP

None: there is no MCP tool for it, and no agent runs it.

## Security

The worker controls the request, so the request decides nothing: root installs only a release the owner signed with the key pinned in root's `/etc/rack/update.pub`, published on the server root's `rack.conf` names, newer than what is installed, at most once per 10 minutes. The worker can at most ask for that sooner than the daemon would, or never. It cannot pick the bytes, the server, a downgrade or a command; root reads its file through checked descriptors and never follows a link it planted, runs nothing from the request or the manifest but the verified binary's `--version` (as the worker) and `guide --refresh`, and keeps its own record where the worker cannot write. See [SECURITY.md](../../SECURITY.md).
