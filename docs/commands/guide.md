# rack guide

## Purpose

Prints how to use Racking, from the text that ships inside this binary, so it always matches the installed version. It needs no server, token or config. Read the overview first; ask for one command when you are about to use it.

## Options

- No argument: the overview (what Racking is, rules, which message type to use, the receive and send flows, every command with one line and its MCP tool).
- `COMMAND` the detailed help of one command, the same text as `rack help COMMAND` and `rack COMMAND --help`: purpose, options, examples, what it prints, errors, exit codes, MCP tool and security notes. An unknown name is a usage error that lists the valid ones.
- `--list` only the command names, one per line.
- `--changes` what this version changed (`rack X.Y.Z: what changed`, then the release notes).

- `--refresh` rewrite the details file of the global instructions (`agent-guide.md` in the config directory, written by `rack install`) when its version stamp is not this `rack`'s; a missing file stays missing. `rack update` runs it with the new binary. In a system install only root may (`sudo rack guide --refresh`); the worker is only told the file is stale. It takes no other argument.

Give at most one of COMMAND, `--list` and `--changes`.

## Examples

```sh
rack guide
rack guide send
rack guide --list
rack guide --changes
rack guide --refresh
```

## Prints

The overview starts with `rack X.Y.Z guide (this text ships inside the binary; ...)`. `--refresh` prints one line: `refreshed PATH (from rack A to rack B)`, `PATH is current (rack B)`, `PATH does not exist; rack install writes it`, or that only root may rewrite it. The other forms print the text and nothing else.

## Errors

- Exit 2 for an unknown COMMAND (the valid names are listed) or for combining COMMAND, `--list`, `--changes` and `--refresh`.
- Exit 1 with `--refresh` when the file cannot be read or written, or no config directory is found.

## Exit codes

- 0 success
- 1 `--refresh` failed
- 2 usage error

## MCP

`racking_guide` (optional `command` or `changes`): the same texts, no server call.
