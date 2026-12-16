#!/usr/bin/env bash
# Cross-build crewwire-server for a Raspberry Pi 5 (aarch64) and pack a bundle to copy to it. Run on the workstation.
#
#   deploy/docker/build-pi-bundle.sh [--dry-run]
#
# Needs zig, cargo-zigbuild and the rustup target aarch64-unknown-linux-gnu (nothing here installs them).
# dist/pi/                          crewwire-server (aarch64), Dockerfile, compose.yaml, config/server.example.toml,
#                                   setup.sh, README.txt, SHA256SUMS
# dist/crewwire-pi-VERSION.tar.gz    that directory packed; the sha256 and the scp/ssh commands are printed, not run
# See deploy/README.md.
set -euo pipefail
cd "$(dirname "$0")/../.."

dry=0
for a in "$@"; do
  case $a in
    --dry-run) dry=1 ;;
    -h | --help) sed -n '2,/^set -e/p' "$0" | sed 's/^# \{0,1\}//' | head -n -1; exit 0 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

version=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="crewwire-server"))')
target=aarch64-unknown-linux-gnu
bin=target/$target/release/crewwire-server
out=dist/pi
tarball=dist/crewwire-pi-$version.tar.gz
echo "crewwire-server $version for $target (glibc 2.28), bundle $out, archive $tarball"

if [ "$dry" = 1 ]; then
  cat <<PLAN
[dry-run] cargo zigbuild --release --locked --target $target.2.28 -p crewwire-server
[dry-run] check $bin: ELF 64-bit ARM aarch64, interpreter /lib/ld-linux-aarch64.so.1, glibc <= 2.28
[dry-run] rm -rf $out; copy crewwire-server, Dockerfile (Dockerfile.prebuilt), compose.yaml (compose.bundle.yaml),
[dry-run]   config/server.example.toml, setup.sh, README.txt; write $out/SHA256SUMS
[dry-run] tar czf $tarball; print its sha256 and the scp/ssh commands
PLAN
  exit 0
fi

command -v cargo-zigbuild >/dev/null && command -v zig >/dev/null \
  || { echo "cargo-zigbuild and zig are needed (docs/building-windows.md)" >&2; exit 1; }
rustup target list --installed 2>/dev/null | grep -x "$target" >/dev/null \
  || { echo "rustup target $target is not installed: rustup target add $target" >&2; exit 1; }
cargo zigbuild --release --locked --target "$target.2.28" -p crewwire-server

# Through zig and glibc 2.28 the loader is the system one; a Nix loader would not exist in the container.
readelf -h "$bin" | grep 'Machine:.*AArch64' >/dev/null || { echo "$bin is not an aarch64 ELF" >&2; exit 1; }
file "$bin" | grep 'ARM aarch64' >/dev/null || { echo "file does not report ARM aarch64 for $bin" >&2; exit 1; }
readelf -l "$bin" | grep 'interpreter: /lib/ld-linux-aarch64.so.1' >/dev/null \
  || { echo "$bin does not use /lib/ld-linux-aarch64.so.1" >&2; exit 1; }
maxglibc=$(readelf -V "$bin" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -n1)
[ -z "$maxglibc" ] || [ "$(printf '%s\n2.28\n' "$maxglibc" | sort -V | tail -n1)" = 2.28 ] \
  || { echo "$bin needs glibc $maxglibc, more than 2.28" >&2; exit 1; }
file "$bin"
readelf -l "$bin" | grep interpreter
echo "needs glibc ${maxglibc:-none} at most"

rm -rf "$out"
mkdir -p "$out/config"
cp "$bin" "$out/crewwire-server"
cp deploy/docker/Dockerfile.prebuilt "$out/Dockerfile"
cp deploy/docker/compose.bundle.yaml "$out/compose.yaml"
cp config/server.example.toml "$out/config/server.example.toml"
cp deploy/docker/setup.sh "$out/setup.sh"
chmod 755 "$out/crewwire-server" "$out/setup.sh"
cat >"$out/README.txt" <<'TXT'
Crewwire server bundle for a Raspberry Pi 5 (aarch64, Docker with the compose plugin). Full guide: deploy/README.md.
1. Copy: unpack this archive on the Pi (a new one over the old updates it; config/server.toml, .env and data stay).
2. Run: ./setup.sh --ip PI_LAN_ADDRESS   (add --dry-run first to see the plan; --subnet CIDR for the firewall rule).
3. Join: docker compose exec crewwire crewwire-server invite --config /config/server.toml --name linux --role main
4. Then on each machine: crew join CODE --server http://PI_LAN_ADDRESS:7878   (LAN only, never forward the port).
5. Backup: ./setup.sh --backup DIR   (briefly stops the server); keep it and config/server.toml off the SD card.
TXT
(cd "$out" && find . -type f ! -name SHA256SUMS | sort | xargs sha256sum >SHA256SUMS)
rm -f "$tarball"
tar czf "$tarball" -C dist --owner=0 --group=0 pi
sum=$(sha256sum "$tarball" | cut -d' ' -f1)

echo "bundle:"
(cd "$out" && find . -type f | sort | xargs ls -l)
echo "$sum  $tarball"
cat <<CMDS

Copy and unpack (nothing was executed; replace PI_USER@PI_HOST):
  scp $tarball PI_USER@PI_HOST:
  ssh PI_USER@PI_HOST 'mkdir -p ~/crewwire && tar xzf ~/crewwire-pi-$version.tar.gz -C ~/crewwire --strip-components=1 && sha256sum -c ~/crewwire/SHA256SUMS'
  ssh PI_USER@PI_HOST 'cd ~/crewwire && ./setup.sh --ip PI_LAN_ADDRESS --dry-run'
Expected archive sha256: $sum
CMDS
