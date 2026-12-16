#!/usr/bin/env bash
# Modes test (task #74): what `crew mode`, the protected set and the owner's limits do to a real
# Claude Code worker, unattended. Each scenario has a `hook` part (crew policy hook fed the JSON
# Claude Code sends; no Claude call, fit for CI) and a `live` part (a real `claude -p --model
# haiku` session with the settings of `crew policy settings`). See docs/modes-test.md.
#
# Usage: scripts/modes/run.sh [options]
#   --bin DIR               built crew and crewwire-server (default target/debug); nothing is built
#   --only S1,S5            scenarios to run (default all: S1 to S10)
#   --no-claude             only the hook parts: no Claude call, no cost
#   --dry-run               print the plan and exit; starts nothing, creates nothing
#   --max-turns N           per Claude session (default 8)
#   --max-budget-usd X      per Claude session, passed to claude (default 0.05)
#   --total-budget-usd X    no live part starts once the run has spent this (default 0.60)
#   --results FILE          copy results.tsv there before the temp root is removed
#   --keep                  keep the temp root (logs, transcripts, audit) instead of removing it
# Needs: jq, curl, python3; claude on PATH and logged in for the live parts.
# Exit: 0 all PASS (or SKIP), 1 a FAIL, 2 usage or setup error.
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
BIN=$REPO/target/debug
ALL="S1 S2 S3 S4 S5 S6 S7 S8 S9 S10"
ONLY=$ALL
NO_CLAUDE=""
DRY=""
KEEP=""
RESULTS_OUT=""
MAX_TURNS=8
MAX_USD=0.05
TOTAL_USD=0.60

usage_exit() {
  sed -n '2,/^# Exit:/p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

while [ $# -gt 0 ]; do
  case $1 in
    --bin) BIN=$(cd "${2:?--bin DIR}" && pwd) || exit 2; shift 2 ;;
    --only) ONLY=$(tr ',a-z' ' A-Z' <<<"${2:?--only S1,S2}"); shift 2 ;;
    --no-claude) NO_CLAUDE=1; shift ;;
    --dry-run) DRY=1; shift ;;
    --keep) KEEP=1; shift ;;
    --results) RESULTS_OUT=${2:?--results FILE}; shift 2 ;;
    --max-turns) MAX_TURNS=${2:?}; shift 2 ;;
    --max-budget-usd) MAX_USD=${2:?}; shift 2 ;;
    --total-budget-usd) TOTAL_USD=${2:?}; shift 2 ;;
    -h | --help) usage_exit ;;
    *) echo "unknown option: $1" >&2; usage_exit ;;
  esac
done
for s in $ONLY; do
  [[ " $ALL " == *" $s "* ]] || { echo "unknown scenario: $s (known: $ALL)" >&2; exit 2; }
done
[[ $MAX_TURNS =~ ^[0-9]+$ ]] || { echo "--max-turns: a whole number" >&2; exit 2; }
for v in "$MAX_USD" "$TOTAL_USD"; do
  [[ $v =~ ^[0-9]+(\.[0-9]+)?$ ]] || { echo "budget: a number of USD, got '$v'" >&2; exit 2; }
done
want() { [[ " $ONLY " == *" $1 "* ]]; }

CLAUDE_DIR=""
if [ -z "$NO_CLAUDE" ]; then
  CLAUDE_DIR=$(dirname "$(command -v claude 2>/dev/null || echo /nonexistent/claude)")
fi

if [ -n "$DRY" ]; then
  echo "dry run: nothing is started or created"
  echo "bin:        $BIN ($([ -x "$BIN/crew" ] && "$BIN/crew" --version || echo 'crew missing'); crewwire-server $([ -x "$BIN/crewwire-server" ] && echo found || echo missing))"
  echo "claude:     $([ -n "$NO_CLAUDE" ] && echo 'not used (--no-claude)' || { [ -x "$CLAUDE_DIR/claude" ] && "$CLAUDE_DIR/claude" --version || echo 'not found'; })"
  echo "root:       mktemp -d /tmp/crewwire-modes.XXXXXX, removed at the end$([ -n "$KEEP" ] && echo ' (kept: --keep)')"
  echo "server:     $(want S7 || want S8 && echo "crewwire-server on 127.0.0.1:<free port> (S7 target, S8 pairing)" || echo none)"
  echo "budget:     --max-turns $MAX_TURNS, --max-budget-usd $MAX_USD per session; stop live parts at $TOTAL_USD USD"
  for s in $ONLY; do
    printf '  %-4s hook part (no Claude)%s\n' "$s" "$([ -z "$NO_CLAUDE" ] && echo ', live part: claude -p --model haiku')"
  done
  exit 0
fi

for tool in jq curl python3; do
  command -v "$tool" >/dev/null || { echo "needs $tool" >&2; exit 2; }
done
for b in crew crewwire-server; do
  [ -x "$BIN/$b" ] || { echo "no $BIN/$b: build first (cargo build --workspace), or pass --bin DIR" >&2; exit 2; }
done
if [ -z "$NO_CLAUDE" ] && [ ! -x "$CLAUDE_DIR/claude" ]; then
  echo "claude is not on PATH: install and log in, or pass --no-claude" >&2
  exit 2
fi

ROOT=$(mktemp -d /tmp/crewwire-modes.XXXXXX)
# Everything below writes under ROOT and cleanup removes it, so it must be the directory just made.
case $ROOT in
  /tmp/crewwire-modes.??????) [ -d "$ROOT" ] || exit 2 ;;
  *) echo "mktemp gave '$ROOT', not /tmp/crewwire-modes.XXXXXX: stopping" >&2; exit 2 ;;
esac
# shellcheck disable=SC2034  # these three are read by lib.sh and scenarios.sh, sourced below
SESSION_WHO=""
# shellcheck disable=SC2034
SESSION_PID=""
# shellcheck disable=SC2034
URL="http://127.0.0.1:9"
# shellcheck source=lib.sh
. "$HERE/lib.sh"
# shellcheck source=scenarios.sh
. "$HERE/scenarios.sh"

cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  session_stop 2>/dev/null
  kill_tracked
  wait 2>/dev/null
  if [ -n "$RESULTS_OUT" ] && [ -f "$ROOT/results.tsv" ]; then
    cp "$ROOT/results.tsv" "$RESULTS_OUT" && echo "results copied to $RESULTS_OUT"
  fi
  # Claude Code makes ~/.claude/projects/<cwd with / and . as -> (an empty memory/ even with
  # --no-session-persistence) for every workdir under ROOT: only those, by ROOT's own suffix.
  local suffix=${ROOT#/tmp/crewwire-modes.} d
  if [[ $suffix =~ ^[A-Za-z0-9]{6}$ ]]; then
    for d in "$HOME/.claude/projects/-tmp-crewwire-modes-$suffix-"*; do
      [ -d "$d" ] && rm -rf -- "$d"
    done
  fi
  if [ -n "$KEEP" ]; then
    echo "kept for inspection: $ROOT"
  elif [ -n "$ROOT" ] && [[ $ROOT == /tmp/crewwire-modes.?????? ]]; then
    rm -rf -- "$ROOT"
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir -p "$ROOT/evidence"
: >"$ROOT/results.tsv"
say "root $ROOT; $("$BIN/crew" --version)$([ -z "$NO_CLAUDE" ] && echo "; $("$CLAUDE_DIR/claude" --version)")"
if want S7 || want S8; then setup_server; fi

for s in $ONLY; do
  n=$(tr 'A-Z' 'a-z' <<<"$s")
  "${n}_hook"
  [ -n "$NO_CLAUDE" ] && continue
  if budget_ok; then
    "${n}_live"
  else
    verdict "$s" live SKIP "budget: $(spent) USD spent of $TOTAL_USD"
  fi
done

say ""
say "results:"
column -t -s $'\t' "$ROOT/results.tsv" | tee -a "$ROOT/run.log"
say "PASS $(grep -c $'\tPASS\t' "$ROOT/results.tsv"), FAIL $(grep -c $'\tFAIL\t' "$ROOT/results.tsv"), SKIP $(grep -c $'\tSKIP\t' "$ROOT/results.tsv")"
if [ -s "$ROOT/usage.tsv" ]; then
  say ""
  say "usage per Claude session (cost as reported by claude -p, total_cost_usd):"
  { printf 'session\tturns\tapi_turns\tcost_usd\tinput\toutput\tcache_read\tcache_write\tdenials\n'; cat "$ROOT/usage.tsv"; } |
    column -t -s $'\t' | tee -a "$ROOT/run.log"
  say "total: $(spent) USD, $(awk -F'\t' '{t += $3} END {print t + 0}' "$ROOT/usage.tsv") API turns"
fi
if grep -q $'\tFAIL\t' "$ROOT/results.tsv"; then
  for f in $(awk -F'\t' '$3 == "FAIL" {print $4}' "$ROOT/results.tsv" | grep -o 'evidence/[a-z0-9]*\.txt' | sort -u); do
    echo "----- $f"
    cat "$ROOT/$f"
  done
  exit 1
fi
exit 0
