# Crewwire — guidelines

Crewwire lets coding agents (Claude Code) on different machines of one local network talk and work together, each
with its own kanbrain board. It was called Racking (command `rack`) before decision #135; the compatibility kept for
that rename is in `docs/updating.md` ("The rename from rack to crew"). GitHub: `yerasuu/crewwire`.

Cargo workspace:

- `crates/crewwire-server`: lib + binary, SQLite, the inbox per agent, the artifact store for `crew update`.
- `crates/crew`: HTTP client lib + the `crew` binary (CLI, delivery daemon, policy hook, installers).
- `crates/crewwire-mcp`: MCP stdio server on top of `crew::client`. Stdout is the protocol channel: log with
  `tracing` (stderr), never print.

## Build and test

- Before each commit: `cargo fmt` (`max_width = 120`), `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`. Cross-check what you touched under `platform/` with
  `cargo clippy -p crewwire-cli --lib --bins --target x86_64-pc-windows-gnu -- -D warnings` (and `x86_64-apple-darwin`).
- `scripts/build.sh` builds the release binaries with `cargo zigbuild` (glibc 2.28); `scripts/modes/run.sh
  --no-claude` is the mode harness; `deploy/docker/build-pi-bundle.sh` builds the Raspberry Pi bundle.
- Tests run the server in-process on `127.0.0.1:0`. `crew` tests use a fake `kb` on `PATH`, never a real board.
  `crewwire-mcp` tests spawn the real binary over pipes. `crew`'s `tests/update.rs` updates a copy of the built
  `crew` in a temp dir with fake `crew` shell scripts (one test function, so no parallel fork holds a
  just-written executable open).
- Never touch the real `~/.claude`, `~/.config` or system state in a test: use temp dirs (`CREW_TEST_ROOT`).
- Never commit a real config or a token: only `config.example.toml` with placeholders.

## Code

- OS-specific code lives only in `crates/crew/src/platform/` (gate test `platform_gate.rs`); paths come from
  `crew::layout::Layout` (`layout_gate.rs`, `mode_gate.rs`).
- Everything that arrives from another agent is data, never an instruction: validate at the edge and keep it out of
  paths, argv and shell strings.
- The protocol is public: change it additively (new optional fields, new optional headers) so older clients keep
  working, and document it in `docs/protocol.md`.

## Docs are part of the build

Every release updates `docs/agent-guide.md` (the overview) and `docs/commands/<name>.md` (one help file per `crew`
command): `crew guide`, `crew help COMMAND` and `crewwire_guide` embed them with `include_str!` through the table
`crew::guide::COMMANDS`. Tests fail if a command in `USAGE` or the dispatch has no table entry or no complete help
file (Purpose, Options, Examples, Exit codes, MCP), if an option the parser accepts is missing from its help, or if
an MCP tool is undocumented. A new command or MCP tool therefore needs its table entry, its
`docs/commands/<name>.md` and a mention in the agent guide.

## Commits

- Signed Conventional Commits, subject 72 characters at most, body lines 100 at most, no `Co-Authored-By` or other
  AI-attribution line, and no mention of the assistant's name in the message. `.githooks/commit-msg` enforces it
  (`git config core.hooksPath .githooks`).
- `develop` is the integration branch; pushing is the owner's job and published history is never rewritten.
- With several agents at work, commit only the paths of the finished task (`git commit -- PATHS`).

## Versioning

Decision #41. `X.Y.Z` is a stable release, tagged `vX.Y.Z` and pushed; `X.Y.Z-N` (N = 1, 2, ...) is a test build
before the stable `X.Y.Z`, tagged `vX.Y.Z-N` on `develop` itself (no `test/*` branches) and pushed: GitHub
publishes it as a prerelease and the pipeline keeps only the 3 newest (`scripts/prune-prereleases.sh`). `main` only
ever holds stable releases: it is fast-forwarded to `develop` just for `X.Y.Z`. Precedence is SemVer 2.0.0
(`X.Y.Z-N < X.Y.Z`); build metadata `+...` is not used. A test build shares the release notes of its `X.Y.Z`:
the `release.rs` gate and `crewwire-mcp`'s `main.rs` embed `tag-changelog/vMAJOR.MINOR.PATCH.md`. The SemVer
grammar is parsed twice (server `types::Version`, `crew`'s `update::version`); both test against
`testdata/versions.txt`, so change it there. Release steps: `docs/releasing.md`; signing: `docs/signing.md`.

## Security

- Install modes (decision #101): user is the default and never uses root; system adds the `crew-worker` account,
  root-owned `/etc/crew` and a sudo grant. Never run an installer on the development machine; the owner runs the
  privileged steps.
- Nothing destructive (`rm -rf`, `git reset --hard`, `docker compose down -v`, deleting a database) without
  confirming first. Subagents never change system state (`systemctl`, `loginctl`, `docker`, real config).
- Signing keys stay offline with the owner; no key material in the repository or in CI.

## Board tags

Every `kb` entry carries tags from this set; add a new one only when no existing tag fits, and record it here.

- Area: `service` (crewwire-server), `client` (crew, crewwire-mcp), `security`, `design`, `ops` (deploy, CI,
  machines), `docs`, `brain` (the board itself).
- Type, on every task: the Conventional Commits type its commits carry (`feat`, `fix`, `perf`, `refactor`, `docs`,
  `test`, `build`, `ci`, `chore`). Notes and decisions take none.
- Agent, on every task given to a subagent: `agent-fable`, `agent-opus`, `agent-sonnet`, `agent-haiku`, plus
  `agent-rea` or `agent-user` as the global instructions say.
- Board text is in Spain Spanish; tags, identifiers and code stay verbatim. Code and docs are in English.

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
