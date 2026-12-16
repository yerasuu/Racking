#!/usr/bin/env bash
# Sign the binaries of a downloaded release offline with minisign (decision #128, docs/signing.md).
#
#   scripts/sign-release.sh VERSION [--dir DIR] [--key FILE] [--pub FILE] [--dry-run] [--publish]
#
# VERSION      X.Y.Z (a leading v is accepted)
# --dir DIR    the downloaded release assets (default ./release-VERSION; `gh release download vX.Y.Z -D DIR`)
# --key FILE   minisign secret key (default ~/.minisign/racking.key); minisign asks for its password itself
# --pub FILE   minisign public key to verify each signature against (default ./racking.pub)
# --dry-run    check SHA256SUMS and print what would be signed and published; sign nothing, run nothing
# --publish    after signing and verifying everything, run each `rack publish` (stops on the first failure)
# Steps: SHA256SUMS is verified first (any mismatch aborts), every binary NAME-TARGET[.exe] is signed to
# FILE.minisig, every signature is verified, then the `rack publish --target T --sig FILE.minisig FILE` commands
# are printed. Archives (.tar.gz, .zip) are not signed. The script never reads or prints the key password.
set -euo pipefail

usage() { sed -n '2,/^set -e/p' "$0" | sed 's/^# \{0,1\}//' | head -n -1; }
die() { echo "sign-release: $*" >&2; exit 1; }

version=""
dir=""
key="$HOME/.minisign/racking.key"
pub="./racking.pub"
dry=0
publish=0
while [ $# -gt 0 ]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --dir) [ $# -ge 2 ] || die "--dir needs a value"; dir=$2; shift ;;
    --key) [ $# -ge 2 ] || die "--key needs a value"; key=$2; shift ;;
    --pub) [ $# -ge 2 ] || die "--pub needs a value"; pub=$2; shift ;;
    --dry-run) dry=1 ;;
    --publish) publish=1 ;;
    -*) echo "sign-release: unknown option: $1" >&2; usage >&2; exit 2 ;;
    *) [ -z "$version" ] || die "one VERSION only"; version=$1 ;;
  esac
  shift
done
[ -n "$version" ] || { usage >&2; exit 2; }
version=${version#v}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "VERSION must be a stable X.Y.Z, got '$version'"
[ -n "$dir" ] || dir="./release-$version"
[ "$dry" = 0 ] || [ "$publish" = 0 ] || die "--dry-run and --publish exclude each other"

[ -d "$dir" ] || die "$dir is not a directory (gh release download v$version -D $dir)"
[ -f "$dir/SHA256SUMS" ] || die "$dir/SHA256SUMS is missing"

echo "== verifying SHA256SUMS in $dir"
(cd "$dir" && sha256sum --check --strict SHA256SUMS) || die "checksum mismatch: do not sign anything from $dir"

# Binaries are the listed files that are neither archives, signatures nor the sums themselves.
files=()
while read -r _ name; do
  name=${name#\*}
  case $name in
    *.tar.gz | *.zip | *.minisig | SHA256SUMS) continue ;;
    */* | "") die "unexpected path in SHA256SUMS: '$name'" ;;
  esac
  files+=("$name")
done <"$dir/SHA256SUMS"
[ ${#files[@]} -gt 0 ] || die "no binaries listed in $dir/SHA256SUMS"

targets=(x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-pc-windows-gnu)
declare -A target_of
for f in "${files[@]}"; do
  stem=${f%.exe}
  found=""
  for t in "${targets[@]}"; do
    case $stem in *-"$t") found=$t ;; esac
  done
  [ -n "$found" ] || die "cannot tell the target of '$f' (known: ${targets[*]})"
  target_of[$f]=$found
done

if [ "$dry" = 1 ]; then
  echo "== dry run: nothing is signed or published"
  for f in "${files[@]}"; do
    t=${target_of[$f]}
    echo "would sign   minisign -Sm $dir/$f -s $key -t \"racking $version $t ${f%"-$t"*}\""
    echo "would verify minisign -Vm $dir/$f -p $pub"
    echo "rack publish --target $t --sig $dir/$f.minisig $dir/$f"
  done
  exit 0
fi

command -v minisign >/dev/null || die "minisign is not installed"
[ -f "$key" ] || die "secret key $key not found (--key)"
[ -f "$pub" ] || die "public key $pub not found (--pub)"

echo "== signing (minisign asks for the key password)"
for f in "${files[@]}"; do
  t=${target_of[$f]}
  name=${f%"-$t"*}
  minisign -Sm "$dir/$f" -s "$key" -t "racking $version $t $name"
done

echo "== verifying every signature against $pub"
for f in "${files[@]}"; do
  [ -f "$dir/$f.minisig" ] || die "$dir/$f.minisig was not written"
  minisign -Vm "$dir/$f" -p "$pub" -x "$dir/$f.minisig" || die "signature of $f does not verify against $pub"
done

cmds=()
for f in "${files[@]}"; do
  cmds+=("rack publish --target ${target_of[$f]} --sig $dir/$f.minisig $dir/$f")
done
if [ "$publish" = 1 ]; then
  echo "== publishing"
  for f in "${files[@]}"; do
    echo "+ rack publish --target ${target_of[$f]} --sig $dir/$f.minisig $dir/$f"
    rack publish --target "${target_of[$f]}" --sig "$dir/$f.minisig" "$dir/$f"
  done
else
  echo "== publish with (not run; add --publish to run them)"
  printf '%s\n' "${cmds[@]}"
fi
