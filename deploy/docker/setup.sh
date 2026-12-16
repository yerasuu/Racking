#!/usr/bin/env bash
# Set up racking-server in Docker on this Raspberry Pi from the unpacked bundle (deploy/README.md). Run it here.
#
#   ./setup.sh --ip LAN_ADDRESS [--subnet CIDR] [--dry-run]
#   ./setup.sh --backup DIR [--dry-run]
#   ./setup.sh --status | --logs
#
# - writes config/server.toml (mode 600) with fresh random tokens, only if it does not exist;
#   the tokens are never printed, and the two placeholder agents are not meant to be used: machines join by pairing
# - writes .env with RACKING_BIND_IP=LAN_ADDRESS (the only thing that decides who can reach the port)
# - docker compose up -d --build from the prebuilt binary, waits for the healthcheck and for GET /help
# - refuses an address that is not private (10/8, 172.16/12, 192.168/16), checks that Docker published the port on
#   that address only, and prints the DOCKER-USER rule that limits it to --subnet (default: the /24 of --ip)
# - --backup DIR: stops the server briefly (the database of a running server is never copied), archives the
#   racking-data volume to DIR/racking-data-DATE.tgz and DIR/server-DATE.toml, starts it again
# Safe to run again. Update = unpack a newer bundle over this directory and run it again: config, .env, data stay.
# Nothing is opened to the Internet: do not forward the port.
set -euo pipefail

ip=""
subnet=""
backup=""
action=up
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --ip) ip=${2:?--ip needs the LAN address of this machine}; shift 2 ;;
    --subnet) subnet=${2:?--subnet needs a CIDR such as 192.168.1.0/24}; shift 2 ;;
    --backup) backup=${2:?--backup needs a directory}; action=backup; shift 2 ;;
    --status) action=status; shift ;;
    --logs) action=logs; shift ;;
    --dry-run) dry=1; shift ;;
    -h | --help) sed -n '2,/^set -e/p' "$0" | sed 's/^# \{0,1\}//' | head -n -1; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

cd "$(dirname "$0")"
run() { if [ "$dry" = 1 ]; then echo "[dry-run] $*"; else "$@"; fi; }
need_docker() {
  command -v docker >/dev/null || { echo "docker is not installed (Docker Engine and the compose plugin are needed)" >&2; exit 1; }
  docker compose version >/dev/null 2>&1 || { echo "the docker compose plugin is missing" >&2; exit 1; }
}

if [ "$action" = backup ]; then
  stamp=$(date +%Y%m%d-%H%M%S)
  if [ "$dry" = 1 ]; then
    echo "[dry-run] would stop racking, tar the racking-data volume to $backup/racking-data-$stamp.tgz, copy"
    echo "[dry-run] config/server.toml to $backup/server-$stamp.toml (mode 600), and start racking again"
    exit 0
  fi
  need_docker
  mkdir -p "$backup"
  backup=$(cd "$backup" && pwd)
  # The restart also happens when the archive fails.
  trap 'docker compose start racking >/dev/null' EXIT
  docker compose stop racking
  docker run --rm -v racking-data:/data:ro -v "$backup":/backup debian:bookworm-slim \
    tar czf "/backup/racking-data-$stamp.tgz" -C /data .
  if [ -e config/server.toml ]; then
    # config/server.toml belongs to uid 10001 after setup: read it through a throwaway root container.
    docker run --rm --user 0 -v "$PWD/config:/c:ro" -v "$backup":/backup debian:bookworm-slim \
      sh -c "cp /c/server.toml /backup/server-$stamp.toml && chown $(id -u):$(id -g) /backup/server-$stamp.toml && chmod 600 /backup/server-$stamp.toml"
  fi
  echo "backup in $backup: racking-data-$stamp.tgz, server-$stamp.toml (holds the tokens: keep it private, off the SD card)"
  exit 0
fi

if [ "$action" = status ] || [ "$action" = logs ]; then
  need_docker
  if [ "$action" = status ]; then docker compose ps; else docker compose logs --tail 100 -f racking; fi
  exit 0
fi

[[ $ip =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || { echo "--ip must be an IPv4 address (the LAN one, never 0.0.0.0)" >&2; exit 2; }
# LAN only: the port is published on one private address, never on every interface or a public one.
IFS=. read -r o1 o2 o3 o4 <<<"$ip"
for o in "$o1" "$o2" "$o3" "$o4"; do
  [ "$((10#$o))" -le 255 ] || { echo "--ip is not a valid IPv4 address" >&2; exit 2; }
done
o1=$((10#$o1)); o2=$((10#$o2))
private=0
[ "$o1" = 10 ] && private=1
[ "$o1" = 192 ] && [ "$o2" = 168 ] && private=1
[ "$o1" = 172 ] && [ "$o2" -ge 16 ] && [ "$o2" -le 31 ] && private=1
[ "$private" = 1 ] || { echo "--ip must be a private LAN address (10/8, 172.16/12, 192.168/16): Racking is for the local network only" >&2; exit 2; }
[ -z "$subnet" ] || [[ $subnet =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}/[0-9]{1,2}$ ]] || { echo "--subnet must be a CIDR such as 192.168.1.0/24" >&2; exit 2; }
[ -n "$subnet" ] || subnet="${ip%.*}.0/24"   # the /24 of the address unless --subnet says otherwise

for f in racking-server Dockerfile compose.yaml; do
  [ -e "$f" ] || { echo "$f is missing: run this from the unpacked bundle" >&2; exit 1; }
done

if [ "$dry" = 1 ]; then
  echo "[dry-run] plan for $ip (firewall subnet $subnet); nothing is changed"
  for c in docker openssl curl; do
    command -v "$c" >/dev/null || echo "[dry-run] note: $c is not installed here, a real run would stop"
  done
else
  need_docker
  command -v openssl >/dev/null || { echo "openssl is needed to make the tokens" >&2; exit 1; }
  command -v curl >/dev/null || { echo "curl is needed to wait for the server" >&2; exit 1; }
fi

if [ -e config/server.toml ]; then
  echo "config/server.toml exists: left as it is"
elif [ "$dry" = 1 ]; then
  echo "[dry-run] would write config/server.toml (mode 600) with two placeholder worker agents and fresh tokens"
else
  umask 077
  mkdir -p config
  {
    cat <<'TOML'
# Written by setup.sh. The agents below only satisfy the server's "at least two agents" rule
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

# The container runs as uid 10001 and cannot read a 600 file owned by the host user: build first, then give
# config/server.toml to that uid with a throwaway root container (no sudo needed), then start.
run docker compose build
run docker run --rm --user 0 --entrypoint chown -v "$PWD/config:/c" "$(docker compose config --images | head -n1)" 10001:10001 /c/server.toml
run docker compose up -d

if [ "$dry" = 0 ]; then
  echo -n "waiting for the server "
  for _ in $(seq 1 60); do
    if curl -fsS "http://$ip:7878/help" >/dev/null 2>&1; then
      echo "up: http://$ip:7878"
      docker compose ps
      published=$(docker compose port racking 7878 2>/dev/null || true)
      case $published in
        "$ip:7878") echo "published only on $published" ;;
        *) echo "WARNING: Docker published the port on '$published', not on $ip:7878: fix RACKING_BIND_IP in .env and run again" >&2; exit 1 ;;
      esac
      break
    fi
    echo -n .
    sleep 2
  done
  if [ -z "${published:-}" ]; then
    echo
    echo "the server did not answer on http://$ip:7878/help; see: ./setup.sh --logs" >&2
    exit 1
  fi
fi

cat <<FW

Optional, as root: Docker bypasses ufw, so limit the port to this network in the DOCKER-USER chain (run once; make
it persistent with your distribution's tool, e.g. iptables-persistent):
  iptables -I DOCKER-USER -p tcp --dport 7878 ! -s $subnet -j DROP
Check from a machine outside $subnet that http://$ip:7878/help does not answer. Never forward the port in the router.

Next, still on this machine (it asks on this terminal, so run it yourself):
  docker compose exec racking racking-server invite --config /config/server.toml --name linux --role main
Then on the machine that becomes main: rack join CODE --server http://$ip:7878
FW
