## Build and test

Cargo workspace: `crates/racking-server` (lib + binary), `crates/rack` (HTTP client lib + `rack`
binary) and `crates/racking-mcp` (MCP stdio server on top of `rack::client`).
`cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt`
(`max_width = 120`) before each commit. Tests run the server in-process on `127.0.0.1:0`; `rack`
tests use a fake `kb` on PATH, never a real board; `rack`'s `tests/update.rs` updates a copy of the
built `rack` in a temp dir with fake `rack` shell scripts (one test function, so no parallel fork
holds a just-written executable open); `racking-mcp` tests spawn the real binary over pipes. In `racking-mcp`, stdout is the protocol channel: log with `tracing` (stderr), never print. Never commit a real config: only `config.example.toml` with placeholders.
Every release updates `docs/agent-guide.md` (the overview) and `docs/commands/<name>.md` (one help file per `rack` command): `rack guide`, `rack help COMMAND` and `racking_guide` embed them with `include_str!` through the table `rack::guide::COMMANDS`.
Tests fail if a command in `USAGE` or the dispatch has no table entry or no complete help file (Purpose, Options, Examples, Exit codes, MCP), if an option the parser accepts is missing from its help, or if an MCP tool is undocumented.
A new command or MCP tool therefore needs its table entry, its `docs/commands/<name>.md`, and a mention in the agent guide.
Version numbers (decision #41): `X.Y.Z` is a stable release, tagged `vX.Y.Z` and pushed; `X.Y.Z-N` (N = 1, 2, ...) is a test build before the stable `X.Y.Z`, tagged locally `vX.Y.Z-N` and never pushed. Precedence is SemVer 2.0.0 (`X.Y.Z-N < X.Y.Z`); build metadata `+...` is not used. A test build shares the release notes of its `X.Y.Z`: the `release.rs` gate and `racking-mcp`'s `main.rs` embed `tag-changelog/vMAJOR.MINOR.PATCH.md`. The SemVer grammar is parsed twice (server `types::Version`, `rack`'s `update::version`); both test against `testdata/versions.txt`, so change it there.

<!-- kanbrain:start v0.9.22 -->
## Project memory: kanbrain

Tasks, to-dos, decisions and notes live in `.brain/`, managed only with `kb`, kanbrain's CLI; never edit its files by
hand. The user follows the board live, and hooks refuse changes made with no task of yours in Doing.
Start of session: `kb context`, unless its output is already above (a session hook adds it).

Every piece of work that changes the repository, or that the user should see (questions and lookups need no task):
1. `add --start TITLE` (or `start ID`) before changing anything; "todos" or a plan are tasks, one `add` each. Your
   built-in to-do list isn't on the board: keep it for steps within the task.
2. `comment ID TEXT` when a step is done, a cause found, and before you stop; stopping early: `comment`, `park ID`.
3. `comment ID` with `Done:` what changed, `Checked:` what you ran and its result, `Not checked:` what's left; then
   `done ID`. What you couldn't check isn't done: `ask ID TEXT` the user to check it, saying how.

Limits:
- Never park, finish or move a task you didn't start (the user's, another session's, or assigned to a person:
  commenting is fine); `assign` only when asked. Never `kb user delete|rename`, `kb profile NAME`, `kb init --user`,
  `kb deinit`, `kb project rename|move|remove` or `done --no-evidence`: the user's own.
- A choice you shouldn't make alone (architecture, a dependency, storage, a public interface): `propose ID --body -
  TITLE`. Blocked on the user (a requirement, access, a choice that's theirs): `ask ID TEXT`, then
  `kb help agents waiting`; don't guess.
- Subagents only do the work and report once it's finished; you run the board and hold the task.

`kb help agents` has the rest (workflow, subagents, notes, decisions, tags, documentation, project, waiting,
dependencies, archive, attachments, people); `context` points to the one that applies.
<!-- kanbrain:end -->
