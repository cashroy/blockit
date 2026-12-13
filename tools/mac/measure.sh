#!/bin/sh
# Real-Mac budget check for block it. (run on a Mac, not in CI: it needs a
# screen and Screen Recording permission for Terminal).
#
#   tools/mac/measure.sh [SECS]          # default 60 s per mode
#
# Builds the release agent (or uses blockit-agent next to this script,
# as in the Mac test pack), then runs each dev mode for SECS while sampling
# the process's CPU and RSS once a second with ps. Prints averages and
# peaks only (counts, never screen text). Budgets: < 1% avg CPU, < 60 MB.
# Run it twice: once on an idle desktop, once with a game (and OBS) running.
set -eu
secs=${1:-60}
here=$(cd "$(dirname "$0")" && pwd)
if [ -x "$here/blockit-agent" ]; then
    bin="$here/blockit-agent" # Mac test pack: the agent sits next to us
else
    cd "$here/../.."
    cargo build --release -p blockit-agent
    bin=./target/release/blockit-agent
fi

sample() { # name, then the command
    name=$1; shift
    "$@" >/dev/null 2>&1 &
    pid=$!
    n=0; cpu=0; rss=0; maxcpu=0; maxrss=0
    sleep 3 # skip start-up
    while kill -0 "$pid" 2>/dev/null; do
        line=$(ps -o %cpu=,rss= -p "$pid" 2>/dev/null) || break
        [ -n "$line" ] || break
        set -- $line
        n=$((n + 1))
        cpu=$(echo "$cpu + $1" | bc -l); rss=$((rss + $2))
        [ "$(echo "$1 > $maxcpu" | bc -l)" = 1 ] && maxcpu=$1
        [ "$2" -gt "$maxrss" ] && maxrss=$2
        sleep 1
    done
    wait "$pid" 2>/dev/null || true
    if [ "$n" -gt 0 ]; then
        printf '%-14s %3d samples  CPU avg %6.2f%%  max %6.2f%%  RSS avg %5.1f MB  max %5.1f MB\n' \
            "$name" "$n" "$(echo "$cpu / $n" | bc -l)" "$maxcpu" \
            "$(echo "$rss / $n / 1024" | bc -l)" "$(echo "$maxrss / 1024" | bc -l)"
    else
        echo "$name: exited before sampling (permission missing?)"
    fi
}

echo "block it. mac budget check, $secs s per mode (ps %cpu is per core)"
"$bin" --capture-check || echo "capture-check did not pass (see above)"
sample capture-bench "$bin" --capture-bench "$secs"
sample ocr-bench "$bin" --ocr-bench "$secs"
sample ocr-bench-accurate "$bin" --ocr-bench "$secs" --accurate
