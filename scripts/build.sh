#!/usr/bin/env bash
# Local build of everything a deployment needs, into dist/ (git-ignored).
#
#   scripts/build.sh [--no-windows] [--no-bundle]
#
# dist/linux/{crew,crewwire-mcp,crewwire-server}     x86_64 Linux release builds
# dist/windows/{crew.exe,crewwire-mcp.exe}          cross-built with zig (docs/building-windows.md)
# dist/crewwire-deploy-VERSION.tar.gz               the tracked tree at HEAD: Dockerfile, compose.yaml, config/,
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

version=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="crewwire-cli"))')
echo "building $version"
rm -rf dist
mkdir -p dist/linux dist/windows

# Through zig, pinned to glibc 2.28 and the system loader (/lib64/ld-linux-x86-64.so.2): a plain `cargo build` on a
# Nix-based toolchain links against a /nix/store loader that other machines do not have ("required file not found").
command -v cargo-zigbuild >/dev/null && command -v zig >/dev/null \
  || { echo "cargo-zigbuild and zig are needed (docs/building-windows.md)" >&2; exit 1; }
cargo zigbuild --release --locked --target x86_64-unknown-linux-gnu.2.28 -p crewwire-cli -p crewwire-mcp
# The server apart: its HTTPS client (rustls) must not be unified into `crew`'s build.
cargo zigbuild --release --locked --target x86_64-unknown-linux-gnu.2.28 -p crewwire-server
lin=target/x86_64-unknown-linux-gnu/release
cp "$lin/crew" "$lin/crewwire-mcp" "$lin/crewwire-server" dist/linux/
for b in crew crewwire-mcp crewwire-server; do
  readelf -l "dist/linux/$b" | grep 'interpreter: /lib64/ld-linux-x86-64.so.2' >/dev/null \
    || { echo "dist/linux/$b does not use the system loader" >&2; exit 1; }
done

if [ "$windows" = 1 ]; then
  cargo zigbuild --release --locked --target x86_64-pc-windows-gnu -p crewwire-cli -p crewwire-mcp
  cp target/x86_64-pc-windows-gnu/release/crew.exe target/x86_64-pc-windows-gnu/release/crewwire-mcp.exe dist/windows/
fi

if [ "$bundle" = 1 ]; then
  git archive --format=tar.gz --prefix="crewwire-$version/" -o "dist/crewwire-deploy-$version.tar.gz" HEAD
fi

(cd dist && find . -type f ! -name SHA256SUMS | sort | xargs sha256sum >SHA256SUMS)
echo "dist/ ready:"
cat dist/SHA256SUMS
echo "built from $(git rev-parse --short HEAD)$(git diff --quiet HEAD -- || echo ' (tracked files have uncommitted changes: the bundle holds HEAD only)')"
