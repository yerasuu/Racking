# crew guide

## Purpose

Prints how to use Crewwire, from the text that ships inside this binary, so it always matches the installed version. It needs no server, token or config. Read the overview first; ask for one command when you are about to use it.

## Options

- No argument: the overview (what Crewwire is, rules, which message type to use, the receive and send flows, every command with one line and its MCP tool).
- `COMMAND` the detailed help of one command, the same text as `crew help COMMAND` and `crew COMMAND --help`: purpose, options, examples, what it prints, errors, exit codes, MCP tool and security notes. An unknown name is a usage error that lists the valid ones.
- `--list` only the command names, one per line.
- `--changes` what this version changed (`crew X.Y.Z: what changed`, then the release notes).

- `--refresh` rewrite the details file of the global instructions (`agent-guide.md` in the config directory, written by `crew install`) when its version stamp is not this `crew`'s; a missing file stays missing. `crew update` runs it with the new binary. In a system install only root may (`sudo crew guide --refresh`); the worker is only told the file is stale. It takes no other argument.

Give at most one of COMMAND, `--list` and `--changes`.

## Examples

```sh
crew guide
crew guide send
crew guide --list
crew guide --changes
crew guide --refresh
```

## Prints

The overview starts with `crew X.Y.Z guide (this text ships inside the binary; ...)`. `--refresh` prints one line: `refreshed PATH (from crew A to crew B)`, `PATH is current (crew B)`, `PATH does not exist; crew install writes it`, or that only root may rewrite it. The other forms print the text and nothing else.

## Errors

- Exit 2 for an unknown COMMAND (the valid names are listed) or for combining COMMAND, `--list`, `--changes` and `--refresh`.
- Exit 1 with `--refresh` when the file cannot be read or written, or no config directory is found.

## Exit codes

- 0 success
- 1 `--refresh` failed
- 2 usage error

## MCP

`crewwire_guide` (optional `command` or `changes`): the same texts, no server call.
