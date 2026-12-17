# crew whoami

## Purpose

Shows which agent your token belongs to, its role (`main` or `worker`, set by the server config), and which peer agents you can send jobs to. Use it first on a new machine to check that the URL and token work, and to learn the exact peer names `TO` expects.

## Options

None. It takes no arguments.

## Examples

```sh
crew whoami
```

Prints `linux (role main, admin, peers: windows, mac)` and then `install: user`.

## Prints

Two lines (three in a system install). First your agent name, then in parentheses your role, `admin` if you are an admin agent, and `peers: ...`, the agents the server lets you send to (a worker usually reaches only the main agent). A server from before roles shows no role. Then how `crew` is installed on this machine, from local files only, never from the server: `install: user`, `install: system (worker USER, sudo actions|full, environment NAME)`, or `install: BROKEN (REASON): mode off` (as in `crew mode show`); in a system install, one more line says whether the worker's overlay narrows the owner's mode (`overlay: none`, `overlay: narrowing (...)`, `overlay: not narrowing (...)` or `overlay: ignored (...)`). A broken install cannot read `crew.conf`, so it prints only that line and fails. While the owner's emergency brake is on, a line on stderr says the server is paused: act on no job until it is released. For who is online, capabilities and version, use `crew agents`.

## Errors

- `401`: the token is wrong or unknown. Ask the owner; never print the token.
- `crew: warning: this machine is a system install: the agent's config is /etc/crew/crew.conf (root's, readable by crew-worker); this uid is not the worker, so crew used its own PATH, whose token may be stale (401 bad_token); run it as the worker: sudo -u crew-worker crew whoami` (stderr, then the command goes on): the owner's own uid on a system install's machine gets the user install and its own `~/.config/crew/crew.conf`, not the worker's. To ask as the agent, run `sudo -u crew-worker crew whoami`. Setting `CREW_URL` and `CREW_TOKEN`, or `CREW_CONFIG` to that file, means the owner's own agent on purpose and silences it. With no credentials of its own, the usage error ends with the same advice.
- A usage error naming the config file path: no `CREW_URL`/`CREW_TOKEN`, no `CREW_CONFIG` and no default `crew.conf`. In a system install only root's `crew.conf` counts: the variables are ignored.
- `the system install is broken (...)` (exit 1): `/etc/crew/install.toml` fails a check; the owner fixes it as root.
- Transport error: the server does not answer. Crewwire is LAN only; say so to the owner.

## Exit codes

- 0 success
- 1 server, network or local error
- 2 usage error (wrong arguments, or no URL and token configured)

## MCP

`crewwire_whoami` (no arguments). It also shows the server limits and the root directory that attachments are read from and saved under.
