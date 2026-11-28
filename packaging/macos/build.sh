#!/bin/bash
# Build Winseat.app: the permission holder for winseatd, with winseatd sealed inside it.
#
#   packaging/macos/build.sh                 # → ~/Applications/Winseat.app
#   packaging/macos/build.sh /Applications   # into another folder
#   UNIVERSAL=1 packaging/macos/build.sh     # arm64 + x86_64 launcher
#   WINSEATD=/path/to/winseatd packaging/macos/build.sh   # another winseatd build
#
# winseatd is copied into Contents/MacOS and the whole bundle is signed (ad hoc, hardened
# runtime), so nobody can swap winseatd without breaking the signature. macOS ties the
# Accessibility / Screen Recording grants to that signature: after installing a new build, open
# Winseat once and grant both again (System Settings shows Winseat already listed).
#
# Needs the Xcode command line tools (swiftc, codesign). Build winseatd first:
#   cargo build --release -p winseatd
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
src="$here/Winseat.app"
bin="${WINSEATD:-${CARGO_TARGET_DIR:-$repo/target}/release/winseatd}"
dest="${1:-$HOME/Applications}"

if [ ! -f "$bin" ]; then
    echo "error: $bin not found (cargo build --release -p winseatd, or set WINSEATD)" >&2
    exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
app="$work/Winseat.app"
mkdir -p "$app/Contents/MacOS"
cp "$src/Info.plist" "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist" >/dev/null

# winseatd first: sign it (hardened runtime, no entitlements: no DYLD_* injection into the
# process that holds the grants) and compile its cdhash into the launcher, which runs nothing else.
install -m 755 "$bin" "$app/Contents/MacOS/winseatd"
codesign --force --options runtime --sign - --identifier dev.winseat.winseatd "$app/Contents/MacOS/winseatd"
cdhash="$(codesign -dvvv "$app/Contents/MacOS/winseatd" 2>&1 | sed -n 's/^CDHash=//p')"
[ -n "$cdhash" ] || { echo "error: cannot read winseatd's cdhash" >&2; exit 1; }
printf 'let expectedWinseatdCdhash = "%s"\n' "$cdhash" > "$work/cdhash.swift"

exe="$app/Contents/MacOS/Winseat"
if [ "${UNIVERSAL:-0}" = "1" ]; then
    for arch in arm64 x86_64; do
        swiftc -O -swift-version 5 -target "$arch-apple-macos12" -o "$work/Winseat-$arch" "$src/main.swift" "$work/cdhash.swift"
    done
    lipo -create -output "$exe" "$work/Winseat-arm64" "$work/Winseat-x86_64"
else
    swiftc -O -swift-version 5 -o "$exe" "$src/main.swift" "$work/cdhash.swift"
fi
codesign --force --options runtime --sign - --identifier dev.winseat.Winseat "$app"
codesign --verify --deep --strict "$app"

mkdir -p "$dest"
rm -rf "$dest/Winseat.app"
ditto "$app" "$dest/Winseat.app"
echo "installed $dest/Winseat.app"
echo "next: open -a Winseat   (grant Accessibility and Screen Recording, see ~/.winseat-status)"
echo "then: open -a Winseat --args serve --port 0 --ready-file /tmp/winseatd.json --token <token>"
