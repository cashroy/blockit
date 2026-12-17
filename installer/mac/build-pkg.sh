#!/bin/sh
# Build the block it. installer for macOS: blockit-<version>.pkg.
#   installer/mac/build-pkg.sh <dir with universal blockit-service + blockit-agent [+ blockit]> <out dir>
# With the app binary (`blockit`, S24) the package also installs
# /Applications/block it.app: the settings app, opened from the menu bar.
# Pixel scanning needs ONNX Runtime and the int8 models in models/
# (libonnxruntime.dylib from Microsoft's onnxruntime-osx release, the
# .onnx files from tools/models/setup.py): they go to bin/models/, where
# the agent looks first, as in the Windows installer. Without them the
# package still builds and the agent runs without pixel scanning.
# Not notarised: that needs a paid Apple Developer account. The binaries
# are ad-hoc signed with a fixed designated requirement (below) so macOS
# keeps Screen Recording and Accessibility across updates.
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
models="$here/../../models"
if [ -f "$models/libonnxruntime.dylib" ] && [ -f "$models/nsfw_mobilenet_v2_140_224.int8.onnx" ]; then
    mkdir -p "$app/bin/models"
    for f in libonnxruntime.dylib nsfw_mobilenet_v2_140_224.int8.onnx nudenet_320n.int8.onnx \
             nsfw_checker.int8.onnx MODELS.md; do
        if [ -f "$models/$f" ]; then cp "$models/$f" "$app/bin/models/"; fi
    done
    chmod 644 "$app/bin/models/"*
else
    echo "note: no ONNX Runtime or classifier in models/: packaging without pixel scanning" >&2
fi
# The app (S24): block it.app/Contents/{Info.plist, MacOS/blockit,
# Resources/icon.icns + bible-web.pack}. Its pages are built into the binary.
if [ -f "$bins/blockit" ]; then
    bundle="$root/Applications/block it.app"
    mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
    cp "$bins/blockit" "$bundle/Contents/MacOS/blockit"
    chmod 755 "$bundle/Contents/MacOS/blockit"
    sed -e "s/@VERSION@/$version/" "$here/app-Info.plist" > "$bundle/Contents/Info.plist"
    plutil -lint "$bundle/Contents/Info.plist"
    cp "$here/../../data/bible/web.pack" "$bundle/Contents/Resources/bible-web.pack"
    iconset="$work/icon.iconset"
    mkdir -p "$iconset"
    png="$here/../../apps/desktop/icons/icon.png"
    for s in 16 32 128 256; do
        sips -z $s $s "$png" --out "$iconset/icon_${s}x${s}.png" >/dev/null
        sips -z $((s * 2)) $((s * 2)) "$png" --out "$iconset/icon_${s}x${s}@2x.png" >/dev/null
    done
    cp "$png" "$iconset/icon_512x512.png"
    iconutil -c icns -o "$bundle/Contents/Resources/icon.icns" "$iconset"
    # Same fixed designated requirement as the binaries below.
    codesign --force --sign - --identifier app.blockit.settings \
        --requirements "=designated => identifier \"app.blockit.settings\"" "$bundle"
    codesign --verify --strict "$bundle"
else
    echo "note: no app binary (blockit) in $bins: packaging without block it.app" >&2
fi
cp "$here/uk.cashroy.blockit.service.plist" "$root/Library/LaunchDaemons/"
cp "$here/uk.cashroy.blockit.agent.plist" "$root/Library/LaunchAgents/"
cp "$here/scripts/preinstall" "$here/scripts/postinstall" "$work/scripts/"
chmod 755 "$app/bin/blockit-service" "$app/bin/blockit-agent" "$app/uninstall.sh" "$work/scripts/"*
# Ad-hoc signatures default to "designated => cdhash …", which changes on
# every build, so macOS forgot the user's Screen Recording and Accessibility
# grants after each update. A fixed requirement keeps them. Anyone can
# ad-hoc sign with this identifier, but only root can write these paths, and
# the grant is for that path. A Developer ID would replace this.
for b in blockit-service blockit-agent; do
    id="uk.cashroy.blockit.${b#blockit-}"
    codesign --force --sign - --identifier "$id" \
        --requirements "=designated => identifier \"$id\"" "$app/bin/$b"
    codesign --verify --strict "$app/bin/$b"
done
plutil -lint "$root/Library/LaunchDaemons/"*.plist "$root/Library/LaunchAgents/"*.plist
mkdir -p "$out"
# Bundles install where they are: by default Installer "relocates" an app
# to wherever a copy with the same id already is (a test build elsewhere).
pkgbuild --analyze --root "$root" "$work/components.plist"
i=0
while plutil -extract "$i.RootRelativeBundlePath" raw "$work/components.plist" >/dev/null 2>&1; do
    plutil -replace "$i.BundleIsRelocatable" -bool NO "$work/components.plist"
    i=$((i + 1))
done
pkgbuild --root "$root" --scripts "$work/scripts" --component-plist "$work/components.plist" \
    --identifier uk.cashroy.blockit --version "$version" \
    --install-location / "$work/blockit-component.pkg"
# The Installer window: welcome, licence, finish page, corner mark.
mkdir -p "$work/resources"
cp "$here/resources/"* "$work/resources/"
cp "$here/../../LICENSE" "$work/resources/license.txt"
# Only the CPUs the binaries are built for (CI: universal; local: arm64).
archs=$(lipo -archs "$bins/blockit-agent" | tr ' ' ',')
sed -e "s/@VERSION@/$version/" -e "s/@ARCHS@/$archs/" "$here/dist.xml" > "$work/dist.xml"
productbuild --distribution "$work/dist.xml" --resources "$work/resources" \
    --package-path "$work" "$out/blockit-$version.pkg"
rm -rf "$work"
echo "built $out/blockit-$version.pkg"
