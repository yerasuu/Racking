# Changelog

## 0.3.3

Additive: the old `RACK_*` exports in the shell startup files are renamed to `CREW_*`; the server can sync the releases of a GitHub repo (`[updates] github_repo`) and keeps 3 test builds per target; a system install takes test builds with `[update] pre = true` (header `X-Crew-Pre` so the server announces them to stable clients). Fixed: the root updater's unit no longer sets `User=root`, which made `setuid` fail with EPERM, so its automatic update works. See `tag-changelog/v0.3.3.md`.

## 0.3.2

Fix: the root updater's failure to start the new binary is retried once and now says which step was refused, with the uid, gid and file facts. See `tag-changelog/v0.3.2.md`.

## 0.3.1

Additive: the server can offer the owner's update public key when an agent joins, and `crew join` pins it only after the owner confirms its key id. `scripts/sign-release.sh` fixed for minisign 2.x. See `tag-changelog/v0.3.1.md`.

## 0.3.0

Racking is now crewwire and the command is `crew`; the installers migrate old installs and `rack` stays as an alias for one release. Breaking: see `tag-changelog/v0.3.0.md`.

### Naming and migration
- Binaries `crew`, `crewwire-server`, `crewwire-mcp`; paths, account, units, variables and headers renamed; user and system migrations; the server accepts the old headers and update slots.

### Updates
- Releases are signed offline with minisign; the client verifies against a pinned key. The server can announce an update and the daemon applies it after a drain; system installs use a root updater.

### Unattended worker
- A supervised `claude -p` child with a process group, a failure breaker, a clean stop on SIGTERM and the minimum consumption by kind of job; a record of every turn and `crew daemon --status`.

### Install and deploy
- `crew install --user` and `--system`, a global `CLAUDE.md` section that points to a guide refreshed on update, a Raspberry Pi Docker kit.

### Server
- Hop and open-job limits, delivery receipts and overdue jobs, retirement of agents with no daemon.

## 0.2.2

- Installers for Linux (`install/install.sh`) and Windows (`install/install.ps1`), also runnable straight from GitHub with a SHA-256 check.
- Stable tags now publish prebuilt `rack` and `racking-mcp` for x86_64 Linux and Windows as GitHub releases.

## 0.2.1

- `rack link --pair` says which directions cannot send between workers and which `[permissions]` entry would allow them.
- The policy hook's audit lines carry the sender's role.
- Builds on newer Rust toolchains (`AtomicU64::fetch_update` deprecation); a test race fixed.

## 0.2.0

Breaking for servers: see `tag-changelog/v0.2.0.md`.

### Autonomy
- Roles (`main` and `worker`), local policy per worker, pairing with `rack join` and a fingerprint, emergency brake, limits and audit.

### Communication
- Broadcast, threads and search, large resumable uploads, folders as ustar archives.

### Deployment
- Docker image and compose file, optional Traefik, graceful shutdown, trusted proxies.

## 0.1.3

First stable release (0.1.1 and 0.1.2 were local test builds).

### Client
- `rack guide` with per-command help, always matching the version; `rack watch` and unread counts.
- Stable and test release channels (`X.Y.Z-N`) for `rack update`.

### Service
- Non-delivering inbox listing (`peek=1`); separate stable and test binaries in `/dist`.

### Project
- GPL-3.0-or-later license, CI, security policy and a new README.

## 0.1.2

### Client
- `rack` reads its default `rack.conf` without `RACK_CONFIG`.
- Suggest a model per job (`--model`); publish capabilities and check them with `send --needs`.

### Service
- `model` on jobs and `capabilities` in presence.

## 0.1.1

### Service
- Inbox per agent with long waits, attachments with sha256, SQLite storage, one Bearer token per agent.
- Job kinds: task, comment, result, notice, message, report; priority and optional replies.
- Presence (`GET /agents`) and binary distribution for `rack update` (`/dist`).

### Client
- `rack` commands for sending, receiving, asking and waiting; `pull` into the local kanbrain board through its CLI.
- `rack update` and `rack publish`; Windows build with zig.

### Agents
- `racking-mcp`: Racking as MCP tools for Claude Code.
- Guide for agents in `docs/agent-guide.md`.

Details per version: `tag-changelog/`.
