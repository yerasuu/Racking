# crew policy

## Purpose

A worker's local policy (decisions #44 and #48, task #49): what this machine's agent may run on its own for a task that carries the owner's delegated authority, and nothing else. A worker never runs anything because a message says so; it works inside a **profile** of this file only after `crew policy decide` allows the task.

The worker's **mode** (`crew help mode`) decides whether the profiles apply at all. They do in modes `profile` and `supervised` (which asks the owner while no profile is active). In the default mode `auto`, and in `open`, a task from main needs no profile and the policy file is optional: when it exists, its `[worker]` limits (`accept_from`, `max_hops`, `max_open_jobs`, `max_runtime_secs`) and `[protected] paths` still hold, and a file that does not validate denies. In `off` nothing is accepted.

The policy is one TOML file per machine, written and edited only by that machine's owner: `~/.config/crew/policy.toml` (`%APPDATA%\crew\policy.toml` on Windows), mode 600, or the file the owner names in `CREW_POLICY`. `crew` never reads a policy from a work directory, a job or a message, and refuses one that lies inside the workdir. `docs/policy-example.toml` is the commented template `init` writes: `[worker]` limits and four starter profiles, `workdir` (enabled: read, write and list inside the workdir, no network), `app-test`, `compat-launch` (an app under Wine or Proton, to be tuned with real runs) and `diagnostics` (logs and fixed metric commands), the last three disabled.

**Root actions** (decision #100): `[root.actions.NAME]` tables define commands `crew root run NAME` may run as root through `sudo -n`, a fixed argv with `{param}` elements checked against an `allow` list; a profile lists the ones it may use in modes `profile` and `supervised` with `root_actions = ["NAME"]` (every name must be a `[root.actions]` table). The schema, the checks `check` makes and how the owner installs the sudoers lines are in `crew help root`; Crewwire itself installs nothing.

A task asks for a profile in its **`profile` field** (`[a-z0-9-]`, 1 to 32), set with `crew send TO TITLE --profile NAME` (MCP: `crewwire_send` with `profile`). The server lets only the agent whose role is `main` set it (a worker gets `403 not_allowed`, and so does everyone on a server without roles), and `decide` reads it only when the job's `from_role`, set by the server, is `main`. The receiver sees `[profile NAME]` on the job line and `Requested profile (set by the sender; applies only if the sender role is main): NAME` in `crew show`.

Older servers have no such field. Only for a job without the `profile` key at all (a server from before it) does `decide` fall back to the **first line of the body**, `Crewwire-Profile: NAME`, and still only when `from_role` is `main`. On a current server the body line is plain text and names nothing, even from main, so it cannot be smuggled in by quoting another job.

Patterns in the file are anchored wildcards: `*` any run of characters, `?` one character, everything else literal, matched against the whole text (no regex, no prefix match). `args = ["--ok", "--n=*"]` allows exactly two arguments, the first `--ok`, the second starting with `--n=`; a wildcard never matches a `..` component the pattern does not spell out. In `read` and `write` paths a wildcard stays inside one directory level (`/var/log/*.log`), and a plain path covers everything under it. `{workdir}` and the keys of a profile's `vars` are replaced first. Paths are resolved before every check: absolute only, no `..`, symlinks followed (a link inside the workdir that points outside it is outside), compared without case on Windows.

Mode recipes: a `[modes.NAME]` table names a base mode and the limits `crew mode set NAME` puts on it (`crew help mode`), so the owner switches to a prepared setup with one command. NAME is 1 to 32 of `a-z`, `0-9` and `-`, and never one of the five modes. `base` is `off`, `profile`, `supervised`, `auto` or `open` (`open` still needs `--for`). `limits` holds each kind as a key, with a list of values or one string: `limits = { fs-write = ["/home/me/proj", "/tmp"], run-deny = ["sudo"], net = "none" }`; an empty list (`fs-write = []`) means nothing at all for `fs-write`, `fs-read` and `run`. The values follow the same rules as `--limit` (absolute paths without `..` or wildcards, programs as absolute paths or bare names, `host:port`). `check` lists every problem of every recipe under `[modes.NAME]`, `show` prints the recipes with what each limit denies. The template ends with four commented examples: `dev`, `review`, `test-unit` and `quarantine`. A recipe is read only when it is set: changing the file later does not change the limits in force until `crew mode set NAME` again.

Subcommands:

- `init` writes the template with its comments, the workdir filled in, mode 600, and creates the workdir. It never overwrites an existing policy.
- `check` validates the file (and prints how many profiles, recipes and root actions it holds): TOML and schema (`version = 1`, no unknown key), patterns and placeholders, absolute paths, an existing workdir, mode 600 on Unix, no command a profile may also write, no write path that reaches the policy or the config directory, no `env_allow` entry that changes which code runs (`LD_*`, `PATH`, `CREW_*`...), and `accept_from` holding only `main`. Every problem is listed. A file that fails and holds paths from before the rename to `crew` (`/etc/rack`, `/var/lib/rack`, `~/.config/rack`, in string values) also gets a `hint:` line naming the command that rewrites them, `sudo crew install --system` (or `crew install --user`), or to change `rack` to `crew` in them by hand.
- `show` prints the effective policy: limits, each profile with its commands, paths, network, variables, timeout, returns and root actions, the root actions, the mode recipes, and the active profile.
- `decide JOB` reads the job with the normal API (`GET /whoami`, `GET /jobs/JOB`, the accepted tasks of the inbox) and prints `allow profile=NAME reason=...` or `deny reason=...`, running nothing. In mode `off` it denies before asking the server. In `auto` and `open` it prints `allow profile=- reason=...; mode auto needs no profile ...` for a task from main and checks only the server's brake, the recipient, `from_role` against `accept_from`, the kind and state, `max_hops`, another active task and `max_open_jobs` (defaults 1, 1, `["main"]` and 3600 s without a policy file). In `profile` and `supervised` it denies when the policy cannot be read or does not validate (fail closed), the server is paused, the job was not sent to this agent, its `from_role` is not in `accept_from`, it is not a `task`, it is closed, its `hops` are above `max_hops`, it names no profile (no `profile` field, or on an older server no body line) or an unknown or disabled one, another task's profile is still active, or `max_open_jobs` tasks are already accepted.
- `decide JOB --accept` also accepts the task and records the profile, the sender and its role as active in `~/.config/crew/policy-active.json` (mode 600) for `max_runtime_secs`. Only this command writes that file. In `auto` and `open` the profile recorded is `-`, until `max_runtime_secs` or the mode's own expiry, whichever comes first; that entry activates nothing in `profile` mode (the hook denies there until it is released).
- `release` ends the active profile when the task is finished (send the result first).
- `hook` is a Claude Code `PreToolUse` command hook for the worker's session: it reads the hook's JSON on stdin and prints a decision (`permissionDecision` `allow`, `deny` or `ask`) as the [hooks reference](https://code.claude.com/docs/en/hooks.md#pretooluse-decision-control) defines it, exit 0. It reads the mode on every call: `off` allows only the read-only `crew` commands, `auto` allows everything but the protected set, `open` allows everything, and `profile` and `supervised` hold the session to the active profile as follows (`crew help mode`). In `profile` and `supervised`, Bash commands are read as a plain argv (any `;`, `|`, `&`, redirection, `$`, backquote, glob or `~` outside single quotes is denied, since commands never go through a shell) and must match an `allow_run` rule of the active profile exactly, from a working directory inside the workdir; leading `NAME=value` words only for names in `env_allow`; the profile's `timeout_secs` caps the call's `timeout` (`updatedInput`), and background runs are denied. `Read`, `Glob` and `Grep` must stay in `read` or `write` paths, `Edit`, `Write` and `NotebookEdit` in `write` paths, `WebFetch` on a `network` host. `crew` itself (by name or this binary's path) may run the worker's protocol (`whoami`, `inbox`, `wait`, `show`, `accept`, `reject`, `result`, `attach`, `get-attachment`, `say`, `notify`, `report`, `links`, `guide`, and `policy decide`, `show`, `check`, `release`) even with no profile, but files it would send or save must be inside the active profile, and `--state` is refused. `AskUserQuestion`, `ExitPlanMode` and `TodoWrite` are left to Claude Code. Anything else is denied; with no active profile, `[worker] no_profile = "ask"` asks the owner instead. Unreadable input, an unusable policy or a damaged active file deny.
- `settings` prints a `--settings` JSON for the worker's Claude Code session, the same for every mode (the hook reads the mode itself, so switching needs no restart): the hook on every tool (`"matcher": "*"`, run as this binary with `args` `["policy", "hook"]`, no shell; in a system install the installed `crew` in its `bin_dir`, `/usr/local/bin/crew` by default, whichever binary printed it), `permissions.defaultMode` `default`, `permissions.allow` for the exact commands of enabled profiles, `permissions.deny` for `sudo` (left out in a system install whose `sudo = "full"` grant is in force, since a deny rule there would outrank the hook for the whole session; the hook still judges every `sudo`) and, when a policy file exists, `WebSearch` and, when no enabled profile has a network host, `WebFetch` (settings are read once when the session starts, so with a policy file those stay denied in every mode, `auto` and `open` included), and `"crossSessionInbound": "accept"`. It needs no policy file; one that exists but does not validate makes it fail. `default` rather than `bypassPermissions` because a hook that crashes or times out is a non-blocking error in Claude Code: with `bypassPermissions` the call would run unchecked, with `default` Claude Code asks instead (checked against Claude Code 2.1.337 on Linux with `claude -p`: a missing or crashing hook fell back to Claude Code's own check, which refused a write it could not ask about; not checked interactively or on Windows). Keys from the [settings reference](https://code.claude.com/docs/en/settings-reference.md) (`hooks`, `permissions`, `crossSessionInbound`) and [permissions](https://code.claude.com/docs/en/permissions.md). Use it only in the worker's own `claude --settings FILE`, never in user settings.

Every decision of `decide`, `release` and `hook` is appended to `~/.config/crew/policy-audit.log`: one JSON line with time, source, decision, job, profile, sender, `from_role`, tool, the effective `mode` and reason (the hook's lines take the sender and its role from the active profile, where `decide --accept` stored them; `from_role` is `null` when the server sent none, or for a state file written by an older `crew`), never a body, command line or token; mode 600, rotated at 1 MiB keeping three old files. An allow that cannot be logged becomes a deny.

On Windows the template's commands and log paths are Unix paths: replace them with absolute Windows paths (`C:\...`) before `check` passes, write such paths in single quotes in a Bash command (a backslash outside quotes is shell syntax and denied), and protect the policy file with its ACL, which `check` does not inspect.

What the hook cannot see: what an allowed program does once it runs (its own file and network access), output sizes (`max_output_bytes` is the most a result should carry back), and anything outside Claude Code. Keep profiles minimal; see SECURITY.md.

## Options

- `--workdir DIR` (`init` only) the workdir to write into the template, an absolute path. Default `~/crew-work` (`%USERPROFILE%\crew-work`).
- `--accept` (`decide` only) when allowed, accept the task and activate its profile.

Environment: `CREW_POLICY=FILE` reads another policy file; set it only as the owner, never from a job. The active profile and audit log stay in the config directory.

## Examples

```sh
crew policy init --workdir /home/me/crew-work
crew policy check
crew policy show
crew policy decide j42                 # allow profile=app-test reason=... | deny reason=...
crew policy decide j42 --accept        # then work inside the profile
crew result j42 --body "tests pass" --attach /home/me/crew-work/logs/run.log
crew policy release
crew policy settings > ~/.config/crew/worker-settings.json
claude --settings ~/.config/crew/worker-settings.json
sudo crew policy settings | sudo tee /etc/crew/worker-settings.json  # a system install: the owner, as root; the hook is /usr/local/bin/crew
crew mode set profile                  # hold the worker to its profiles (the default is auto)
```

A task from main that asks for a profile:

```sh
crew send win1 "Run the self-test" --profile app-test --body "Run the self-test and send back the output."
```

The same for a server from before the `profile` field (the first body line names it):

```sh
crew send win1 "Run the self-test" --body "Crewwire-Profile: app-test
Run the self-test and send back the output."
```

## Exit codes

- 0 success; `decide`: allowed; `hook`: always, with its decision on stdout
- 1 `decide`: denied (or the server could not be read); `check`, `show`: the policy has problems or is missing; `settings`: a policy file exists and has problems; `init`: the file exists; local error
- 2 usage error

## MCP

None: there is no MCP tool for it. The policy is the owner's, and the hook runs inside Claude Code; an agent on MCP still runs `crew policy decide` through Bash.
