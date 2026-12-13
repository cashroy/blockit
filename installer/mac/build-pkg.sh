#!/bin/sh
# Build the block it. installer for macOS: blockit-<version>.pkg.
#   installer/mac/build-pkg.sh <dir with universal blockit-service + blockit-agent> <out dir>
# Unsigned: signing and notarising need a paid Apple Developer account.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bins=$1
out=$2
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/../../Cargo.toml" | head -1)
work=$(mktemp -d)
root="$work/root"
app="$root/Library/Application Support/blockit"
mkdir -p "$app/bin" "$root/Library/LaunchDaemons" "$root/Library/LaunchAgents" "$work/scripts"
cp "$bins/blockit-service" "$bins/blockit-agent" "$app/bin/"
cp "$here/uninstall.sh" "$app/"
cp "$here/uk.cashroy.blockit.service.plist" "$root/Library/LaunchDaemons/"
cp "$here/uk.cashroy.blockit.agent.plist" "$root/Library/LaunchAgents/"
cp "$here/scripts/preinstall" "$here/scripts/postinstall" "$work/scripts/"
chmod 755 "$app/bin/"* "$app/uninstall.sh" "$work/scripts/"*
plutil -lint "$root/Library/LaunchDaemons/"*.plist "$root/Library/LaunchAgents/"*.plist
mkdir -p "$out"
pkgbuild --root "$root" --scripts "$work/scripts" \
    --identifier uk.cashroy.blockit --version "$version" \
    --install-location / "$out/blockit-$version.pkg"
rm -rf "$work"
echo "built $out/blockit-$version.pkg"
