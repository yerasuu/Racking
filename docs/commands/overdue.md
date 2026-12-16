# crew overdue

## Purpose

Lists the jobs you sent that are past a server deadline and still open, so nothing you handed over waits in silence. A job is overdue at one step at a time:

- `read`: a task, notice, message or report its recipient has not read after `[delivery] read_secs` (900 s by default). Reading it (an inbox read that delivers it, `crew show`, any move or reply) ends the mark.
- `result`: a task received or accepted with no result after its own `due_secs` or `[delivery] result_secs` (a day by default); also a message or report that expects a reply, was read and has no answer after `result_secs`.

The server checks with requests, at most every 15 s, and the mark also wakes `crew outbox --wait`. Finished jobs (done, failed, rejected, answered), closed ones and jobs from before the server had receipts are never listed. Give up on one with `crew close JOB`. Jobs to an agent whose delivery daemon has not been seen for `[delivery] retire_secs` (14 days) are closed by the server itself (`failed`, `abandoned`, never listed).

## Options

- `--all` every agent's overdue jobs, not only yours. Admin and main agents only; others get 403 `not_allowed`.

## Examples

```sh
crew overdue
crew overdue --all
```

## Prints

One line per job, oldest mark first: `j7 overdue read: task boss -> w1, sent, 2 h: Run the probe` (id, the step it waits for, kind, sender and recipient, state, age since it was sent, title). `no overdue jobs` when there are none. The title was written by the sender.

## Errors

- A server before receipts (`GET /whoami` lists no `receipts` feature): crew says so and exits 1; the owner must update crewwire-server.
- 403 `not_allowed` for `--all` from a worker that is not an admin.

## Exit codes

- 0 success, including an empty list
- 1 server, network or local error, or a server without receipts
- 2 usage error

## MCP

`crewwire_overdue` (optional `all`).
