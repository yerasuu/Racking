# Setting up Racking on the LAN

The server runs in Docker on one machine of the network (a Raspberry Pi 5 here); this Linux PC and a Windows PC join it. Nothing is exposed to the Internet ([SECURITY.md](../SECURITY.md), decision #57). Scripts live in [scripts/lan/](../scripts/lan/).

## 1. The server (on the Pi)

Needs Docker with the compose plugin, `openssl`, `git`. Give the Pi a fixed address (a DHCP reservation in the router), because every client stores it.

```sh
git clone https://github.com/yerasuu/Racking.git && cd Racking
scripts/lan/server-docker.sh --ip 192.168.1.50 --dry-run     # the plan, nothing changed
scripts/lan/server-docker.sh --ip 192.168.1.50
```

It writes `config/server.toml` (mode 600, fresh tokens, never printed) and `.env` with `RACKING_BIND_IP`, builds the image on the Pi (slow the first time, arm64 native), starts it and waits for `GET /help`. Rerunning it is safe: an existing config is kept. Data lives in the `racking-data` volume; keep backups off the SD card ([deploy.md](deploy.md#backup)). Updating: `git pull && docker compose up -d --build`.

## 2. This Linux PC becomes `main`

On the Pi, in the checkout, ask for the pairing code (it waits and asks on that terminal):

```sh
docker compose exec racking racking-server invite --config /config/server.toml --name linux --role main
```

On this PC, with the code it printed:

```sh
scripts/lan/client-linux.sh --server http://192.168.1.50:7878 --code ABCD-EFGH-JKMN-PQRS
```

Compare the four words on both screens and answer `y` on the Pi. An old `~/.config/rack/rack.conf` (the previous server) is kept as `rack.conf.bak`. Then register the tools and start sessions as the script prints.

## 3. The Windows PC joins as a worker

On the Pi, the same as for `main` with the other name:

```sh
docker compose exec racking racking-server invite --config /config/server.toml --name windows --role worker
```

On Windows, in PowerShell from a checkout or the unpacked release:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\lan\client-windows.ps1 -Server http://192.168.1.50:7878 -Code ABCD-EFGH-JKMN-PQRS
```

## 4. Check

```sh
rack whoami          # name, role, links
rack agents          # who is online
rack send windows "ping" --body "reply with rack result"    # from main
```

A worker starts in mode `auto` (nothing to confirm; protected files and `sudo` stay refused). `rack mode` shows it; `rack mode set off` is the emergency stop. Unattended checks: [modes-test.md](modes-test.md).

## What was not run

The scripts were written and syntax-checked on Linux without Docker, a Pi or Windows. The server script was run only as far as its argument checks; the Windows script never ran. Run each with its dry-run flag first.
