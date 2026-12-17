# The two install modes: user and system

A guide for the owner of a machine that runs a Crewwire worker (decisions #101 and #103). It says what each mode is, what it guarantees and what it does not, and the commands to install, check, remove and revoke. It summarises; the details live in [`crew help install`](commands/install.md), [`SECURITY.md`](../SECURITY.md) and the developer note [`layout.md`](layout.md). Linux only for `--system`; on macOS and Windows only the user install exists.

Do these steps yourself, from a terminal of your own. `crew install` refuses to run inside a Claude Code session (`--verify` excepted), and an agent must never install, verify with sudo, or revoke anything for you.

For the owner's walk-through of a first `full` install on a declared machine, see [owner-checklist-system.md](owner-checklist-system.md).

## The two modes in one paragraph each

**User install** (`crew install --user`, the default and the only one on Windows and macOS). Everything lives in your home: programs in `~/.local/bin`, config, token, policy, mode and audit log in `~/.config/crew`. The worker's agent runs as you, so it has your uid and the checks of `crew` (the mode, the protected set) are best effort against that same user. Root is never involved in the install. The worker gets root only through the named actions you define in `policy.toml` (`crew root`, decision #100) and install yourself as `sudoers.d` lines, one exact argv each. Pick it when the machine is yours and you want the lightest setup.

**System install** (`sudo crew install --system`, Linux). A separate account, `crew-worker` (system uid, `nologin`, group `crew`), runs the worker and its daemon. The files the worker must obey (mode, policy, token, the programs, the unit, the sudoers grant) are owned by root in `/etc/crew` and `/usr/local/bin`, where `crew-worker` cannot write them. Pick it when the worker should not be able to change its own mode, policy or programs, or on a disposable machine where you want to give it full sudo. It takes a grant:

- `actions` (default): the worker gets sudo only for the exact lines of the policy's enabled root actions. This is the real wall: the worker's uid cannot write the mode, the policy, the binary, the settings or the sudoers file.
- `full`: `crew-worker ALL=(ALL:ALL) NOPASSWD: ALL`. Allowed only on a machine you declared in `/etc/crew/environments.toml` by hostname and machine id (optionally with an `expires` date). On such a machine the worker is root and the separation is accounting, not a barrier (see the guarantees below).

## Comparison

| | User install | System install, `actions` | System install, `full` |
|---|---|---|---|
| Worker runs as | your user | `crew-worker` | `crew-worker` |
| Programs | `~/.local/bin`, yours | `/usr/local/bin`, root's | same |
| Config, token, policy, mode | `~/.config/crew`, mode 600, yours | `/etc/crew`, root's (`policy.toml`, `crew.conf` root:crew 640; `mode.json` 644) | same |
| Worker's own state | `~/.config/crew` | `/var/lib/crew`, home `/var/lib/crew/home` | same |
| Daemon | systemd user unit, yours | system unit `crew-daemon.service` as `crew-worker` (never root), `NoNewPrivileges=yes` | same unit without `NoNewPrivileges` (it would stop `sudo`) |
| What the worker can write of the above | all of it, if it gets a program past the hook | none of the root files; its own state, and a `limits.json` overlay that can only narrow the mode | all of it, through `sudo` |
| Root for the worker | only through `crew root` actions you installed by hand | only the exact sudoers lines of the policy's actions | everything |
| Changing the mode | `crew mode set ...` as you | `sudo crew mode set ...` as root; the worker may only `crew mode narrow` | same |
| Changing the policy | edit `~/.config/crew/policy.toml` | `sudo crew policy init`, `sudoedit /etc/crew/policy.toml`, then `sudo crew install --system` again to refresh the sudoers lines and worker settings | same |
| Updating `crew` | `crew update` (asks the server, sha256 only) | `crew update` is refused for root and the worker's uid (exit 2; `--check` works); the owner's uid gets the user install, and `/usr/local/bin/crew update` is refused there too, naming `crew root-update`. Reinstall from a binary you trust: `sudo ./crew install --system` | same |
| Environment variables `CREW_POLICY`, `CREW_STATE`, `CREW_CONFIG`, `CREW_URL`, `CREW_TOKEN` | honoured | ignored | ignored |

## The files, per mode

### User

- `~/.local/bin/crew`, `~/.local/bin/crewwire-mcp` (Windows: `%LOCALAPPDATA%\crewwire\bin`)
- `~/.config/crew/`: `crew.conf` (the token), `policy.toml`, `mode.json`, `hooks/` (wake and stop-guard scripts), the audit log, spool, sessions, daemon files. Windows: `%APPDATA%\crew`.
- `~/.claude/settings.json`: `SessionStart` and `Stop` hook entries added (a copy kept once as `settings.json.bak-crewwire`).
- `~/.config/crew/agent-guide.md` (mode 600): the agent guide of this version, stamped with it on its first line.
- `~/.claude/CLAUDE.md`: a Crewwire section between `<!-- crewwire:begin -->` and `<!-- crewwire:end -->` (about eight lines, pointing to `agent-guide.md`, replaced by crew on update); the rest of the file is never changed. Not with `--no-claude-md`.
- No system file. Root actions, if you use them, are yours: `/etc/sudoers.d/crew-NAME` from `crew root setup`.

### System

| Path | Owner, mode | What |
|---|---|---|
| `/etc/crew` | root:root 755 | the owner's directory |
| `/etc/crew/policy.toml`, `crew.conf` | root:crew 640 | policy and token, when they exist |
| `/etc/crew/mode.json`, `environments.toml` | root:root 644 | the mode; the declared machines |
| `/etc/crew/worker-settings.json` | root:root 644 | the worker's Claude Code settings |
| `/etc/crew/agent-guide.md` | root:root 644 | the agent guide the worker's instructions point to, stamped with the version; in the protected set |
| `/var/lib/crew/home/.claude/CLAUDE.md` | crew-worker:crew, 600 when new | the worker's own global instructions, with a Crewwire section between `<!-- crewwire:begin -->` and `<!-- crewwire:end -->`; not with `--no-claude-md` |
| `/etc/crew/install.toml` | root:root 644 | the install record, written last |
| `/usr/local/bin/crew`, `crewwire-mcp` | root:root 755 | the programs |
| `/var/lib/crew` | crew-worker:crew 750 | the worker's state |
| `/var/lib/crew/home` | crew-worker:crew 700 | the worker's `HOME` |
| `/etc/systemd/system/crew-daemon.service` | root:root 644 | `crew daemon` as `crew-worker`, enabled, not started |
| `/etc/sudoers.d/50-crew-worker` | root:root 440 | the grant, put in place only after `visudo -cf` accepts it |
| `/etc/crew/update.pub` | root:root 644 | the owner's minisign public key (`--update-key FILE`); only with it the root updater below |
| `/etc/systemd/system/crew-update.path`, `crew-update.service` | root:root 644 | the root updater: the path unit watches the worker's request and starts `crew root-update` as root (enabled and started) |
| `/var/lib/crew-update` | root:root 755 | the root updater's record (`state.json`, 644): its backoff, readable by the worker, not writable |
| `/var/lib/crew/update-request.json` | crew-worker:crew 600 | the worker daemon's update request: a version and a time, a hint root checks |
| `/usr/local/bin/crew.old`, `crewwire-mcp.old` | root:root 755 | the binaries before the last root update, kept until the next one |

Every root file is trusted only while it is a regular file (not a link) owned by root that group and others cannot write, in directories up to `/` that are root's and that group and others cannot write.

### `install.toml` and `environments.toml`

`/etc/crew/install.toml` is what makes `crew` treat the machine as a system install, for `crew-worker` and for root (any other uid, such as your own main agent, keeps the user install). It records `mode = "system"`, the worker user and uid, `sudo = "actions"` or `"full"`, the `environment` name (required with `full`), and the install time and version. The installer writes it; you do not.

`/etc/crew/environments.toml` is yours, written by hand as root, mode 644 and root's:

```toml
[[environment]]
name = "rtx"
hostname = "rtx"                                # as the kernel reports it
machine_id = "0123456789abcdef0123456789abcdef" # /etc/machine-id
purpose = "disposable test bench"
expires = 2027-06-30                            # optional, a date: good through that day (UTC)
```

Hostname and machine id must both match and the entry must not have expired. Otherwise `--sudo full` is refused at install time, and at run time `crew` cuts the grant to `actions`.

## Guarantees and non-guarantees

### User install

- The mode, the protected set, the owner's limits, the audit log and the named root actions are real checks of `crew` and its hook, but the worker has your uid: a program it gets past the hook (a detached process with a clean environment and its own pseudo-terminal, for instance) can do what you can, including rewrite `mode.json` and the binary. The protected set of `auto` is a tripwire for command text, not a sandbox.
- A fooled worker can call any installed `sudoers.d` line directly with `sudo -n`, bypassing `crew`. Those lines allow one exact argv each; never put `*` in one.

### System install with `actions`

- This is the real guarantee: the worker's uid cannot write the mode, the policy, the binary, the settings, the unit or the sudoers file. The worker's own overlay (`limits.json`) can only narrow the mode and add limits, never loosen anything.
- It does not stop what the worker may do inside its own permissions: in `auto` that is everything outside the protected set, and a root action does what its argv does (an `allow` list of packages is a list of code you let run as root).

### System install with `full`

- None against a worker that tries: it is root and can rewrite `mode.json`, the binary, the sudoers file, `environments.toml`, delete the audit log and read your files as root. `--verify` can be rewritten by the same hand.
- What remains: accident containment (the worker's `HOME` is not yours), the hook's tripwire on the names of `/etc/crew`, sudoers and the unit, attribution (sudo logs `crew-worker`), and drift detection with `crew install --system --verify`. All of it is deletable by the same root.
- `environments.toml` guards against granting `full` on the wrong machine; it is a seat belt, not a barrier.
- The real controls of a `full` machine are external: a disposable machine, snapshots, none of your secrets on it, and a limited network.
- In `auto` an ordinary `sudo CMD ARGS` passes the hook, and the rest of the line is still scanned for protected places. `sudo -i`, `-s`, `-u`, `-E`, a shell, an interpreter, an editor, a program that runs other programs, a path outside the system bin directories and any `$`, backquote or glob stay denied. Also a tripwire.

### Unattended child

The daemon can run an unattended `claude` child (`daemon_child`, never for a `main` agent). Under `actions` the unit sets `NoNewPrivileges=yes`, so `sudo` fails inside the child and it can run no root action: root actions are for the worker's interactive sessions. Under `full` the flag is dropped, so the child can use `sudo` like any session. The child gets root's `/etc/crew/worker-settings.json`, and a turn is held (`settings_changed`) while that file differs from what `crew policy settings` makes of the current policy; reinstall after changing the policy.

## Step by step

All `sudo` commands are for you, from your own terminal.

### User

```sh
crew install --user --dry-run
crew install --user
crew install --user --verify
```

Then run the `claude mcp add --scope user crewwire -- PATH` line it prints, and join the server (`crew join`, see [setup-lan.md](setup-lan.md)).

Remove: `crew install --user --uninstall` (the config directory and token stay; it prints the `claude mcp remove --scope user crewwire` command). Add `--purge` to delete the config directory and token as well.

### System

1. For `--sudo full` only: as root, write `/etc/crew/environments.toml` for this machine (above), owned by root, not writable by group or others.
2. Copy the new `crew` and `crewwire-mcp` somewhere only you can write and run that copy; the installer refuses a binary, or a directory, that anyone but root or you could write.
3. Look at the plan, including the sudoers file line by line:

   ```sh
   sudo crew install --system --dry-run
   ```

4. Install, with the grant you want:

   ```sh
   sudo crew install --system
   sudo crew install --system --sudo full
   ```

5. Give the worker its agent and its policy. The installer prints these steps when they apply: `sudo crew join CODE --server URL --config-dir /etc/crew`, then `sudo crew install --system` again to set `crew.conf`'s owner; `sudo crew policy init` and `sudoedit /etc/crew/policy.toml` for the policy and root actions, then `sudo crew policy check`, then `sudo crew install --system` again to refresh the sudoers lines.
6. Start the daemon once `crew.conf` is in place: `sudo systemctl start crew-daemon.service`.
7. Check:

   ```sh
   sudo crew install --system --verify
   sudo -u crew-worker crew mode show
   ```

   `--verify` exits 0 with no `drift:` line, 1 otherwise. `crew mode show` prints the `install:` line (`install: system (worker crew-worker, sudo actions, ...)`).

### Revoke `full`

An expired entry or a changed machine makes `crew` treat the worker as `actions`, but `sudo` reads the drop-in, not `crew`: `NOPASSWD: ALL` stays in force until the file changes. `crew mode show`, `crew whoami` and print a `WARNING:` line when the process can read the drop-in. Only root can (`root:root 0440`): it shows in `sudo crew mode show` and `sudo crew whoami`, not for the worker and not in the daemon, which runs as `crew-worker`. Revoke it:

```sh
sudo crew install --system --sudo actions
```

This rewrites the drop-in with the policy's root actions only. `--uninstall` removes it too.

### Uninstall the system install

```sh
sudo crew install --system --uninstall
sudo crew install --system --uninstall --purge
```

`--uninstall` removes the sudoers file first, then the unit (`systemctl disable --now`), the root updater's units and the `.old` binaries, `install.toml`, `worker-settings.json` and the two programs. `/etc/crew` and your files in it stay (`update.pub` too). `--purge` also deletes `/var/lib/crew` (the worker's state and home), `/var/lib/crew-update` and the user `crew-worker` and group `crew`. After `--uninstall` the machine resolves as a user install again.

### The global instructions and the agent guide

Both installs add a short Crewwire section to Claude Code's global instructions (the user's `~/.claude/CLAUDE.md`; in a system install the worker's, never root's) and write the details file it points to, `agent-guide.md` in the owner's directory. Skip the section with `--no-claude-md`. Remove it with `--uninstall`, or by hand: delete the lines from `<!-- crewwire:begin -->` to `<!-- crewwire:end -->`. The markers exist so crew can replace the section: it is crew's text, kept current on every update, and your own instructions go outside it.

The details file is kept current. User install: `crew update` has the new binary rewrite it, and `crew daemon` (at start) and `crew install --user --verify` rewrite it whenever its version stamp is not the running version. System install: the file is root's, so the worker's daemon cannot rewrite it and only logs a line (`... is from crew A, this is crew B, and only root may rewrite it`); it is rewritten by `sudo crew install --system` (and its `--verify`, and `sudo crew guide --refresh`), which you run anyway after putting a new `crew` in place, or by root's updater (`crew root-update`), which runs the new `crew guide --refresh` as root. Until then the worker reads the guide of the older version.

The section is kept current the same way, by the same runs of `crew guide --refresh`: when the file has a section whose text is not the running version's, it is replaced between its markers (the old `<!-- racking:begin -->` / `<!-- racking:end -->` pair too, which becomes the new one), and nothing outside them changes, byte for byte, line endings (CRLF), mode and owner included; the file is written to a temporary file and renamed into place. A refresh never creates the file and never adds a section: if you installed with `--no-claude-md` or deleted the section, it stays out. Markers that are unbalanced, out of order or repeated are left alone with a line saying so; fix them by hand. User install: the file is yours, so your `crew update` and your daemon (at start) replace it, following a `CLAUDE.md` that is a link as the installer does. System install: the worker's file is changed only by root, through the installer's checked directory walk (a link, a file with other hard links or one that is not the worker's is refused): `sudo crew guide --refresh`, `sudo crew install --system`, and root's updater after an update. The worker's daemon never rewrites it and only logs `the Crewwire section in ... is not crew B's, and only root may rewrite it: the owner runs sudo crew guide --refresh`. `crew install --verify` still reports a stale section as drift.

### Update

In a system install `crew update` is refused for root and the worker's uid (and for the owner's uid running root's `/usr/local/bin/crew`, which resolves the user install but cannot write `/usr/local/bin`: refused with the same advice), since it would put, as root, a binary checked only by sha256 from a LAN without TLS into `/usr/local/bin`. `crew update --check` and `--show-key` still work. Two ways to update:

- **By hand**: fetch the new binary yourself, put it where only you can write, and run `sudo ./crew install --system` from it.
- **The root updater** (task #131): install your minisign public key once, `sudo crew install --system --update-key crewwire.pub`, and set `auto = true` under `[update]` in `/etc/crew/crew.conf`. Then the worker's daemon, when the server announces a newer stable release, only writes a request (`/var/lib/crew/update-request.json`: a version and a time) and keeps working; `crew-update.path` starts `crew root-update` as root, which installs the release only if your key signed it (and it is newer than the installed one and not older than the request), runs its `--version` as the worker, keeps the previous binaries as `.old`, rewrites `agent-guide.md` and restarts `crew-daemon.service` (which drains; no job is lost). At most one update per 10 minutes, and an hour's wait after a failure. Its log: `journalctl -u crew-update.service`. Details: [updating.md](updating.md#system-installs); checking it on a real machine: [owner-checklist-system.md](owner-checklist-system.md#the-root-updater).

### From before the rename

An install made when the command was `rack` (decision #135) is moved over by the same commands: `crew install --user` (after the first `crew` run has copied `~/.config/rack` to `~/.config/crew`) rewrites the old hook entries and CLAUDE.md section and turns the old programs into links; `sudo crew install --system` renames the old worker, group, directories, units and grant in place, keeping uids, owners and modes, then rewrites the old paths (`/etc/rack`, `/var/lib/rack`, `/var/lib/rack-update`; `~/.config/rack` for a user install) in the string values of `policy.toml` and `mode.json`, keeping each file as it was once as `*.before-crew`, before the policy is read, so one run is enough (a machine migrated by an earlier version without that rewrite is repaired by one more run). The daemon's trusted instructions are never re-pinned for the owner: a `todo:` line (and a `note:` in `--verify`) names `sudo -u crew-worker crew daemon --trust-instructions` (`crew daemon --trust-instructions` for a user install) while the record names the old folder. A user install's shell startup files (`~/.bashrc`, `~/.profile`, `~/.zshrc`, fish's `config.fish`...) get their simple `export RACK_X=...` lines renamed to `CREW_X` by `crew install --user` and by every `crew guide --refresh` (after `crew update`, at daemon start), the old config path becoming the new one, each file kept once as `FILE.before-crew`; any other line naming an old variable is reported by file and line, never edited; a system install's files are never touched. Until then the new binary treats an old system install as broken. Details and the exact steps: [updating.md](updating.md#the-rename-from-rack-to-crew).

## Troubleshooting

- **`install: BROKEN (REASON): mode off`** (from `crew mode show` or `crew whoami`). `/etc/crew/install.toml` exists but fails a check (not a regular file, not root's, group or others can write it or a directory above it, does not parse, unknown key, worker uid 0 or unreadable). Nothing is then trusted: the mode is `off`, the hook denies every tool call (even the read-only protocol, since no audit line can be written), no task is accepted, no command reaches the server and the daemon does not start. Fix it as root: repair or remove `/etc/crew/install.toml`, or run `sudo crew install --system` again. The check is per process, at start.
- **`mode: off` with a `reason:` line in a system install.** `/etc/crew/mode.json` is missing or fails the root-file check (not owned by root, writable by group or others, a link). Run `sudo crew mode set auto` (or the mode you want) and `sudo crew install --system --verify`.
- **`sudo: full refused (REASON), so actions only`.** `install.toml` asks for `full`, but this machine is not (or no longer) declared in `environments.toml`: hostname or machine id differs, the entry expired, or the file is missing or not root's. `crew` treats the worker as `actions`. If you want `full`, fix the entry; if not, revoke it (above).
- **`WARNING: ... still grants the worker every command as root (NOPASSWD: ALL)`.** The install is held to `actions` but the sudoers drop-in still says `ALL`. Run `sudo crew install --system --sudo actions`.
- **`overlay: ignored (REASON)` or `overlay: not narrowing (REASON)`.** The worker's `limits.json` is not the worker's file, is writable by others, is damaged, asks for `open`, or does not narrow the mode in force. It is ignored; the owner's mode stands. Delete the file or let the worker rewrite it with `crew mode narrow`.
- **`crew mode set` fails for the worker (exit 1) or says to run it with sudo.** In a system install only root sets the owner's mode; the worker may only `crew mode narrow` and `crew mode limit add`.
- **A command run with `sudo crew ...` exits 2 and names `sudo -u crew-worker crew ...`.** In a system install root runs only the owner's commands (`mode`, `policy init|check|show|settings`, `root list|show|setup`, `install`, `join --config-dir`, `update`, `root-update`, `whoami`, `guide`, `help`, `version`). The rest would write into the worker's directory as root.
- **`crew whoami` (or any command) as your own user says `401 bad_token: unknown token`, after `crew: warning: this machine is a system install: ...`.** Your own uid is neither root nor `crew-worker`, so `crew` uses your user install and your own `~/.config/crew/crew.conf`, often a token from before the worker was linked; the agent's config is `/etc/crew/crew.conf`, which you cannot read. Run the command as the worker: `sudo -u crew-worker crew whoami`. Remove the stale `~/.config/crew/crew.conf` if you have no agent of your own on this machine; if you do, set `CREW_CONFIG` to that file to silence the warning. `crew update` run as your own user from `/usr/local/bin` is refused (exit 2): root's `crew root-update` updates that binary (`[update] auto = true`, and `pre = true` for test builds, in `/etc/crew/crew.conf`).
- **A missing directory error that names the installer.** In a system install only `crew install --system` creates directories, as root with the right owners.
- **Installer refusals (exit 2).** Not root; inside a Claude Code session; a needed program (`groupadd`, `useradd`, `usermod`, `visudo`, `systemctl`) missing; `--sudo full` without a matching, unexpired, root-owned `environments.toml`; an existing `crew-worker` that does not look like crew's (uid 0, a person's uid, a login shell, another home, membership of `sudo`, `wheel`, `admin`, `root`, `adm` or any group but `crew`); a group `crew` with a member besides `crew-worker`; a `crew` or `crewwire-mcp` that others could write; a `/etc/sudoers.d/50-crew-worker` crew did not write (use `--force` to replace it); your own user-level `crew daemon` serving the same agent. Nothing is changed before a refusal. If `visudo` rejects the sudoers file, nothing is installed.
- **The root updater did nothing.** `journalctl -u crew-update.service` says why: no request; the requested version is not newer than the installed one, or a test build while `[update] pre` is off in `/etc/crew/crew.conf`; `[update] auto` is off in `/etc/crew/crew.conf`; the backoff (`/var/lib/crew-update/state.json`: 10 minutes after an update, an hour after a failure); a request that is a link, not the worker's, over 1 KiB or not `{version, requested_at}`; no key at `/etc/crew/update.pub`; a binary not signed by it, or for another version. The old binaries stay on every failure.
- **A run cut short.** `install.toml` is written last, so an install that stopped halfway leaves a user install, never a half system one. Run the command again; every step is idempotent.
- **Tests and tooling.** A debug build honours `CREW_TEST_ROOT`; a release build never does. If a debug `crew` ignores your `/etc/crew`, that is why ([layout.md](layout.md)).
