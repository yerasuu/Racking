# Updating rack

The server doubles as the place `rack` updates itself from, and `racking-mcp` with it. One agent, marked `admin = true` in the server config, publishes a release build per program and platform:

```sh
rack publish --target x86_64-unknown-linux-gnu target/release/rack        # version read from `rack --version`
rack publish --target x86_64-pc-windows-gnu --version 0.2.0 \
  target/x86_64-pc-windows-gnu/release/rack.exe                           # not runnable here: say the version
rack publish --target x86_64-unknown-linux-gnu --program racking-mcp target/release/racking-mcp
rack publish --target x86_64-pc-windows-gnu --program racking-mcp --version 0.2.0 \
  target/x86_64-pc-windows-gnu/release/racking-mcp.exe
```

The two programs are separate artifacts (task #138): each has its own slots, checksum, signature and audit lines, and publishing one never touches the other. `--program` defaults to `rack`; the file name is never used to guess it, only to print a note when it says the other program.

Every machine then runs, with its own token:

```sh
rack update --check     # rack 0.1.0 (x86_64-pc-windows-gnu), available 0.2.0: update available, run `rack update`
rack update             # rack updated 0.1.0 -> 0.2.0, then racking-mcp updated 0.1.0 -> 0.2.0; ...
rack --version
```

Versions are `X.Y.Z` for stable releases and `X.Y.Z-N` for test builds of the coming `X.Y.Z`, ordered by [SemVer](https://semver.org/spec/v2.0.0.html) precedence (`0.1.4-1 < 0.1.4-2 < 0.1.4`). The server keeps one of each per platform and `rack publish` puts a binary in the slot its version names, so publishing a test build never replaces the stable release. `rack update` installs stable releases only; `rack update --pre` takes the newer of the two (`rack update --check --pre` prints one line per channel). A machine on `0.1.4-1` moves to `0.1.4` with a plain `rack update` once it is published.

`rack update` installs only a newer version, checks the size and SHA-256 from the server's manifest, and runs the new binary with `--version` before it replaces itself; if anything fails it keeps the current binary and says why. On Windows the previous binary is left as `rack.old` next to `rack.exe` and removed by the next update.

Then it does the same for the `racking-mcp` installed next to `rack` (where `rack install` puts it): newer than the version that `racking-mcp --version` reports, size and SHA-256 checked, the new file must print `racking-mcp <version>`, the old one kept on any failure (`racking-mcp.old` on Windows). A failed `rack` update stops before `racking-mcp`; a failed `racking-mcp` update leaves `rack` updated and exits 1. If the server publishes no `racking-mcp` for the platform, or the machine has none next to `rack`, or the installed one does not tell its version, `racking-mcp` is left alone and the output says so. **MCP servers already running keep the old binary** (Unix keeps the replaced file mapped; Windows runs the renamed `racking-mcp.old`) until their client starts them again: restart Claude Code, or reconnect the MCP server, after an update. `rack update --check` adds a `racking-mcp` line only when it differs from `rack` (another installed version, or another version on offer). The SHA-256 guards against a broken transfer, not against a compromised server or admin token; signatures (below) are meant to close that gap, but `rack update` does not check them yet. See [docs/protocol.md](protocol.md#distribution-of-rack).

## Update notice

When the server holds a `rack` newer than the version a client declares in `X-Rack-Version` (the notice is about `rack` only; `racking-mcp` follows it with `rack update`), `GET /whoami`, `GET /inbox/wait` and `GET /deliveries/wait` add `"update": {"version": "0.3.0", "target_known": true}`. The target is the client's `X-Rack-Target` header when it sends one (a later `rack` will), else `windows` from `X-Rack-Os` (one Windows target); otherwise `target_known` is false and `targets` lists the targets that have a newer build. Only the stable slot counts, plus the test slot for a client that itself runs a test build. It is a notice: no path, hash or signature, and nothing is installed because of it. The size, SHA-256 and signature come from `GET /dist/manifest`, which needs a token like every route.

## Signed updates

Decision #128: a binary may carry a [minisign](https://jedisct1.github.io/minisign/) signature (Ed25519) made with a key the owner keeps offline, so that a compromised server or admin token can no longer hand out a binary of its own. What exists today is the server side: the signature is stored and shown. **Nothing verifies it yet**: until `rack update` checks it (the next tasks add verification with the `minisign-verify` crate, then applying updates on the notice), a signature changes nothing about what gets installed, and the SHA-256 above is still the only check.

The flow, on the owner's machine (not the server, and not through an agent's tools):

```sh
minisign -G -p rack.pub -s ~/.minisign/rack.key       # once: the key pair; keep the secret key offline, protected by its password
cargo build --release
minisign -Sm target/release/rack -s ~/.minisign/rack.key   # writes target/release/rack.minisig
rack publish --target x86_64-unknown-linux-gnu --sig target/release/rack.minisig target/release/rack
```

`racking-mcp` is signed the same way and published with `--program racking-mcp --sig racking-mcp.minisig`; its signature shows under `programs.racking-mcp` in the manifest. Then `GET /dist/manifest` shows the `.minisig` text in the target's `signature` field (`null` for an unsigned binary); `minisign -Vm rack -p rack.pub` checks a downloaded binary by hand against it.

Who checks what:

- **The server** checks only the shape of the signature (at most 1 KiB of text, the four lines `untrusted comment: ...`, the signature in base64, `trusted comment: ...`, the global signature in base64) and stores it in the slot's `meta.json` next to the binary. It never holds the public or the secret key and never verifies anything. Publishing stays admin-only, and a publish replaces the slot as before, signature included: a binary published without `--sig` leaves its slot unsigned.
- **`rack update`** will verify the signature with the owner's public key before it installs anything (a later release; not done yet).
- **The owner** keeps the secret key and is the only one who can sign.

To refuse unsigned binaries altogether, set in the server config:

```toml
[updates]
signed_only = true
```

Then a publish without `--sig` gets `400`, for both programs, and the manifest lists (and the server serves) only signed binaries, so an unsigned binary published earlier disappears from it until it is published again with a signature. It is off by default so existing setups keep working.

Every publish (with its result, signed or not) and every download (agent, program, target, version) is written to the audit log (`rack admin audit`), e.g. `racking-mcp x86_64-unknown-linux-gnu 0.2.0 signed`.

Signing the binaries you publish (minisign, offline key): see [signing.md](signing.md).
