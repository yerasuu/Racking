# Layout: where rack keeps its files (developer note)

Internal note for people changing `rack` or `racking-mcp`; not a command, so it is not in `rack guide`. Background: decisions #101 and #103 (two install modes). This is phase 1: only the user install exists, and it behaves exactly as before `Layout`.

## What it is

`rack::layout::Layout` (`crates/rack/src/layout.rs`) answers two questions for the whole process: where each file is, and who must own the files the worker obeys. It is resolved once, by `Layout::user()` at the top of `rack`'s `run` and in `racking-mcp`'s startup, and passed down. No other module finds the config directory or reads a path variable.

- `install()`: `Install::User`. `sudo()`: `Sudo::Actions` (only the owner's root actions, decision #100). Neither carries logic yet.
- `policy_dir()`, `state_dir()`: the owner's files and the worker's own files. In the user install both are the config directory.
- `owner_writes()`: the `Trust` rule for files the owner writes for the worker; `Trust::check(path)` gives the problem `rack policy check` lists. `Trust::OwnerPrivate` refuses any group or other bit on Unix and checks nothing on Windows.
- `env_overrides()`: whether the path variables below were honoured (true for `Layout::user()`).
- One accessor per file: `policy_file()`, `mode_file()`, `mode_lock()`, `rack_conf()`, `rack_config()` (`RACK_CONFIG`), `state_file(--state)`, `audit_log()`, `active_file()`, `spool_dir()`, `sessions_dir()`, `daemon_lock()`, `notified_file()`, and `Layout::watch_lock(state_file)`, which follows the state file rather than the directory. The file names are constants in the same module.
- `Layout::user_in(dir)`: every file in `dir`, no environment override; used by `rack join --config-dir DIR`, and by tests that want an explicit directory.

A missing config directory (no `HOME`, no `APPDATA`) does not fail resolution: each accessor that needs it fails with `cannot find a config directory; pass --state FILE`, so `rack update`, `rack --version` and `rack guide` still work.

## The user install

The config directory is `$XDG_CONFIG_HOME/rack` (an absolute value only), else `$HOME/.config/rack` on Unix, `%APPDATA%\rack` on Windows. On top of it:

| Variable | Effect |
|---|---|
| `RACK_POLICY` | the policy file, when non-empty and absolute; ignored otherwise |
| `RACK_STATE` | the state file, below `--state FILE` |
| `RACK_CONFIG` | a `rack.conf` read before the default one; `rack join --resume` also treats it as set when empty |
| `RACK_URL`, `RACK_TOKEN` | credentials, read by `rack::config`, above any file |

Some code still builds paths from a directory it is given (`Files` in `policy_cmd.rs`, `session::register`, the daemon's hand-off context, `protected::Sources`): their callers get that directory from the `Layout`, and their unit tests pass a temporary one.

## The gate

`crates/rack/tests/layout_gate.rs` scans `crates/rack/src` and `crates/racking-mcp/src` and fails on `default_dir(`, `"RACK_POLICY"`, `"RACK_STATE"`, `"RACK_CONFIG"`, `"XDG_CONFIG_HOME"` or `"APPDATA"` outside `layout.rs` and `config.rs`, skipping comments and each file's `mod tests`. Its short `ALLOWED` list names the exceptions and why: the job-environment deny list in `policy/mod.rs`, and the protected set in `policy/protected.rs`, which moves onto `Layout` in a later phase. A new file location goes into `Layout`, not next to its first user.
