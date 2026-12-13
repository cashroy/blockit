#!/bin/sh
# Remove block it. from this Mac. Run: sudo "/Library/Application Support/blockit/uninstall.sh"
# It asks the service first: open the block it. app and approve the
# uninstall with your password (or have no password set), then run this
# within the approval window.
set -u
DIR="/Library/Application Support/blockit"
if [ "$(id -u)" -ne 0 ]; then
    echo "Run it with sudo." >&2
    exit 1
fi
"$DIR/bin/blockit-service" pkg-gate
code=$?
if [ "$code" -ne 0 ]; then
    echo "Uninstall not approved. Approve it in the block it. app first." >&2
    exit "$code"
fi
for uid in $(ps -axo uid=,comm= | awk '/blockit-agent$/ {print $1}' | sort -u); do
    launchctl bootout "gui/$uid/uk.cashroy.blockit.agent" 2>/dev/null || true
done
launchctl bootout system/uk.cashroy.blockit.service 2>/dev/null || true
rm -f /Library/LaunchAgents/uk.cashroy.blockit.agent.plist \
      /Library/LaunchDaemons/uk.cashroy.blockit.service.plist
rm -rf "$DIR"
pkgutil --forget uk.cashroy.blockit >/dev/null 2>&1 || true
echo "block it. is removed."
