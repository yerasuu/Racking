#!/usr/bin/env bash
# Chooses which prerelease tags to delete: reads tag names on stdin, keeps the newest KEEP (default 3) by SemVer
# precedence (X, then Y, then Z, then N, all numeric: never by date or string order) and prints the rest, newest
# first. Only tags shaped vX.Y.Z-N are considered; every other line (stable tags, anything else) is ignored, so it
# can never be chosen for deletion. Fewer than KEEP tags: prints nothing.
# Usage: scripts/prune-prereleases.sh [--keep N] [--dry-run] < tags
#   default   prints one tag per line, to be deleted by the caller (release.yml: gh release delete TAG --cleanup-tag --yes)
#   --dry-run prints "would delete TAG" lines instead
# Exit: 0 ok, 2 usage error.
set -euo pipefail

keep=3
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --dry-run) dry=1 ;;
    --keep)
      shift
      keep=${1:-}
      ;;
    *)
      echo "usage: $0 [--keep N] [--dry-run] < tags" >&2
      exit 2
      ;;
  esac
  shift
done
if ! [[ $keep =~ ^[0-9]+$ ]]; then
  echo "usage: $0 [--keep N] [--dry-run] < tags (N is a number)" >&2
  exit 2
fi

# "X Y Z N tag", sorted numerically, newest first; the first KEEP are skipped.
{ grep -E '^v[0-9]+\.[0-9]+\.[0-9]+-[0-9]+$' || true; } |
  awk '{ t = substr($0, 2); split(t, a, /[.-]/); print a[1], a[2], a[3], a[4], $0 }' |
  sort -k1,1nr -k2,2nr -k3,3nr -k4,4nr -u |
  tail -n +"$((keep + 1))" |
  while read -r _ _ _ _ tag; do
    if [ "$dry" = 1 ]; then echo "would delete $tag"; else echo "$tag"; fi
  done
