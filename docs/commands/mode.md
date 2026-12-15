# rack mode

## Purpose

The owner's switch for what this worker's agent does on its own. Every permission decision of the worker goes through its mode: the `PreToolUse` hook of `rack policy settings` reads it on every tool call, and `rack policy decide` on every task, so a switch takes effect on the next call, without restarting Claude Code. With nothing configured the mode is `auto`: the worker works on its own, no prompts and no policy file needed, and only the protected set below is refused.

Modes:

- `off`: accepts no task (`rack policy decide` denies) and denies every tool call except the `rack` commands that only read (`whoami`, `agents`, `inbox`, `wait`, `show`, `links`, `guide`, `help`, `version`, `policy show` and `policy check`) and the matching `racking-mcp` tools. `rack listen` wakes no session: it keeps running, sends nothing, leaves the cursor where it is and resumes when the mode leaves `off`; the wake hooks in `docs/hooks` stay quiet and leave the cursor too, so the jobs are shown once the mode allows work again.
- `profile`: the profiles of `policy.toml`, exactly as `rack help policy` describes; with no profile active, the policy's `no_profile` answers (`deny` by default). Needs a valid policy file: without one, everything is denied.
- `supervised`: `profile`, but with no profile active each call is put to the owner (`no_profile = "ask"` whatever the file says).
- `auto` (the default): every tool call is allowed without asking, except the protected set, which is denied and audited. A task from main needs no profile.
- `open`: every tool call is allowed, still audited. Only for a limited time (`--for`, at most 24h), and only after the owner confirms on the terminal; when it expires the mode is `auto` again.

Internally each mode is "allow everything" with restriction layers on top, and a call gets the strictest answer of all the layers (deny over ask over allow), so a layer can only tighten: `open` has none, `auto` the protected set, `profile` and `supervised` the active profile, `off` the read-only protocol.

## Limits

On top of the mode the owner can stack limits, one more layer each. A limit only denies or lets a call pass; it never allows what the mode refuses, so the order does not matter and two limits of the same kind intersect (`fs-write=/a` and `fs-write=/b` leave only what lies under both). Limits stay in `mode.json` across mode changes, expiry included, until `limit remove` or `limit clear`; in `off` they are kept but add nothing, and in `profile` and `supervised` the profile still applies, the limits on top of it. Each is `KIND=VALUE`, VALUE a comma-separated list:

| Kind | Value | What it denies |
|---|---|---|
| `fs-write` | absolute paths, or nothing (`fs-write=`) | a file tool writing (`Write`, `Edit`, `MultiEdit`, `NotebookEdit`) outside them; a command that looks like it writes (`>`, `cp`, `mv`, `rm`, `tee`, `sed -i`...) naming a path outside them or run from a directory outside them; with no paths, every write |
| `fs-read` | absolute paths, or nothing | a file tool reading (`Read`, `Edit`...) or a search (`Glob`, `Grep`) outside them; a command naming an absolute path (or `~`, `$VAR`, `%VAR%`) outside them or run from outside them |
| `fs-deny` | absolute paths | a file tool or search touching them (or a search that would reach them), a command naming them or run from inside them |
| `run` | absolute paths, bare program names or `root:NAME`, or nothing | any command that is not one plain argv (no `;`, `|`, `>`, `$`, globs, no `VAR=` in front) running a listed program; a bare name matches the program written as that name, a path matches the file the program resolves to (through `PATH` for a bare name). The worker's `rack` protocol (`rack accept`, `rack result`...) always passes, except `rack root run NAME`, which passes only when the list holds `root:NAME` |
| `run-deny` | absolute paths, bare program names, or `root:NAME` | a command with that program name in any word (a path entry also by its file name); `root:NAME` removes the root action NAME (`rack help root`), which `rack root run` refuses too |
| `net` | `none`, or `host:port` list | `WebFetch` to any other host (`none`: every one), `WebSearch` always, a command running `curl`, `wget`, `nc`, `ncat`, `netcat`, `ssh`, `scp`, `sftp`, `rsync`, `ftp`, `telnet`, `socat`, or `git` with `clone`, `fetch`, `pull`, `push`, `ls-remote`, `submodule`, `remote`; an URL among an unknown tool's strings to another host |
| `tools-deny` | tool names, `*` and `?` allowed | those tools (`WebSearch`, `mcp__github__*`) |

Paths are compared resolved (symlinks followed, so a link out of an allowed directory counts where it lands; a path with `..` or a dangling link is denied) and, on Windows and macOS, without case. An MCP or unknown tool has every absolute path among its strings held to `fs-write`, `fs-read` and `fs-deny`. The Racking protocol itself (`rack`, `racking-mcp`) is not network for `net`.

**How exact it is**: for the file tools and `WebFetch`, and for commands under `run` (one plain argv whose program is known), limits are exact. For any other command they are tripwires on its text, like the protected set: a script, a variable or a program that opens files or connects on its own gets past `fs-*` and `net`, and a program a `run` limit allows does whatever it does (`run=python` allows any Python). For a real boundary pair `run` with programs you trust, or use the OS or Claude Code's sandbox.

Recipes: a `[modes.NAME]` table of `policy.toml` names a base mode and its limits (see `rack help policy`); `rack mode set NAME` applies the base and replaces the limits in force with the recipe's (plus any `--limit`). `rack mode list` shows them.

Who may change limits: adding only tightens, so `limit add` and a `set` that keeps the mode and every limit in force (with `--limit`) work from anywhere, even inside Claude Code, and go ahead when the audit log cannot be written (with a warning). `limit remove`, `limit clear` and any `set` that changes the mode (to anything but `off`), sets a new end, or drops a limit loosen: only the owner, outside Claude Code, and only with an audit line. Every change is one `policy-audit.log` line (`source` `mode`, `decision` `set`, `limit-add`, `limit-remove` or `limit-clear`).

The protected set of `auto`, on Linux and macOS (Windows in brackets, compared without case):

- the rack config directory `~/.config/rack` (`%APPDATA%\rack`): `policy.toml`, `policy-active.json`, `mode.json`, the audit log and `rack.conf` with the token; also `RACK_POLICY` and `RACK_CONFIG` when they point elsewhere;
- Claude Code's own config: `~/.claude` (`%USERPROFILE%\.claude`, or `CLAUDE_CONFIG_DIR`), `~/.claude.json`, and in every project `.claude/settings*.json`, `.claude/hooks/` and `.mcp.json`;
- the running `rack` binary and the `rack*` files next to it (`racking-mcp`...), for writing only: running it is the protocol;
- the agent instruction files `CLAUDE.md`, `CLAUDE.local.md` and `AGENTS.md` wherever they are (the worker's folder, a repo checkout, `.claude/CLAUDE.md`, a subdirectory; compared without case), for writing only: reading them is the worker's own instructions. Claude Code loads them at the start of every session, so a poisoned turn that rewrote one would steer every later unattended launch. The consequence: in `auto` an agent can no longer edit any `CLAUDE.md`, including the project's own in a normal checkout; the owner edits it in `open` or from a terminal outside the session. The user-level `~/.claude/CLAUDE.md` (or the one in `CLAUDE_CONFIG_DIR`) lies in `~/.claude`, protected in full above;
- shell startup files: `~/.bashrc`, `~/.bash_profile`, `~/.bash_login`, `~/.profile`, `~/.zshrc`, `~/.zshenv`, `~/.zprofile`, `~/.config/fish`, the PowerShell profiles (`~/.config/powershell`, `Documents\PowerShell`, `Documents\WindowsPowerShell`);
- credentials: `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.azure`, `~/.config/gcloud`, `~/.kube`, `~/.config/gh`, `~/.docker/config.json`, `~/.netrc` (`_netrc`), `~/.git-credentials`, `~/.npmrc`, `~/.password-store`, `~/.local/share/keyrings` (`%USERPROFILE%\...`, plus `%APPDATA%\gcloud`, `%APPDATA%\gnupg`, `%APPDATA%\GitHub CLI`);
- `sudo`, `su`, `doas`, `pkexec` and `run0` anywhere in a command line (also after `eval`, `env`, `timeout`, `find -exec`, `ssh`...); the owner's named root actions go through `rack root run NAME --arg KEY=VALUE` instead (`rack help root`), which the hook lets through only as one plain command (no pipes, `;`, `&&`, substitutions or `VAR=` in front);
- writing the files that decide who runs what as root: `/etc/sudoers`, `/etc/sudoers.d/...` (any path that starts with `/etc/sudoers`), `/etc/polkit-1/...` and `/usr/share/polkit-1/...` (Linux and macOS; reading them stays allowed);
- `rack` (by name or by this binary's path) followed by the subcommand `mode` (but `mode show`, `mode list`, `mode narrow`, `mode limit list`, `mode limit add` and `mode limit apply`), `admin`, `pause`, `link`, `unlink`, `join`, `update`, `publish`, or `policy init`, anywhere in a command line (also inside `script -c`, `python -c`, `expect`...);
- any absolute path the owner adds in `policy.toml`: `[protected] paths = ["/srv/secrets"]`. It only adds: the built-in set cannot be made smaller. A policy file that exists but does not validate denies everything in `auto`, since its additions are then unknown.

How exact it is: the hook judges a call by the shape of its input, not by the tool's name, so a tool it does not know is held to the same checks. A `file_path` or `notebook_path` (`Read`, `Write`, `Edit`, `MultiEdit`, `NotebookEdit`...) is checked by its resolved path (absolute, no `..`, symlinks followed, so a link into the config directory is caught; on Unix a hard link is compared by inode with the files under the protected places; a path with `..` or a dangling link is denied); a `path` to search (`Glob`, `Grep`...) is denied when it is protected or contains a protected place (search a narrower directory). A `command`, `script` or `cmd` field (`Bash`, `PowerShell`, `Monitor`, an MCP shell...) goes through the command scan, and every string of an MCP or unknown tool is scanned for protected names and paths. **For commands it is a tripwire, not a sandbox**: the text (continuation lines joined, quotes dropped, `/./` and `//` collapsed) is scanned for the protected paths (as written, resolved, and through `~`, `$HOME`, `%USERPROFILE%`...), for the variables `$XDG_CONFIG_HOME`, `$CLAUDE_CONFIG_DIR`, `$RACK_CONFIG`, `$RACK_POLICY`, `$APPDATA`, for the file names `mode.json`, `rack.conf`, `policy.toml`, `policy-active.json`, `policy-audit.log`, `.credentials.json`, `.mcp.json`, for the commands above in any position, for a command that writes (`cp`, `mv`, `ln`, `install`, `dd`, `tee`, `sed -i`, `rm`, `>`...) to the `rack` binary or its directory, for a redirection (`>`, `>>`) into an instruction file and for a writing command (`tee`, `cp`, `mv`, `rm`, `truncate`, `sed -i`, `perl -i`, `Set-Content`, `Add-Content`, `Out-File`, `Copy-Item`...) that names one anywhere on its line (so `cp CLAUDE.md /tmp/x` is denied too: read it with the Read tool or `cat`), and for a command that reads or enters a whole tree (`cd`, `find`, `tar`, `grep -r`, `rg`...) at `/`, home or `~/.config`. A script, an encoded string, a program that reads the files itself or a path the scan cannot follow gets past it, and a text that merely mentions these words (`git commit -m "fix sudo docs"`, `echo rack update`) is denied. `auto` also does not limit the network, other directories, or what an allowed program does; for that use `profile`, the OS, or Claude Code's sandbox.

The hook runs with Claude Code's `permissions.defaultMode` `default` and answers `allow` itself, so `auto` asks nothing. A hook that crashes or times out is a non-blocking error in Claude Code (the [hooks reference](https://code.claude.com/docs/en/hooks.md#exit-code-output)): under `bypassPermissions` the call would then run unchecked, under `default` Claude Code falls back to asking. Checked on 2026-12-12 with Claude Code 2.1.337 on Linux (`claude -p`, model haiku, temporary config): an `allow` from the hook ran a Bash redirect and a Read with no prompt; a protected Read was refused with the hook's reason; and a hook binary that did not exist, or one that exited 1, let Claude Code fall back to its own permission check, which refused the Bash write because `-p` cannot ask. Not checked: an interactive session, where the fallback is a prompt, and Windows.

The mode lives in `~/.config/rack/mode.json` (`%APPDATA%\rack\mode.json`): `{"mode", "set_at", "expires_at", "then", "limits", "recipe"}`, mode 600, written atomically and only by this command; every change (`set`, `off`, `limit add|apply|remove|clear`) holds `mode.json.lock` (mode 600) from its read to its write, so two changes never undo each other (an agent's `limit add` cannot undo the owner's `off`), and one that cannot get the lock within 10 s writes nothing. A limit value with a control character (newline, escape...) is refused, and in a hand-edited file it makes the file invalid. No file means `auto`. A file that cannot be read, is damaged, is a link (even a dangling one), was set more than 5 minutes in the future, holds an `open` without expiry or an invalid limit means `off` (fail closed); `show` and every audit line say why. A mode set with `--for` falls back when it expires: `off`, `profile` and `supervised` to the mode that was in force before (`auto` if that was `open`), `auto` and `open` to `auto`; `set` prints which.

In a system install (decision #101, [the layout note](../layout.md)) the mode is split in two. The owner's `mode.json` lies in the root-owned policy directory (`/etc/rack/mode.json`), mode 644, and counts only while it is a regular file (not a link) owned by root that group and others cannot write, in directories up to `/` that are root's and that group and others cannot write; missing or failing that check, the mode is `off`, and `show` says why. Only root writes it: `set`, `off`, `limit remove` and `limit clear` refuse to run for the worker's uid (run them with `sudo` from your own terminal), and root writes it atomically (a synced temp file renamed over it). The worker keeps its own narrowing in an overlay, `limits.json` in its state directory (`/var/lib/rack/limits.json`, mode 600): `narrow`, `limit add` and `limit apply` run by the worker write there, never in `mode.json`. The overlay can only narrow: its mode counts only when it narrows the owner's (below), its limits are added to the owner's, and the mode in force is the stricter of the two. An overlay that is a link, is not the worker's file, can be written by group or others, is damaged, asks for `open`, holds an invalid limit or was set in the future is ignored as a whole, and a mode in it that does not narrow the owner's is ignored while its limits still apply; either way `rack` prints one warning on stderr and `show` an `overlay:` line. Root's next change (`sudo rack mode set`, `limit add`...) starts from the mode in force, overlay included (a plain mode keeps its limits, as above), writes `mode.json` and removes the overlay. Root's audit line goes to the worker's audit log, never through a link and leaving it the worker's file. The lock of such a change is `mode.json.lock` for root plus the worker's state directory itself for both.

Which mode narrows which: `off` narrows every mode, every mode narrows `open`, `profile` narrows `supervised`; `auto` and the profile modes do not narrow each other (a profile may allow what `auto`'s protected set denies, and `auto` allows what no profile names), so `narrow` refuses those.

The hook itself fails closed: if it panics, cannot print its answer, or has not answered after 20 s (its settings give it 30), it exits 2, which Claude Code treats as a blocking error, or prints a deny. Every `set` is one line in `policy-audit.log` (`source` `mode`); every hook and decide line carries the effective `mode`.

Only the owner switches modes: from a terminal of that machine outside Claude Code, never from a job. The worker's agent cannot run `rack mode` (the hook denies it in every mode but `open`, except that `auto`, `profile` and `supervised` let `rack mode show`, `list`, `narrow`, `limit list`, `limit add` and `limit apply` through, which only read or tighten); a `set` or `limit` change that loosens refuses to run inside a Claude Code session (`CLAUDECODE` or `CLAUDE_CODE_ENTRYPOINT` set, or on Linux Claude Code among its parent processes: the `claude` executable, or node running `@anthropic-ai/claude-code/cli.js`; another program merely named `claude` does not count), so `rack mode off`, `narrow` and adding limits are the only changes that work from there; and `set open` reads its confirmation from the terminal (`/dev/tty`, the console on Windows), never from stdin.

All of this is best effort against the same user. The agent runs as the owner's user, who can write `mode.json`, the config directory and the binary; the hook and these checks stop the plain ways in, but an agent that gets a program past them (a detached process with a clean environment and its own pseudo-terminal, say) can do what that user can. A path is also checked before the tool opens it, so a link swapped in between (a race) is not caught. A real guarantee needs the mode, the policy and the hook binary stored where the worker's user cannot write (another user, root-owned files): a system install keeps the owner's `mode.json` there, but nothing installs one yet, and the worker can still delete its own overlay (which only ever narrowed what the owner set).

Subcommands:

- `show` (also plain `rack mode`) prints `mode:`, `recipe:` when one was set, `since:`, `expires:`, `reason:` when the mode fell back, and the layers in force: the mode's, then each limit and what it denies. Last comes the install, read from this machine's files only (never from the server): `install: user`; `install: system (worker USER, sudo actions|full, environment NAME)` for the worker of a system install (decision #101); or `install: BROKEN (REASON): mode off` when `/etc/rack/install.toml` exists but fails a check, and then the mode is `off` whatever `mode.json` says. In a system install a last line says what the worker's overlay does: `overlay: none`, `overlay: narrowing (mode off; limits net=none)`, `overlay: not narrowing (REASON)` or `overlay: ignored (REASON)`. When `install.toml` asks for `sudo = "full"` but this machine is not, or no longer, declared in `/etc/rack/environments.toml` (hostname and machine id, not expired), a line `sudo: full refused (REASON), so actions only` says why. See [the layout note](../layout.md) for what each install means.
- `list` prints the five modes and the recipes of `policy.toml`, the current one marked `*`, then the limits in force.
- `set NAME [--for DURATION] [--limit KIND=VALUE]...` switches to the mode or recipe NAME. A mode keeps the limits in force; a recipe replaces them with its own; `--limit` adds to either. `open` asks for the owner's `y` on the terminal; the others need no confirmation.
- `off [--for DURATION]` is `set off`.
- `narrow MODE` switches to MODE only if it narrows the mode in force (above): `off` always, `auto` from `open`, `profile` from `supervised` or `open`. It keeps the limits, has no end, and never asks, so it works from anywhere, inside Claude Code too (the hook lets it through); `open` is refused, and so is a mode that does not narrow (exit 1). In the user install it writes `mode.json` like `set`; for the worker of a system install it writes the overlay. A mode already in force prints `already`.
- `limit apply JOB` adds the limits the main agent put in the `limits` field of JOB (`rack send ... --limit KIND=VALUE`). It reads the job from the server and refuses, writing nothing, unless the job is addressed to this agent, the server set its `from_role` to `main` (a server without roles or from before the field is refused), it is a task or notice not yet closed, this agent is not paused, and every string parses as for `limit add`; the one other string allowed is `mode=off`, which switches to `off`. All or none: one bad string refuses the job. It only ever adds, so it works from inside Claude Code (in `auto` and in a profile the hook lets it through); a job already applied prints `already in force`. Nothing in the job's body is read. The audit line has `decision` `limit-apply`, the job id, the sender and `from_role` `main`.
- `limit add KIND=VALUE...` adds limits (a mode never set becomes an explicit `auto` in the user install; the worker of a system install adds them to its overlay); `limit remove KIND` removes every limit of that kind, `limit remove KIND=VALUE` the one with those values (in any order); `limit list` prints them; `limit clear` removes them all.

## Options

- `--for DURATION` (`set` and `off`) how long the mode lasts, then the fallback above: a whole number and `s`, `m`, `h` or `d` (`30m`, `2h`, `1d`). Required for `open`, at most `24h`; optional for the others (at most a year), which otherwise last until changed. Limits do not expire with it.
- `--limit KIND=VALUE` (`set` only, repeatable) a limit to add, as in the table above.

## Examples

Linux or macOS:

```sh
rack mode                         # mode: auto / since: never set (auto is the default)
rack mode list
rack mode set supervised
rack mode set open --for 2h       # asks on the terminal: Switch to open? [y/N]
rack mode off                     # stop the worker now
rack mode narrow off              # the same from inside Claude Code, or for a system install's worker
rack mode set auto
rack mode limit add fs-write=/home/me/proj,/tmp net=none
rack mode set auto --limit run-deny=sudo,docker
rack mode set dev                 # a [modes.dev] recipe of policy.toml
rack mode limit apply j42         # limits main sent with rack send --limit
rack mode limit list
rack mode limit remove net        # owner only, outside Claude Code
rack mode limit clear
sudo rack mode set auto           # a system install: only root sets the owner's mode
```

Windows PowerShell:

```powershell
rack mode show
rack mode set profile
rack mode set open --for 30m
rack mode off --for 1d
rack mode narrow profile
rack mode limit add 'fs-write=C:\Users\me\proj' net=github.com:443
rack mode set review
rack mode limit remove 'fs-write=C:\Users\me\proj'
```

## Exit codes

- 0 success
- 1 `set open` not confirmed, or no terminal to confirm on; in a system install, `set`, `off`, `limit remove` or `limit clear` run by the worker instead of root; `narrow` to a mode that does not narrow the one in force; a change that loosens (a `set` of anything but `off` or the mode in force, `limit remove`, `limit clear`) from inside a Claude Code session; a recipe whose `policy.toml` does not validate; a `limit` change while `mode.json` is unusable; `mode.json.lock` held by another change for over 10 s; `limit apply` of a job that is not from main, not to this agent, closed, without a `limits` field, or with a string that does not parse; server or network error; the mode file or the audit log cannot be written (the mode is unchanged; only `off` is set even when the audit log fails); local error
- 2 usage error: unknown mode or recipe, `narrow open`, bad duration, `open` without `--for` or for more than 24h, a bad `KIND=VALUE` (unknown kind, relative path, `..`, wildcard in a path, bad `host:port`, empty list for `fs-deny`, `run-deny`, `tools-deny` or `net`), `limit remove` of a limit not in force

## MCP

None: there is no MCP tool for it, on purpose. The mode is the owner's; an agent must not switch it, and the hook denies `rack mode` to the worker's session. The main agent tightens a worker through a job instead: `rack send ... --limit` (`racking_send` with `limits`), which the worker applies with `limit apply`.
