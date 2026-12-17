# Signing releases

Decision #128: releases are signed **offline by the owner** with [minisign](https://jedisct1.github.io/minisign/) (ed25519). The private key never goes to GitHub or CI. CI builds and publishes **unsigned** binaries; you download them, check CI's checksums, sign them on your own machine and publish binary plus signature to the Crewwire server.

Status: the signing side (this page, `scripts/sign-release.sh`, the CI assets), `crew publish --sig FILE.minisig` and the client side exist: `crew update` (and `crew daemon` when the owner turned on automatic updates) verifies the signature against the public key pinned on the machine. **A machine enforces signatures only once its key is pinned** (below); until then it checks the server's SHA-256 only and says so.

## 1. Generate the key (once)

```sh
mkdir -p ~/.minisign && chmod 700 ~/.minisign
minisign -G -E -p crewwire.pub -s ~/.minisign/crewwire.key     # asks for a password: choose a strong one
# minisign 2.x makes post-quantum (SLH-DSA) keys unless given -E; crew verifies Ed25519 only, so keep -E; sign without -l (the verifier refuses the legacy format)
```

`crewwire.pub` is public: keep a copy where you can find it (the release machine, a password manager, a printed note). The secret key is `~/.minisign/crewwire.key`, protected by its password.

## 2. Where the private key lives

- Offline: on the owner's machine or a removable drive, not on a server, not on the Crewwire host, not on a CI runner.
- Backed up: at least one encrypted copy on separate media. Losing the key means a rotation (section 7), not a recovery.
- Never in a repository, a GitHub secret, an environment variable or a chat. The workflows reference no signing key.
- The password is typed into minisign by you. `scripts/sign-release.sh` never reads or prints it.

## 3. Tag and wait for CI

Follow [releasing.md](releasing.md) up to the pushed tag `vX.Y.Z`. `release.yml` runs the gate, builds, and creates the GitHub release with, besides the install archives:

| Asset | Targets |
|---|---|
| `crew-TARGET`, `crewwire-server-TARGET` | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` |
| `crewwire-mcp-TARGET` | `x86_64-unknown-linux-gnu` |
| `crew-x86_64-pc-windows-gnu.exe`, `crewwire-mcp-x86_64-pc-windows-gnu.exe` | `x86_64-pc-windows-gnu` |
| `SHA256SUMS` | every file above |

The Linux binaries are built through zig for glibc 2.28 and the system loader, as `scripts/build.sh` does; CI checks the interpreter and the glibc symbol versions.

## 4. Download

```sh
gh release download vX.Y.Z -D release-X.Y.Z
```

## 5. Verify and sign

```sh
scripts/sign-release.sh X.Y.Z --pub crewwire.pub --dry-run     # checks SHA256SUMS, prints the plan, signs nothing
scripts/sign-release.sh X.Y.Z --pub crewwire.pub               # signs every binary, verifies every signature
```

Options: `--dir DIR` (default `./release-X.Y.Z`), `--key FILE` (default `~/.minisign/crewwire.key`), `--pub FILE` (default `./crewwire.pub`). The script first runs `sha256sum --check` on `SHA256SUMS` and aborts on any mismatch, then runs `minisign -S -m FILE -s KEY -x FILE.minisig -t "crewwire X.Y.Z TARGET NAME"` for each binary (the password is asked once; the script signs with a temporary unencrypted copy of the key in RAM, shredded on exit), then `minisign -Vm` against the public key, and prints the publish commands. Archives are not signed.

Note what the checksum step proves: that the files you downloaded are the ones the release holds. It does not prove CI built them from the tagged source. Build provenance attestation is not wired yet (a TODO in `release.yml`: it needs a pinned action). For a stronger check, rebuild one binary with `scripts/build.sh` and compare hashes, which is only reproducible on the same toolchain.

## 6. Upload the signatures (the server syncs from GitHub)

When the server has `[updates] github_repo` set (decision #167, [updating.md](updating.md)), upload the signatures to the GitHub release and let the server fetch the rest:

```sh
scripts/sign-release.sh X.Y.Z --pub crewwire.pub --upload
```

After signing and verifying everything it runs `gh release upload vX.Y.Z FILE.minisig FILE.legacy.minisig ... --clobber` (`gh` must be logged in with write access to the repository; `--dry-run` prints the command). The flow is then: CI builds and creates the release, you download, sign and `--upload`, and within `sync_minutes` the server downloads each binary whose `.minisig` is on the release, checks it against `SHA256SUMS` and stores it with its signature, exactly as `crew publish --sig` would. A binary without its signature on the release is skipped and tried again next cycle, so nothing unsigned is ever offered; the server only checks the signature's shape, the clients verify it against the pinned key.

## 6b. Publish to the server by hand (fallback)

For a server without `github_repo`, or to publish at once, the script prints one command per `crew` and `crewwire-mcp` binary; the server distributes both, each on its own (task #138), so `crewwire-mcp` goes with `--program crewwire-mcp`:

```sh
crew publish --target x86_64-unknown-linux-gnu --sig release-X.Y.Z/crew-x86_64-unknown-linux-gnu.minisig release-X.Y.Z/crew-x86_64-unknown-linux-gnu
crew publish --target x86_64-unknown-linux-gnu --program crewwire-mcp --sig release-X.Y.Z/crewwire-mcp-x86_64-unknown-linux-gnu.minisig release-X.Y.Z/crewwire-mcp-x86_64-unknown-linux-gnu
```

`crewwire-server` binaries are signed but not published: the server does not distribute itself, and the script says so (`not published ...`). `--program` needs a `crew` and a `crewwire-server` from the same release or later; an older server refuses it before the upload.

Run them yourself, or add `--publish` to the script to run them in order, stopping at the first failure. Publishing needs your admin token as before ([updating.md](updating.md)). The `--sig` option may not exist in your `crew` yet; until it does, publish without it and keep the `.minisig` files with the release.

## How clients get the public key

Each machine **pins** `crewwire.pub`; the pin is always the owner's decision, never taken silently from the server or GitHub. Copy the file to the machine out of band (a USB stick, a password manager, `scp` from your own machine) and run, as the user whose `crew` it is:

```sh
crew update --set-key crewwire.pub     # writes update.pub into crew's config directory, mode 600
crew update --show-key                # update key 95546C2D8A39262F (~/.config/crew/update.pub)
```

Compare the id with the one in the first line of your `crewwire.pub` (`untrusted comment: minisign public key ...`). From then on `crew update` refuses a binary whose signature does not verify against that key, is missing, or whose trusted comment names another version than the server offers (or another target or program). In a system install the key is root's file `/etc/crew/update.pub`, which root installs with `sudo crew install --system --update-key crewwire.pub` (it checks the file is a minisign public key, writes it root:root 644 and installs the root updater with it, [updating.md](updating.md#system-installs)); the worker cannot change it.

### Offered on `crew join` (decision #153)

To save copying the file to each new machine, put the public key in the server config (`server.toml`):

```toml
[updates]
public_key = "RWQ..."   # paste the second line of your crewwire.pub; never the secret key
```

A multi-line `"""..."""` string with both lines of `crewwire.pub` works too. The server refuses to start if the value is not a minisign public key (a secret key or a signature pasted by mistake stops it). Restart the server after the change.

When a new machine's `crew join` is confirmed, it prints the key and its id:

```
The server offers this update public key, for crew update to check the owner's signatures:
  untrusted comment: minisign public key 95546C2D8A39262F
  RWQvJjmKLWxUlVTkz2yOYKkzY9w4SvPHcoOHUwmDt8U90HXbgkhDI1rF
key id: 95546C2D8A39262F
Pin update key 95546C2D8A39262F for crew update? ... [y/N]
```

Answer `y` only if the id is the one in the first line of **your offline** `crewwire.pub` (or what `minisign -V` shows for it): the server could be compromised and offer its own key. The question is asked only when `crew join` runs from a terminal in a user install with no key pinned yet, and the answer is read from the terminal, so an agent cannot answer it. Otherwise nothing is pinned and the join prints what to run instead: `crew update --set-key FILE` (user install), or `sudo crew install --system --update-key FILE` (system install, where the worker cannot write `/etc/crew/update.pub`), with the key saved to FILE by the owner. A key already pinned is never replaced from a join, even by a different offered key (which is reported and ignored); rotating stays `crew update --set-key` (section 7).

The trusted comment matters: `scripts/sign-release.sh` signs with `-t "crewwire VERSION TARGET NAME"`, which binds the version, so an older signed binary cannot be served as a newer one. A signature made by hand without `-t` binds the bytes only; sign with the script.

## 7. Rotation and revocation

What the first version does and does not do:

- **Rotation**: generate a new key, sign new releases with it, and pin the new public key on every machine by hand (`crew update --set-key crewwire.pub`, which replaces the old pin; `sudo crew install --system --update-key crewwire.pub` in a system install). Machines still pinning the old key will reject releases signed by the new one; there is no automatic key handover, because an automatic handover signed by a stolen key would defeat the point.
- **Revocation**: there is no revocation list. If the key is compromised, the answer is to stop trusting it: every machine must replace the pin (which makes the old key's signatures be refused), then you publish new releases signed with the new key. Until a machine is re-pinned, it still trusts the stolen key. Nothing tells machines about the compromise automatically.
- A lost key (not stolen) is the same operation: new key, re-pin everywhere.
- Keep a record of which key signed which version.

## What an attacker can and cannot do

For machines that pinned the key (`crew update --set-key`); for a machine without one, the "cannot" column does not hold.

| Attacker holds | Can | Cannot |
|---|---|---|
| The Crewwire server or its admin token | Replace or delete published binaries and signatures, withhold updates, serve an old signed version (rollback) | Produce a signature that verifies against the pinned key, so a swapped binary is refused |
| The GitHub repository or release | Change the unsigned CI assets, and the CI workflow itself | Sign them. You catch it only if you compare against a build you trust before signing: signing is your approval of those bytes, so check the checksums and the release page before you sign |
| The LAN | Read and modify traffic between a machine and the server, block updates | Make a client accept a binary without a valid signature |
| The offline private key and its password | Sign any binary | Nothing is left: rotate (section 7) |

Not covered: a signed but vulnerable old version stays installable where a machine runs an even older one (`crew update` installs only newer versions, and the signed trusted comment names the version, so an old binary cannot pass for a new one, but the server can withhold the newest); a release signed without the `crewwire VERSION ...` comment is bound only by its bytes; and a compromised machine that holds the pin (in a user install, anything running as the user can replace `update.pub`).
