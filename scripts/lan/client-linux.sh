#!/usr/bin/env bash
# Set up this Linux machine as a Crewwire agent. Run it on the machine that joins.
#
#   scripts/lan/client-linux.sh --server http://HOST:7878 [--code CODE | --token [--force]] [--dry-run]
#
# - checks that the server answers (GET /help needs no token)
# - installs crew and crewwire-mcp with install/install.sh when they are not on PATH
# - with --code: crew join CODE --server URL (an existing crew.conf is kept as crew.conf.bak by --force)
# - with --token (the main agent, whose token is in the server's config file): writes crew.conf (url and token, mode
#   600) from the environment variable CREW_TOKEN or a prompt, never from an argument; refuses to overwrite one
#   unless --force (the old one is kept as crew.conf.bak)
# - writes ~/.config/crew/worker-settings.json from `crew policy settings` (the hook, mode auto by default)
# Registering the MCP tools and starting the session stay yours: the last lines print the commands.
set -euo pipefail

server=""
code=""
use_token=0
force=0
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --server) server=${2:?--server needs a URL}; shift 2 ;;
    --code) code=${2:?--code needs the pairing code}; shift 2 ;;
    --token) use_token=1; shift ;;
    --force) force=1; shift ;;
    --dry-run) dry=1; shift ;;
    -h | --help) sed -n '2,/^set -e/p' "$0" | sed 's/^# \{0,1\}//' | head -n -1; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
[[ $server =~ ^http://[^/]+$ ]] || { echo "--server must look like http://HOST:7878" >&2; exit 2; }
host=${server#http://}; host=${host%%:*}
if ! [[ $host =~ ^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|127\.|169\.254\.) ]] && [[ $host != localhost && $host != *.local && $host != *.lan ]]; then
  echo "refusing $server: Crewwire has no TLS and is for the local network only (private address or a .local/.lan name)" >&2
  exit 2
fi
cd "$(dirname "$0")/../.."
run() { if [ "$dry" = 1 ]; then echo "[dry-run] $*"; else "$@"; fi; }

curl -fsS --max-time 5 "$server/help" >/dev/null || { echo "no answer from $server/help: is the server up and this machine on the LAN?" >&2; exit 1; }
echo "server answers: $server"

if ! command -v crew >/dev/null || ! command -v crewwire-mcp >/dev/null; then
  run install/install.sh
  export PATH="$HOME/.local/bin:$PATH"
fi
[ "$dry" = 1 ] || crew --version

conf=${XDG_CONFIG_HOME:-$HOME/.config}/crew
if [ "$use_token" = 1 ]; then
  [ -z "$code" ] || { echo "--token and --code are exclusive" >&2; exit 2; }
  if [ -e "$conf/crew.conf" ] && [ "$force" = 0 ]; then
    echo "$conf/crew.conf exists: not overwritten (use --force to replace it; the old one is kept as crew.conf.bak)" >&2
    exit 1
  fi
  if [ "$dry" = 1 ]; then
    echo "[dry-run] would read the token from CREW_TOKEN or a prompt and write $conf/crew.conf (mode 600) for $server"
  else
    tok=${CREW_TOKEN:-}
    if [ -z "$tok" ]; then
      [ -t 0 ] || { echo "set CREW_TOKEN or run this on a terminal: the token is not read from arguments" >&2; exit 1; }
      read -rsp "token of this agent (not shown): " tok; echo
    fi
    [[ $tok =~ ^[[:graph:]]{16,}$ && $tok != *\"* && $tok != *\\* ]] || { echo "that does not look like a token" >&2; exit 1; }
    ( umask 077; mkdir -p "$conf"; [ ! -e "$conf/crew.conf" ] || cp -p "$conf/crew.conf" "$conf/crew.conf.bak"
      printf 'url = "%s"\ntoken = "%s"\n' "$server" "$tok" >"$conf/crew.conf.new" && mv "$conf/crew.conf.new" "$conf/crew.conf" )
    chmod 600 "$conf/crew.conf"
    echo "wrote $conf/crew.conf (mode 600)"
  fi
elif [ -n "$code" ]; then
  if [ -e "$conf/crew.conf" ]; then
    echo "an existing $conf/crew.conf will be kept as crew.conf.bak (--force)"
    run crew join "$code" --server "$server" --force
  else
    run crew join "$code" --server "$server"
  fi
elif [ ! -e "$conf/crew.conf" ]; then
  echo "no crew.conf yet: ask the owner for a pairing code and run again with --code CODE (the main agent: --token)"
fi

if [ "$dry" = 0 ] && [ -e "$conf/crew.conf" ]; then
  ( umask 077; crew policy settings >"$conf/worker-settings.json" )
  echo "wrote $conf/worker-settings.json"
  crew mode || true
fi

cat <<NEXT

Register the tools once:   claude mcp add --scope user --transport stdio crewwire -- crewwire-mcp
Start a worker session:    claude --settings $conf/worker-settings.json
Mode (default auto):       crew mode set profile | auto | off   (see crew help mode)
NEXT
