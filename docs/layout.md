# Layout: where crew keeps its files (developer note)

Internal note for people changing `crew` or `crewwire-mcp`; not a command, so it is not in `crew guide`. Background: decisions #101 and #103 (two install modes). Phase 1 introduced `Layout` with the user install only; phase 2 lets `crew` resolve and check a system install; phase 3 gives the mode a `ModeStore`: in a system install the owner's root-owned `mode.json` plus the worker's narrowing overlay (below); phase 4 derives the protected set of `auto` and the sudo grant from the `Layout` (below); phase 6 (this state) installs it with `crew install --system` (below).

## What it is

`crew::layout::Layout` (`crates/crew/src/layout.rs`, with `layout/facts.rs` and `layout/system.rs`) answers two questions for the whole process: where each file is, and who must own the files the worker obeys. It is resolved once, by `Layout::resolve()` at the top of `crew`'s `run` and in `crewwire-mcp`'s startup, and passed down. No other module finds the config directory, reads a path variable or decides the install.

- `install()`: `Install::User`, `Install::System` or `Install::Broken` (below). `sudo()`: `Sudo::Actions` (only the owner's root actions, decision #100) or `Sudo::Full`; only `full` lets `sudo` through the protected set in `auto` (below) and drops the static `sudo` deny of `crew policy settings`. `sudo_refused()`: why a system install's `full` was cut to actions. `broken_reason()`.
- `install_line()`: the `install:` line of `crew mode show` and `crew whoami`, from local files only.
- `policy_dir()`: the owner's files (policy, `mode.json` and its lock, `crew.conf`). `state_dir()`: the worker's own files (audit log, active profile, spool, sessions, daemon lock and notified jobs, default state file). In the user install both are the config directory.
- `owner_writes()`: the `Trust` rule for the policy; `Trust::check(path)` gives the problem `crew policy check` lists, and `policy::load(path, state_dir, trust)` applies it. `Trust::OwnerPrivate` (user install) refuses any group or other bit on Unix and checks nothing on Windows. `Trust::Root` (system install) wants a regular file (not a link) owned by root that group and others may not write, in directories up to `/` that are root's and that group and others may not write; group read is allowed, since the worker reads its policy through its group.
- `env_overrides()`: whether the path and credential variables below are honoured: only by the user install from the environment, never by `Layout::user_in` or a system install.
- `dirs()`: `Dirs::OnDemand` (user install: callers create missing directories, as always) or `Dirs::Installed` (system and broken: only the installer creates them, as root with their owners). `Dirs::check(dir)` runs before every on-demand creation of a layout directory: the mode lock, the daemon lock, `crew session register`, `crew policy init`, `crew join` writing `crew.conf`, and `Files::locate` (everything it serves writes the audit log). In a system install a missing directory is an error that names the installer, so a `crew` run as root never makes one with root's owner.
- `mode_store()`: the `ModeStore` (`policy/mode_store.rs`), the only way to the mode files (below). `mode(now)`: the effective mode through it, except that a broken install is `off`; `mode_reading(now)` adds what the overlay did, for `crew mode show` and `crew whoami`.
- One accessor per file: `policy_file()`, `mode_file()`, `mode_lock()` (both read only by `mode_store()`), `crew_conf()`, `crew_config()` (`CREW_CONFIG`), `state_file(--state)`, `audit_log()`, `active_file()`, `spool_dir()`, `sessions_dir()`, `daemon_lock()`, `notified_file()`, `bin_dir()`, and `Layout::watch_lock(state_file)`, which follows the state file rather than the directory. The file names are constants in the same module.
- `worker_home()`: `<state_dir>/home` (`WORKER_HOME`) in a system install, the worker's `~` for the protected set and where its Claude Code config (`.claude/settings.json`, `.claude/hooks/`) lives; `None` in the user install.
- `protected_sources()`: the `protected::Sources` of the protected set of `auto`, the only place that reads the environment for it (`HOME`/`USERPROFILE` or the passwd entry, `APPDATA`, `CLAUDE_CONFIG_DIR`, the running binary). The user install's set is exactly the one before phase 4. A system install sets `~` to `worker_home()` whatever `HOME` says, ignores `CREW_CONFIG` and `APPDATA`, and adds `SystemPlaces`: the policy directory and `/etc/crew` (whole trees), the worker's files in the state directory that only `crew` writes (`limits.json`, the audit log and its rotations, `policy-active.json`, `spool`, `sessions`, `daemon.lock`, `daemon-notified.json`, `state.json`, the unattended child's `daemon-child.json`, `daemon-instructions.json`, `daemon-child-settings.json` and `daemon-child.ran`; not `home`), `crew*` entries of `/etc/sudoers.d`, `/etc/systemd/system`, `/usr/lib/systemd/system` and `/lib/systemd/system`, the installer's `/etc/sudoers.d/50-crew-worker` (`SYSTEM_SUDOERS`, whose name does not start with `crew`), the bare name `limits.json`, and `sudo()`. Under a test root both the prefixed and the real spellings are named. `Files::locate` keeps it, and the hook adds the policy's `[protected]` paths. A broken install has none (the hook denies everything anyway).
- `bin_dir()` is also where `crew policy settings` points the hook in a system install.
- `Layout::user()`: the user install whatever `/etc/crew` holds. `Layout::user_in(dir)`: every file in `dir`, no environment override; used by `crew join --config-dir DIR`, and by tests that want an explicit directory.

A missing config directory (no `HOME`, no `APPDATA`) does not fail resolution: each accessor that needs it fails with `cannot find a config directory; pass --state FILE`, so `crew update`, `crew --version` and `crew guide` still work.

## The user install

`/etc/crew/install.toml` does not exist, or names another uid as the worker, or this is Windows. The config directory is `$XDG_CONFIG_HOME/crew` (an absolute value only), else `$HOME/.config/crew` on Unix, `%APPDATA%\crew` on Windows. On top of it:

| Variable | Effect |
|---|---|
| `CREW_POLICY` | the policy file, when non-empty and absolute; ignored otherwise |
| `CREW_STATE` | the state file, below `--state FILE` |
| `CREW_CONFIG` | a `crew.conf` read before the default one; `crew join --resume` also treats it as set when empty |
| `CREW_URL`, `CREW_TOKEN` | credentials, read by `crew::config`, above any file |

Some code still builds paths from a directory it is given (`session::register`, the daemon's hand-off context): their callers get that directory from the `Layout`, and their unit tests pass a temporary one. `Files` (`policy_cmd.rs`) carries the policy, the state directory, the `ModeStore`, the trust rule and `Dirs`; tests build it with `Files::in_dir` (a user store, `ModeStore::user_in`).

## The system install

Resolved only on Unix (where `platform::FILE_MODES` holds: Windows files have no owner uid or mode bits for the checks below), from the fixed path `/etc/crew/install.toml` (never from a variable), and only when all of this holds:

1. The file is a regular file (not a link), owned by uid 0, not writable by group or others, and every directory above it up to `/` is root's and not writable by group or others.
2. It parses strictly (unknown keys refused):

   ```toml
   version = 1
   mode = "system"
   worker_user = "crew-worker"        # a-z, 0-9, _ and -, at most 32
   worker_uid = 990                   # never 0
   sudo = "actions"                   # or "full"
   environment = "rtx"                # required with sudo = "full": an entry of environments.toml
   installed_at = 2026-12-15T18:00:00Z
   installer_version = "0.3.0"
   # Optional, absolute, no `.` or `..`; policy_dir and state_dir must differ:
   policy_dir = "/etc/crew"
   state_dir = "/var/lib/crew"
   bin_dir = "/usr/local/bin"
   ```

3. The process's effective uid is `worker_uid`, or 0 (the owner's `sudo crew ...`). Any other uid, such as the owner's own main agent on the same machine, gets the user install: the system install is not theirs. That user install remembers the system one (`system_elsewhere()`: the worker's name, root's `crew.conf` and `bin_dir`), so the owner's uid is told rather than failing on its own stale `~/.config/crew/crew.conf` with a bare `401 bad_token`: when its credentials come from that default file (`config::credentials_from` reports it), `crew` prints `crew: warning: this machine is a system install: the agent's config is /etc/crew/crew.conf (root's, readable by crew-worker); this uid is not the worker, so crew used its own PATH, whose token may be stale (401 bad_token); run it as the worker: sudo -u crew-worker crew COMMAND` and goes on (its own main agent may really live there; `CREW_URL` and `CREW_TOKEN`, or `CREW_CONFIG` pointing at the file, silence it); with no credentials at all the usage error ends with the same advice; and `crew update` (not `--check`) run from the system install's `bin_dir` is refused (exit 2) with the root updater's way.

Then `policy_file()`, `mode_file()`, `mode_lock()` and `crew_conf()` are in `policy_dir`; the worker's files in `state_dir`; `owner_writes()` is `Trust::Root`; `env_overrides()` is false, so `CREW_POLICY`, `CREW_STATE`, `CREW_CONFIG`, `CREW_URL`, `CREW_TOKEN`, `XDG_CONFIG_HOME` and `APPDATA` are ignored (by `Layout` and by `config::credentials`); `--state FILE` still works, being an argument and not the environment.

`sudo = "full"` is honoured only if `/etc/crew/environments.toml` (same root-file checks) declares this machine under `environment` at resolution time:

```toml
[[environment]]
name = "rtx"
hostname = "rtx"                                # as the kernel reports it
machine_id = "0123456789abcdef0123456789abcdef" # /etc/machine-id
purpose = "disposable test bench"
expires = 2027-06-30                            # optional, a date: good through that day (UTC)
```

The hostname and the machine id must both match, and the entry must not have expired. Otherwise the grant degrades to `actions` (never the reverse) and `crew mode show` prints `sudo: full refused (REASON), so actions only`. The file is the owner's seat belt against granting full sudo on the wrong machine, not a barrier: whoever can write `/etc` is root already.

## The mode store

`crew::policy::mode_store::ModeStore`, from `Layout::mode_store()`, is the only reader and writer of the mode: the hook, `crew policy decide`, `crew root`, the daemon, `crew listen`, `crew mode` and `crew whoami` all go through it (`Files::mode`, `Layout::mode`). Its `writer()` says where a change goes.

- **User install** (`Writer::User`): `mode.json` in the config directory, read (`policy::mode::read`) and written (mode 600, under `mode.json.lock`) exactly as before phase 3. `crew mode narrow MODE` writes it too.
- **System install, read**: the owner's `mode.json` in `policy_dir()` counts only while it passes `Trust::Root` (a regular file owned by root, group and others cannot write it, root's directories above); missing or failing that, the mode is `off` with the reason. Then the worker's overlay, `limits.json` (`MODE_OVERLAY`) in `state_dir()`: `{"mode", "limits", "set_at"}`, unknown keys refused. It is read only when it is a regular file (not a link) owned by the worker uid of `install.toml`, that group and others cannot write, and still the same inode once opened; it is ignored as a whole (one warning on stderr per process, and `overlay: ignored (...)` in `show`) when it fails that, is damaged, asks for `open`, holds an invalid limit or was set in the future. Its limits are added to the owner's; its mode is taken only when it narrows the owner's mode in force (`Mode::narrows`: `off` narrows all, all narrow `open`, `profile` narrows `supervised`), else ignored with a warning while its limits stay. The effective mode then carries `narrowed by the worker's ...` as its reason.
- **System install, root writes** (`Writer::Root`: the effective uid is the root uid, 0 or `CREW_TEST_ROOT_UID`): every change holds `mode.json.lock` in the policy directory and tries once, never waiting, for a lock on the state directory itself (a directory lock, so root creates no file in the worker's directory): when the worker holds it, root goes on, leaves the overlay where it is and says so on stderr, so the worker can never block the owner's change. It starts from `mode.json` with the overlay folded in (its limits, and its mode when it narrows), writes `mode.json` atomically (temp file, fsync, rename, directory fsync, mode 644: root writes it, so root owns it) and removes the overlay when it got the directory lock. Root's audit line goes to the worker's log with `journal::audit_for`: a new log is created exclusively and handed to the worker uid (`platform::give_to`), an existing one must be the worker's plain file and the same inode once opened; it does not rotate.
- **Root's other commands**: in a system install the process with the root uid (`Layout::runs_as_root`) runs only the owner's commands (`main.rs`'s `root_refusal`: `mode`, `policy init|check|show|settings`, `root list|show|setup`, `install`, `join --config-dir`, `update`, `whoami`, `guide`, `help`, `version`); the rest exits 2 and names `sudo -u crew-worker crew ...`. Atomic writes (`journal::write_atomic`, `write_private`, the state file) create their temporary file with `create_new` on a fresh name, so a link planted there is never followed, and set its mode through the descriptor; the installer sets owners and modes with `platform::set_owner_and_mode` (`fchown`/`fchmod` on an opened file that must be the one `lstat` saw, never a link).
- **System install, the worker writes** (`Writer::Worker`): `set`, `off`, `limit remove` and `limit clear` fail (`ModeStore::require_owner`: run it with sudo from your own terminal). `narrow`, `limit add` and `limit apply` (the daemon's hand-off included) hold the state-directory lock, refuse a mode that does not narrow the one in force, and write the overlay atomically, mode 600.

## The installer

`crew install --system` (`crates/crew/src/install/system.rs`, `docs/commands/install.md`) makes exactly the install this note describes, with the defaults of `install.toml`, and nothing else:

| Path | Owner, mode | What |
|---|---|---|
| `/etc/crew` | root:root 755 | the owner's directory (`policy_dir`) |
| `/etc/crew/policy.toml`, `crew.conf` | root:crew 640 | the owner's, when they exist: only their owner and mode are set |
| `/etc/crew/mode.json`, `environments.toml` | root:root 644 | the same |
| `/etc/crew/worker-settings.json` | root:root 644 | the worker's Claude Code settings (`crew policy settings` for this install); also the daemon child's `--settings` (`Layout::worker_settings`), checked with `Trust::Root` |
| `/etc/crew/agent-guide.md` | root:root 644 | the details file of the worker's global instructions (`crew::guide::details`, stamped with the version; `Layout::agent_guide`), in the protected set; only root rewrites it (`sudo crew install --system`, `sudo crew guide --refresh`) |
| `/var/lib/crew/home/.claude/CLAUDE.md` | crew-worker, 600 when new | the worker's global instructions (`Layout::worker_claude_md`); `crew install --system` keeps a Crewwire section in it, written as root through checked directory descriptors; root's `crew guide --refresh` replaces that section with the running version's, the worker's daemon only reports it |
| `/etc/crew/install.toml` | root:root 644 | written last, after checking it parses with `parse_install` |
| `/usr/local/bin/crew`, `crewwire-mcp` | root:root 755 | the programs (`bin_dir`) |
| `/var/lib/crew` | crew-worker:crew 750 | the worker's state (`state_dir`) |
| `/var/lib/crew/home` | crew-worker:crew 700 | the worker's `HOME` (`WORKER_HOME`) |
| `/etc/systemd/system/crew-daemon.service` | root:root 644 | `crew daemon` as `crew-worker`, enabled, not started |
| `/etc/sudoers.d/50-crew-worker` | root:root 440 | the grant, renamed into place only after `visudo -cf` accepts it |

The user `crew-worker` (system uid, `nologin`, home `/var/lib/crew/home`) and the group `crew` come first. The plan is a pure function of `SystemFacts` (gathered once: accounts from `/etc/passwd`, `/etc/group` and `/etc/login.defs`, the policy through `Trust::Root`, `environments.toml` through `Layout::this_machine_environment`, which reads the hostname and `/etc/machine-id` with the same `Facts` as resolution); `refusal` decides from those facts alone; every other program runs through the `install::runner::Runner` trait (an argv, a cleared environment with `PATH` and `LC_ALL=C`), which tests replace with a recorder; the real one (`PathRunner::for_root`) keeps only the directories of `PATH` that are root's and not writable by group or others up to `/` (a sticky directory above passes), else `/usr/sbin:/usr/bin:/sbin:/bin`. The programs to install are read once into `SystemFacts` (`install::source::Program`: bytes, sha256, and whether anyone but root or `SUDO_UID` could write the file or its directory, which `refusal` refuses), so the plan's sha256 and the installed bytes are the same. The sudoers step comes right before `install.toml`; `execute` removes a drop-in it wrote if a later step fails. A `crew-worker` in any group but `crew`, and a group `crew` with another member, are refused. Owners are resolved by name when a step runs, since the worker's uid exists only after `useradd`. With `--root DIR` every path, the account files and the machine's identity are read under `DIR` (`SystemRoot::under`), and in a debug build `CREW_TEST_ROOT_UID` stands for root as everywhere else, so `crates/crew/tests/install.rs` installs, verifies and uninstalls on a staged root with shim programs on `PATH`; it runs the installer detached from its own process tree, since the installer refuses to run below a Claude Code process.

## From before the rename

The names were `rack`, `/etc/rack`, `/var/lib/rack`, `rack-worker` and `rack.conf` before decision #135. `crew::legacy` holds every old name in one place; `crew::migrate` copies an old user config directory, `install/shell_env.rs` renames the old `RACK_*` variables (`crew::legacy::VARS`) in the user's shell startup files, and `install/migration.rs` plans the in-place move of a system install (steps through the same `Step` executors, each checking its own precondition, so `--dry-run`, `--verify` and a resumed run all work). `/etc/rack/install.toml` without `/etc/crew/install.toml` resolves as a broken install. The protected set also lists the old names. See [updating.md](updating.md#the-rename-from-rack-to-crew).

## A broken install

`/etc/crew/install.toml` exists but fails any check above, cannot be read, does not parse, or the process's uid cannot be told. Nothing then says where the files are, so `Layout` knows none: every file accessor fails with `the system install is broken (REASON), so crew finds none of its files and the mode is off`, and `Layout::mode` is `off` with that reason, as a damaged `mode.json` is (`policy::mode::read`). In practice: `crew mode show` prints `mode: off` and `install: BROKEN (REASON): mode off`; the hook denies every call, even the read-only `crew` protocol `off` would allow, since no audit line can be written; `crew policy decide` fails (no task starts); credentials cannot be read, so no command reaches the server and `crew whoami` prints only the install line; `crew daemon` does not start. The fix is the owner's, as root: repair or remove the file, or reinstall. The check is per process, at start: a file damaged later is seen by the next `crew`.

## Tests and `CREW_TEST_ROOT`

The ownership checks cannot be faked without root, so:

- Unit tests drive resolution through the `Facts` trait (`layout/facts.rs`: effective uid, `lstat`/`stat` owner and mode, file text, hostname, machine id, clock; the production `Machine` reads the uid, owner and mode through `crew::platform`) with an in-memory machine (`layout::system::tests::Fake`); no test reads the real `/etc`.
- A debug build honours `CREW_TEST_ROOT=DIR` (absolute): every fixed system path (`/etc/crew/...`, the `/var/lib/crew` and `/usr/local/bin` defaults, `install.toml`'s own paths, `/etc/machine-id`, `/etc/hostname`, `/proc/sys/kernel/hostname`) is read under `DIR`, and `CREW_TEST_ROOT_UID` replaces 0 as the owner every root file must have, so a test builds a tree owned by itself (`crates/crew/tests/system_layout.rs`). The walk up a root file's directories stops at `DIR`. A release build never reads either variable: `SystemRoot::from_env` passes `cfg!(debug_assertions)` to a const-generic helper, and a unit test checks the `false` branch.
- A root action's program is proven root's by walking its canonical path up to `/` (`policy::root`). A debug build that has `CREW_TEST_WALK_TOP=DIR` (absolute) stops that walk at `DIR` for a program under it (`layout::facts::program_walk_root`), still requiring uid 0: `.cargo/config.toml` sets it to `/usr/bin`, since the tests name `/usr/bin/true` and some hosts (a Steam Deck) give `/usr` to another uid. A release build never reads it, and a unit test checks that branch.
- `.cargo/config.toml` sets `CREW_TEST_ROOT` to `target/no-system-install`, which does not exist, for every process `cargo test` and `cargo run` start, so the integration tests' binaries (and a debug `cargo run`) resolve the user install whatever this machine's `/etc/crew` holds; `tests/guide.rs`, which clears the environment, passes it on. A debug binary started outside cargo (`scripts/modes/run.sh --bin target/debug`) reads the real path, like a release one.

## The gates

`crates/crew/tests/mode_gate.rs` fails on `MODE_FILE`, `MODE_LOCK`, `MODE_OVERLAY`, `"mode.json"`, `"limits.json"`, `mode_file(`, `mode_lock(`, `mode_path(`, `mode::read(`, `mode::load(`, `mode::write(`, `mode::write_shared(` or `mode::lock(` outside `layout.rs`, `policy/mode.rs` and `policy/mode_store.rs` (comments and each file's test module skipped; one `ALLOWED` entry: the file name the protected set scans for in `policy/protected/command.rs`). A new reader of the mode takes a `ModeStore`.

`crates/crew/tests/layout_gate.rs` scans `crates/crew/src` and `crates/crewwire-mcp/src` and fails on `default_dir(`, `"CREW_POLICY"`, `"CREW_STATE"`, `"CREW_CONFIG"`, `"XDG_CONFIG_HOME"`, `"APPDATA"`, `"HOME"`, `"USERPROFILE"` or `"CLAUDE_CONFIG_DIR"` outside `layout.rs`, `config.rs` and the platform files (which name each system's home variable), skipping comments and each file's test module. Its short `ALLOWED` list names the exceptions and why: the job-environment deny list in `policy/mod.rs`. A second test holds `policy/protected/` to reading nothing itself: no `env::var`, `var_os(`, `current_exe(`, `own_passwd(`, `HOME_VAR` or `from_env(` there; its places come from `Layout::protected_sources`. A new file location goes into `Layout`, not next to its first user. Where the per-user config base lies is the platform's (`platform::CONFIG_BASE`: XDG or `APPDATA`), but the variable names stay in `layout.rs`, which reads them. A second gate, `tests/platform_gate.rs`, keeps every operating-system `cfg` in `crates/crew/src/platform/` (`docs/architecture.md`).
