#!/usr/bin/env bash
# Local build of everything a deployment needs, into dist/ (git-ignored).
#
#   scripts/build.sh [--no-windows] [--no-bundle]
#
# dist/linux/{rack,racking-mcp,racking-server}     x86_64 Linux release builds
# dist/windows/{rack.exe,racking-mcp.exe}          cross-built with zig (docs/building-windows.md)
# dist/racking-deploy-VERSION.tar.gz               the tracked tree at HEAD: Dockerfile, compose.yaml, config/,
#                                                  scripts/lan, docs: copy it to the Pi and run scripts/lan/server-docker.sh
# dist/SHA256SUMS                                  checksums of all of the above
# The server image itself is built on the Pi (native arm64): `docker compose up -d --build`.
set -euo pipefail
cd "$(dirname "$0")/.."

windows=1
bundle=1
for a in "$@"; do
  case $a in
    --no-windows) windows=0 ;;
    --no-bundle) bundle=0 ;;
    -h | --help) sed -n '2,/^set -e/p' "$0" | sed 's/^# \{0,1\}//' | head -n -1; exit 0 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

version=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="rack"))')
echo "building $version"
rm -rf dist
mkdir -p dist/linux dist/windows

cargo build --release --locked -p rack -p racking-mcp -p racking-server
cp target/release/rack target/release/racking-mcp target/release/racking-server dist/linux/

if [ "$windows" = 1 ]; then
  command -v cargo-zigbuild >/dev/null && command -v zig >/dev/null \
    || { echo "cargo-zigbuild and zig are needed for Windows (docs/building-windows.md), or pass --no-windows" >&2; exit 1; }
  cargo zigbuild --release --locked --target x86_64-pc-windows-gnu -p rack -p racking-mcp
  cp target/x86_64-pc-windows-gnu/release/rack.exe target/x86_64-pc-windows-gnu/release/racking-mcp.exe dist/windows/
fi

if [ "$bundle" = 1 ]; then
  git archive --format=tar.gz --prefix="racking-$version/" -o "dist/racking-deploy-$version.tar.gz" HEAD
fi

(cd dist && find . -type f ! -name SHA256SUMS | sort | xargs sha256sum >SHA256SUMS)
echo "dist/ ready:"
cat dist/SHA256SUMS
echo "built from $(git rev-parse --short HEAD)$(git diff --quiet HEAD -- || echo ' (tracked files have uncommitted changes: the bundle holds HEAD only)')"
