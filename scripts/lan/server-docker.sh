#!/usr/bin/env bash
# Set up racking-server in Docker on one LAN machine (a Raspberry Pi 5, say). Run it there, from a checkout.
#
#   scripts/lan/server-docker.sh --ip LAN_ADDRESS [--dry-run]
#
# - writes config/server.toml (mode 600) with fresh random tokens, only if it does not exist;
#   the tokens are never printed, and no agent of this file is meant to be used: real machines join by pairing
# - writes .env with RACKING_BIND_IP=LAN_ADDRESS (the only thing that decides who can reach the port)
# - docker compose up -d --build, waits for the healthcheck and for GET /help
# Safe to run again. Nothing is opened to the Internet: do not forward the port (docs/deploy.md).
set -euo pipefail

ip=""
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --ip) ip=${2:?--ip needs the LAN address of this machine}; shift 2 ;;
    --dry-run) dry=1; shift ;;
    -h | --help) sed -n '2,/^set -e/p' "$0" | sed 's/^# \{0,1\}//' | head -n -1; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
[[ $ip =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || { echo "--ip must be an IPv4 address (the LAN one, never 0.0.0.0)" >&2; exit 2; }
case $ip in 0.0.0.0 | 127.*) echo "--ip must be this machine's LAN address" >&2; exit 2 ;; esac

cd "$(dirname "$0")/../.."
run() { if [ "$dry" = 1 ]; then echo "[dry-run] $*"; else "$@"; fi; }

command -v docker >/dev/null || { echo "docker is not installed" >&2; exit 1; }
docker compose version >/dev/null 2>&1 || { echo "the docker compose plugin is missing" >&2; exit 1; }
command -v openssl >/dev/null || { echo "openssl is needed to make the tokens" >&2; exit 1; }

if [ -e config/server.toml ]; then
  echo "config/server.toml exists: left as it is"
elif [ "$dry" = 1 ]; then
  echo "[dry-run] would write config/server.toml (mode 600) with two placeholder worker agents and fresh tokens"
else
  umask 077
  {
    cat <<'TOML'
# Written by scripts/lan/server-docker.sh. The agents below only satisfy the server's "at least two agents" rule
# and give the roles a home; machines join with `racking-server invite` / `rack link` / `rack join`.
bind = "0.0.0.0:7878"
allow_public_bind = true
allow_from = ["0.0.0.0/0", "::/0"]
data_dir = "/data"

TOML
    for n in ops spare; do
      printf '[agents.%s]\ntoken = "%s"\nrole = "worker"\n\n' "$n" "$(openssl rand -hex 32)"
    done
  } >config/server.toml
  chmod 600 config/server.toml
  echo "wrote config/server.toml (mode 600)"
fi

if [ "$dry" = 1 ]; then
  echo "[dry-run] would write .env with RACKING_BIND_IP=$ip"
else
  ( umask 077; printf 'RACKING_BIND_IP=%s\n' "$ip" >.env )
fi

run docker compose up -d --build

if [ "$dry" = 0 ]; then
  echo -n "waiting for the server "
  for _ in $(seq 1 60); do
    if curl -fsS "http://$ip:7878/help" >/dev/null 2>&1; then
      echo "up: http://$ip:7878"
      docker compose ps
      cat <<NEXT

Next, still on this machine (it asks on this terminal, so run it yourself):
  docker compose exec racking racking-server invite --config /config/server.toml --name linux --role main
Then on the machine that becomes main: rack join CODE --server http://$ip:7878
See docs/setup-lan.md.
NEXT
      exit 0
    fi
    echo -n .
    sleep 2
  done
  echo
  echo "the server did not answer on http://$ip:7878/help; see: docker compose logs racking" >&2
  exit 1
fi
