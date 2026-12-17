#!/bin/sh
# Real-Mac budget check for block it. (run on a Mac, not in CI: it needs a
# screen and Screen Recording permission for Terminal).
#
#   tools/mac/measure.sh [SECS] [MODE...]   # default 60 s, all modes
#
# Modes: capture-bench ocr-bench ocr-bench-accurate agent-idle agent
# (agent-idle = the real agent without pixel scanning, agent = with it;
# both use default settings, not the service's).
#
# Builds the release agent (or uses blockit-agent next to this script,
# as in the Mac test pack), then runs each mode for SECS while sampling
# the process once a second. Prints averages and peaks only (counts,
# never screen text).
#
# Budgets: < 1% avg CPU of ALL cores (ps %cpu is per core, so divide by
# the core count; the "all" column does that) and < 60 MB memory, where
# memory is the physical footprint: what Activity Monitor's Memory column
# and macOS itself charge to the process. ps RSS is printed too, but it
# also counts shared system framework pages (AppKit alone is ~50 MB of
# RSS that every app shares), so it is not the budget.
# Run it twice: once on an idle desktop, once with a game (and OBS) running.
# MEASURE_LOG=file keeps the agent modes' --verbose log (counts, block
# categories and app names; never screen text), e.g. to count cards.
set -eu
secs=${1:-60}
[ $# -gt 0 ] && shift
modes=${*:-capture-bench ocr-bench ocr-bench-accurate agent-idle agent}
cores=$(sysctl -n hw.ncpu)
here=$(cd "$(dirname "$0")" && pwd)
if [ -x "$here/blockit-agent" ]; then
    bin="$here/blockit-agent" # Mac test pack: the agent sits next to us
else
    cd "$here/../.."
    cargo build --release -p blockit-agent
    bin=$(pwd)/target/release/blockit-agent
fi
cfg=$(mktemp -t blockit-measure)
echo '{}' >"$cfg"
trap 'rm -f "$cfg"' EXIT

# Physical footprint in KB (footprint(1) prints "Footprint: 12 MB").
foot() {
    footprint -p "$1" 2>/dev/null | awk '/Footprint:/ {
        for (i = 1; i < NF; i++) if ($i == "Footprint:") {
            v = $(i + 1); u = $(i + 2)
            if (u == "B") v /= 1024; else if (u == "MB") v *= 1024; else if (u == "GB") v *= 1048576
            printf "%d\n", v; exit
        }
    }'
}

sample() { # name, then the command (stopped after SECS + 3)
    name=$1; shift
    if [ -n "${MEASURE_LOG:-}" ]; then
        "$@" >/dev/null 2>>"$MEASURE_LOG" &
    else
        "$@" >/dev/null 2>&1 &
    fi
    pid=$!
    (sleep $((secs + 3)); kill "$pid" 2>/dev/null) &
    stopper=$!
    n=0; cpu=0; rss=0; fp=0; maxcpu=0; maxrss=0; maxfp=0
    sleep 3 # skip start-up
    while kill -0 "$pid" 2>/dev/null; do
        line=$(ps -o %cpu=,rss= -p "$pid" 2>/dev/null) || break
        [ -n "$line" ] || break
        f=$(foot "$pid"); [ -n "$f" ] || f=0
        set -- $line
        n=$((n + 1))
        cpu=$(echo "$cpu + $1" | bc -l); rss=$((rss + $2)); fp=$((fp + f))
        [ "$(echo "$1 > $maxcpu" | bc -l)" = 1 ] && maxcpu=$1
        [ "$2" -gt "$maxrss" ] && maxrss=$2
        [ "$f" -gt "$maxfp" ] && maxfp=$f
        sleep 1
    done
    { wait "$pid"; } 2>/dev/null || true
    pkill -P "$stopper" sleep 2>/dev/null || true # its sleep, so it exits quietly
    if [ "$n" -gt 0 ]; then
        avg=$(echo "$cpu / $n" | bc -l)
        printf '%-19s %3d s  CPU avg %5.2f%% (all %4.2f%%) max %6.2f%%  footprint avg %5.1f max %5.1f MB  RSS avg %5.1f max %5.1f MB\n' \
            "$name" "$n" "$avg" "$(echo "$avg / $cores" | bc -l)" "$maxcpu" \
            "$(echo "$fp / $n / 1024" | bc -l)" "$(echo "$maxfp / 1024" | bc -l)" \
            "$(echo "$rss / $n / 1024" | bc -l)" "$(echo "$maxrss / 1024" | bc -l)"
    else
        echo "$name: exited before sampling (permission missing?)"
    fi
}

echo "block it. mac budget check, $secs s per mode, $cores cores (ps %cpu is per core)"
"$bin" --capture-check || echo "capture-check did not pass (see above)"
for m in $modes; do
    case $m in
    capture-bench) sample "$m" "$bin" --capture-bench "$secs" ;;
    ocr-bench) sample "$m" "$bin" --ocr-bench "$secs" ;;
    ocr-bench-accurate) sample "$m" "$bin" --ocr-bench "$secs" --accurate ;;
    agent-idle) sample "$m" "$bin" --config "$cfg" --no-pixels --verbose ;;
    agent) sample "$m" "$bin" --config "$cfg" --pixels --verbose ;;
    *) echo "unknown mode: $m" ;;
    esac
done
