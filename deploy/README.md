# Deploying the server with Docker on a Raspberry Pi 5

Everything for a Docker deployment on a Pi 5 (arm64, Raspberry Pi OS or similar, Docker Engine and the compose plugin)
lives here. The server is cross-built on your workstation, so the Pi never compiles Rust. LAN only: never forward the
port, never publish on `0.0.0.0` or a public address ([docs/deploy.md](../docs/deploy.md), [SECURITY.md](../SECURITY.md)).

| File | What |
|---|---|
| `docker/build-pi-bundle.sh` | Workstation: cross-builds `racking-server` for aarch64 and packs `dist/racking-pi-VERSION.tar.gz` |
| `docker/setup.sh` | Goes into the bundle, runs on the Pi: config, `.env`, `docker compose up`, checks, backup |
| `docker/Dockerfile.prebuilt` | Same image as the root `Dockerfile`, around the prebuilt binary |
| `docker/compose.bundle.yaml` | The bundle's `compose.yaml` (same hardening as the root one) |
| `docker/compose.prebuilt.yaml` | Override for the root `compose.yaml`, to use the prebuilt binary from a checkout |

## 1. Build the bundle (workstation)

Needs `zig`, `cargo-zigbuild` and `rustup target add aarch64-unknown-linux-gnu` (nothing installs them for you).

```sh
deploy/docker/build-pi-bundle.sh --dry-run    # the plan
deploy/docker/build-pi-bundle.sh
```

It pins glibc 2.28, checks the ELF (aarch64, loader `/lib/ld-linux-aarch64.so.1`), writes `dist/pi/` and
`dist/racking-pi-VERSION.tar.gz`, and prints the sha256 and the `scp`/`ssh` commands (it runs none of them).

## 2. Copy and set up (the Pi)

```sh
scp dist/racking-pi-VERSION.tar.gz PI_USER@PI_HOST:
ssh PI_USER@PI_HOST 'mkdir -p ~/racking && tar xzf ~/racking-pi-VERSION.tar.gz -C ~/racking --strip-components=1'
ssh PI_USER@PI_HOST        # then, on the Pi:
cd ~/racking && ./setup.sh --ip PI_LAN_ADDRESS --dry-run && ./setup.sh --ip PI_LAN_ADDRESS
```

Give the Pi a fixed address first. `setup.sh` refuses an `--ip` that is not private, writes `config/server.toml` (mode
600, fresh tokens, never printed; the main agent `linux` with `admin = true`, changeable with `--main NAME`, plus two placeholder workers) and `.env`, builds the small runtime image, starts it, waits for `GET /help`, checks
that Docker published the port on that address only and prints the firewall rule. `--status` and `--logs` are shortcuts; `--show-token NAME` prints one agent's token on request (a secret).

## 3. Pair the machines

Exactly as [docs/setup-lan.md](../docs/setup-lan.md) describes. The main agent is in `server.toml` already. On the Pi,
from `~/racking`, print its token (a secret):

```sh
./setup.sh --show-token linux
```

On the machine that becomes main, `scripts/lan/client-linux.sh --server http://PI_LAN_ADDRESS:7878 --token` asks for it
and writes `rack.conf` (mode 600). Without a checkout, write `~/.config/rack/rack.conf` by hand (mode 600) with
`url = "http://PI_LAN_ADDRESS:7878"` and `token = "..."`. Workers are added from main: `rack link NAME --role worker`
there, `rack join CODE --server http://PI_LAN_ADDRESS:7878` on the worker.

## 4. Update

Build a new bundle, copy it, unpack it over the old directory (same `tar` command) and run `./setup.sh --ip PI_LAN_ADDRESS`
again. `config/server.toml`, `.env` and the `racking-data` volume are kept.

## 5. Backup

```sh
./setup.sh --backup /mnt/usb/racking-backup
```

It stops the server for a moment (the database of a running server is never copied, see
[docs/deploy.md](../docs/deploy.md#backup)), archives the `racking-data` volume plus a private copy of `server.toml`,
and starts it again. Keep backups off the SD card; they hold the tokens.

## 6. Firewall

Docker bypasses `ufw`. `setup.sh` prints the `DOCKER-USER` rule limiting port 7878 to your subnet (`--subnet`, default
the /24 of `--ip`); run it as root and make it persistent ([docs/deploy.md](../docs/deploy.md#firewall)).

## 7. Uninstall

```sh
cd ~/racking && docker compose down          # keeps the data
docker compose down -v                       # also deletes the racking-data volume (the database)
cd ~ && rm -r ~/racking                      # config, .env and the binary
```

## Alternative: build on the Pi

From a git checkout the root `Dockerfile` compiles the server on the Pi (slow the first time):
`scripts/lan/server-docker.sh --ip PI_LAN_ADDRESS`. From a checkout you can also reuse the root compose file with the
prebuilt binary: `docker compose -f compose.yaml -f deploy/docker/compose.prebuilt.yaml up -d --build`
(`RACKING_PREBUILT_DIR` names the unpacked bundle, default `dist/pi`).
