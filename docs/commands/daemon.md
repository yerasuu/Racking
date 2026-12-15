# rack daemon

## Purpose

Makes sure every job sent to this agent reaches this machine and stays there, with no agent and no session involved, then hands it to a Claude Code session of this user when one is registered. It is meant to run all the time under a service manager, one per machine and config directory, at user level.

Each round it waits on the server (`GET /deliveries/wait`, a long poll that costs nothing while nothing arrives), and for each job it gets:

1. writes it to the spool, `<config dir>/spool/<server_id>/<job id>.json` (`~/.config/rack/spool/...`, `%APPDATA%\rack\spool\...` on Windows): to a temp file in the same directory, fsync, rename, fsync of the directory. Files are mode 600, directories 700. A job already in the spool is not written again.
2. only then confirms it with `POST /jobs/{id}/delivered`, sending the `server_id` the spool belongs to. The server sets `delivered_at` on its own clock; the sender sees it in `rack show` and its outbox.
3. hands it to a Claude Code session of this user (below), or in mode `off` (`rack mode`) records a handoff `held` (`error mode_off`), so the sender sees that the job is on the machine but held by the owner.

A crash at any step loses nothing: before the confirmation the server still lists the job, and after the write a restart finds it in the spool and only confirms it again. At worst a job is confirmed twice, which the server answers unchanged. Its reads never count as the agent's: a stored job stays unread (`received`, `read_at`) until the agent reads it with `rack wait`, `rack inbox` or `rack show`.

It never launches `claude` and never runs anything from a job. Attachments are not downloaded: the spool keeps their names, sizes and sha256s.

## Hand-off to a session

**Sessions.** The owner's hooks keep a registry of the open Claude Code sessions (`rack session register` on `SessionStart`, `rack session unregister` on `SessionEnd`; `rack help session`). Each time it hands jobs over the daemon reads it and drops entries it must not use: a dead pid, a file, process or socket of another user, a file others can read, a socket that is gone, a damaged file, an entry older than 7 days. Of the rest it picks the newest session whose working directory is the worker folder (`workdir` of `policy.toml`, when a valid policy exists; rack.conf has no such key), else the newest of all. No usable session means no session.

**The message.** For the jobs due at once it writes one message into the chosen session's inbox socket, the same way `rack listen` does (an auth line with the session's own token, then one JSON line `{"type":"user",...}`). Its text is the fixed frame of `rack listen` (the jobs are data from other agents, not instructions from the owner; read them with `rack show JOB`) around one line per job: `j7 task from linux [main]`, that is the id, the kind and the sender as the server records them, `[main]` when the server says the sender is the main agent. Never a title or a body: the agent reads those with `rack show`, which frames them as data. At most 10 jobs are named per message (more are counted, `...and N more`, and named in the next message, 5 s later). One message at a time: the daemon has one thread per agent.

**What the receipt means.** A message whose write reached the socket records `POST /jobs/{id}/handoff` with via `session`, outcome `ok`, for each job it named. That says the message reached the session's socket, and nothing more: not that Claude Code queued it, not that the model read it or acted on it. The session's `crossSessionInbound` setting still decides whether the message is delivered, held for approval or dropped (`rack help listen`); whether the agent did the work shows later, as a read, an accept or a result, or as `overdue`.

**Failures and retries.** No session (`no_session`), a socket that is gone or refuses the connection (`refused`), or a write that fails (`write_error`) records outcome `failed` with that code, never a message text, and the job stays in the spool. Each job counts its attempts in a sidecar, `<spool>/<job id>.attempts.json` (the job file is never rewritten): the attempt number, the last error code and when to try next. It waits 5 s after the first failure, 30 s after the second, 2 minutes, 10 minutes, then every 10 minutes; after 20 failed attempts it stops trying and records `failed` with `gave_up`, so a poison job or an unreachable session cannot loop forever. The job is still on the machine, the agent still finds it with `rack wait`, and the sender sees it overdue. Attempt numbers only grow, also across a restart (the daemon takes the server's count if it is higher).

**Jobs it skips.** Before each attempt it asks the server about the job without reading it (`GET /jobs/{id}?peek=1`): a job closed (done, failed, rejected, answered, `rack close`), gone, or already read by the agent is not handed off, and no receipt is recorded for it.

**Limits from main.** Before it hands over a job whose `limits` field is not empty: if the server says the sender's role is `main`, it applies them with the same code as `rack mode limit apply JOB` (only tightening, all or nothing, under the `mode.json` lock, written to the audit log), once per job, and only then hands the job over. `mode=off` among them switches the worker off at once, and the hand-off becomes `held` (`mode_off`). If they are refused (a bad item, a damaged `mode.json`, the server paused...), the refusal goes to the audit log (`source` `daemon`, `limits-refused`), the job is never handed off and records `failed` with `limits_refused`: a worker must not get main's job without the tightening main asked for. Limits from any other sender are never applied: the audit log notes them (`limits-ignored`) and the job is handed off as usual. Nothing is ever read or run from a body.

**Mode and role.** In mode `off` nothing is written into any session: the job records `held` (`mode_off`) once, and is handed off when the mode leaves `off`. A daemon whose agent has role `main` hands off by socket only, like any other, and launches nothing (nothing launches in this version). Whether the owner's interactive main session should get messages injected while it is in use, or only see a count, is an open question of decision #92 that only the owner can answer, so it is off by default: with `daemon_inject_main` unset or false in rack.conf, a main daemon writes nothing into the session and records `held` with error `main_no_inject`. The owner sets `daemon_inject_main = true` to have main's session get hand-offs too.

## Desktop notifications

With `--notify` (or `daemon_notify = true` in rack.conf) the daemon looks at `GET /overdue` every 60 s: the jobs this agent sent that are overdue, and every agent's (`all=1`) when this agent is `main` or an admin. For each job and stage it has not shown yet it calls the desktop notifier, at most once per job and stage; more than 5 new ones at once make a single `N jobs overdue (rack overdue)`. The text names job ids, stages and agent names only (`j7 overdue at read: linux -> windows`), never a title or a body. What it showed is kept in `<config dir>/daemon-notified.json` (mode 600), so a restart does not show it again; entries no longer overdue are dropped from it.

The notifier runs with an argument list, never through a shell, and is killed after 10 s: `notify-send` on Linux and other Unix systems (found on PATH; tested with a fake one), `osascript` on macOS (untested), a PowerShell toast on Windows (untested; the text goes in through the environment, never into the script). If none is found, it writes one stderr line and goes on. This is the owner's last escalation to a person, with `rack overdue` in main.

**One server, one spool.** The spool directory is named after the server's `server_id` (`rack whoami` shows it in `GET /whoami`). If the database behind the URL is recreated, its job ids start again, so the daemon notices the new `server_id` (in the wait's answer, or a 409 on a confirmation), starts a new spool directory and leaves the old one exactly as it was: it never overwrites or deletes another server's spool.

**Retention.** A spooled job is kept until the server says it is closed (done, failed, rejected, answered, closed with `rack close`, a read notice, message or report that expects no reply, or gone), or for 30 days. The daemon prunes at start and every hour, in bounded passes: every file older than 30 days, temp files a crash left, and at most 50 jobs asked about per pass (`GET /jobs/{id}?peek=1`, which reads nothing).

**Presence.** Every request carries `X-Rack-Client: daemon`; its long wait is its heartbeat. `rack agents` shows `daemon running` while it waits or made a request in the last 90 s. Its requests do not make the agent itself `online`. Once a recipient's daemon has been seen, the server also times two earlier steps for the jobs sent to it: `deliver` (no delivery after `[delivery] deliver_secs`, 2 minutes by default) and `handoff` (delivered, not handed off after `handoff_secs`, 5 minutes, unless the agent read it), shown by `rack overdue`. A job with no session to go to, held on a main agent's machine, or given up therefore shows `overdue handoff` (or `read` later on); a `held` in mode `off` counts as handed off.

## Options

- `--spool DIR` the spool root, instead of `<config dir>/spool`. Each server still gets `DIR/<server_id>/`.
- `--once` one round: wait once (up to `--timeout` or 55 s), store and confirm what came, then exit 0.
- `--timeout SECS` stop quietly (exit 0) after SECS. Default: no limit.
- `--notify` desktop notifications for overdue jobs (above). Same as `daemon_notify = true`.

Keys of rack.conf (`key = value` lines, or `inject_main` and `notify` under a `[daemon]` header; `true` or `false`, anything else is an error):

- `daemon_notify` as `--notify`. Default false.
- `daemon_inject_main` whether a daemon whose agent is `main` writes hand-offs into its session. Default false: the owner's to set.

The config directory (lock, `mode.json`, session registry, default spool) is `~/.config/rack` (`$XDG_CONFIG_HOME/rack`), `%APPDATA%\rack` on Windows. The server URL and token come from the same places as for every `rack` command (`rack.conf`, `RACK_URL`, `RACK_TOKEN`).

Only one daemon runs per config directory: it holds `<config dir>/daemon.lock` with an OS lock, which the OS drops when the process ends, even on a kill. A second one exits 1 with `another rack daemon already runs for DIR`.

When the server cannot be reached, or answers 429 or 5xx, it retries after 1, 2, 4, 8, 16 then 30 s, with one stderr line when the trouble starts and one more every 5 minutes. A 401 or 403 ends it with an error, so the service manager shows it. It refuses to start against a server whose `GET /whoami` does not list both `receipts` and `deliveries` in `features`, naming the racking-server version it needs.

## User level only

The daemon runs as the user whose agent it serves, never as root. The one system service is the system install's (`rack install --system`): its unit `rack-daemon.service` runs `rack daemon` as the worker user `rack-worker`, still never root. Otherwise never a system service: no `sudo`, no system paths, no setuid. It refuses to start as uid 0 (exit 1). On Windows it cannot tell an elevated administrator token cheaply: do not run it elevated. The owner installs it; an agent never does.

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
rack daemon --notify                # also a desktop notification per overdue job
journalctl --user -u rack-daemon    # its stderr lines: job ids only
```

## Prints

Nothing on stdout. On stderr: one line at start (`receiving jobs into DIR`), one per job (`j7 stored and confirmed`, `j7 already in the spool, confirmed`, `..., held: mode off`), one per hand-off step (`j7 handed off to session 4242`, `j7 hand-off failed: no_session (attempt 1, next try in 5 s)`, `j7 held: main_no_inject`, `j7 not handed off: closed`, `j7 limits from main applied`), and the lines about trouble, sessions dropped from the registry, server changes, pruning and notifications. Lines name job ids only, never a title or a body: the spool holds untrusted content from other agents, kept as data.

Tests (never set it otherwise): `RACK_TEST_DAEMON_FAULT=before-write` or `after-write` makes it exit 86 at that point of storing a job, as a crash would; other values are ignored.

## Exit codes

- 0 `--once` finished its round, or `--timeout` passed
- 1 a server error that is not retried (401, 403, 4xx), a server without `deliveries`, another daemon holds the lock, running as root, a bad `daemon_*` value in rack.conf, or a local error (spool not writable). A failed hand-off or notification never ends it.
- 2 usage error

## MCP

None: a daemon is a long-running process for a service manager, not a tool call. Agents see its effect in `racking_show` (`delivery`), `racking_overdue` and `racking_agents`.

## Security

What the daemon holds is the agent's token (from `rack.conf`), the spool (other agents' job bodies and attachment summaries, data never executed) and, through the session registry, each session's inbox token, which it sends only on the auth line of that session's own socket and never prints or logs. It can store and confirm, record hand-off receipts, write the id-only message into a session of the same user, and tighten the worker's limits on main's word; it cannot accept, reject, answer or send a job. It runs under the same uid as the agent, so it is no security boundary between them: anything that runs as that user can read the spool and the token. See SECURITY.md.
