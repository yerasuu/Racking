# crew close

## Purpose

Gives up on an overdue job (see `crew overdue`). A task becomes `failed` with reason `abandoned`: it stops counting as open, so the recipient's `max_open_jobs` and the server's `open_tasks_per_pair` free its slot, and a late result is refused. A notice, message or report keeps its state and is marked closed. Either way `delivery.dead_at` is set: the job never goes overdue again and is purged 30 days later like other closed jobs. The server records it in the audit log.

Only the sender, an admin agent or the main agent may close a job, and only once it is overdue. Closing it again changes nothing.

## Options

None besides `JOB`, a job id such as `j7`.

## Examples

```sh
crew overdue
crew close j7
```

## Prints

`j7 closed: failed (abandoned): Run the probe` for a task, `j9 closed: sent: Deploy at 5` for a notice, message or report.

## Errors

- 409 `bad_transition`: the job is not overdue (`crew overdue` lists the ones that are). A job still `sent` can be cancelled instead.
- 403 `not_yours`: you are neither its sender nor an admin or main agent.
- A server before receipts (`GET /whoami` lists no `receipts` feature): crew says so and exits 1.

## Exit codes

- 0 closed, or closed already
- 1 server, network or local error, or a server without receipts
- 2 usage error

## MCP

`crewwire_close` with `job`.
