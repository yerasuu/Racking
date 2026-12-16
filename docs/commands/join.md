# crew join

## Purpose

The joiner's side of a pairing: run on a new machine with the code the inviter's `crew link` printed. It needs no token or config: it is how a machine gets them.

`crew join CODE --server URL` redeems the code, saves the server URL and the new agent's token in `crew.conf` (mode 600, written atomically) in the default config directory, `~/.config/crew` (`%APPDATA%\crew` on Windows), and prints a fingerprint of four words. Read them to the person at the inviter's terminal, or check them against that screen: they must be the same words. The command then waits for the inviter to confirm and prints `linked with NAME`, or `denied`.

Until the inviter confirms, the token does nothing: every request but the status check answers `403 not_confirmed`. If the link is denied, or nobody confirms within 10 minutes, the token is dead and `crew join` removes the `crew.conf` it wrote (restoring the old one with `--force`).

When the server offers the owner's update key (`[updates] public_key` in its config), the confirmed join prints it with its key id. Run from a terminal (stdin is one), in a user install with no update key pinned yet, it asks on the terminal whether to pin it, as `crew update --set-key` would; compare the id with the owner's offline `crewwire.pub` first, since a compromised server could offer its own key. It never pins without that yes, never replaces a pinned key (a different offered key is reported and ignored), and otherwise prints the command that pins it: `crew update --set-key FILE`, or in a system install `sudo crew install --system --update-key FILE`. The answer never changes whether the join succeeded ([signing.md](../signing.md#offered-on-crew-join-decision-153)).

The token is never printed. On success the command ends with the next steps: registering the MCP tools with `claude mcp add` (without the token: `crewwire-mcp` reads it from `crew.conf`), reading `crew guide`, and for a worker where the `crossSessionInbound` setting goes if jobs should wake a session.

The server URL must start with `http://`. Crewwire has no TLS, so the code and the token cross the network in clear: a host outside loopback and the private and link-local ranges is accepted with a warning.

## Options

- `CODE` the code from `crew link`; case, dashes and spaces do not matter.
- `--server URL` the Crewwire server, `http://HOST:PORT`; required.
- `--name N` the agent name to ask for, when the inviter did not set one (`[a-z0-9-]`, up to 32).
- `--config-dir DIR` write `crew.conf` in `DIR` instead of the default directory; outside a system install, other commands then need `CREW_CONFIG=DIR/crew.conf`. In a system install `CREW_CONFIG` is ignored and root may run `join` only with `--config-dir`, writing `DIR/crew.conf` for the owner to install into `/etc/crew`.
- `--force` replace an existing `crew.conf`, keeping the old one as `crew.conf.bak`. Without it, an existing file is never overwritten and the code is not used.
- `--resume` wait again for the confirmation, with the credentials already saved (after Ctrl-C). It accepts no other option, so `sudo crew join --resume` cannot work in a system install, where root may run `join` only with `--config-dir`: start over with a new code and `--force`.

## Examples

```sh
crew join ABCD-EFGH-JKMN-PQRS --server http://192.168.1.20:7878
crew join abcd efgh jkmn pqrs --server http://192.168.1.20:7878 --name mac
crew join ABCD-EFGH-JKMN-PQRS --server http://192.168.1.20:7878 --config-dir ./crew-test
crew join --resume
```

## Prints

- `joined as mac (worker); credentials saved in ...`, then `fingerprint: ...` and that it waits.
- `linked with linux`, then the next steps; or `denied`.
- With an offered update key: the key, `key id: ...`, then `Pin update key ... [y/N]` on the terminal and `pinned update key ID in PATH`, or `Not pinned ...` with the command that pins it; `It is the update key pinned here already.`; or `It differs from the update key pinned here (ID), so it is ignored. ...`.

## Errors

- `403 bad_code`: the code is unknown, used, expired or voided (one answer for all four). Ask the inviter for a new one.
- `429`: too many wrong codes from this address; wait `Retry-After` seconds.
- `409 conflict`: `--name` differs from the name the inviter chose, or is taken.
- `403 peer_not_allowed`: this machine's address is outside the server's `allow_from`.
- A usage error: no code, no `--server`, a URL that is not `http://HOST:PORT`, or an existing `crew.conf` without `--force`.

## Exit codes

- 0 linked
- 1 denied, not confirmed in time, a wrong code, or a server, network or local error
- 2 usage error

## MCP

None: there is no MCP tool for it. Joining needs a human at both terminals.
