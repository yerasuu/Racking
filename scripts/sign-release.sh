#!/usr/bin/env bash
# Sign the binaries of a downloaded release offline with minisign (decision #128, docs/signing.md).
#
#   scripts/sign-release.sh VERSION [--dir DIR] [--key FILE] [--pub FILE] [--dry-run] [--upload] [--publish]
#
# VERSION      X.Y.Z, or a test build X.Y.Z-N (published in the pre slot); a leading v is accepted
# --dir DIR    the downloaded release assets (default ./release-VERSION; `gh release download vX.Y.Z -D DIR`)
# --key FILE   minisign secret key (default ~/.minisign/crewwire.key, or the older ~/.minisign/racking.key when only
#              that one exists); the password is asked once, see below
# --pub FILE   minisign public key to verify each signature against (default ./crewwire.pub, or ./racking.pub)
# --dry-run    check SHA256SUMS and print what would be signed, uploaded and published; sign nothing, run nothing
# --upload     after signing and verifying everything, upload the .minisig and .legacy.minisig files to the
#              GitHub release vVERSION (`gh release upload vVERSION FILES --clobber`); a server with
#              `[updates] github_repo` picks the signed binaries up within its sync_minutes (decision #167)
# --publish    after signing and verifying everything, run each `crew publish` (stops on the first failure); the
#              fallback for a server that does not sync from GitHub. --upload and --publish may go together.
# Steps: SHA256SUMS is verified first (any mismatch aborts), every binary NAME-TARGET[.exe] is signed to
# FILE.minisig, every signature is verified, then the `crew publish --target T --sig FILE.minisig FILE` commands
# are printed (`--program crewwire-mcp` added for crewwire-mcp-TARGET[.exe]). Archives (.tar.gz, .zip) are not signed. The script never reads or prints the key password: minisign asks for it once and the script signs with a temporary unencrypted copy of the key in RAM ($XDG_RUNTIME_DIR or /dev/shm), shredded on exit.
# Transition after the rename (decision #135, docs/updating.md): crew and crewwire-mcp are also signed a second time
# for the old program names, to FILE.legacy.minisig with the trusted comment "racking VERSION TARGET rack" (or
# racking-mcp) that clients from before the rename check, and published to the old slots too
# (`--program rack`, `--program racking-mcp`), so their `rack update` fetches the new binary.
set -euo pipefail

usage() { sed -n '2,/^set -e/p' "$0" | sed 's/^# \{0,1\}//' | head -n -1; }
die() { echo "sign-release: $*" >&2; exit 1; }

version=""
dir=""
key="$HOME/.minisign/crewwire.key"
[ -e "$key" ] || [ ! -e "$HOME/.minisign/racking.key" ] || key="$HOME/.minisign/racking.key"
pub="./crewwire.pub"
[ -e "$pub" ] || [ ! -e ./racking.pub ] || pub="./racking.pub"
dry=0
publish=0
upload=0
while [ $# -gt 0 ]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --dir) [ $# -ge 2 ] || die "--dir needs a value"; dir=$2; shift ;;
    --key) [ $# -ge 2 ] || die "--key needs a value"; key=$2; shift ;;
    --pub) [ $# -ge 2 ] || die "--pub needs a value"; pub=$2; shift ;;
    --dry-run) dry=1 ;;
    --publish) publish=1 ;;
    --upload) upload=1 ;;
    -*) echo "sign-release: unknown option: $1" >&2; usage >&2; exit 2 ;;
    *) [ -z "$version" ] || die "one VERSION only"; version=$1 ;;
  esac
  shift
done
[ -n "$version" ] || { usage >&2; exit 2; }
version=${version#v}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9]+)?$ ]] || die "VERSION must be X.Y.Z or a test build X.Y.Z-N, got '$version'"
[ -n "$dir" ] || dir="./release-$version"
[ "$dry" = 0 ] || [ "$publish" = 0 ] || die "--dry-run and --publish exclude each other"
[ "$dry" = 0 ] || [ "$upload" = 0 ] || die "--dry-run and --upload exclude each other"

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

# The server distributes crew and crewwire-mcp, apart (task #138): crewwire-mcp is
# published with --program crewwire-mcp, crew with no flag, so the command also works
# on an older crew that knows no --program. Other binaries (crewwire-server) are
# signed but not published: the server does not distribute them.
declare -A flag_of old_of
publishable=()
for f in "${files[@]}"; do
  stem=${f%.exe}
  case ${stem%"-${target_of[$f]}"} in
    crew) flag_of[$f]=""; old_of[$f]=rack ;;
    crewwire-mcp) flag_of[$f]="--program crewwire-mcp "; old_of[$f]=racking-mcp ;;
    *) continue ;;
  esac
  publishable+=("$f")
done
not_published() {
  for f in "${files[@]}"; do
    [ -n "${flag_of[$f]+set}" ] || echo "not published (the server distributes crew and crewwire-mcp only): $f"
  done
}

if [ "$dry" = 1 ]; then
  echo "== dry run: nothing is signed or published"
  for f in "${files[@]}"; do
    t=${target_of[$f]}
    echo "would sign   minisign -S -m $dir/$f -s $key -t \"crewwire $version $t ${f%"-$t"*}\""
    echo "would verify minisign -Vm $dir/$f -p $pub"
    [ -n "${flag_of[$f]+set}" ] || continue
    echo "would sign   minisign -S -m $dir/$f -s $key -x $dir/$f.legacy.minisig -t \"racking $version $t ${old_of[$f]}\""
    echo "crew publish --target $t --version $version ${flag_of[$f]}--sig $dir/$f.minisig $dir/$f"
    echo "crew publish --target $t --version $version --program ${old_of[$f]} --sig $dir/$f.legacy.minisig $dir/$f"
  done
  not_published
  sigs=()
  for f in "${files[@]}"; do
    sigs+=("$dir/$f.minisig")
    [ -z "${flag_of[$f]+set}" ] || sigs+=("$dir/$f.legacy.minisig")
  done
  echo "gh release upload v$version ${sigs[*]} --clobber"
  exit 0
fi

command -v minisign >/dev/null || die "minisign is not installed"
[ -f "$key" ] || die "secret key $key not found (--key)"
[ -f "$pub" ] || die "public key $pub not found (--pub)"

# minisign asks for the password at every signature, and there are a dozen. Ask once: minisign -C -W writes an
# unencrypted copy of the key (it asks for the password that one time) into RAM-backed storage, the signatures use
# that copy, and a trap shreds it on any exit. The key on disk is never changed.
ramdir=${XDG_RUNTIME_DIR:-/dev/shm}
[ -d "$ramdir" ] && [ -w "$ramdir" ] || die "no RAM-backed directory to hold the temporary key (XDG_RUNTIME_DIR, /dev/shm)"
tmpkey=$(mktemp "$ramdir/sign-release.XXXXXX")
trap 'shred -u "$tmpkey" 2>/dev/null || rm -f "$tmpkey"' EXIT
chmod 600 "$tmpkey"
cp "$key" "$tmpkey"
echo "== unlocking the key once (minisign asks for the password)"
minisign -C -W -s "$tmpkey" || die "could not unlock $key"
key=$tmpkey

echo "== signing"
for f in "${files[@]}"; do
  t=${target_of[$f]}
  name=${f%"-$t"*}
  minisign -S -m "$dir/$f" -s "$key" -x "$dir/$f.minisig" -t "crewwire $version $t $name"
  [ -z "${old_of[$f]+set}" ] \
    || minisign -S -m "$dir/$f" -s "$key" -x "$dir/$f.legacy.minisig" -t "racking $version $t ${old_of[$f]}"
done

echo "== verifying every signature against $pub"
for f in "${files[@]}"; do
  for sig in "$f.minisig" ${old_of[$f]+"$f.legacy.minisig"}; do
    [ -f "$dir/$sig" ] || die "$dir/$sig was not written"
    minisign -Vm "$dir/$f" -p "$pub" -x "$dir/$sig" || die "signature $sig does not verify against $pub"
  done
done

# The signatures for the GitHub release: every .minisig written above, legacy ones included.
sigs=()
for f in "${files[@]}"; do
  sigs+=("$dir/$f.minisig")
  [ -z "${old_of[$f]+set}" ] || sigs+=("$dir/$f.legacy.minisig")
done
if [ "$upload" = 1 ]; then
  command -v gh >/dev/null || die "gh is not installed (needed by --upload)"
  echo "== uploading the signatures to the GitHub release v$version"
  echo "+ gh release upload v$version ${sigs[*]} --clobber"
  gh release upload "v$version" "${sigs[@]}" --clobber || die "gh release upload failed"
else
  echo "== upload the signatures with (not run; add --upload to run it)"
  echo "gh release upload v$version ${sigs[*]} --clobber"
fi

cmds=()
for f in "${publishable[@]}"; do
  cmds+=("crew publish --target ${target_of[$f]} --version $version ${flag_of[$f]}--sig $dir/$f.minisig $dir/$f")
  cmds+=("crew publish --target ${target_of[$f]} --version $version --program ${old_of[$f]} --sig $dir/$f.legacy.minisig $dir/$f")
done
not_published
if [ "$publish" = 1 ]; then
  echo "== publishing"
  for f in "${publishable[@]}"; do
    flag=${flag_of[$f]}
    echo "+ crew publish --target ${target_of[$f]} --version $version $flag--sig $dir/$f.minisig $dir/$f"
    # shellcheck disable=SC2086 # $flag is empty or two words, on purpose
    crew publish --target "${target_of[$f]}" --version "$version" $flag--sig "$dir/$f.minisig" "$dir/$f"
    echo "+ crew publish --target ${target_of[$f]} --version $version --program ${old_of[$f]} --sig $dir/$f.legacy.minisig $dir/$f"
    crew publish --target "${target_of[$f]}" --version "$version" --program "${old_of[$f]}" --sig "$dir/$f.legacy.minisig" "$dir/$f"
  done
else
  echo "== publish with (not run; add --publish to run them)"
  printf '%s\n' "${cmds[@]}"
fi
