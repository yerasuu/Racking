#!/usr/bin/env bash
# Set up this Linux machine as a Racking agent. Run it on the machine that joins.
#
#   scripts/lan/client-linux.sh --server http://HOST:7878 [--code CODE] [--dry-run]
#
# - checks that the server answers (GET /help needs no token)
# - installs rack and racking-mcp with install/install.sh when they are not on PATH
# - with --code: rack join CODE --server URL (an existing rack.conf is kept as rack.conf.bak by --force)
# - writes ~/.config/rack/worker-settings.json from `rack policy settings` (the hook, mode auto by default)
# Registering the MCP tools and starting the session stay yours: the last lines print the commands.
set -euo pipefail

server=""
code=""
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --server) server=${2:?--server needs a URL}; shift 2 ;;
    --code) code=${2:?--code needs the pairing code}; shift 2 ;;
    --dry-run) dry=1; shift ;;
    -h | --help) sed -n '2,/^set -e/p' "$0" | sed 's/^# \{0,1\}//' | head -n -1; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
[[ $server =~ ^http://[^/]+$ ]] || { echo "--server must look like http://HOST:7878" >&2; exit 2; }
host=${server#http://}; host=${host%%:*}
if ! [[ $host =~ ^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|127\.|169\.254\.) ]] && [[ $host != localhost && $host != *.local && $host != *.lan ]]; then
  echo "refusing $server: Racking has no TLS and is for the local network only (private address or a .local/.lan name)" >&2
  exit 2
fi
cd "$(dirname "$0")/../.."
run() { if [ "$dry" = 1 ]; then echo "[dry-run] $*"; else "$@"; fi; }

curl -fsS --max-time 5 "$server/help" >/dev/null || { echo "no answer from $server/help: is the server up and this machine on the LAN?" >&2; exit 1; }
echo "server answers: $server"

if ! command -v rack >/dev/null || ! command -v racking-mcp >/dev/null; then
  run install/install.sh
  export PATH="$HOME/.local/bin:$PATH"
fi
[ "$dry" = 1 ] || rack --version

conf=${XDG_CONFIG_HOME:-$HOME/.config}/rack
if [ -n "$code" ]; then
  if [ -e "$conf/rack.conf" ]; then
    echo "an existing $conf/rack.conf will be kept as rack.conf.bak (--force)"
    run rack join "$code" --server "$server" --force
  else
    run rack join "$code" --server "$server"
  fi
elif [ ! -e "$conf/rack.conf" ]; then
  echo "no rack.conf yet: ask the owner for a pairing code and run again with --code CODE"
fi

if [ "$dry" = 0 ] && [ -e "$conf/rack.conf" ]; then
  ( umask 077; rack policy settings >"$conf/worker-settings.json" )
  echo "wrote $conf/worker-settings.json"
  rack mode || true
fi

cat <<NEXT

Register the tools once:   claude mcp add --scope user --transport stdio racking -- racking-mcp
Start a worker session:    claude --settings $conf/worker-settings.json
Mode (default auto):       rack mode set profile | auto | off   (see rack help mode)
NEXT
