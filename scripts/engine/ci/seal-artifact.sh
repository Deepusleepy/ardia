#!/usr/bin/env bash
# Encrypts a PR job's engine archives to the store's age recipient and writes meta.json beside them, so the
# Actions artifact (readable by anyone signed in to GitHub) holds only ciphertext until Engine store moves it.
#
#   seal-artifact.sh --dir <archives> --recipient <file> --pr <n> --head <sha> --attempt <run attempt> --platform <p> --out <dir>
set -euo pipefail
dir="" recipient="" pr="" head="" attempt="" platform="" out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --dir) dir=$2; shift 2 ;;
    --recipient) recipient=$2; shift 2 ;;
    --pr) pr=$2; shift 2 ;;
    --head) head=$2; shift 2 ;;
    --attempt) attempt=$2; shift 2 ;;
    --platform) platform=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    -h | --help) awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"; exit 0 ;;
    *) echo "seal-artifact: unknown argument $1" >&2; exit 64 ;;
  esac
done
for v in dir recipient pr head attempt platform out; do [ -n "${!v}" ] || { echo "seal-artifact: --$v is required" >&2; exit 64; }; done
grep -Eqx 'age1[0-9a-z]{58}' "$recipient" || { echo "::error::$recipient holds no age recipient: the owner sets it up (spec/engine/ci.md)"; exit 1; }
if ! command -v age >/dev/null; then
  case "$(uname -s)" in
    Darwin) brew install -q age ;;
    *) sudo apt-get install -y -qq age >/dev/null ;;
  esac
fi
mkdir -p "$out"
files=()
for f in "$dir"/*; do
  [ -f "$f" ] || continue
  name=$(basename "$f")
  case "$name" in engine-key) continue ;; esac
  sha=$(shasum -a 256 "$f" | awk '{ print $1 }')
  size=$(wc -c <"$f" | tr -d ' ')
  age -R "$recipient" -o "$out/$name.age" "$f"
  files+=("$(printf '{"name":"%s","sha256":"%s","size":%s}' "$name" "$sha" "$size")")
done
[ ${#files[@]} -gt 0 ] || { echo "seal-artifact: nothing to seal in $dir" >&2; exit 1; }
key=$(cat "$dir/engine-key" 2>/dev/null || echo "")
joined=$(IFS=,; echo "${files[*]}")
printf '{"format":1,"pr":%s,"head":"%s","attempt":%s,"platform":"%s","key":"%s","files":[%s]}\n' \
  "$pr" "$head" "$attempt" "$platform" "$key" "$joined" >"$out/meta.json"
