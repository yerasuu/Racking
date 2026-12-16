# crew root

## Purpose

Named root actions (decision #100): a few commands the owner lets the worker run as root, such as installing a package from a closed list, without giving it root. The owner defines each action in `[root.actions.NAME]` of `policy.toml` (`crew help policy`) as a fixed argv whose only variable parts are parameters with a closed `allow` list, then installs the matching `sudoers.d` lines by hand, as root, once. The worker runs `crew root run NAME --arg KEY=VALUE`; `crew` checks the mode, the active profile, the owner's limits and every argument, then runs the action through `sudo -n` with no shell.

**Crewwire never installs or changes anything in the system.** `crew root setup` only prints the lines; it never writes a file and never runs `sudo`. Installing them, checking them with `visudo` and removing them is the owner's job.

Linux only in this phase. On Windows `crew root` says `not available on Windows yet; planned as per-action elevated scheduled tasks the owner creates once` and exits 2. macOS and the BSDs are not tested.

An action in `policy.toml`:

```toml
[root.actions.pkg-install]
description = "Install a package from the reviewed list"
enabled = true
argv = ["/usr/bin/pacman", "-S", "--needed", "--noconfirm", "{pkg}"]
params.pkg = { allow = ["htop", "git", "ripgrep"] }
timeout_secs = 900
```

- `NAME` is 1 to 32 of `a-z`, `0-9` and `-` (it becomes the file name `/etc/sudoers.d/crew-NAME`, which may hold no dot).
- `argv` (required): the program by its absolute path, then the arguments. Each element is a literal or a whole `{param}` (`--pkg={pkg}` is refused: write `{pkg}` as its own element). The program may not be a shell or interpreter, or anything that runs what it is given (`sh`, `bash`, `dash`, `zsh`, `fish`, `ksh`, `mksh`, `csh`, `tcsh`, `busybox`, `python*`, `perl*`, `ruby*`, `node*`, `env`, `xargs`, `su`, `sudo`, `doas`, `pkexec`, `run0`), also through a symlink; on Unix the program, with every link resolved, and every directory above it up to `/` must be owned by root and writable by root only (otherwise the worker, as your user, could replace it or a directory on its way); an enabled action's program must exist. A literal may hold no blank, control character or `; | & < > ( ) $ ` \ " ' * ? [ ] { } ~ # !` (shell syntax and sudoers wildcards).
- `params.NAME` (one per `{NAME}` in `argv`, and each used): `{ allow = ["htop", "git"] }`, a closed list (preferred: values of 1 to 128 of `A-Z a-z 0-9 . _ + : -`, starting with a letter or digit), or `{ pattern = "token" }`, the one built-in pattern `[a-z0-9][a-z0-9._+-]{0,63}`. One of the two is required. No other pattern is accepted: the crate has no regex engine, and a closed list is what sudoers can express.
- `timeout_secs` (default 600, at most 3600): after it, `crew` sends SIGTERM (sudo passes it on to the command), then SIGKILL to sudo 5 s later.
- `max_output_bytes` (default 65536, at most 16 MiB): stdout and stderr together; the rest is read and dropped, and the summary says `truncated=yes`.
- `enabled` (default `false`) and `description`.
- With allow lists only, at most 256 argument combinations (each one is a sudoers line).

`crew policy check` validates all of this; a policy with any problem runs no action (fail closed), as before.

Who may run an action, checked by `crew root run` itself and, inside Claude Code, by the hook:

| Mode | `crew root run NAME` |
|---|---|
| `off` | refused |
| `profile`, `supervised` | only while a profile is active whose `root_actions = ["NAME"]` lists it |
| `auto`, `open` | any enabled action |

In `off` the hook also denies `crew root list`, `show` and `setup` inside the session; from a terminal they work in every mode.

On top of any mode, the owner's limits (`crew help mode`) can only take actions away: `run-deny=root:NAME` removes one, and a `run` limit lets an action run only when it lists `root:NAME` (`run=cargo,root:pkg-install`). A limit from main (`crew send --limit`, applied with `crew mode limit apply`) works the same way: it can remove an action, never add or enable one, since actions exist only in `policy.toml`.

Inside a Claude Code session (`crew policy hook`): `sudo`, `su`, `doas`, `pkexec` and `run0` stay denied everywhere in `auto`, except an ordinary `sudo CMD ARGS` in a system install whose `sudo = "full"` grant is in force (`crew help mode`). The hook lets through exactly one plain command `crew root ...` (`crew` by name or by this binary's path, no pipes, `;`, `&&`, substitutions or `VAR=` in front), so the worker needs no prompt; any other command that names `crew root` is denied. In `profile` and `supervised` the hook also checks that the active profile lists the action. `crew root list`, `show` and `setup` are not the owner's only: they print and change nothing. Writing `/etc/sudoers`, `/etc/sudoers.d/...`, `/etc/polkit-1/...` or `/usr/share/polkit-1/...` is denied in `auto` (file tools exactly; Bash commands that write and name them, as a tripwire); reading them is not.

Subcommands:

- `list`: every action of the policy, enabled or not, with its description.
- `show NAME`: its argv, parameters, timeout, output cap, the profiles that list it, and whether it may run now (mode, active profile, limits) and why not.
- `setup [NAME...]`: prints, for each named action (all enabled ones without names), what the owner installs: the exact `sudoers.d` lines, one per combination of the allow lists, for this user (`USER ALL=(root) NOPASSWD: /usr/bin/pacman -S --needed --noconfirm htop`), the file to use (`/etc/sudoers.d/crew-NAME`, owner `root:root`, mode `0440`), the `visudo -cf` check, an install command and a one-line uninstall, after a "Read first" block. An action with a `token` parameter gets no line and a comment saying why: sudoers cannot express a pattern safely (a `*` there matches any text, options and spaces included). An action with no arguments gets `""` after the program, since a sudoers command with no arguments allows any. Every other line is a `#` comment, so the output of `setup NAME` is a valid sudoers file by itself. The polkit rule that decision #100 also mentions is not printed: `sudo -n` is the only path `crew root run` uses.
- `run NAME [--arg KEY=VALUE]...`: checks, in order, the policy (it must validate), the action (it must exist and be enabled), the mode and the active profile, the limits, then each argument (an unknown, repeated or missing parameter, a value not in its allow list or not a token, or any value that starts with `-`, is refused). Then it runs `sudo -n -- ARGV...` from `/` with no shell (`std::process::Command`), stdin closed, and an environment of only `PATH=/usr/sbin:/usr/bin:/sbin:/bin` and `LANG=C`. `sudo` is taken from `/usr/bin/sudo`, `/bin/sudo`, `/usr/sbin/sudo` or `/sbin/sudo`, never from `PATH`. If `sudo -n` says a password is required or the user may not run that command, `crew` says "not configured: run `crew root setup NAME` and install it as root" and exits 3; it never retries and never asks for a password.

Every call that names an action leaves lines in `policy-audit.log` (`source` `root`): `refuse` with the reason, or `allow` before the action runs (no audit line, no run) and `done` after it, with the user, the active job, sender and profile, the mode, the action, its `KEY=VALUE` arguments, the exit code or `status` (`exited`, `signalled`, `timed-out`, `not-configured`), `truncated` and `duration_ms`. Never the environment or the output.

## Options

- `--arg KEY=VALUE` (`run` only, repeatable) one parameter of the action. The value is used as one whole argv element, never through a shell.

## Examples

An `apt-get` action on Debian or Ubuntu:

```toml
[root.actions.apt-install]
description = "Install a reviewed package"
enabled = true
argv = ["/usr/bin/apt-get", "install", "-y", "--no-install-recommends", "{pkg}"]
params.pkg = { allow = ["htop", "git"] }
```

```sh
crew policy check
crew root list
crew root show apt-install
crew root setup apt-install
```

prints, for the user `me`:

```text
# action apt-install: Install a reviewed package
#   argv: /usr/bin/apt-get install -y --no-install-recommends {pkg}
#   file: /etc/sudoers.d/crew-apt-install (owner root:root, mode 0440)
me ALL=(root) NOPASSWD: /usr/bin/apt-get install -y --no-install-recommends htop
me ALL=(root) NOPASSWD: /usr/bin/apt-get install -y --no-install-recommends git
#   install, as the owner (sudo asks for your password):
#     f=$(mktemp) && crew root setup apt-install > "$f" && sudo visudo -cf "$f" \
#       && sudo install -o root -g root -m 0440 "$f" /etc/sudoers.d/crew-apt-install; rm -f "$f"
#   check:     sudo visudo -cf /etc/sudoers.d/crew-apt-install
#   uninstall: sudo rm /etc/sudoers.d/crew-apt-install
```

The worker, in `auto` or with a profile that lists the action:

```sh
crew root run pkg-install --arg pkg=htop
# ... pacman's output ...
# root pkg-install: exit=0 truncated=no duration=4.2s
crew root run pkg-install --arg pkg=vim        # refused: not one of htop, git, ripgrep (exit 2)
```

A profile that may use it in `profile` and `supervised`:

```toml
[profiles.maintenance]
description = "Install reviewed packages"
enabled = true
root_actions = ["pkg-install"]
```

Take it away again without editing the policy: `crew mode limit add run-deny=root:pkg-install`.

## Prints

`list`: `root actions of FILE (mode M):`, then `NAME (enabled|disabled): DESCRIPTION`. `show`: `action:`, `description:`, `argv:`, `param NAME:`, `timeout:`, `max output:`, `profiles listing it:`, `may run now:`. `setup`: the text above. `run`: the action's stdout and stderr as they came (up to `max_output_bytes`), then `root NAME: exit=N truncated=yes|no duration=S.Ss` (`exit=timeout (stopped)` or `exit=signal` when it did not exit).

## Exit codes

- 0 success; `run`: the action exited 0
- 1 the policy is missing or has problems; `run`: refused by the mode, the active profile, a limit, a disabled or unknown action, or no audit line could be written; `setup`: an action it covers has a `token` parameter, or a named one is disabled, so it has no line (the rest is still printed); local error
- 2 usage error: unknown subcommand, bad NAME, `--arg` that is not `KEY=VALUE` or outside `run`, an argument the action refuses; on Windows, always
- 3 `run`: not configured: no sudo, or `sudo -n` refused the argv (no sudoers line, or one that wants a password)
- 4 `run`: the action ran and exited non-zero, was killed by a signal, or ran past its timeout

## MCP

None: there is no MCP tool for it, on purpose. A root action is the most powerful thing a worker can do, so it goes only through Bash, where the hook checks that it is one plain `crew root run` command and `crew` checks the mode, profile, limits and arguments again; a second entry point through `crewwire-mcp` would add a path to review for no gain, since an agent on MCP still has Bash.
