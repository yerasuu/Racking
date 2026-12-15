# rack install

## Purpose

Sets up this machine's client for the user who runs it: copies the running `rack` and the `racking-mcp` next to it into the user's bin directory (`~/.local/bin`; `%LOCALAPPDATA%\Racking\bin` on Windows), creates the config directory, installs the wake and stop-guard hook scripts into its `hooks/` directory, and adds `SessionStart` and `Stop` hook entries to Claude Code's `~/.claude/settings.json`. It never runs `claude`: the last line it prints is the exact `claude mcp add --scope user racking -- PATH` command for the owner to run.

Do it only when the owner asks: it changes the owner's programs and Claude Code settings. Every step is idempotent (a second run changes nothing), settings are only added to (other keys and hooks are kept, though the file is rewritten with its keys sorted; the file is first copied once to `settings.json.bak-racking`), and every program and file is written to a temporary file and renamed into place. A settings file that is not valid JSON is refused, never overwritten.

## Options

- `--user` the install for the current user. The only mode that works today.
- `--system` reserved for the system-wide install: exits 2 with "not available yet".
- `--dry-run` print what would change (`would:`) and what is already right (`ok:`); change nothing.
- `--verify` read everything back and list the differences from what an install makes (`drift:` lines). Exit 0 when there are none, 1 otherwise. Cannot be combined with `--dry-run` or `--uninstall`.
- `--uninstall` remove only what install added: the two programs, the hook scripts (only while they are unchanged), the hook entries in the settings, and the `hooks/` directory if empty. The config directory and the token it holds stay. It prints the `claude mcp remove --scope user racking` command to run.
- `--purge` with `--uninstall`: also delete the config directory and everything in it, `rack.conf` and its token included.
- `--root DIR` treat DIR as the home directory (config in `DIR/.config/rack`, programs in `DIR/.local/bin`, settings in `DIR/.claude`), for a trial run or tests.

It refuses to run as root.

## Examples

```sh
rack install --user --dry-run
rack install --user
rack install --user --verify
rack install --user --uninstall
rack install --user --root /tmp/trial
```

## Exit codes

- 0 success; with `--verify`, no drift
- 1 a failure (a file could not be written, the settings file is not valid JSON, running as root), or `--verify` found drift
- 2 usage error, including `--system`

## MCP

None: there is no MCP tool for it.
