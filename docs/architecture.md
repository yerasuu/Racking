# Architecture (developer note)

Internal note for people changing the code; not a command, so it is not in `crew guide`. Where files live and who must own them is in [layout.md](layout.md); the wire protocol in [protocol.md](protocol.md).

## Crates

| Crate | What it is |
|---|---|
| `crates/crewwire-server` | The HTTP server (lib + `crewwire-server` binary): jobs, agents, links, uploads, the release store. Runs on Unix. |
| `crates/crew` | The client: a library (`crew::...`, also used by `crewwire-mcp`) and the `crew` binary. Runs on Linux, macOS and Windows. |
| `crates/crewwire-mcp` | An MCP stdio server over `crew::client`; stdout is the protocol, logs go to stderr. |

## `crew`: the library (`src/lib.rs`)

| Module | Purpose |
|---|---|
| `client.rs` | Blocking HTTP client over the Crewwire API, errors (`CrewError`) and job types. |
| `config.rs` | The server URL and token (`CREW_URL`, `CREW_TOKEN`, `crew.conf`) and the daemon switches, from the `Layout`. |
| `layout.rs`, `layout/facts.rs`, `layout/system.rs` | Where every file is and who must own it: user, system or broken install ([layout.md](layout.md)). |
| `platform/` | Everything that differs per operating system (below). |
| `policy/mod.rs` | The worker's local policy: loading, validation, profiles. |
| `policy/decide.rs` | Whether a job may start a profile (`crew policy decide`). |
| `policy/hook/mod.rs` | The `PreToolUse` hook's decision: verdicts, layers per mode, the truth-table tests. |
| `policy/hook/settings.rs` | `settings_for`: the `--settings` file that registers the hook. |
| `policy/hook/shape.rs` | The shape of a hook input and the field helpers shared with the limits. |
| `policy/hook/background.rs`, `policy/hook/unasked.rs` | The unattended child's layer (`CREW_UNATTENDED=1`): no background forms, no `crew say`, `notify` or `report` nobody asked for. |
| `policy/hook/attribution.rs` | The unattended child's audit attribution: its turn and job ids (`CREW_TURN`, `CREW_JOBS`, or the daemon's current-turn file for a later turn of the same child) and the short SHA-256 of a Bash command. |
| `policy/protected/mod.rs` | The protected set of `auto`: its places (`Sources`, built by `Layout::protected_sources`, with a system install's `SystemPlaces`), file and search checks, hard links, path spellings. |
| `policy/protected/command.rs` | The Bash tripwire: command lines scanned for protected names, `sudo` (and what a `full` grant still refuses) and the owner's `crew` subcommands. |
| `policy/protected/rules.rs` | Files protected by what they are: instruction files, Claude Code settings and hooks, sudoers and polkit. |
| `policy/limits.rs` | The owner's limits stacked on any mode. |
| `policy/mode.rs` | `mode.json`: read, plan, write, and the writers' lock. |
| `policy/mode_store.rs` | `ModeStore`: which mode files an install has and who may write them (the system install's root `mode.json` and the worker's narrowing overlay). |
| `policy/journal.rs` | The active profile, the audit log and `append_bounded`, the rotated append-only JSON-lines writer the turn records share. |
| `policy/paths.rs`, `policy/glob.rs`, `policy/shell.rs` | Resolved paths, anchored patterns, a plain-argv reader of Bash commands. |
| `policy/root.rs` | Root actions: their definitions and argument checks. |
| `root.rs` | Runs one root action through `sudo -n`. |
| `ask.rs`, `history.rs`, `needs.rs`, `receipts.rs`, `text.rs`, `upload.rs` | Shared by `crew` and `crewwire-mcp`: ask-and-wait, threads and search, capability checks, receipts, one-line job text, chunked uploads. |
| `tar/` | A strict ustar reader and a deterministic writer for folder attachments. |
| `guide.rs`, `release.rs`, `out.rs` | Embedded help (`COMMANDS`) and the version-stamped details file of the global instructions (`details`, `refresh_details`, used by `crew guide --refresh`, `crew update`, `crew daemon` and `crew install --verify`; the Crewwire section in the global instructions is refreshed beside it by `install/refresh.rs`, except in `--verify`), the release-notes gate, stdout that survives a closed pipe. |

## `crew`: the binary (`src/main.rs`)

`main.rs` holds the entry point, `USAGE`, the option parser (`Opts`) and the dispatch; each command is a function in one of the `commands/` modules, which are glue over the modules below them.

| Module | Purpose |
|---|---|
| `commands/agents.rs` | `whoami`, `agents`, `about`, `capabilities`, `admin`. |
| `commands/send.rs` | `send`, `say`, `notify`, `ask`, `report`. |
| `commands/inbox.rs` | `inbox`, `wait`, `outbox`, `pull`, and the listing lines. |
| `commands/jobs.rs` | `show`, `thread`, `search`, `accept`, `reject`, `result`, `overdue`, `close`. |
| `commands/attachments.rs` | `attach`, `get-attachment`. |
| `commands/delivery.rs` | `watch`, `listen`, `daemon`, `session`. |
| `commands/links.rs` | `link`, `join`, `links`, `unlink`. |
| `commands/local.rs` | `mode`, `policy`, `root`: this machine's controls, no server needed. |
| `commands/binary.rs` | `update` (refused in a system install but `--check` and `--show-key`), `--set-key`, `publish`, `root-update`. |
| `root_update/` | `crew root-update`, root's updater of a system install (task #131): the worker's request read through the checked walk (`request.rs`), the backoff record in `/var/lib/crew-update` (`backoff.rs`), the pure `decide`, `update::update_as_root` and the restart of the daemon through the `Runner`. |
| `commands/install.rs` | `install`: `--user` and `--system`, their options and refusals. |
| `mode_cmd/`, `policy_cmd.rs`, `root_cmd.rs` | The work behind `crew mode` (`narrow.rs`: `crew mode narrow` and the worker's overlay), `crew policy` (`Files`) and `crew root`. |
| `pairing.rs` | Pairing codes, fingerprints, the terminal confirmation, writing `crew.conf`. |
| `daemon/` | `crew daemon`: the spool, the hand-off to a session, desktop notifications, the service manager (`service.rs`: `sd_notify` and the exit codes), the stop on SIGTERM or SIGINT (`shutdown.rs`: the signal count and the drain's decision; `Handoff::shut_down` stops the child through `ChildSlot::stop` and settles its jobs), the updates the server announces (`autoupdate.rs`: applied with `update::update_at` when the owner opted in, then the same drain and a restart; in a system install only a request for `crew root-update`); `daemon/child/` its own `claude` child (caps, the limit matcher in `limit.rs`, the pinned instruction files in `trust.rs`, what a job costs in `plan.rs`: level 0 without a model, the plan by kind of job, escalation, the appended system prompt; the evidence of each turn in `record.rs`: `turns.jsonl`, the bounded raw stream `turns/t<N>.jsonl` and the current-turn file); `daemon/status.rs` the read-only `crew daemon --status` and `daemon-status.json` (start, last error). |
| `session.rs`, `listen.rs`, `watch.rs` | The session registry, a session's inbox, the watch loop. |
| `install/` | `crew install`: the pure plan, the executors (`Real`, `DryRun`, `Recorder`) and the file writes (`mod.rs`, `files.rs`, `json.rs`); the system install (`system.rs`, `accounts.rs`; `updater.rs`: the key, root's directory and the units of the root updater), the Crewwire section of the global `CLAUDE.md` (`claude_md.rs`: pure edits between the markers, a refresh that replaces only one well-formed section, and root's descriptor-checked walk into the worker's home; `refresh.rs`: which file `crew guide --refresh` and the daemon refresh, and who may write it) and the `Runner` every other program goes through (`runner.rs`). |
| `pull.rs`, `state.rs`, `update/` | Jobs to `kb` entries, local cursors, `crew update` (`update/verify.rs`: the owner's minisign signature against the pinned `update.pub`, decision #128; `update_as_root`: the same machinery in the root updater's mode, `--version` run as the worker through `platform::run_as`). |

A new command needs its dispatch arm and `USAGE` line in `main.rs`, its function in a `commands/` module (a `pub(crate) fn` named after the command; `update` is `self_update`), its `COMMANDS` entry and `docs/commands/<name>.md`; `guide.rs`'s tests read `main.rs` and every file of `commands/` to check all of it.

## The platform layer

`crates/crew/src/platform/` is the only place that asks which operating system `crew` is built for:

- `mod.rs` declares every operation once, documented, as a wrapper or a constant, and selects the implementation with one `cfg` each: `#[cfg(unix)] #[path = "unix.rs"] mod imp;` and the same for `windows.rs`.
- `unix.rs` is Linux and macOS. Where they differ it uses `target_os` inside the file: `/proc` (parent process, command line, the uid behind `/etc/passwd`) is Linux only, so macOS gets the fallback it always had (no process walk, `kill -0` for liveness, its own parent pid); the notifier is `notify-send` on Linux and `osascript` on macOS; macOS folds case in the protected set.
- `windows.rs` implements the same signatures. Where Windows has no implementation yet, it keeps what `crew` always did there: no owner or mode checks, no process tree (`--pid` asked for), every process alive, no `crew root` (the caller prints `root_cmd::WINDOWS`), the console instead of `/dev/tty`, a PowerShell toast, the inbox as a named pipe opened as a file.

What it covers: private files and directories (`private_mode`, `private_dir_mode`, `set_mode`), file owner and mode (`file_uid`, `file_mode`, `FILE_MODES`, `is_executable`, `hard_link_id`, `file_id`, `give_to`), `sync_dir`, the current user (`effective_uid`, `own_passwd`), processes (`parent_pid`, `process_args`, `own_parent`, `process_alive`, `terminate`, `low_priority_command`), process groups (`own_process_group`, `signal_group`, `group_alive`, `group_guard`, the guard staying the safety net for a daemon killed by SIGKILL), stop signals (`shutdown_flag`: SIGTERM and SIGINT set a flag through `signal-hook`, a Unix-only dependency, so `crew` itself keeps `unsafe` forbidden; on Windows a flag nothing sets, since std has no Ctrl-C handler without `unsafe`), the service manager (`notify_service`, `sd_notify` by hand), the terminal (`open_terminal`), the notifier (`NOTIFIER`, `NOTIFIER_NAME`, `notifier_command`), the session inbox (`InboxConn`, `connect_inbox`, `inbox_alive`, `usable_socket`, `INBOX_NEEDS_TOKEN`), and facts the callers branch on (`CONFIG_BASE`, `HOME_VAR`, `WINDOWS_PATHS`, `FOLDS_CASE`, `ROOT_ACTIONS`, `RUNNING_EXE_LOCKED`). Locks need nothing of their own: `File::try_lock` is the same on every system, and the lock files are created through `private_mode`.

Rules:

- No `cfg` that names the system (`unix`, `windows`, `target_os`...) and no `std::os::unix` or `std::os::windows` outside `platform/`. A caller that needs a new difference adds a function (or constant) to `mod.rs`, `unix.rs` and `windows.rs` with the same signature and calls it.
- Unit tests that need one system (a symlink, a mode bit, a Unix socket) may keep their `cfg` inside their file's `mod tests`, next to the code they test; tests of the platform functions themselves live in `unix.rs` and `windows.rs`. Integration tests in `crates/crew/tests/` may gate a whole file (`#![cfg(unix)]`).
- `cfg!(debug_assertions)` (the `CREW_TEST_ROOT` switch in `layout/facts.rs`) is a build profile, not a system, and stays where it is.

Adding a Windows implementation of something that is a no-op today: write it in `windows.rs` behind the existing signature (a new crate for Windows APIs is a dependency decision for the owner), keep the Unix behaviour unchanged, add tests under `#[cfg(test)]` in `windows.rs`, check the build with `cargo clippy -p crewwire-cli --target x86_64-pc-windows-gnu --lib --bins -- -D warnings`, and update SECURITY.md where it says Windows is not covered. It changes behaviour on Windows, so it gets its own task and release note.

## The grep gates

- `crates/crew/tests/layout_gate.rs`: only `layout.rs` and `config.rs` find the config directory or read the path variables, and the protected set reads nothing itself ([layout.md](layout.md#the-gates)).
- `crates/crew/tests/mode_gate.rs`: only `layout.rs`, `policy/mode.rs` and `policy/mode_store.rs` name the mode files or read, write and lock them ([layout.md](layout.md#the-gates)).
- `crates/crew/tests/platform_gate.rs`: no OS `cfg` or `std::os::{unix,windows}` outside `platform/` (each file's `mod tests` excepted), its `ALLOWED` list is empty, and `platform/mod.rs` selects exactly one file per system.
- `crates/crew/src/guide.rs` tests: every command in `USAGE` and the dispatch has a `COMMANDS` entry and a complete help file, and every option a command parses is in its help.

## Tests never touch the real machine's files

- `crew`'s files: tests pass a temporary directory (`Layout::user_in(dir)`, `Files::in_dir`, `Fixture` in `policy::tests`), or set `XDG_CONFIG_HOME`/`HOME` for the processes they spawn; nothing reads `~/.config/crew`.
- The system install: unit tests use the in-memory `Facts` (`layout::system::tests::Fake`), and `.cargo/config.toml` points `CREW_TEST_ROOT` at a directory that does not exist, so every debug binary a test starts resolves the user install whatever `/etc/crew` holds ([layout.md](layout.md#tests-and-crew_test_root)).
- External programs are fakes on `PATH` or in a temp directory: `kb` for `crew pull`, `sudo` for root actions (`root::tests::FakeSudo`), `crew` scripts for `crew update`. No test runs `claude`, a real `sudo` or the real board.
