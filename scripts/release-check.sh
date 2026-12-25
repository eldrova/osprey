#!/bin/sh
# The final check before anything is shared. Runs every gate on this Mac, in order:
#   1. cargo clippy --workspace --all-targets -- -D warnings
#   2. cargo test --workspace
#   3. scripts/build-macos.sh debug   (Rust library, string table check, then swift build)
#   4. swift test --package-path apps/macos
#   5. scripts/check-windows.sh       (Windows clippy and link through zig)
#   6. gitleaks over the whole git history, then over uncommitted changes and untracked files
# Usage: scripts/release-check.sh
#
# Every step runs even when an earlier one failed, so one run shows every problem. It exits 0 only
# when all passed. It builds and reads, and never pushes, tags, uploads or publishes anything.
#
# A dirty tree is allowed, so the check can run before a commit, and gitleaks scans the uncommitted
# changes too. The summary then says the tree was dirty: a pass certifies HEAD only on a clean tree.
set -u

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  # apps/macos/Package.swift links <root>/target, so another target folder links a stale library.
  echo "release-check: unset CARGO_TARGET_DIR first" >&2
  exit 1
fi
command -v gitleaks >/dev/null 2>&1 || { echo "release-check: gitleaks not found on PATH" >&2; exit 1; }

SUMMARY=""
FAILED=0

step() {
  name=$1
  shift
  echo
  echo "==> release-check: $name"
  if "$@"; then
    SUMMARY="$SUMMARY
  passed  $name"
  else
    SUMMARY="$SUMMARY
  FAILED  $name (exit $?)"
    FAILED=1
  fi
}

# Uncommitted tracked changes, staged and unstaged, then each untracked file git does not ignore.
# --redact keeps a found secret out of the log.
scan_worktree() {
  gitleaks git --pre-commit --redact --no-banner || return 1
  gitleaks git --staged --redact --no-banner || return 1
  git ls-files --others --exclude-standard | while IFS= read -r file; do
    gitleaks dir --redact --no-banner "$file" || exit 1
  done
}

step "cargo clippy (workspace, all targets)" cargo clippy --workspace --all-targets -- -D warnings
step "cargo test (workspace)" cargo test --workspace
step "swift build (scripts/build-macos.sh debug)" scripts/build-macos.sh debug
# OSPREY_KEYCHAIN_CHECK stays unset: that test touches the real Keychain and is run by hand.
step "swift test" env -u OSPREY_KEYCHAIN_CHECK swift test --package-path apps/macos
step "Windows type-check and link (scripts/check-windows.sh)" scripts/check-windows.sh
step "gitleaks (git history)" gitleaks git --redact --no-banner
step "gitleaks (uncommitted and untracked files)" scan_worktree

HEAD=$(git rev-parse --short HEAD)
if [ -n "$(git status --porcelain)" ]; then
  TREE="dirty: uncommitted changes on top of $HEAD, so this run does not certify a commit"
else
  TREE="clean at $HEAD"
fi

echo
echo "release-check summary:$SUMMARY"
echo "  tree    $TREE"
if [ "$FAILED" -ne 0 ]; then
  echo "release-check: FAILED"
  exit 1
fi
echo "release-check: all passed"
