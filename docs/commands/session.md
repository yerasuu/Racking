# crew session

## Purpose

Keeps the registry of this user's open Claude Code sessions that `crew daemon` hands jobs to. Claude Code tells a session's inbox socket only to that session's hooks and Bash commands (`CLAUDE_CODE_MESSAGING_SOCKET`, with its token in `CLAUDE_CODE_MESSAGING_TOKEN`), so the owner's hooks record it:

- `crew session register`, from a `SessionStart` hook, writes `<config dir>/sessions/<pid>.json` (`~/.config/crew/sessions/`, `%APPDATA%\crew\sessions\` on Windows): the socket path, the token, the session's working directory (the hook's current directory), its pid and when it registered. The directory is mode 700, the file 600, written to a temp file and renamed, so the daemon never reads half of one. Before writing it checks that the socket is a socket owned by this user.
- `crew session unregister`, from a `SessionEnd` hook, removes that file. Nothing to remove is fine.

The pid names the session: the nearest Claude Code process above `crew` (the hook runs through a shell that exits at once), else `crew`'s parent. `register` and `unregister` find the same one.

The token comes from the environment only: it is never an argument, never printed, never logged. Both commands print nothing on stdout, since a `SessionStart` hook's stdout goes into the session's context.

`crew daemon` reads the registry each time it hands jobs over and removes entries it must not use: a pid that no longer runs, a file, process or socket of another user, a file others can read, a socket that is gone, a damaged file, and any entry older than 7 days. When several sessions remain it picks the newest one whose working directory is the worker folder (`workdir` of `policy.toml`), else the newest of all. See `crew help daemon`.

Hooks to copy: `docs/hooks/settings.example.json` (Linux, macOS) and `docs/hooks/settings.windows.example.json`. The owner merges them into their Claude Code settings; an agent never does.

## Options

- `register` or `unregister` (one of them).
- `--pid PID` name the session by PID instead of finding it. Needed on Windows, where `crew` cannot find its parent: the example hook passes the parent of its PowerShell (untested).

The config directory is `~/.config/crew` (`$XDG_CONFIG_HOME/crew`), `%APPDATA%\crew` on Windows. Neither command needs the server or a token.

## Examples

```sh
# What the hooks run (docs/hooks/settings.example.json):
crew session register        # SessionStart
crew session unregister      # SessionEnd
ls ~/.config/crew/sessions/  # one PID.json per open session
```

## Exit codes

- 0 registered, or unregistered (also when there was nothing to remove)
- 1 the socket is not usable (gone, not a socket, another user's), or the registry cannot be written
- 2 usage error: no `CLAUDE_CODE_MESSAGING_SOCKET` (not run from a Claude Code hook, or a Claude Code without the inbox socket), no token on Windows, no `--pid` on Windows, or a bad `--pid`

## MCP

None: the registry is written by the owner's hooks, not by an agent.

## Security

The registry holds each session's inbox token, which lets whoever has it write messages into that session. It stays in the user's config directory, private to the user (700 and 600), like `crew.conf`. Anything that runs as the same user can read it, as it can read the session's own environment: it is no boundary between processes of one user. See SECURITY.md.
