#!/usr/bin/env bash
# End-to-end test for steery-dev/sdk release.sh covering package-release weave call
# awaiting, refusal/queued handling before tagging, tag-push failure cleanup + fail trap,
# happy-path release, post-push shipped failure recovery output, and rustup resolution.
set -euo pipefail

repo_root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

setup_fixture() {
  local dir=$1
  mkdir -p "$dir/origin.git" "$dir/work" "$dir/bin" "$dir/toolchain/bin"
  git init --bare --quiet "$dir/origin.git"
  git init --quiet "$dir/work"
  git -C "$dir/work" config user.email "test@example.com"
  git -C "$dir/work" config user.name "Test"
  cp "$repo_root/release.sh" "$dir/work/release.sh"
  chmod +x "$dir/work/release.sh"
  git -C "$dir/work" add release.sh
  git -C "$dir/work" commit --quiet -m "init"
  git -C "$dir/work" remote add origin "$dir/origin.git"
  git -C "$dir/work" push --quiet -u origin HEAD:main

  # Stub rustup: resolves toolchain cargo.
  cat >"$dir/bin/rustup" <<EOF
#!/usr/bin/env bash
set -euo pipefail
echo "rustup \$*" >>"\$TEST_LOG"
if [[ "\${1:-}" == "which" && "\${2:-}" == "cargo" ]]; then
  echo "$dir/toolchain/bin/cargo"
  exit 0
fi
echo "unexpected rustup invocation: \$*" >&2
exit 1
EOF
  chmod +x "$dir/bin/rustup"

  cat >"$dir/toolchain/bin/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "cargo $*" >>"$TEST_LOG"
printf 'path+file:///tmp/steery-sdk#%s\n' "${PKG_VERSION:-28.5.0}"
EOF
  chmod +x "$dir/toolchain/bin/cargo"

  cat >"$dir/bin/steery" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "steery $*" >>"$TEST_LOG"
action=""
has_wait=0
prev=""
for a in "$@"; do
  if [[ "$prev" == "--action" ]]; then
    action=$a
  fi
  case "$a" in
    --wait|--wait=*) has_wait=1 ;;
  esac
  prev=$a
done

# Mirror real `steery weaves call`: omitting --wait immediately returns exit 0 with state=queued.
if [[ $has_wait -eq 0 ]]; then
  printf '{"state":"queued","place":1}\n'
  exit 0
fi

case "$action" in
  build)   printf '%s\n' "${BUILD_RESPONSE:-{\"state\":\"done\"}}" ;;
  shipped) printf '%s\n' "${SHIPPED_RESPONSE:-{\"state\":\"done\"}}" ;;
  fail)    printf '%s\n' "${FAIL_RESPONSE:-{\"state\":\"done\"}}" ;;
  *)       printf '{"state":"done"}\n' ;;
esac
EOF
  chmod +x "$dir/bin/steery"
}

assert_contains() {
  local haystack=$1 needle=$2 label=$3
  if [[ "$haystack" != *"$needle"* ]]; then
    echo "FAIL ($label): expected output to contain: $needle" >&2
    echo "Actual:" >&2
    echo "$haystack" >&2
    exit 1
  fi
}

assert_not_contains() {
  local haystack=$1 needle=$2 label=$3
  if [[ "$haystack" == *"$needle"* ]]; then
    echo "FAIL ($label): expected output NOT to contain: $needle" >&2
    echo "Actual:" >&2
    echo "$haystack" >&2
    exit 1
  fi
}

# 1. Refused build: awaits, exits non-zero with refusal reason, creates/pushes no tag, does not call fail.
case1="$tmp/case1"
setup_fixture "$case1"
set +e
err1=$(cd "$case1/work" && PATH="$case1/bin:$PATH" STEERY="$case1/bin/steery" TEST_LOG="$case1/log" \
  PKG_VERSION=28.4.1 \
  BUILD_RESPONSE='{"state":"refused","why":"v28.4.1 is published already or older than v28.4.1. Take the next version after v28.4.1, then build again"}' \
  /bin/bash "$case1/work/release.sh" 2>&1)
code1=$?
set -e
log1=$(cat "$case1/log" 2>/dev/null || true)
[[ $code1 -ne 0 ]] || { echo "FAIL (case1): expected non-zero exit when build is refused, got 0" >&2; exit 1; }
assert_contains "$log1" "--wait" "case1 weaves call uses --wait"
assert_contains "$err1" "v28.4.1 is published already or older than v28.4.1" "case1 prints refusal reason"
assert_not_contains "$log1" "--action fail" "case1 does not call fail when build was refused"
! git -C "$case1/work" rev-parse -q --verify refs/tags/v28.4.1 >/dev/null || { echo "FAIL (case1): tag v28.4.1 should not exist locally" >&2; exit 1; }
! git -C "$case1/origin.git" rev-parse -q --verify refs/tags/v28.4.1 >/dev/null || { echo "FAIL (case1): tag v28.4.1 should not exist on origin" >&2; exit 1; }

# 2. Queued (timed-out wait) build: aborts before tagging.
case2="$tmp/case2"
setup_fixture "$case2"
set +e
err2=$(cd "$case2/work" && PATH="$case2/bin:$PATH" STEERY="$case2/bin/steery" TEST_LOG="$case2/log" \
  BUILD_RESPONSE='{"state":"queued","place":2}' \
  /bin/bash "$case2/work/release.sh" 2>&1)
code2=$?
set -e
[[ $code2 -ne 0 ]] || { echo "FAIL (case2): expected non-zero exit when build stays queued, got 0" >&2; exit 1; }
assert_contains "$err2" "queued" "case2 prints queued state"
! git -C "$case2/origin.git" rev-parse -q --verify refs/tags/v28.5.0 >/dev/null || { echo "FAIL (case2): tag should not be pushed" >&2; exit 1; }

# 3. Happy path: awaits build, creates and pushes tag, awaits shipped.
case3="$tmp/case3"
setup_fixture "$case3"
(cd "$case3/work" && PATH="$case3/bin:$PATH" STEERY="$case3/bin/steery" TEST_LOG="$case3/log" \
  /bin/bash "$case3/work/release.sh" >/dev/null)
log3=$(cat "$case3/log")
assert_contains "$log3" "--action build" "case3 records build"
assert_contains "$log3" "--action shipped" "case3 records shipped"
assert_not_contains "$log3" "--action fail" "case3 does not call fail"
git -C "$case3/origin.git" rev-parse -q --verify refs/tags/v28.5.0 >/dev/null || { echo "FAIL (case3): tag v28.5.0 missing on origin" >&2; exit 1; }

# 4. Shipped failure after tag push: exits non-zero, prints recovery command with --wait, does not call fail.
case4="$tmp/case4"
setup_fixture "$case4"
set +e
err4=$(cd "$case4/work" && PATH="$case4/bin:$PATH" STEERY="$case4/bin/steery" TEST_LOG="$case4/log" \
  SHIPPED_RESPONSE='{"state":"failed","why":"shipped flow failed"}' \
  /bin/bash "$case4/work/release.sh" 2>&1)
code4=$?
set -e
log4=$(cat "$case4/log")
[[ $code4 -ne 0 ]] || { echo "FAIL (case4): expected non-zero exit when shipped fails, got 0" >&2; exit 1; }
assert_contains "$err4" "shipped flow failed" "case4 prints shipped failure reason"
assert_contains "$err4" "Record it with:" "case4 prints manual shipped recovery command"
assert_contains "$err4" "--wait=" "case4 recovery command includes --wait"
assert_not_contains "$log4" "--action fail" "case4 does not call fail after tag push"

# 5. Tag push failure: trap deletes local tag and records fail with --wait.
case5="$tmp/case5"
setup_fixture "$case5"
chmod -R a-w "$case5/origin.git/refs/tags" "$case5/origin.git/objects"
set +e
(cd "$case5/work" && PATH="$case5/bin:$PATH" STEERY="$case5/bin/steery" TEST_LOG="$case5/log" \
  /bin/bash "$case5/work/release.sh" >/dev/null 2>&1)
code5=$?
set -e
chmod -R u+w "$case5/origin.git"
log5=$(cat "$case5/log")
[[ $code5 -ne 0 ]] || { echo "FAIL (case5): expected non-zero exit when git push fails, got 0" >&2; exit 1; }
assert_contains "$log5" "--action fail" "case5 records fail on push error"
! git -C "$case5/work" rev-parse -q --verify refs/tags/v28.5.0 >/dev/null || { echo "FAIL (case5): local tag should be deleted on push failure" >&2; exit 1; }

# 6. Homebrew cargo shadowing PATH: rustup toolchain bin goes first so Homebrew cargo is never called.
case6="$tmp/case6"
setup_fixture "$case6"
mkdir -p "$case6/homebrew/bin"
cat >"$case6/homebrew/bin/cargo" <<'EOF'
#!/usr/bin/env bash
echo "homebrew-cargo $*" >>"$TEST_LOG"
exit 101
EOF
chmod +x "$case6/homebrew/bin/cargo"
(cd "$case6/work" && PATH="$case6/homebrew/bin:$case6/bin:$PATH" CARGO="$case6/homebrew/bin/cargo" RUSTC="$case6/homebrew/bin/rustc" \
  STEERY="$case6/bin/steery" TEST_LOG="$case6/log" \
  /bin/bash "$case6/work/release.sh" >/dev/null)
log6=$(cat "$case6/log")
assert_contains "$log6" "rustup which cargo" "case6 resolves toolchain via rustup which cargo"
assert_contains "$log6" "cargo pkgid" "case6 runs rustup cargo pkgid"
assert_not_contains "$log6" "homebrew-cargo" "case6 never invokes shadowing Homebrew cargo"

# 7. Missing rustup: exits 1 with one clear line before recording build.
case7="$tmp/case7"
setup_fixture "$case7"
set +e
err7=$(cd "$case7/work" && PATH="$case7/bin:$PATH" RUSTUP="" STEERY="$case7/bin/steery" TEST_LOG="$case7/log" \
  /bin/bash "$case7/work/release.sh" 2>&1)
code7=$?
set -e
log7=$(cat "$case7/log" 2>/dev/null || true)
[[ $code7 -ne 0 ]] || { echo "FAIL (case7): expected non-zero exit when rustup is missing, got 0" >&2; exit 1; }
assert_contains "$err7" "release.sh: rustup is missing" "case7 prints clear missing-rustup message"
assert_not_contains "$log7" "--action build" "case7 stops before recording build"

echo "PASS: all 7 sdk release.sh end-to-end scenarios passed"
