# Signing releases

Decision #128: releases are signed **offline by the owner** with [minisign](https://jedisct1.github.io/minisign/) (ed25519). The private key never goes to GitHub or CI. CI builds and publishes **unsigned** binaries; you download them, check CI's checksums, sign them on your own machine and publish binary plus signature to the Racking server.

Status: the signing side (this page, `scripts/sign-release.sh`, the CI assets), `rack publish --sig FILE.minisig` and the client side exist: `rack update` (and `rack daemon` when the owner turned on automatic updates) verifies the signature against the public key pinned on the machine. **A machine enforces signatures only once its key is pinned** (below); until then it checks the server's SHA-256 only and says so.

## 1. Generate the key (once)

```sh
mkdir -p ~/.minisign && chmod 700 ~/.minisign
minisign -G -p racking.pub -s ~/.minisign/racking.key     # asks for a password: choose a strong one
```

`racking.pub` is public: keep a copy where you can find it (the release machine, a password manager, a printed note). The secret key is `~/.minisign/racking.key`, protected by its password.

## 2. Where the private key lives

- Offline: on the owner's machine or a removable drive, not on a server, not on the Racking host, not on a CI runner.
- Backed up: at least one encrypted copy on separate media. Losing the key means a rotation (section 7), not a recovery.
- Never in a repository, a GitHub secret, an environment variable or a chat. The workflows reference no signing key.
- The password is typed into minisign by you. `scripts/sign-release.sh` never reads or prints it.

## 3. Tag and wait for CI

Follow [releasing.md](releasing.md) up to the pushed tag `vX.Y.Z`. `release.yml` runs the gate, builds, and creates the GitHub release with, besides the install archives:

| Asset | Targets |
|---|---|
| `rack-TARGET`, `racking-server-TARGET` | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` |
| `racking-mcp-TARGET` | `x86_64-unknown-linux-gnu` |
| `rack-x86_64-pc-windows-gnu.exe`, `racking-mcp-x86_64-pc-windows-gnu.exe` | `x86_64-pc-windows-gnu` |
| `SHA256SUMS` | every file above |

The Linux binaries are built through zig for glibc 2.28 and the system loader, as `scripts/build.sh` does; CI checks the interpreter and the glibc symbol versions.

## 4. Download

```sh
gh release download vX.Y.Z -D release-X.Y.Z
```

## 5. Verify and sign

```sh
scripts/sign-release.sh X.Y.Z --pub racking.pub --dry-run     # checks SHA256SUMS, prints the plan, signs nothing
scripts/sign-release.sh X.Y.Z --pub racking.pub               # signs every binary, verifies every signature
```

Options: `--dir DIR` (default `./release-X.Y.Z`), `--key FILE` (default `~/.minisign/racking.key`), `--pub FILE` (default `./racking.pub`). The script first runs `sha256sum --check` on `SHA256SUMS` and aborts on any mismatch, then runs `minisign -Sm FILE -s KEY -t "racking X.Y.Z TARGET NAME"` for each binary (minisign prompts for the password), then `minisign -Vm` against the public key, and prints the publish commands. Archives are not signed.

Note what the checksum step proves: that the files you downloaded are the ones the release holds. It does not prove CI built them from the tagged source. Build provenance attestation is not wired yet (a TODO in `release.yml`: it needs a pinned action). For a stronger check, rebuild one binary with `scripts/build.sh` and compare hashes, which is only reproducible on the same toolchain.

## 6. Publish to the server

The script prints one command per `rack` and `racking-mcp` binary; the server distributes both, each on its own (task #138), so `racking-mcp` goes with `--program racking-mcp`:

```sh
rack publish --target x86_64-unknown-linux-gnu --sig release-X.Y.Z/rack-x86_64-unknown-linux-gnu.minisig release-X.Y.Z/rack-x86_64-unknown-linux-gnu
rack publish --target x86_64-unknown-linux-gnu --program racking-mcp --sig release-X.Y.Z/racking-mcp-x86_64-unknown-linux-gnu.minisig release-X.Y.Z/racking-mcp-x86_64-unknown-linux-gnu
```

`racking-server` binaries are signed but not published: the server does not distribute itself, and the script says so (`not published ...`). `--program` needs a `rack` and a `racking-server` from the same release or later; an older server refuses it before the upload.

Run them yourself, or add `--publish` to the script to run them in order, stopping at the first failure. Publishing needs your admin token as before ([updating.md](updating.md)). The `--sig` option may not exist in your `rack` yet; until it does, publish without it and keep the `.minisig` files with the release.

## How clients get the public key

Each machine **pins** `racking.pub` by hand, never fetched from the server or GitHub. Copy the file to the machine out of band (a USB stick, a password manager, `scp` from your own machine) and run, as the user whose `rack` it is:

```sh
rack update --set-key racking.pub     # writes update.pub into rack's config directory, mode 600
rack update --show-key                # update key 95546C2D8A39262F (~/.config/rack/update.pub)
```

Compare the id with the one in the first line of your `racking.pub` (`untrusted comment: minisign public key ...`). From then on `rack update` refuses a binary whose signature does not verify against that key, is missing, or whose trusted comment names another version than the server offers (or another target or program). In a system install the key is root's file `/etc/rack/update.pub`, which root installs with `sudo rack install --system --update-key racking.pub` (it checks the file is a minisign public key, writes it root:root 644 and installs the root updater with it, [updating.md](updating.md#system-installs)); the worker cannot change it.

The trusted comment matters: `scripts/sign-release.sh` signs with `-t "racking VERSION TARGET NAME"`, which binds the version, so an older signed binary cannot be served as a newer one. A signature made by hand without `-t` binds the bytes only; sign with the script.

## 7. Rotation and revocation

What the first version does and does not do:

- **Rotation**: generate a new key, sign new releases with it, and pin the new public key on every machine by hand (`rack update --set-key racking.pub`, which replaces the old pin; `sudo rack install --system --update-key racking.pub` in a system install). Machines still pinning the old key will reject releases signed by the new one; there is no automatic key handover, because an automatic handover signed by a stolen key would defeat the point.
- **Revocation**: there is no revocation list. If the key is compromised, the answer is to stop trusting it: every machine must replace the pin (which makes the old key's signatures be refused), then you publish new releases signed with the new key. Until a machine is re-pinned, it still trusts the stolen key. Nothing tells machines about the compromise automatically.
- A lost key (not stolen) is the same operation: new key, re-pin everywhere.
- Keep a record of which key signed which version.

## What an attacker can and cannot do

For machines that pinned the key (`rack update --set-key`); for a machine without one, the "cannot" column does not hold.

| Attacker holds | Can | Cannot |
|---|---|---|
| The Racking server or its admin token | Replace or delete published binaries and signatures, withhold updates, serve an old signed version (rollback) | Produce a signature that verifies against the pinned key, so a swapped binary is refused |
| The GitHub repository or release | Change the unsigned CI assets, and the CI workflow itself | Sign them. You catch it only if you compare against a build you trust before signing: signing is your approval of those bytes, so check the checksums and the release page before you sign |
| The LAN | Read and modify traffic between a machine and the server, block updates | Make a client accept a binary without a valid signature |
| The offline private key and its password | Sign any binary | Nothing is left: rotate (section 7) |

Not covered: a signed but vulnerable old version stays installable where a machine runs an even older one (`rack update` installs only newer versions, and the signed trusted comment names the version, so an old binary cannot pass for a new one, but the server can withhold the newest); a release signed without the `racking VERSION ...` comment is bound only by its bytes; and a compromised machine that holds the pin (in a user install, anything running as the user can replace `update.pub`).
