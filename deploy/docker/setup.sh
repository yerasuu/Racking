#!/usr/bin/env bash
# Set up crewwire-server in Docker on this Raspberry Pi from the unpacked bundle (deploy/README.md). Run it here.
#
#   ./setup.sh --ip LAN_ADDRESS [--subnet CIDR] [--main NAME] [--dry-run]
#   ./setup.sh --show-token NAME
#   ./setup.sh --backup DIR [--dry-run]
#   ./setup.sh --status | --logs
#
# - writes config/server.toml (mode 600) with fresh random tokens, only if it does not exist: the main agent
#   (--main NAME, default linux; role main, admin) and two placeholder workers (ops, spare) that are not meant to be
#   used: workers join by pairing (`crew link NAME --role worker` on main). The tokens are never printed;
#   --show-token NAME prints one, on request only, for the machine that becomes main
# - writes .env with CREWWIRE_BIND_IP=LAN_ADDRESS (the only thing that decides who can reach the port)
# - docker compose up -d --build from the prebuilt binary, waits for the healthcheck and for GET /help
# - refuses an address that is not private (10/8, 172.16/12, 192.168/16), checks that Docker published the port on
#   that address only, and prints the DOCKER-USER rule that limits it to --subnet (default: the /24 of --ip)
# - --backup DIR: stops the server briefly (the database of a running server is never copied), archives the
#   racking-data volume (its name from before the rename, kept with the data) to DIR/crewwire-data-DATE.tgz and DIR/server-DATE.toml, starts it again
# Safe to run again. Update = unpack a newer bundle over this directory and run it again: config, .env, data stay.
# Nothing is opened to the Internet: do not forward the port.
set -euo pipefail

ip=""
subnet=""
backup=""
action=up
dry=0
main=linux
show=
while [ $# -gt 0 ]; do
  case $1 in
    --ip) ip=${2:?--ip needs the LAN address of this machine}; shift 2 ;;
    --subnet) subnet=${2:?--subnet needs a CIDR such as 192.168.1.0/24}; shift 2 ;;
    --backup) backup=${2:?--backup needs a directory}; action=backup; shift 2 ;;
    --status) action=status; shift ;;
    --logs) action=logs; shift ;;
    --main) main=${2:?--main needs the name of the main agent}; shift 2 ;;
    --show-token) show=${2:?--show-token needs an agent name}; action=show; shift 2 ;;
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

name_ok() { [[ $1 =~ ^[a-z0-9-]{1,32}$ ]]; }
# config/server.toml belongs to uid 10001 after setup: read it through a throwaway root container.
read_conf() { docker run --rm --user 0 -v "$PWD/config:/c:ro" debian:bookworm-slim cat /c/server.toml; }
if [ "$action" = show ]; then
  name_ok "$show" || { echo "--show-token: the name must be [a-z0-9-], up to 32 characters" >&2; exit 2; }
  if [ "$dry" = 1 ]; then
    echo "[dry-run] would print the token of agent $show from config/server.toml (read through a throwaway root container)"
    exit 0
  fi
  need_docker
  [ -e config/server.toml ] || { echo "config/server.toml does not exist: run the setup first" >&2; exit 1; }
  token=$(read_conf | awk -v n="$show" 'BEGIN { h = "[agents." n "]" } /^\[/ { cur = ($0 == h) } cur && /^token *=/ { gsub(/^token *= *"|" *$/, ""); print; found = 1; exit } END { exit !found }') \
    || { echo "no agent named $show in config/server.toml" >&2; exit 1; }
  echo "WARNING: this token is a secret: it is the password of agent $show. Do not paste it into a chat, a ticket or a shared log." >&2
  echo "$token"
  exit 0
fi

if [ "$action" = backup ]; then
  stamp=$(date +%Y%m%d-%H%M%S)
  if [ "$dry" = 1 ]; then
    echo "[dry-run] would stop crewwire, tar the racking-data volume to $backup/crewwire-data-$stamp.tgz, copy"
    echo "[dry-run] config/server.toml to $backup/server-$stamp.toml (mode 600), and start crewwire again"
    exit 0
  fi
  need_docker
  mkdir -p "$backup"
  backup=$(cd "$backup" && pwd)
  # The restart also happens when the archive fails.
  trap 'docker compose start crewwire >/dev/null' EXIT
  docker compose stop crewwire
  docker run --rm -v racking-data:/data:ro -v "$backup":/backup debian:bookworm-slim \
    tar czf "/backup/crewwire-data-$stamp.tgz" -C /data .
  if [ -e config/server.toml ]; then
    # config/server.toml belongs to uid 10001 after setup: read it through a throwaway root container.
    docker run --rm --user 0 -v "$PWD/config:/c:ro" -v "$backup":/backup debian:bookworm-slim \
      sh -c "cp /c/server.toml /backup/server-$stamp.toml && chown $(id -u):$(id -g) /backup/server-$stamp.toml && chmod 600 /backup/server-$stamp.toml"
  fi
  echo "backup in $backup: crewwire-data-$stamp.tgz, server-$stamp.toml (holds the tokens: keep it private, off the SD card)"
  exit 0
fi

if [ "$action" = status ] || [ "$action" = logs ]; then
  need_docker
  if [ "$action" = status ]; then docker compose ps; else docker compose logs --tail 100 -f crewwire; fi
  exit 0
fi

name_ok "$main" || { echo "--main must be [a-z0-9-], up to 32 characters" >&2; exit 2; }
case $main in ops | spare) echo "--main: $main is taken by a placeholder worker" >&2; exit 2 ;; esac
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
[ "$private" = 1 ] || { echo "--ip must be a private LAN address (10/8, 172.16/12, 192.168/16): Crewwire is for the local network only" >&2; exit 2; }
[ -z "$subnet" ] || [[ $subnet =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}/[0-9]{1,2}$ ]] || { echo "--subnet must be a CIDR such as 192.168.1.0/24" >&2; exit 2; }
[ -n "$subnet" ] || subnet="${ip%.*}.0/24"   # the /24 of the address unless --subnet says otherwise

for f in crewwire-server Dockerfile compose.yaml; do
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
  if [ "$dry" = 0 ] && ! read_conf 2>/dev/null | grep -E '^role *= *"main"' >/dev/null; then
    echo "note: it has no agent with role = \"main\". Add one by hand, with a token from \`openssl rand -hex 32\`:"
    echo "  [agents.$main]"
    echo "  token = \"...\""
    echo "  role = \"main\""
    echo "  admin = true"
    echo "then restart the server (docker compose restart crewwire)."
  fi
elif [ "$dry" = 1 ]; then
  echo "[dry-run] would write config/server.toml (mode 600) with main agent $main (role main, admin) and placeholder workers ops, spare, fresh tokens"
else
  umask 077
  mkdir -p config
  {
    cat <<'TOML'
# Written by setup.sh. The main agent is a file agent with admin = true: only file agents are linked with everyone and can
# be admin. ops and spare satisfy the "at least two agents" rule and give the worker role a home;
# other machines join with `crew link NAME --role worker` on main and `crew join CODE` on the worker.
bind = "0.0.0.0:7878"
allow_public_bind = true
allow_from = ["0.0.0.0/0", "::/0"]
data_dir = "/data"

TOML
    # Only agents of this file count as linked with everyone and can be admin: main must be one of them.
    printf '[agents.%s]\ntoken = "%s"\nrole = "main"\nadmin = true\n\n' "$main" "$(openssl rand -hex 32)"
    for n in ops spare; do
      printf '[agents.%s]\ntoken = "%s"\nrole = "worker"\n\n' "$n" "$(openssl rand -hex 32)"
    done
  } >config/server.toml
  chmod 600 config/server.toml
  echo "wrote config/server.toml (mode 600)"
fi

if [ "$dry" = 1 ]; then
  echo "[dry-run] would write .env with CREWWIRE_BIND_IP=$ip"
else
  ( umask 077; printf 'CREWWIRE_BIND_IP=%s\n' "$ip" >.env )
fi

# The container runs as uid 10001 and cannot read a 600 file owned by the host user: build first, then give
# config/server.toml to that uid with a throwaway root container (no sudo needed), then start.
run docker compose build
# A bundle from before the rename to crewwire ran as the compose project `racking`, which holds the port: it is
# taken down (its containers only; the racking-data volume, which this project uses too, stays).
if [ "$dry" = 1 ]; then
  echo "[dry-run] would take down the old compose project racking if it exists (its volume stays)"
elif [ -n "$(docker compose -p racking ps -aq 2>/dev/null)" ]; then
  docker compose -p racking down
fi
run docker run --rm --user 0 --entrypoint chown -v "$PWD/config:/c" "$(docker compose config --images | head -n1)" 10001:10001 /c/server.toml
run docker compose up -d

if [ "$dry" = 0 ]; then
  echo -n "waiting for the server "
  for _ in $(seq 1 60); do
    if curl -fsS "http://$ip:7878/help" >/dev/null 2>&1; then
      echo "up: http://$ip:7878"
      docker compose ps
      published=$(docker compose port crewwire 7878 2>/dev/null || true)
      case $published in
        "$ip:7878") echo "published only on $published" ;;
        *) echo "WARNING: Docker published the port on '$published', not on $ip:7878: fix CREWWIRE_BIND_IP in .env and run again" >&2; exit 1 ;;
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

Next:
  1. On the machine that becomes main ($main), give it its token (it asks on that terminal, or reads CREW_TOKEN):
       on this machine:  ./setup.sh --show-token $main      (prints a secret; copy it to that machine, not to a chat)
       on main:          scripts/lan/client-linux.sh --server http://$ip:7878 --token     (Windows: client-windows.ps1 -Token)
     This writes crew.conf (url and token, mode 600). Without a checkout, write ~/.config/crew/crew.conf by hand (mode 600):
       url = "http://$ip:7878"  and  token = "THE-TOKEN"
  2. For each worker, on main:  crew link NAME --role worker      (prints a code)
     on that worker:            crew join CODE --server http://$ip:7878
     (crewwire-server invite is only the bootstrap of a server whose file has no main agent.)
FW
