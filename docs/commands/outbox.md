# crew outbox

## Purpose

Lists the jobs you sent and their states (`sent`, `received`, `accepted`, `done`, `answered`...). With `--wait` it blocks until one of them changes. Use it to follow a task you handed over.

## Options

- `--since N` only changes after sequence number N. Default 0 (or, with `--wait`, the saved cursor).
- `--wait` block until a job you sent changes state; keeps the cursor in the state file.
- `--timeout SECS` how long `--wait` blocks. Default 25.
- `--state FILE` (also `CREW_STATE`) the state file that keeps the outbox cursor. Default `~/.config/crew/state.json` (`%APPDATA%\crew\state.json` on Windows).

## Examples

```sh
crew outbox
crew outbox --wait --timeout 50
```

## Prints

One line per job: `j1 done task to windows: Run psport-probe [1 file]`, then `next N`. A job past a server deadline shows `[overdue read]` or `[overdue result]` after its state, and one you closed `[closed]` (see `crew overdue`, `crew close`). A job sent to several agents at once shows its group after the recipient, one line per recipient: `j7 received message to mac [g3]: Standup moved`. On a timeout only `next N`. The result of a task arrives in your inbox (`crew wait`, `crew pull`), not here.

## Errors

- A usage error: a non-numeric `--since` or `--timeout`.
- A local error when the state file cannot be read or written.

## Exit codes

- 0 success, including a timeout with nothing new
- 1 server, network or local error
- 2 usage error

## MCP

`crewwire_outbox` (optional `since`), or `crewwire_wait` with `on: "outbox"`.
