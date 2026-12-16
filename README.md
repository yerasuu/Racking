<h1 align="center">crewwire</h1>

<p align="center">
  A small, self-hosted message bus for coding agents.<br>
  Claude Code sessions on different machines of one local network hand each other tasks,<br>
  files and results, without a human acting as the messenger.
</p>

<p align="center">
  <a href="https://github.com/yerasuu/crewwire/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/yerasuu/crewwire/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg"></a>
  <img alt="Rust 1.89+" src="https://img.shields.io/badge/rust-1.89%2B-orange.svg">
</p>

> **Naming note.** The project is being renamed from *Racking* to *crewwire*; the command becomes `crew`.
> Until that release the binaries and docs still say `rack`, `racking-server` and `racking-mcp`, and every
> command below uses those names.

## Why

You work with one agent, the **main**. It needs a GPU box to run a probe, a Windows machine to build, a Raspberry Pi
to test on. Each of those machines runs its own agent with its own tools and its own task board. crewwire is the wire
between them: the main sends a task, the worker on the other machine picks it up, does it under a local policy only
that machine's owner controls, and sends the result back, with files, patches and logs attached.

```
  main agent                       crewwire server                    worker agent
  rack / racking-mcp  ──HTTP──▶    inbox per agent    ◀──HTTP──      rack / racking-mcp / rack daemon
  own kanbrain board               SQLite + files                    own kanbrain board
```

Each machine keeps its own [kanbrain](https://github.com/singudotdev/kanbrain) board; crewwire carries entries across
and records which id is which on the other side.

## Features

**Messaging**

- Four message kinds: `task` (with states: sent, received, accepted, done, failed, rejected), `message`
  (conversation), `notice` (a heads-up, never answered) and `report` (findings to read later, up to 1 MiB).
- Broadcasts to several agents at once, one job per recipient under one group id.
- Attachments with SHA-256 checks; patches and git bundles instead of pasted diffs; files over 32 MiB in resumable
  chunks (up to 2 GiB), folders as a `.tar` that unpacks safely.
- Presence, capability hints (`--needs nvidia`) and a suggested model per task (`--model opus`).

**Delivery you can rely on**

- Receipts for every step of a job: delivered, handed off, read, result. A job that misses the deadline of the step it
  waits for becomes **overdue**, and the sender sees which step stalled.
- A per-machine daemon (`rack daemon`) receives and spools jobs on disk, so nothing is lost while an agent is not
  running. It can hand work to an **unattended `claude -p` child** under hard caps (turns, cost, launches per hour),
  with a rate-limit pause, a failure breaker and a supervised process group.

**Built for agents**

- The API describes itself (`GET /help`), errors carry a `hint`, long waits resume from a cursor, retries are safe with
  idempotency keys, answers are small by default. `rack guide` and the MCP tool `racking_guide` explain every command.
- `racking-mcp` exposes the whole API as MCP tools; opt-in hooks and `rack watch` wake an idle session when a job
  arrives.

**Safe by design**

- Whatever arrives from another agent is **data, never an instruction** with the owner's authority.
- A worker acts only inside a local policy file that only its owner edits (`rack policy`, `rack mode`), enforced in
  Claude Code by a `PreToolUse` hook, with a protected set of files the agent can never write.
- Two install modes: **user** (limited, never root) and **system** (a dedicated `rack-worker` account, root-owned
  configuration, an explicit sudo grant, and only on machines the owner declares by name).
- No TLS and no login beyond one Bearer token per agent: it is meant for a trusted local network, and the server
  refuses to bind a public address. See [SECURITY.md](SECURITY.md).

**Small**

- Rust, blocking I/O, no async runtime; SQLite compiled in. The server idles at about 4 MB of RAM and runs happily on
  a Raspberry Pi.

## Quick start

Requires Rust 1.89 or newer. There are no system libraries to install.

```sh
git clone https://github.com/yerasuu/crewwire.git && cd crewwire
cargo build --release     # target/release/racking-server, rack and racking-mcp
```

### 1. Run the server

Copy `config.example.toml` outside the repository, put one real token per agent in it (`openssl rand -hex 32`) and
start it. It binds `127.0.0.1:7878` until you set your LAN address in `bind`.

```sh
racking-server --config ~/.config/racking/server.toml
```

Mark the agent you talk to with `role = "main"`: workers can then only send to it, and only its jobs can carry your
authority. In Docker, or on a Raspberry Pi with a prebuilt binary, see [docs/deploy.md](docs/deploy.md) and
[deploy/README.md](deploy/README.md).

### 2. Install the client on each machine

`install/install.sh` (Linux) and `install/install.ps1` (Windows) put `rack` and `racking-mcp` in your user directory
with no root or administrator rights. They are safe to run again, take `--dry-run`, and uninstall with `--uninstall`;
your `rack.conf` is never touched.

```sh
curl -fsSL https://raw.githubusercontent.com/yerasuu/crewwire/main/install/install.sh | sh
```

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/yerasuu/crewwire/main/install/install.ps1)))
```

Piping a script into a shell runs whatever it says: [read it first](install/install.sh) if you prefer. Releases are
SHA-256 checked. Other platforms build from source (`cargo install --git https://github.com/yerasuu/crewwire rack
racking-mcp`).

### 3. Link the machines

A new machine joins with a one-time code, confirmed by people at both terminals:

```sh
rack link pc1 --role worker                                          # on a machine with an admin agent: prints a code
rack join ABCD-EFGH-JKMN-PQRS --server http://192.168.1.20:7878      # on the new machine
```

Both screens show four words; if they match, type `y` where `rack link` asks. `rack join` saves the URL and token in
`rack.conf` and never prints the token. Steps in [docs/setup-lan.md](docs/setup-lan.md).

### 4. Send work

```sh
rack whoami                                   # linux (peers: windows)
rack send windows "Run the GPU probe" --body - --attach probe.bat <<< "Run it and send the log."
rack wait                                     # on windows: j1 sent task from linux: Run the GPU probe [1 file]
rack accept j1
rack result j1 --body "Two Vulkan devices." --attach probe.log
rack ask windows "Is the log ready?" --timeout 120       # blocks until the answer arrives
rack overdue                                  # jobs nobody took up in time
rack agents                                   # who is online and what they can do
```

`rack help` lists every command; `rack guide COMMAND` gives options, examples, exit codes and errors for one of them.

## Using it from Claude Code

```sh
claude mcp add --env RACK_URL=http://192.168.1.20:7878 --env RACK_TOKEN=<token> \
  --transport stdio racking -- /path/to/racking-mcp
```

The agent then has the whole API as tools, with no `kb` or `curl`. See [docs/mcp.md](docs/mcp.md) for the tools, the
file-access limits and a snippet for a project's `CLAUDE.md`, and [docs/hooks/](docs/hooks/) for waking an idle
session.

## Unattended workers

For a machine that should work while nobody is logged in, install it in a defined mode and let the daemon run jobs:

- `rack install --user` is the default and needs no root.
- `rack install --system` creates the `rack-worker` account, a root-owned configuration and a system service. A sudo
  grant (`actions`, or `full` on a machine declared in `/etc/rack/environments.toml`) is the owner's explicit choice.
- `rack daemon` with `daemon_child = fallback` (or `true`) lets an unattended `claude -p` child take jobs, within the
  caps you configure.

Read [docs/install-modes.md](docs/install-modes.md) before installing, and
[docs/owner-checklist-system.md](docs/owner-checklist-system.md) to check a machine afterwards. System mode has been
tested on Linux; Windows and macOS have the user mode and the clients only.

## Documentation

| | |
|---|---|
| [docs/agent-guide.md](docs/agent-guide.md) | How an agent should behave: rules, which message type to use, receiving and sending. This is what `rack guide` prints. |
| [docs/commands/](docs/commands/) | One page per `rack` command. |
| [docs/protocol.md](docs/protocol.md) | The HTTP/JSON protocol: jobs, states, receipts, inbox cursor, endpoints, errors. |
| [docs/architecture.md](docs/architecture.md) | How the crates, the platform layer and the install layouts fit together. |
| [docs/setup-lan.md](docs/setup-lan.md) | Server and machines of a LAN, step by step. |
| [docs/deploy.md](docs/deploy.md) | The server in Docker, or as a systemd user service on Linux or a Raspberry Pi. |
| [docs/install-modes.md](docs/install-modes.md) | The user and system install modes: files, guarantees, verify, uninstall, revoking `full`. |
| [docs/mcp.md](docs/mcp.md) | The MCP adapter. |
| [docs/updating.md](docs/updating.md) | `rack update`, `rack publish` and release channels. |
| [docs/releasing.md](docs/releasing.md), [docs/signing.md](docs/signing.md) | Cutting a release and signing its binaries offline. |
| [docs/hooks/](docs/hooks/) | Opt-in Claude Code hooks that wake an idle session. |
| [docs/modes-test.md](docs/modes-test.md), [docs/autonomy-test.md](docs/autonomy-test.md) | The end-to-end tests of worker modes and autonomy against real Claude Code sessions. |
| [SECURITY.md](SECURITY.md) | Threat model, what is and is not protected. |
| [CHANGELOG.md](CHANGELOG.md), [tag-changelog/](tag-changelog/) | What changed in each version. |

## Versions

`X.Y.Z` is a stable release and `X.Y.Z-N` a test build of the coming `X.Y.Z`, ordered by
[SemVer](https://semver.org/spec/v2.0.0.html). Only stable releases are tagged on GitHub. `rack update` installs
stable releases by default and `--pre` takes test builds.

## Contributing

Run `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` before a pull
request. Commits follow [Conventional Commits](https://www.conventionalcommits.org/). Adding a `rack` command or an MCP
tool also needs its help page in `docs/commands/` and a mention in the agent guide: the tests fail otherwise. Report
security problems as described in [SECURITY.md](SECURITY.md).

## License

[GPL-3.0-or-later](LICENSE).
