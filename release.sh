#!/usr/bin/env bash
# Releases the SDK from the checkout it runs in: tags its commit v<version>, the version
# Cargo.toml names, pushes the tag, and records the release on Steery's sdk-releases train.
#
#   ./release.sh
#
# Needs a clean checkout of a commit on origin/main whose Cargo.toml names a new version,
# rustup, and `steery` on PATH (or STEERY=/path/to/steery) signed in to the steery-dev workspace.
set -euo pipefail

[[ $# -eq 0 ]] || { echo "usage: $0" >&2; exit 2; }
cd "$(git rev-parse --show-toplevel)"
steery=${STEERY:-steery}

# Resolve cargo through rustup and put its toolchain bin first on PATH so a Homebrew
# cargo/rustc earlier in PATH never shadows the rustup toolchain.
rustup_bin=""
if [[ ${RUSTUP+x} ]]; then
  if [[ -n "$RUSTUP" ]]; then
    rustup_bin=$(command -v "$RUSTUP" 2>/dev/null || true)
  fi
elif ! rustup_bin=$(command -v rustup 2>/dev/null); then
  for candidate in "${CARGO_HOME:-$HOME/.cargo}/bin/rustup" /opt/homebrew/opt/rustup/bin/rustup /usr/local/opt/rustup/bin/rustup; do
    if [[ -x "$candidate" ]]; then
      rustup_bin=$candidate
      break
    fi
  done
fi
if [[ -z "$rustup_bin" ]]; then
  echo "release.sh: rustup is missing; install rustup (https://rustup.rs)" >&2
  exit 1
fi
if [[ -f rust-toolchain.toml ]]; then
  unset RUSTUP_TOOLCHAIN
fi
unset CARGO RUSTC
if ! cargo_bin=$("$rustup_bin" which cargo) || [[ -z "$cargo_bin" ]]; then
  echo "release.sh: rustup could not resolve cargo" >&2
  exit 1
fi
toolchain_bin=$(cd "$(dirname "$cargo_bin")" && pwd)
export PATH="$toolchain_bin:$PATH"

tag=v$(cargo pkgid | sed 's/.*[#@]//')
commit=$(git rev-parse HEAD)
git fetch --quiet --tags origin
git merge-base --is-ancestor "$commit" origin/main || { echo "release.sh: $commit is not on origin/main" >&2; exit 1; }
[[ -z $(git status --porcelain --untracked-files=no) ]] || { echo "release.sh: commit or drop the changes first" >&2; exit 1; }
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
  echo "release.sh: $tag exists: raise the version in Cargo.toml first" >&2
  exit 1
fi

# The train records `build` as this script starts, then `shipped`, or `fail` if it stops first.
# Each takes the release as `version`, and the commit's URL as `commit` (`fail`: the `reason`).
# Wait for each action's flow and require `state == "done"` because `weaves call` exits 0
# with JSON `{"state": "queued"|"refused"|"failed", ...}` when unawaited or refused.
record() {
  local action=$1 args=$2 said
  shift 2
  said=$("$steery" --workspace steery-dev weaves call --wait=120 \
    --address resource/sdk-releases --action "$action" --arguments "$args" \
    ${@+"$@"} </dev/null) || return 1
  python3 -c '
import json, sys
action, raw = sys.argv[1], sys.argv[2]
try:
    answer = json.loads(raw)
except Exception as exc:
    sys.stderr.write("release.sh: sdk-releases %s returned invalid JSON (%s): %s\n" % (action, exc, raw))
    sys.exit(1)
if not isinstance(answer, dict):
    sys.stderr.write("release.sh: sdk-releases %s returned unexpected payload: %s\n" % (action, raw))
    sys.exit(1)
state = answer.get("state")
if state == "done":
    sys.exit(0)
why = answer.get("why") or ""
if not why and answer.get("cards"):
    why = ", ".join(str(c) for c in answer["cards"])
if not why and answer.get("place") is not None:
    why = "place %s in queue" % answer["place"]
detail = (": " + why) if why else ""
sys.stderr.write("release.sh: sdk-releases %s %s%s\n" % (action, state or "unknown", detail))
sys.exit(1)
' "$action" "$said"
}
# A UUIDv7, the id `weaves call` takes: the same id again reads the act and acts nothing.
uuid7() {
  local ms hex
  ms=$(printf '%012x' $(($(date +%s) * 1000)))
  hex=$(od -An -N10 -tx1 /dev/urandom | tr -d ' \n')
  printf '%s-%s-7%s-%x%s-%s\n' "${ms:0:8}" "${ms:8:4}" "${hex:0:3}" $((8 + (0x${hex:3:1} & 3))) "${hex:4:3}" "${hex:7:12}"
}
commit_url=https://github.com/steery-dev/sdk/commit/$commit
record build "{\"version\":\"$tag\",\"commit\":\"$commit_url\"}"
step=tagging tagged=0 shipped=0
# A tag that never reached origin is deleted, so the same version can be released again.
trap 'code=$?; if [[ $code -ne 0 && $shipped -eq 0 ]]; then
  [[ $tagged -eq 0 ]] || git tag -d "$tag" >/dev/null || true
  record fail "{\"version\":\"$tag\",\"reason\":\"release.sh exited $code while $step\"}" || true
fi' EXIT

git tag -a "$tag" -m "steery-sdk ${tag#v}" "$commit"
tagged=1
step="pushing the tag"
git push --quiet origin "refs/tags/$tag"
shipped=1
shipment="{\"version\":\"$tag\",\"commit\":\"$commit_url\"}"
id=$(uuid7)
record shipped "$shipment" --id "$id" \
  --words "Pushed [its tag](https://github.com/steery-dev/sdk/tree/$tag)" || {
  echo "release.sh: $tag is pushed, but sdk-releases did not record it. Record it with:" >&2
  echo "  steery --workspace steery-dev weaves call --wait=120 --address resource/sdk-releases --action shipped --id $id --arguments '$shipment'" >&2
  exit 1
}
echo "release.sh: released and recorded $tag"
