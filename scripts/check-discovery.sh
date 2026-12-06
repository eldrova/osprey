#!/bin/sh
# Runs two instances of dist/Osprey.app with separate data folders and checks that they find
# each other. They start through LaunchServices, because Local Network privacy charges a process
# started from a shell to its parent. Each exits by itself, within 18 s.
#
# Exit 0: all passed. 1: a check failed. 2: macOS has not granted Local Network to the app, so
# someone must answer its dialog at an unlocked Mac and run this again.
#
# Until that answer, a registration from the bundle gets no reply and no error, and the browser
# says ready and finds nothing. An answer of Don't Allow shows as -65570.
#
# With --evaluate, this only reads the logs already in target/discovery-check.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

APP=dist/Osprey.app
OUT="$ROOT/target/discovery-check"
LONG=12
SHORT=6

start() {
    : >"$OUT/$1/log"
    : >"$OUT/$1/err"
    open -n "$APP" --stdout "$OUT/$1/log" --stderr "$OUT/$1/err" \
        --args --data-dir "$OUT/$1/data" --discovery-probe "$2"
}

if [ "${1:-}" != "--evaluate" ]; then
    [ -d "$APP" ] || { echo "check-discovery: run scripts/bundle-macos.sh first" >&2; exit 64; }
    mkdir -p "$OUT"
    rm -rf "$OUT/a" "$OUT/b"
    mkdir -p "$OUT/a" "$OUT/b"

    start a "$LONG"
    start b "$SHORT"

    # Each probe ends by itself, so this only waits for that.
    waited=0
    while [ "$waited" -lt 19 ]; do
        if grep -q ' exit$' "$OUT/a/log" && grep -q ' exit$' "$OUT/b/log"; then
            break
        fi
        sleep 1
        waited=$((waited + 1))
    done
fi

echo "--- a"; cat "$OUT/a/log"
echo "--- b"; cat "$OUT/b/log"

if grep -qE 'PolicyDenied|-65570' "$OUT/a/log" "$OUT/b/log"; then
    echo "check-discovery: Local Network was refused (-65570)"
    exit 2
fi
if ! grep -q ' registered$' "$OUT/a/log" && ! grep -q ' registered$' "$OUT/b/log"; then
    echo "check-discovery: no registration got a reply, so Local Network is not granted yet"
    exit 2
fi

awk -v a="$OUT/a/log" -v b="$OUT/b/log" '
function fail(what) { print "FAIL " what; failed = 1 }
function pass(what) { print "ok   " what }
FILENAME == a { side = "a" }
FILENAME == b { side = "b" }
$2 == "started" { started[side] = $1 + 0; pid[side] = $4 }
$2 == "registered" { registered[side] = 1 }
$2 == "added" && !(side in added) { added[side] = $1 + 0; found[side] = $3 }
$2 == "resolved" { resolved[side] = 1 }
$2 == "named" { named[side] = $0 }
$2 == "changed" && $4 == "vis=e" { changed[side] = 1 }
$2 == "named" && $NF == "accepting=true" { accepting[side] = 1 }
$2 == "removed" { removed[side] = 1 }
$2 == "exit" { exited[side] = 1 }
END {
    late = started["a"] > started["b"] ? started["a"] : started["b"]
    n = split("a b", sides, " ")
    for (i = 1; i <= n; i++) {
        s = sides[i]
        other = s == "a" ? "b" : "a"
        if (!(s in started)) { fail(s " did not start"); continue }
        if (s in registered) pass(s " registered"); else fail(s " did not register")
        if (s in added) {
            took = added[s] - late
            if (took <= 3) pass(s " saw its peer " sprintf("%.3f", took) " s after both ran")
            else fail(s " took " sprintf("%.3f", took) " s")
        } else fail(s " saw no peer")
        if (s in resolved) pass(s " resolved its peer"); else fail(s " resolved nothing")
        if (index(named[s], "\"Probe " pid[other] "\"")) pass(s " got its peer name from the core")
        else fail(s " has no name for its peer")
        if (s in changed) pass(s " saw the TXT change"); else fail(s " saw no TXT change")
        if (s in accepting) pass(s " saw accepting follow it"); else fail(s " saw no accepting")
        if (s in exited) pass(s " exited"); else fail(s " did not exit")
    }
    if ("a" in removed) pass("a saw b leave"); else fail("a did not see b leave")
    exit failed
}' "$OUT/a/log" "$OUT/b/log"
