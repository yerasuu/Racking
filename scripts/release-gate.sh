#!/usr/bin/env bash
# Release gate: refuses a stable tag that is not ready to publish.
# Usage: scripts/release-gate.sh vX.Y.Z      (run from a checkout of the tagged commit, full history)
# Checks: the tag is a stable one, is annotated, matches the workspace version, has its notes in
# tag-changelog/ and its section in CHANGELOG.md, and its commit is on origin/main.
# Exit: 0 ready, 1 not ready (every failed check is printed), 2 usage error.
set -uo pipefail

tag=${1:-}
if ! [[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "usage: $0 vX.Y.Z (a stable tag; X.Y.Z-N test builds are never published)" >&2
  exit 2
fi
ver=${tag#v}
cd "$(git rev-parse --show-toplevel)" || exit 2
fail=0
bad() {
  echo "FAIL: $*" >&2
  fail=1
}

[ "$(git cat-file -t "refs/tags/$tag" 2>/dev/null)" = tag ] || bad "$tag is not an annotated tag"

cargo_ver=$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' Cargo.toml | head -n1)
[ "$cargo_ver" = "$ver" ] || bad "workspace version is '$cargo_ver', the tag says '$ver'"

[ -s "tag-changelog/$tag.md" ] || bad "tag-changelog/$tag.md is missing or empty"
grep -q "^## $ver\$" CHANGELOG.md || bad "CHANGELOG.md has no '## $ver' section"

# Every crate inherits the workspace version, and Cargo.lock names it for each of them.
for crate in crewwire-cli crewwire-server crewwire-mcp; do
  lock=$(awk -v c="$crate" '$0 == "name = \"" c "\"" {getline; gsub(/[^0-9.]/, "", $0); print; exit}' Cargo.lock)
  [ "$lock" = "$ver" ] || bad "Cargo.lock has $crate at '$lock', not '$ver'"
done

if git rev-parse --verify -q origin/main >/dev/null; then
  git merge-base --is-ancestor "$tag^{commit}" origin/main || bad "$tag is not on origin/main (fast-forward main first)"
else
  bad "origin/main is not fetched: fetch the full history"
fi

[ "$fail" = 0 ] && echo "release gate: $tag is ready"
exit "$fail"
