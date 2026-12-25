#!/bin/sh
# Measures dist/Osprey.app against the macOS budget (app size, idle footprint, idle CPU),
# and appends the result to docs/measurements.md with the date and commit.
#
# - App size: the bundle on disk, the larger of its allocated and its apparent size.
# - Idle footprint: phys_footprint from footprint(1), read SETTLE + WINDOW seconds after launch.
# - Idle CPU: CPU time used over WINDOW seconds, from ps, after SETTLE seconds of launch.
# - Full event queue: the core's MAX_BACKLOG, the event data that may wait for a slow sink before
#   a new Ask is refused as busy, added to the idle footprint and to the peak footprint since
#   launch. Both sums must fit the footprint target. This counts the queue at its limit, not what
#   Event::to_json can make of one event at the C boundary, and not the reports of transfers
#   that started before the limit, which still queue past it.
#
# Targets are in decimal units, the stricter reading: 8,000,000 bytes, 25,000,000 bytes, 0.1%.
#
# The app runs as `--data-dir <scratch> --idle-probe <seconds>` through LaunchServices, as
# scripts/check-discovery.sh starts its probes. That run starts the core and discovery the way
# the real start does, asks for no permission, keeps its identity in memory, and exits by itself.
#
# Usage: scripts/measure-macos.sh [--no-build]. Without --no-build, scripts/bundle-macos.sh runs
# first, so the bundle matches the commit recorded.
# Exit 0: every target met. 1: a target missed. 2: something could not be measured.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

APP=dist/Osprey.app
OUT="$ROOT/target/measure-macos"
DOC=docs/measurements.md
SETTLE=15
WINDOW=60
LIFETIME=$((SETTLE + WINDOW + 10))

SIZE_TARGET=8000000
FOOTPRINT_TARGET=25000000
# Hundredths of a percent: 0.1% is 10.
CPU_TARGET=10

fail() {
    echo "measure-macos: $1" >&2
    exit 2
}

now() {
    perl -MTime::HiRes=time -e 'printf "%.3f\n", time'
}

# ps prints CPU time as [[dd-]hh:]mm:ss.ss. This turns it into milliseconds.
cpu_ms() {
    ps -p "$1" -o cputime= | awk '{
        n = split($1, part, ":")
        seconds = 0
        for (i = 1; i <= n; i++) {
            if (i == 1 && index(part[i], "-")) { split(part[i], day, "-"); seconds = day[1] * 24 + day[2]; continue }
            seconds = seconds * 60 + part[i]
        }
        printf "%d\n", seconds * 1000 + 0.5
    }'
}

if [ "${1:-}" != "--no-build" ]; then
    scripts/bundle-macos.sh >/dev/null
fi
[ -d "$APP" ] || fail "run scripts/bundle-macos.sh first"
[ -f "$DOC" ] || fail "$DOC is missing"

# The core's limit, read from the source so this check follows any change to it.
backlog_expr=$(sed -n 's/^const MAX_BACKLOG: usize = \([0-9 *]*\);$/\1/p' crates/osprey-core/src/engine.rs)
[ -n "$backlog_expr" ] || fail "MAX_BACKLOG not found in crates/osprey-core/src/engine.rs"
BACKLOG=$(($backlog_expr))

# Allocated blocks, and the sum of the files' own sizes, as Finder counts them.
allocated=$(($(du -sk "$APP" | awk '{print $1}') * 1024))
apparent=$(find "$APP" -type f -exec stat -f %z {} + | awk '{ s += $1 } END { printf "%d\n", s }')
size=$allocated
[ "$apparent" -gt "$size" ] && size=$apparent

mkdir -p "$OUT"
rm -rf "$OUT/data"
mkdir -p "$OUT/data"
: >"$OUT/log"
: >"$OUT/err"

open -n "$APP" --stdout "$OUT/log" --stderr "$OUT/err" \
    --args --data-dir "$OUT/data" --idle-probe "$LIFETIME"

pid=""
waited=0
while [ -z "$pid" ] && [ "$waited" -lt 20 ]; do
    sleep 0.5
    pid=$(awk '$2 == "started" && $3 == "pid" { print $4; exit }' "$OUT/log")
    waited=$((waited + 1))
done
[ -n "$pid" ] || fail "the app did not start; see $OUT/err"
launched=$(now)
locked=$(awk '$2 == "started" { sub("locked=", "", $5); print $5; exit }' "$OUT/log")

# The run ends by itself within LIFETIME + 6 s. This only waits for that, and stops this one
# pid if it outlives its own limit.
finish() {
    waited=0
    while kill -0 "$pid" 2>/dev/null && [ "$waited" -lt $((LIFETIME + 15)) ]; do
        sleep 1
        waited=$((waited + 1))
    done
    if kill -0 "$pid" 2>/dev/null; then
        kill "$pid" 2>/dev/null || true
        echo "measure-macos: pid $pid outlived its limit and was stopped" >&2
    fi
}

sleep "$SETTLE"
kill -0 "$pid" 2>/dev/null || fail "the app exited early; see $OUT/log and $OUT/err"
grep -q ' core started$' "$OUT/log" || { finish; fail "the core did not start; see $OUT/log"; }
cpu_start=$(cpu_ms "$pid")
window_start=$(now)
sleep "$WINDOW"
cpu_end=$(cpu_ms "$pid")
window_end=$(now)
footprint -p "$pid" -f bytes --noCategories >"$OUT/footprint" 2>&1 || true
read_at=$(now)
kill -0 "$pid" 2>/dev/null || fail "the app exited during the window; see $OUT/log"

finish

footprint=$(awk '$1 == "phys_footprint:" { print $2; exit }' "$OUT/footprint")
peak=$(awk '$1 == "phys_footprint_peak:" { print $2; exit }' "$OUT/footprint")
[ -n "$footprint" ] && [ -n "$peak" ] || fail "footprint gave no phys_footprint; see $OUT/footprint"
grep -q ' exit$' "$OUT/log" || echo "measure-macos: the app did not log its exit" >&2

cpu_used=$((cpu_end - cpu_start))
# Hundredths of a percent, and the window's real length, which sleep can stretch.
cpu_pct=$(awk -v used="$cpu_used" -v a="$window_start" -v b="$window_end" \
    'BEGIN { printf "%d\n", used / ((b - a) * 1000) * 10000 + 0.5 }')
cpu_text=$(awk -v used="$cpu_used" -v a="$window_start" -v b="$window_end" \
    -v start="$cpu_start" \
    'BEGIN { printf "%.3f%% (%d ms of CPU time in %.1f s; %d ms before it)", used / ((b - a) * 1000) * 100, used, b - a, start }')
read_after=$(awk -v a="$launched" -v b="$read_at" 'BEGIN { printf "%d\n", b - a }')
queued=$((footprint + BACKLOG))
# The highest this run reached. The app at work, with a panel open or a transfer running, is not
# measured here, so this is a floor for that case, not a bound.
peak_queued=$((${peak:-0} + BACKLOG))

verdict() {
    if [ "$1" -lt "$2" ]; then echo met; else echo missed; fi
}
size_ok=$(verdict "$size" "$SIZE_TARGET")
footprint_ok=$(verdict "$footprint" "$FOOTPRINT_TARGET")
queued_ok=$(verdict "$queued" "$FOOTPRINT_TARGET")
peak_queued_ok=$(verdict "$peak_queued" "$FOOTPRINT_TARGET")
cpu_ok=$(verdict "$cpu_pct" "$CPU_TARGET")

registered=no
grep -q ' registered$' "$OUT/log" && registered=yes
peers=$(grep -c ' peer added$' "$OUT/log" || true)
commit=$(git rev-parse --short HEAD)
# The record of an earlier run is the one change that does not alter what was measured.
if [ -n "$(git status --porcelain -- . ":(exclude)$DOC")" ]; then
    commit="$commit with uncommitted changes"
fi
firewall=$(/usr/libexec/ApplicationFirewall/socketfilterfw --getglobalstate 2>/dev/null | sed 's/\.$//' || echo unknown)
grouped() {
    awk -v n="$1" 'BEGIN {
        s = sprintf("%d", n); out = ""
        while (length(s) > 3) { out = "," substr(s, length(s) - 2) out; s = substr(s, 1, length(s) - 3) }
        print s out
    }'
}

{
    printf '\n## %s, commit %s: scripts/measure-macos.sh\n\n' "$(date '+%Y-%m-%d %H:%M %Z')" "$commit"
    printf '| Metric | Measured | Target | Result |\n|---|---|---|---|\n'
    printf '| App size | %s bytes (allocated %s, apparent %s) | under 8,000,000 bytes | %s |\n' \
        "$(grouped "$size")" "$(grouped "$allocated")" "$(grouped "$apparent")" "$size_ok"
    printf '| Idle footprint, %s s after launch | %s bytes (peak %s) | under 25,000,000 bytes | %s |\n' \
        "$read_after" "$(grouped "$footprint")" "$(grouped "${peak:-0}")" "$footprint_ok"
    printf '| Idle footprint plus a full event queue (%s bytes) | %s bytes | under 25,000,000 bytes | %s |\n' \
        "$(grouped "$BACKLOG")" "$(grouped "$queued")" "$queued_ok"
    printf '| Peak footprint plus a full event queue | %s bytes | under 25,000,000 bytes | %s |\n' \
        "$(grouped "$peak_queued")" "$peak_queued_ok"
    printf '| Idle CPU, %s s after launch, over %s s | %s | under 0.1%% | %s |\n' \
        "$SETTLE" "$WINDOW" "$cpu_text" "$cpu_ok"
    printf '\nConditions: macOS %s on %s; screen locked: %s; discovery registered: %s; peers seen: %s; %s.\n' \
        "$(sw_vers -productVersion)" "$(sysctl -n hw.model)" "${locked:-unknown}" "$registered" \
        "$peers" "$firewall"
} >>"$DOC"

echo "app size: $size bytes ($size_ok)"
echo "idle footprint: $footprint bytes ($footprint_ok)"
echo "idle footprint with a full event queue: $queued bytes ($queued_ok)"
echo "peak footprint with a full event queue: $peak_queued bytes ($peak_queued_ok)"
echo "idle cpu: $cpu_text ($cpu_ok)"
echo "measure-macos: appended to $DOC"

for result in "$size_ok" "$footprint_ok" "$queued_ok" "$peak_queued_ok" "$cpu_ok"; do
    [ "$result" = met ] || exit 1
done
exit 0
