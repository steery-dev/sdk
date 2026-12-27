#!/usr/bin/env bash
# Tests rustup toolchain resolution in steery-dev/sdk release.sh:
# shadows PATH with a failing Homebrew cargo and verifies rustup's cargo wins,
# and verifies missing rustup stops immediately before calling steery or tagging.
set -euo pipefail

repo_root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

setup_fixture() {
  local dir=$1
  mkdir -p "$dir/origin.git" "$dir/work" "$dir/bin" "$dir/toolchain/bin" "$dir/homebrew/bin"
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

  cat >"$dir/homebrew/bin/cargo" <<'EOF'
#!/usr/bin/env bash
echo "homebrew-cargo $*" >>"$TEST_LOG"
echo "homebrew cargo must not run" >&2
exit 101
EOF
  chmod +x "$dir/homebrew/bin/cargo"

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
printf 'path+file:///tmp/steery-sdk#%s\n' "${PKG_VERSION:-28.2.2}"
EOF
  chmod +x "$dir/toolchain/bin/cargo"

  cat >"$dir/bin/steery" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "steery $*" >>"$TEST_LOG"
printf '{"state":"done"}\n'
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

# 1. Shadowing Homebrew cargo on PATH: rustup's cargo wins and release succeeds.
case1="$tmp/case1"
setup_fixture "$case1"
(cd "$case1/work" && PATH="$case1/homebrew/bin:$case1/bin:$PATH" CARGO="$case1/homebrew/bin/cargo" \
  STEERY="$case1/bin/steery" TEST_LOG="$case1/log" \
  /bin/bash "$case1/work/release.sh" >/dev/null)
log1=$(cat "$case1/log")
assert_contains "$log1" "rustup which cargo" "case1 resolves cargo through rustup"
assert_contains "$log1" "cargo pkgid" "case1 runs rustup cargo pkgid"
assert_not_contains "$log1" "homebrew-cargo" "case1 never invokes Homebrew cargo"
git -C "$case1/origin.git" rev-parse -q --verify refs/tags/v28.2.2 >/dev/null || { echo "FAIL (case1): tag v28.2.2 missing on origin" >&2; exit 1; }

# 2. Missing rustup: exits 1 with one clear line before recording build or tagging.
case2="$tmp/case2"
setup_fixture "$case2"
set +e
err2=$(cd "$case2/work" && PATH="$case2/homebrew/bin:$case2/bin:$PATH" RUSTUP="" \
  STEERY="$case2/bin/steery" TEST_LOG="$case2/log" \
  /bin/bash "$case2/work/release.sh" 2>&1)
code2=$?
set -e
log2=$(cat "$case2/log" 2>/dev/null || true)
[[ $code2 -ne 0 ]] || { echo "FAIL (case2): expected non-zero exit when rustup is missing, got 0" >&2; exit 1; }
assert_contains "$err2" "release.sh: rustup is missing" "case2 prints clear missing-rustup message"
assert_not_contains "$log2" "steery " "case2 stops before calling steery"
assert_not_contains "$log2" "homebrew-cargo" "case2 stops before calling cargo"

echo "PASS: all 2 sdk release-toolchain scenarios passed"
