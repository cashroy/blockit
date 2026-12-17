#!/bin/sh
# Remove block it. from this Mac. Run: sudo "/Library/Application Support/blockit/uninstall.sh"
# It asks the service first: in the menu bar, block it. › Settings…, type
# your password under "Remove block it." and press Allow removal (with no
# password set, no approval is needed), then run this within 10 minutes.
# The app's Remove button runs it the same way (S24); with --keep-stats the
# counts (stats.json, recall.json) stay for a later install.
set -u
DIR="/Library/Application Support/blockit"
APP="/Applications/block it.app"
KEEP=0
[ "${1:-}" = "--keep-stats" ] && KEEP=1
if [ "$(id -u)" -ne 0 ]; then
    echo "Run it with sudo." >&2
    exit 1
fi
"$DIR/bin/blockit-service" pkg-gate
code=$?
if [ "$code" -ne 0 ]; then
    echo "Removal not allowed yet. In the menu bar, open block it. > Settings..., type your password under \"Remove block it.\" and press Allow removal. Then run this again within 10 minutes." >&2
    exit "$code"
fi
for uid in $(ps -axo uid=,comm= | awk '/blockit-agent$/ {print $1}' | sort -u); do
    launchctl bootout "gui/$uid/uk.cashroy.blockit.agent" 2>/dev/null || true
done
launchctl bootout system/uk.cashroy.blockit.service 2>/dev/null || true
# bootout can return before the processes exit, and the service writes a
# last record to data/ as it stops: wait for both, or that write makes
# data/ again after the rm below (seen in the S19c uninstall test).
i=0
while pgrep -x blockit-service >/dev/null || pgrep -x blockit-agent >/dev/null; do
    i=$((i + 1))
    if [ "$i" -gt 100 ]; then
        pkill -9 -x blockit-service; pkill -9 -x blockit-agent
        sleep 1
        break
    fi
    sleep 0.1
done
rm -f /Library/LaunchAgents/uk.cashroy.blockit.agent.plist \
      /Library/LaunchDaemons/uk.cashroy.blockit.service.plist
# The settings app (S24): it may be the one that asked, so stop it too.
pkill -x blockit 2>/dev/null || true
rm -rf "$APP"
if [ "$KEEP" -eq 1 ] && [ -d "$DIR/data" ]; then
    keep=$(mktemp -d /tmp/blockit-keep.XXXXXX)
    for f in stats.json recall.json; do
        [ -f "$DIR/data/$f" ] && mv "$DIR/data/$f" "$keep/"
    done
    rm -rf "$DIR"
    mkdir -p "$DIR/data"
    chmod 700 "$DIR/data"
    mv "$keep"/* "$DIR/data/" 2>/dev/null || true
    rmdir "$keep"
else
    rm -rf "$DIR"
fi
pkgutil --forget uk.cashroy.blockit >/dev/null 2>&1 || true
echo "block it. is removed."
