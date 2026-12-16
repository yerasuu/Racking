# rack publish

## Purpose

Admin agents only: uploads a `rack` or `racking-mcp` binary to the server for one platform, so other agents get it with `rack update`. Do it only when the owner asks. The two programs are published apart, each with its own slots, signature and checksum: publish both for a release. The version picks the slot: a stable `X.Y.Z` replaces that platform's stable release, a test build `X.Y.Z-N` replaces its test build (installed only by `rack update --pre`); the other slot is left as it is, and older versions are not kept. With `--sig` the minisign signature of the binary goes along; the server stores it next to the binary and shows it in its manifest, and `rack update` verifies it on every machine that pinned the owner's key (see [Signed updates](../updating.md#signed-updates)).

## Options

- `FILE` the binary to publish.
- `--program rack|racking-mcp` which program `FILE` is. Default `rack`. The program is never guessed: when the file's name says the other one (`racking-mcp`, `racking-mcp.exe`, `rack`, `rack.exe`), a note on stderr suggests `--program`, and the publish goes on as the program given. Without `--version`, a `racking-mcp` file published as `rack` stops there anyway, since its `--version` does not print `rack X.Y.Z`.
- `--target TRIPLE` the platform, for example `x86_64-pc-windows-gnu` or `x86_64-unknown-linux-gnu`. Required; the server checks it against its list.
- `--sig FILE` the detached signature of `FILE` that `minisign -Sm FILE` wrote (`FILE.minisig`). At most 1 KiB of text; the server checks it has minisign's four lines (`untrusted comment:`, the signature, `trusted comment:`, the global signature). Required when the server config sets `[updates] signed_only = true`. Optional otherwise; without it the binary is published unsigned.
- `--version V` the version being published: `X.Y.Z` (stable) or `X.Y.Z-N` (test build), [semantic versioning](https://semver.org/spec/v2.0.0.html) without build metadata (`+...`). Default: what `FILE --version` prints, which needs a binary that runs on this machine; otherwise pass it.

## Examples

```sh
rack publish --target x86_64-unknown-linux-gnu target/release/rack
rack publish --target x86_64-pc-windows-gnu --version 0.1.2 target/x86_64-pc-windows-gnu/release/rack.exe
rack publish --target x86_64-pc-windows-gnu --version 0.1.3-1 target/x86_64-pc-windows-gnu/release/rack.exe
minisign -Sm target/release/rack                     # on the owner's machine, with the offline key
rack publish --target x86_64-unknown-linux-gnu --sig target/release/rack.minisig target/release/rack
rack publish --target x86_64-unknown-linux-gnu --program racking-mcp --sig target/release/racking-mcp.minisig target/release/racking-mcp
rack publish --target x86_64-pc-windows-gnu --program racking-mcp --version 0.2.3 target/x86_64-pc-windows-gnu/release/racking-mcp.exe
```

## Prints

`published rack 0.1.2 for x86_64-pc-windows-gnu in the stable slot: 4812800 bytes, sha256 ..., signed` (or `unsigned`); a test build says `in the pre slot`; `racking-mcp` says `published racking-mcp ...`. Possibly first, on stderr: `note: FILE looks like racking-mcp, but it is published as rack ...`.

## Errors

- `403 not_admin`: your agent is not marked `admin = true` in the server config.
- `400 bad_request`: the version has build metadata (`+...`); publish `X.Y.Z` or `X.Y.Z-N`.
- `400 bad_request` naming `X-Minisig`: the `--sig` file is not a minisign signature (four lines, the two signatures in base64 of their fixed length, no carriage returns).
- `400 bad_request`, "this server publishes signed binaries only, rack included" (or `racking-mcp included`): the server has `[updates] signed_only = true`; sign the binary and pass `--sig`.
- `--sig FILE is over 1024 bytes` or `is not text` (exit 2): the file is not a `.minisig`; nothing is sent.
- A signature to a server from before signatures: refused before the upload, since that server would publish the binary unsigned. Update `racking-server` first, or publish without `--sig`.
- `--program racking-mcp` to a server from before programs: refused before the upload ("the server distributes rack only"). Update `racking-server` first.
- `413`: the file is over the server's limit (32 MiB).
- A test build to a server from before test builds: refused before the upload, since that server would make it the stable release. Update `racking-server` first.
- A usage error: `--target` missing or not a plain triple, `--program` not `rack` nor `racking-mcp`, or a `--version` that is not valid, or `pass --version` when the file cannot report its own, or a `--sig` file over 1 KiB or not text.

## Exit codes

- 0 success
- 1 server, network or local error
- 2 usage error

## MCP

None: there is no MCP tool for it.

## Security

Whoever can publish controls what `rack update` installs on every machine. Publish only a binary you built and checked. A signature is only as good as the place its secret key lives: sign on the owner's machine, never on the server or with an agent's tools. Until `rack update` verifies signatures (a later release), a signature is stored and shown, not checked.
