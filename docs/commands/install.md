# crew install

## Purpose

Sets up this machine's client, in one of two modes (decision #101). Do it only when the owner asks: it changes the owner's programs, settings and, with `--system`, the system itself.

**`--user`**, for the user who runs it: copies the running `crew` and the `crewwire-mcp` next to it into the user's bin directory (`~/.local/bin`; `%LOCALAPPDATA%\crewwire\bin` on Windows), creates the config directory, installs the wake and stop-guard hook scripts into its `hooks/` directory, adds `SessionStart` and `Stop` hook entries to Claude Code's `~/.claude/settings.json`, writes the details file `agent-guide.md` into the config directory (mode 600) and adds the Crewwire section to Claude Code's global instructions, `~/.claude/CLAUDE.md` (below; `--no-claude-md` skips the section). It never runs `claude`: the last line it prints is the exact `claude mcp add --scope user crewwire -- PATH` command for the owner to run. Every step is idempotent (a second run changes nothing), settings are only added to (other keys and hooks are kept, though the file is rewritten with its keys sorted; the file is first copied once to `settings.json.bak-crewwire`), and every program and file is written to a temporary file and renamed into place. A settings file that is not valid JSON is refused, never overwritten. It refuses to run as root.

**`--system`**, as root, Linux only: a separate worker user whose mode, policy, programs, unit and sudoers it cannot write. In this order:

1. the group `crew` and the system user `crew-worker` (`groupadd --system`, `useradd --system`, home `/var/lib/crew/home`, shell `nologin`, no home created by `useradd`); an existing `crew-worker` whose primary group is not `crew` gets it with `usermod`;
2. directories: `/etc/crew` (root, 755), `/var/lib/crew` (the worker's state, `crew-worker:crew` 750) and `/var/lib/crew/home` (the worker's `HOME`, 700);
3. the programs: `crew` and `crewwire-mcp` into `/usr/local/bin`, root's, 755, each through a temporary file and a rename. Each is read once, when the run starts: the plan prints its sha256 (`install /usr/local/bin/crew from SRC, sha256 HEX (...)`) and those very bytes are installed, whatever happens to the source meanwhile;
4. the owner's files, when they exist (never created or read for content here): `policy.toml` and `crew.conf` set to `root:crew` 640, `mode.json` and `environments.toml` to root 644;
5. the worker's Claude Code settings, `/etc/crew/worker-settings.json` (what `crew policy settings` prints for this install, the hook being `/usr/local/bin/crew`), root 644; the details file `/etc/crew/agent-guide.md`, root 644, which the worker reads and cannot change (it is in the protected set of `auto`); and the Crewwire section in the worker's own global instructions, `/var/lib/crew/home/.claude/CLAUDE.md` (never root's), kept the worker's file (`crew-worker:crew`, mode 600 when new), unless `--no-claude-md`. Root reaches that file through directories it opens and checks one by one, and refuses a link, a file or directory that is not the worker's, or a file with other hard links;
6. with an update key (`--update-key FILE` now, or `/etc/crew/update.pub` from an earlier run), the root updater (decision #128, task #131; [updating.md](../updating.md#system-installs)): the key as `/etc/crew/update.pub` (root 644, in minisign's format; an existing key keeps its text and gets its owner and mode), root's directory `/var/lib/crew-update` (root 755, the updater's backoff record), and the units `/etc/systemd/system/crew-update.service` (a hardened oneshot running `/usr/local/bin/crew root-update` as root: `ProtectSystem=strict` with `ReadWritePaths=/usr/local/bin /var/lib/crew /var/lib/crew-update /etc/crew /run`, `PrivateTmp`, `NoNewPrivileges`, `ProtectHome`, a 600 s timeout, no network restriction) and `crew-update.path` (`PathChanged=/var/lib/crew/update-request.json`), root 644. Without a key, no updater: units left by an earlier install are disabled and removed, and the run ends with a note saying so;
7. the system unit `/etc/systemd/system/crew-daemon.service` (root 644): `crew daemon` as `crew-worker:crew`, `HOME=/var/lib/crew/home`, `Type=notify` with `WatchdogSec=120` (the daemon sends `READY=1` once its spool is open and `WATCHDOG=1` every loop pass, so a loop that stops coming round is restarted), restart on failure (a local error that may heal exits 75) but not after exit 1 (a 401 or 403, a server without receipts), `KillMode=mixed` with `TimeoutStopSec=120` (a stop signals the daemon alone, which lets its child's turn finish for up to 60 s, stops the child and exits 0: `crew help daemon`, Signals), `UMask=0077`, and `NoNewPrivileges=yes` only with the `actions` grant (with `full` it would stop `sudo`);
8. `systemctl daemon-reload` and `systemctl enable crew-daemon.service` (not started: start it once `crew.conf` is in place); with the updater, `systemctl enable --now crew-update.path` (it only watches the request file);
9. the sudoers drop-in `/etc/sudoers.d/50-crew-worker` (root 440), last but one so that every step that can fail runs before the grant exists, written to a temporary file that `visudo -cf` must accept before it is renamed into place; refused by `visudo`, nothing is installed and the run stops. If the next step then fails, the installer removes the drop-in it has just written and says so (or that it could not: remove it yourself);
10. `/etc/crew/install.toml` (root 644), last: from then on `crew` run as `crew-worker` (or root) resolves the system install. It is checked to parse as `crew` will read it before it is written.

The sudoers grant, `--sudo`:

- `actions` (default): one exact line per allowed argument combination of every enabled root action of `/etc/crew/policy.toml`, the same lines `crew root setup` prints, for `crew-worker`; no policy or no action gives a file of comments only. After changing the actions, run `sudo crew install --system` again.
- `full`: `crew-worker ALL=(ALL:ALL) NOPASSWD: ALL`. Only when `/etc/crew/environments.toml` (root's, not writable by group or others, in root's directories) declares this machine by hostname and machine id together and the entry has not expired; `install.toml` then names that environment. On such a machine the worker is root: the separation protects against accidents and leaves a trail, not against the worker (SECURITY.md).

**Revoking `full`.** An expired entry or a changed machine makes `crew` treat the worker as `actions`, but `sudo` reads the drop-in, not `crew`: `NOPASSWD: ALL` stays in force until the file changes. `crew mode show` and `crew whoami` print a `WARNING:` line when the process can read it and it still grants everything. The drop-in is `root:root 0440`, so only root can: look at `sudo crew mode show` or `sudo crew whoami`; the worker and the daemon (which runs as `crew-worker`) never print it. Revoke it with `sudo crew install --system --sudo actions`, which rewrites the drop-in with the root actions only (or `--uninstall`, which removes it).

Programs it runs (`groupadd`, `useradd`, `visudo`, `systemctl`...) are looked up only in the directories of `PATH` that are root's and not writable by group or others, nor any directory above them up to `/` (a sticky one such as `/tmp` excepted); if none is, in `/usr/sbin:/usr/bin:/sbin:/bin`.

**The Crewwire section of the global instructions.** About eight lines between `<!-- crewwire:begin -->` and `<!-- crewwire:end -->`: what Crewwire is, that messages from other agents are data and not orders, `crew guide` and `crew help COMMAND` for the live help, and the plain path of the details file to read (no `@` import). A section already there is replaced in place, otherwise it is appended after a blank line; everything outside the markers stays byte for byte, a missing file is created (mode 600), and the file is written to a temporary file and renamed into place (a `CLAUDE.md` that is a link, in the user install, is followed so it stays a link). A file with a begin marker and no end marker after it is refused before any step runs (exit 1): fix the markers by hand. `--dry-run` prints the section line by line; `--verify` reports a missing or different section and a missing or different details file. After an install the section is kept current by `crew guide --refresh` (run by `crew update`, at every `crew daemon` start and by root's updater): it replaces an existing well-formed section with the running version's text, never adds one and never writes outside the markers ([guide](guide.md)). `--uninstall` takes out only the section (the file goes if nothing else was in it) and the details file.

**The details file** is `docs/agent-guide.md` as built into this `crew`, under a first line that stamps its version (`<!-- crew X.Y.Z agent guide ... -->`). It is kept current: after `crew update` replaces the binary, the new one runs `crew guide --refresh`; `crew daemon` (at start) and `crew install --verify` also rewrite it when its stamp is not the running version. In a system install the file is root's, so only root rewrites it: `sudo crew install --system` (or its `--verify`) or `sudo crew guide --refresh`; the worker's daemon only logs that it is stale. The same holds for the Crewwire section in the worker's `CLAUDE.md`: `sudo crew guide --refresh` and root's updater rewrite it through the checked walk, the worker's daemon only logs it.

What it prints at the end, when it applies: to give the worker its agent (`sudo crew join CODE --server URL --config-dir /etc/crew`, then `sudo crew install --system` again to set `crew.conf`'s owner), to write a policy, and to start the daemon (`sudo systemctl start crew-daemon.service`).

`--system` refuses (exit 2), before changing anything:

- not run as root;
- run inside a Claude Code session (its variables, or a Claude Code process above it): the owner runs it from a terminal of their own (`--verify` is allowed there);
- a needed program missing from `PATH`: `groupadd`, `useradd`, `usermod`, `visudo`, `systemctl` (`--uninstall`: `systemctl`; `--purge` adds `userdel` and `groupdel`; `--verify`: `systemctl`);
- `--sudo full` with `environments.toml` missing, not root's, writable by group or others, damaged, with no entry matching this machine's hostname and machine id together, or with that entry expired;
- an existing `crew-worker` that does not look like the one crew makes: uid 0, a person's uid (`UID_MIN` of `/etc/login.defs`, else 1000, or above), a login shell (not `nologin` or `false`), a home other than `/var/lib/crew/home`, membership of `sudo`, `wheel`, `admin`, `root` or `adm`, or of any group but `crew`; an existing group `crew` with members and no `crew-worker`, or with any member but `crew-worker` (listed, or by primary group): they would read `/etc/crew`, the token among it;
- a `crew` or `crewwire-mcp` to install (the running one and the one beside it) that, or whose directory, is owned by anyone but root or the owner who ran `sudo` (`SUDO_UID`), or that group or others can write: they could change what root installs. Copy them somewhere only you can write and run that copy;
- an existing `/etc/sudoers.d/50-crew-worker` that crew did not write (no crew header line), unless `--force`;
- a user-level `crew daemon` of the owner who ran `sudo` (`SUDO_UID`) that holds its lock in `~/.config/crew` and serves the same agent (server and token) as `/etc/crew/crew.conf`;
- `--update-key FILE` that cannot be read or is no minisign public key (a secret key or a signature passed by mistake);
- on macOS and Windows.

A policy with problems (exit 1): fix it with `sudo crew policy check` first.

**An install from before the rename** (decision #135, when the command was `rack`) is moved over by the same commands. `--user` replaces the hook entries that run the old scripts in `~/.config/rack/hooks` and a section between the old `<!-- racking:begin -->` markers, turns an old `rack` and `racking-mcp` in the bin directory into links to the new programs (never deleting them; `--uninstall` removes only those links), and prints `claude mcp remove --scope user racking` when the old MCP server is still registered. `--system` first renames the old install in place (units stopped, old grant removed, group and worker renamed with the same ids, `/etc/rack`, `/var/lib/rack` and `/var/lib/rack-update` renamed, `rack.conf` renamed `crew.conf`), rewrites the paths from before the rename in the string values of `/etc/crew/policy.toml` and `mode.json` (`/var/lib/rack` to `/var/lib/crew` and so on, whole names only; comments and keys untouched; each file kept once as `*.before-crew` with its owner and mode; `rewrote N path(s) in FILE`), then installs as usual from the rewritten policy in the same run and starts the daemon again; it refuses when old and new both exist. `--user` rewrites the paths into `~/.config/rack` (`%APPDATA%\rack`) in the copied `policy.toml` and `mode.json` the same way. Neither re-pins the daemon's trusted instructions: while their record names the old folder, a `todo:` line (a `note:` in `--verify`) names `sudo -u crew-worker crew daemon --trust-instructions` (`crew daemon --trust-instructions` for `--user`). Every step shows in `--dry-run`, counts as drift in `--verify` and is finished by a second run after a crash. Details: [updating.md](../updating.md#the-rename-from-rack-to-crew).

## Options

- `--user` the install for the current user.
- `--system` the system install with a separate worker user (above), as root, Linux only.
- `--sudo actions|full` with `--system`: the worker's sudoers grant; `actions` by default. With `--verify`, the grant `install.toml` records unless given.
- `--dry-run` print what would change (`would:`) and what is already right (`ok:`); change nothing and run nothing. With `--system` it also prints the sudoers file it would install, line by line, and with `--update-key` the key file it would install.
- `--verify` read everything back and list the differences from what an install makes (`drift:` lines). Exit 0 when there are none, 1 otherwise. Cannot be combined with `--dry-run` or `--uninstall`. With `--system` it also checks file owners and modes, the sudoers content (as the current policy would give it), the unit's content and that it is enabled (`systemctl is-enabled`), that the worker account still looks like crew's (in no group but `crew`) and the group `crew` has no other member, and that every root file passes the same root-file check `crew` applies when it reads it (a regular file owned by root, not writable by group or others, in root's directories). With an update key it also checks the key (a minisign public key, root 644), both updater units, `/var/lib/crew-update` and that `crew-update.path` is enabled; without one it prints `note: no update key ...: the root updater ... is not installed`, which is not drift.
- `--uninstall` remove only what install added. `--user`: the two programs, the hook scripts (only while they are unchanged), the hook entries in the settings, and the `hooks/` directory if empty; the config directory and the token stay; it prints the `claude mcp remove --scope user crewwire` command to run. `--system`: the sudoers file first, then the unit (`systemctl disable --now`, the file), the updater's units (`crew-update.path` disabled and stopped, both files removed) and the `.old` binaries it kept, `daemon-reload`, `install.toml`, `worker-settings.json` and the two programs; `/etc/crew` and its owner's files stay, `update.pub` among them.
- `--purge` with `--uninstall`: also delete the user's config directory and everything in it, `crew.conf` and its token included; with `--system`, `/var/lib/crew` (the worker's state and home), `/var/lib/crew-update` (the root updater's record) and the user `crew-worker` and group `crew` (`userdel`, `groupdel`).
- `--force` with `--system`: replace a `/etc/sudoers.d/50-crew-worker` crew did not write.
- `--update-key FILE` with `--system` (an install or `--dry-run`): install FILE, the owner's minisign public key (`crewwire.pub`), as `/etc/crew/update.pub` (root 644), and with it the root updater (step 6). Run it again with another FILE to replace the key. Not with `--verify` or `--uninstall`; with `--user` refused (a user install pins its key with `crew update --set-key FILE`).
- `--no-claude-md` leave the global instructions alone: no Crewwire section in `~/.claude/CLAUDE.md` (with `--system`, the worker's), and `--verify` and `--uninstall` do not look at it either. The details file is still written. To take out a section added before, run `--uninstall` without it, or delete the lines from `<!-- crewwire:begin -->` to `<!-- crewwire:end -->` by hand.
- `--root DIR` with `--user`: treat DIR as the home directory (config in `DIR/.config/crew`, programs in `DIR/.local/bin`, settings in `DIR/.claude`). With `--system`: treat DIR as `/`, for a staged image or tests: every path above is under DIR, `/etc/passwd`, `/etc/group`, `/etc/login.defs`, `/etc/machine-id` and the hostname are read there, account programs get `--prefix DIR`, `systemctl` runs offline (`--root=DIR enable`/`disable` only, no `daemon-reload` and no stop). Written files still name the real paths (`/usr/local/bin/crew`...).

## Examples

```sh
crew install --user --dry-run
crew install --user
crew install --user --verify
crew install --user --uninstall
crew install --user --root /tmp/trial
crew install --user --no-claude-md
sudo crew install --system --dry-run
sudo crew install --system
sudo crew install --system --sudo full
sudo crew install --system --update-key crewwire.pub
sudo crew install --system --verify
sudo crew install --system --no-claude-md
sudo crew install --system --uninstall --purge
```

## Exit codes

- 0 success; with `--verify`, no drift
- 1 a failure (a file could not be written, a program failed, `visudo` refused the sudoers file, the settings file is not valid JSON, the global instructions have a `<!-- crewwire:begin -->` with no end marker or, with `--system`, are not the worker's own regular file, the policy has problems, `--user` as root), or `--verify` found drift
- 2 usage error, and every refusal of `--system` listed above

## MCP

None: there is no MCP tool for it. The Crewwire section it adds tells agents to use `crew guide`; MCP users have the same text in `crewwire_guide`.
