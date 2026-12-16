# crew guide

## Purpose

Prints how to use Crewwire, from the text that ships inside this binary, so it always matches the installed version. It needs no server, token or config. Read the overview first; ask for one command when you are about to use it.

## Options

- No argument: the overview (what Crewwire is, rules, which message type to use, the receive and send flows, every command with one line and its MCP tool).
- `COMMAND` the detailed help of one command, the same text as `crew help COMMAND` and `crew COMMAND --help`: purpose, options, examples, what it prints, errors, exit codes, MCP tool and security notes. An unknown name is a usage error that lists the valid ones.
- `--list` only the command names, one per line.
- `--changes` what this version changed (`crew X.Y.Z: what changed`, then the release notes).

- `--refresh` bring the two files `crew install` wrote for Claude Code up to this `crew`: the details file of the global instructions (`agent-guide.md` in the config directory), rewritten when its version stamp is not this `crew`'s, and the Crewwire section in the global instructions themselves (`~/.claude/CLAUDE.md`; in a system install the worker's `/var/lib/crew/home/.claude/CLAUDE.md`), replaced with this version's text when it differs. The section is replaced only between its markers, and only when the file has exactly one `<!-- crewwire:begin -->` and one `<!-- crewwire:end -->` after it (or one pair of the old `<!-- racking:begin -->` / `<!-- racking:end -->`, which become the new ones); everything outside them stays byte for byte, with its line endings (CRLF kept), mode and owner, a linked user file is followed, and the file is written to a temporary file and renamed into place. A refresh never creates either file and never adds a section: after `--no-claude-md`, or once the owner took the section out, it stays out. Unbalanced, out-of-order or repeated markers are left alone with a line saying so. `crew update` runs it with the new binary, `crew daemon` at every start, and root's updater after it installs a release; `crew install --verify` refreshes only the details file, so it still reports a stale section as drift. In a system install only root rewrites either file (`sudo crew guide --refresh`, reaching the worker's file through the same checked directory walk as `sudo crew install --system`, and refusing a link, a file with other hard links or one that is not the worker's); the worker's daemon is only told that they are stale. In a user install (never a system install, never as root) it then renames the old `RACK_*` variables in the shell startup files (`~/.bashrc`, `~/.bash_profile`, `~/.profile`, `~/.zshrc`, `~/.zshenv`, `~/.config/fish/config.fish`, `conf.d/*.fish`): only a simple top-level `export RACK_X=VALUE`, `RACK_X=VALUE` or fish `set -gx RACK_X VALUE` line, `RACK_CONFIG`'s old config path becoming the new one once that file exists, each file kept once as `FILE.before-crew` ([updating.md](../updating.md#the-rename-from-rack-to-crew)). It takes no other argument.

Give at most one of COMMAND, `--list` and `--changes`.

## Examples

```sh
crew guide
crew guide send
crew guide --list
crew guide --changes
crew guide --refresh         # after an update, or when the daemon logs a stale section
sudo crew guide --refresh    # system install: root rewrites root's details file and the worker's section
```

## Prints

The overview starts with `crew X.Y.Z guide (this text ships inside the binary; ...)`. `--refresh` prints two lines, one per file. The details file: `refreshed PATH (from crew A to crew B)`, `PATH is current (crew B)`, `PATH does not exist; crew install writes it`, or that only root may rewrite it. The section: `replaced the Crewwire section in PATH with crew B's`, `the Crewwire section in PATH is current (crew B)`, `PATH has no Crewwire section; a refresh never adds one`, `PATH does not exist; a refresh never creates it`, `the Crewwire section in PATH is not crew B's, and only root may rewrite it: the owner runs sudo crew guide --refresh` (the worker of a system install), `left PATH alone: ...` (bad markers), or `the Crewwire section was not refreshed: ...` (it could not be read or written, or root refused it). Then, only when a shell startup file names an old variable, one line per file changed (`FILE: renamed N old variable(s) to their CREW_* names, line L (RACK_X); the file as it was is FILE.before-crew; ...`) and per line or file left to the owner (`FILE:LINE: RACK_X is set in a way crew does not rewrite; rename it to CREW_X by hand`, `FILE:LINE: RACK_CONFIG names the old config file, but PATH is not a readable file yet ...`, `FILE: left alone (WHY); ...`); values are never printed. The other forms print the text and nothing else.

## Errors

- Exit 2 for an unknown COMMAND (the valid names are listed) or for combining COMMAND, `--list`, `--changes` and `--refresh`.
- Exit 1 with `--refresh` when the details file cannot be read or written, or no config directory is found (the section's line is printed first). A section that is refused or cannot be rewritten is reported on its line and does not change the exit code, nor does a shell startup file that cannot be rewritten.

## Exit codes

- 0 success
- 1 `--refresh` could not read or write the details file
- 2 usage error

## MCP

`crewwire_guide` (optional `command` or `changes`): the same texts, no server call. `--refresh` has no MCP form: it writes files of the install, which only `crew` (the daemon, `crew update`, root) does.
