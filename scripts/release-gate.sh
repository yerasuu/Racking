#!/usr/bin/env bash
# Release gate: refuses a tag that is not ready to publish.
# Usage: scripts/release-gate.sh vX.Y.Z      (stable)
#        scripts/release-gate.sh vX.Y.Z-N    (test build, published as a GitHub prerelease)
# Run from a checkout of the tagged commit, full history.
# Checks: the tag is annotated, matches the workspace version and the Cargo.lock entries, has the notes of its
# base X.Y.Z in tag-changelog/vX.Y.Z.md and its section in CHANGELOG.md, and its commit is on origin/main (stable)
# or on origin/develop (test build).
# Exit: 0 ready, 1 not ready (every failed check is printed), 2 usage error.
set -uo pipefail

tag=${1:-}
if ! [[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9]+)?$ ]]; then
  echo "usage: $0 vX.Y.Z | vX.Y.Z-N" >&2
  exit 2
fi
ver=${tag#v}
base=${ver%-*}
branch=main
[ "$base" = "$ver" ] || branch=develop
cd "$(git rev-parse --show-toplevel)" || exit 2
fail=0
bad() {
  echo "FAIL: $*" >&2
  fail=1
}

[ "$(git cat-file -t "refs/tags/$tag" 2>/dev/null)" = tag ] || bad "$tag is not an annotated tag"

cargo_ver=$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' Cargo.toml | head -n1)
[ "$cargo_ver" = "$ver" ] || bad "workspace version is '$cargo_ver', the tag says '$ver'"

[ -s "tag-changelog/v$base.md" ] || bad "tag-changelog/v$base.md is missing or empty"
grep -q "^## $base\$" CHANGELOG.md || bad "CHANGELOG.md has no '## $base' section"

# Every crate inherits the workspace version, and Cargo.lock names it for each of them.
for crate in crewwire-cli crewwire-server crewwire-mcp; do
  lock=$(awk -v c="$crate" '$0 == "name = \"" c "\"" {getline; split($0, q, "\""); print q[2]; exit}' Cargo.lock)
  [ "$lock" = "$ver" ] || bad "Cargo.lock has $crate at '$lock', not '$ver'"
done

if git rev-parse --verify -q "origin/$branch" >/dev/null; then
  git merge-base --is-ancestor "$tag^{commit}" "origin/$branch" || bad "$tag is not on origin/$branch (push $branch first)"
else
  bad "origin/$branch is not fetched: fetch the full history"
fi

[ "$fail" = 0 ] && echo "release gate: $tag is ready"
exit "$fail"
