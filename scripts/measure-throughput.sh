#!/bin/sh
# Compares raw TCP with a full session over loopback, and appends the result to
# docs/measurements.md with the date and commit.
#
# tools/osprey-bench sends one 1 GiB file per run, five rounds of raw TCP file to file, a session
# and raw TCP memory to memory, on 127.0.0.1 only. The file and every copy live in a new folder
# under the temp folder, and the bench removes it when it ends, however it ends. The run is
# bounded twice: the bench stops itself after LIMIT seconds, and an alarm ends it 20 s later.
#
# The bench is built with the release profile the apps ship with (opt-level "z", LTO).
#
# Usage: scripts/measure-throughput.sh [--no-build] [--size-mib N] [--rounds N]
# Exit 0: the session reached at least 80% of raw TCP file to file. 1: it did not.
# 2: the run failed.
set -eu

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

DOC=docs/measurements.md
OUT="$ROOT/target/measure-throughput"
LIMIT=600
BUILD=yes
SIZE_MIB=1024
ROUNDS=5

while [ $# -gt 0 ]; do
    case "$1" in
        --no-build) BUILD=no; shift ;;
        --size-mib) SIZE_MIB=$2; shift 2 ;;
        --rounds) ROUNDS=$2; shift 2 ;;
        *) echo "usage: scripts/measure-throughput.sh [--no-build] [--size-mib N] [--rounds N]" >&2; exit 2 ;;
    esac
done

[ -f "$DOC" ] || { echo "measure-throughput: $DOC is missing" >&2; exit 2; }
mkdir -p "$OUT"

if [ "$BUILD" = yes ]; then
    cargo build --release -p osprey-bench >"$OUT/build.log" 2>&1 || {
        echo "measure-throughput: build failed, see $OUT/build.log" >&2
        exit 2
    }
fi
BENCH="$ROOT/target/release/osprey-bench"
[ -x "$BENCH" ] || { echo "measure-throughput: $BENCH is missing" >&2; exit 2; }

load_before=$(sysctl -n vm.loadavg | tr -d '{}' | awk '{print $1", "$2", "$3}')
status=0
perl -e 'alarm shift; exec @ARGV' $((LIMIT + 20)) \
    "$BENCH" loopback --size-mib "$SIZE_MIB" --rounds "$ROUNDS" --seconds "$LIMIT" \
    >"$OUT/report.md" 2>"$OUT/stderr.log" || status=$?
load_after=$(sysctl -n vm.loadavg | tr -d '{}' | awk '{print $1", "$2", "$3}')

if [ "$status" -ne 0 ] && [ "$status" -ne 1 ]; then
    echo "measure-throughput: the bench failed with exit $status:" >&2
    cat "$OUT/stderr.log" >&2
    exit 2
fi

commit=$(git rev-parse --short HEAD)
# The record of an earlier run is the one change that does not alter what was measured.
if [ -n "$(git status --porcelain -- . ":(exclude)$DOC")" ]; then
    commit="$commit with uncommitted changes"
fi
power=$(pmset -g batt 2>/dev/null | head -1 | sed -n "s/.*'\(.*\)'.*/\1/p")

{
    printf '\n## %s, commit %s: scripts/measure-throughput.sh\n\n' "$(date '+%Y-%m-%d %H:%M %Z')" "$commit"
    cat "$OUT/report.md"
    printf '\nConditions: loopback (127.0.0.1); release profile; macOS %s on %s; power: %s; load average %s before, %s after.\n' \
        "$(sw_vers -productVersion)" "$(sysctl -n hw.model)" "${power:-unknown}" "$load_before" "$load_after"
} >>"$DOC"

cat "$OUT/report.md"
echo "measure-throughput: appended to $DOC"
exit "$status"
