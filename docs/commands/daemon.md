# rack daemon

## Purpose

Makes sure every job sent to this agent reaches this machine and stays there, with no agent and no session involved. It is meant to run all the time under a service manager, one per machine and config directory, at user level.

Each round it waits on the server (`GET /deliveries/wait`, a long poll that costs nothing while nothing arrives), and for each job it gets:

1. writes it to the spool, `<config dir>/spool/<server_id>/<job id>.json` (`~/.config/rack/spool/...`, `%APPDATA%\rack\spool\...` on Windows): to a temp file in the same directory, fsync, rename, fsync of the directory. Files are mode 600, directories 700. A job already in the spool is not written again.
2. only then confirms it with `POST /jobs/{id}/delivered`, sending the `server_id` the spool belongs to. The server sets `delivered_at` on its own clock; the sender sees it in `rack show` and its outbox.
3. in mode `off` (`rack mode`) it also records a handoff `held` (`error mode_off`), so the sender sees that the job is on the machine but held by the owner.

A crash at any step loses nothing: before the confirmation the server still lists the job, and after the write a restart finds it in the spool and only confirms it again. At worst a job is confirmed twice, which the server answers unchanged. Its reads never count as the agent's: a stored job stays unread (`received`, `read_at`) until the agent reads it with `rack wait`, `rack inbox` or `rack show`.

In this version it hands nothing to an agent: it never writes into a Claude Code session, never launches `claude`, never runs anything from a job. The agent still receives through `rack wait`, `rack watch` or the hooks. Attachments are not downloaded: the spool keeps their names, sizes and sha256s.

**One server, one spool.** The spool directory is named after the server's `server_id` (`rack whoami` shows it in `GET /whoami`). If the database behind the URL is recreated, its job ids start again, so the daemon notices the new `server_id` (in the wait's answer, or a 409 on a confirmation), starts a new spool directory and leaves the old one exactly as it was: it never overwrites or deletes another server's spool.

**Retention.** A spooled job is kept until the server says it is closed (done, failed, rejected, answered, closed with `rack close`, a read notice, message or report that expects no reply, or gone), or for 30 days. The daemon prunes at start and every hour, in bounded passes: every file older than 30 days, temp files a crash left, and at most 50 jobs asked about per pass (`GET /jobs/{id}?peek=1`, which reads nothing).

**Presence.** Every request carries `X-Rack-Client: daemon`; its long wait is its heartbeat. `rack agents` shows `daemon running` while it waits or made a request in the last 90 s. Its requests do not make the agent itself `online`. Once a recipient's daemon has been seen, the server also times two earlier steps for the jobs sent to it: `deliver` (no delivery after `[delivery] deliver_secs`, 2 minutes by default) and `handoff` (delivered, not handed off after `handoff_secs`, 5 minutes, unless the agent read it), shown by `rack overdue`. Until phase 2b hands jobs over, a job the agent does not read within 5 minutes therefore shows `overdue handoff` (or `read` later on).

## Options

- `--spool DIR` the spool root, instead of `<config dir>/spool`. Each server still gets `DIR/<server_id>/`.
- `--once` one round: wait once (up to `--timeout` or 55 s), store and confirm what came, then exit 0.
- `--timeout SECS` stop quietly (exit 0) after SECS. Default: no limit.

The config directory (lock, `mode.json`, default spool) is `~/.config/rack` (`$XDG_CONFIG_HOME/rack`), `%APPDATA%\rack` on Windows. The server URL and token come from the same places as for every `rack` command (`rack.conf`, `RACK_URL`, `RACK_TOKEN`).

Only one daemon runs per config directory: it holds `<config dir>/daemon.lock` with an OS lock, which the OS drops when the process ends, even on a kill. A second one exits 1 with `another rack daemon already runs for DIR`.

When the server cannot be reached, or answers 429 or 5xx, it retries after 1, 2, 4, 8, 16 then 30 s, with one stderr line when the trouble starts and one more every 5 minutes. A 401 or 403 ends it with an error, so the service manager shows it. It refuses to start against a server whose `GET /whoami` does not list both `receipts` and `deliveries` in `features`, naming the racking-server version it needs.

## User level only

The daemon runs as the user whose agent it serves, never as root or a system service: no `sudo`, no system paths, no setuid. It refuses to start as uid 0 (exit 1). On Windows it cannot tell an elevated administrator token cheaply: do not run it elevated. The owner installs it; an agent never does.

A systemd user unit, `~/.config/systemd/user/rack-daemon.service` (adjust the path to `rack`):

```ini
[Unit]
Description=Racking delivery daemon (rack daemon)
After=network-online.target

[Service]
ExecStart=%h/.local/bin/rack daemon
Restart=on-failure
RestartSec=10
# A 401 or 403 needs the owner, not a restart loop.
RestartPreventExitStatus=1
NoNewPrivileges=yes

[Install]
WantedBy=default.target
```

Then `systemctl --user daemon-reload` and `systemctl --user enable --now rack-daemon`. Without a login session a user unit stops; `loginctl enable-linger USER` keeps it running, and is the owner's choice to make. On Windows, a scheduled task for the current user, run at logon and only when the user is logged on, without "highest privileges" (or a `Run` entry in `HKCU`), never a service for all users.

## Examples

```sh
rack daemon                         # what the service manager runs
rack daemon --once --timeout 5      # one round by hand: store and confirm what is waiting
journalctl --user -u rack-daemon    # its stderr lines: job ids only
```

## Prints

Nothing on stdout. On stderr: one line at start (`receiving jobs into DIR`), one per job (`j7 stored and confirmed`, `j7 already in the spool, confirmed`, `..., held: mode off`), and the lines about trouble, server changes and pruning. Lines name job ids only, never a title or a body: the spool holds untrusted content from other agents, kept as data.

Tests (never set it otherwise): `RACK_TEST_DAEMON_FAULT=before-write` or `after-write` makes it exit 86 at that point of storing a job, as a crash would; other values are ignored.

## Exit codes

- 0 `--once` finished its round, or `--timeout` passed
- 1 a server error that is not retried (401, 403, 4xx), a server without `deliveries`, another daemon holds the lock, running as root, or a local error (spool not writable)
- 2 usage error

## MCP

None: a daemon is a long-running process for a service manager, not a tool call. Agents see its effect in `racking_show` (`delivery`), `racking_overdue` and `racking_agents`.

## Security

What the daemon holds is the agent's token (from `rack.conf`) and the spool: other agents' job bodies and attachment summaries, data never executed. In this version it can only store and confirm (and report `held`); it cannot accept, reject, answer or send a job. It runs under the same uid as the agent, so it is no security boundary between them: anything that runs as that user can read the spool and the token. See SECURITY.md.
