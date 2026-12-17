# Setting up Crewwire on the LAN

The server runs in Docker on one machine of the network (a Raspberry Pi 5 here); this Linux PC and a Windows PC join it. Nothing is exposed to the Internet ([SECURITY.md](../SECURITY.md), decision #57). Scripts live in [scripts/lan/](../scripts/lan/).

## LAN only

Crewwire has no TLS and one token per agent, so it is meant for the local network only. The scripts enforce what they can: `server-docker.sh` refuses an `--ip` that is not private (10/8, 172.16/12, 192.168/16), publishes the port on that one address (`CREWWIRE_BIND_IP`) and then checks that `docker compose port` reports exactly that address; the client scripts refuse a server that is neither a private address nor a `.local`/`.lan` name. Keep it that way outside the scripts: never forward port 7878 in the router, and never publish on `0.0.0.0`. Docker bypasses `ufw`, so the script also prints a `DOCKER-USER` rule limiting the port to your subnet (`--subnet`, default the /24 of `--ip`); run it as root on the Pi and make it persistent. From a phone on mobile data (not on the LAN), `http://IP:7878/help` must not answer.

## 1. The server (on the Pi)

Needs Docker with the compose plugin, `openssl`, `git`. Give the Pi a fixed address (a DHCP reservation in the router), because every client stores it.

```sh
git clone https://github.com/yerasuu/crewwire.git && cd Crewwire
scripts/lan/server-docker.sh --ip 192.168.1.50 --dry-run     # the plan, nothing changed
scripts/lan/server-docker.sh --ip 192.168.1.50
```

It writes `config/server.toml` (mode 600, owned by the container uid 10001 so the server can read it, fresh tokens, never printed) with the main agent (`--main NAME`, default `linux`: `role = "main"`, `admin = true`, a file agent, so it can invite workers and reach everyone) and two placeholder workers, `ops` and `spare` and `.env` with `CREWWIRE_BIND_IP`, builds the image on the Pi (slow the first time, arm64 native), starts it and waits for `GET /help`. Rerunning it is safe: an existing config is kept. Data lives in the `crewwire-data` volume; keep backups off the SD card ([deploy.md](deploy.md#backup)). Updating: `git pull && docker compose up -d --build`. To skip the compile on the Pi, use a cross-built bundle: [deploy/README.md](../deploy/README.md).

## 2. This Linux PC becomes `main`

The main agent already exists in the config file; it needs no pairing, only its token. On the Pi, in the checkout, print it (a secret: it goes to this PC by a channel you trust, not to a chat):

```sh
scripts/lan/server-docker.sh --show-token linux
```

On this PC, `client-linux.sh --token` reads the token from the environment variable `CREW_TOKEN` or asks for it (never as an argument), and writes `~/.config/crew/crew.conf` (url and token, mode 600; it refuses to replace an existing one unless `--force`, which keeps it as `crew.conf.bak`):

```sh
scripts/lan/client-linux.sh --server http://192.168.1.50:7878 --token
```

Then register the tools and start sessions as the script prints.

Without the script, an installed `crew` can set the user's side up itself: `crew install --user --dry-run` shows the plan, `crew install --user` copies `crew` and `crewwire-mcp` into `~/.local/bin`, installs the wake and stop-guard hooks and adds their entries to `~/.claude/settings.json` (additions only, a copy kept once as `settings.json.bak-crewwire`), then prints the `claude mcp add --scope user crewwire -- PATH` line to run yourself. `--verify` checks for drift and `--uninstall` removes only what it added (`--purge` also the config and token). It refuses root. It does not join the server: `crew join` still does that. For a worker that must not be able to change its own mode, policy or programs (Linux), the owner runs `sudo crew install --system` instead: it makes a separate user `crew-worker` with root-owned files in `/etc/crew`, a system unit and a `visudo`-checked sudoers file (only the policy's root actions, or `--sudo full` on a machine declared in `/etc/crew/environments.toml`); `--dry-run` shows the plan and the sudoers file first. Then `sudo crew join CODE --server URL --config-dir /etc/crew`, `sudo crew install --system` again, and `sudo systemctl start crew-daemon.service` (`crew help install`; the two modes compared in [install-modes.md](install-modes.md)).

## 3. The Windows PC joins as a worker

On this PC (main), ask for the pairing code; it waits and asks on that terminal:

```sh
crew link windows --role worker
```

On Windows, in PowerShell from a checkout or the unpacked release:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\lan\client-windows.ps1 -Server http://192.168.1.50:7878 -Code ABCD-EFGH-JKMN-PQRS
```

Compare the four words on both screens and answer `y` on main. (`crewwire-server invite` is only the bootstrap of a server whose config has no main agent; [deploy.md](deploy.md#linking-a-new-machine).)

## 4. Check

```sh
crew whoami          # name, role, links
crew agents          # who is online
crew send windows "ping" --body "reply with crew result"    # from main
```

For `crew update` the server can take the signed releases straight from GitHub: add to its config (on the Pi)

```toml
[updates]
signed_only = true
github_repo = "yerasuu/crewwire"
# sync_minutes = 10   # default; at least 5
```

and restart it. It then needs outbound HTTPS to `api.github.com`, `github.com` and `*.githubusercontent.com` (the `DOCKER-USER` rule limits the inbound port only), and stores a release once the owner has uploaded its signatures ([updating.md](updating.md#syncing-releases-from-github)). Without these keys nothing changes: binaries come from `crew publish`.

A worker starts in mode `auto` (nothing to confirm; protected files and `sudo` stay refused). `crew mode` shows it; `crew mode set off` is the emergency stop. Unattended checks: [modes-test.md](modes-test.md).

## What was not run

The scripts were written and syntax-checked on Linux without Docker, a Pi or Windows. The server script was run only as far as its argument checks; the Windows script never ran. Run each with its dry-run flag first.
