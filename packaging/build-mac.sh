#!/bin/bash
# Build the Dispatch test package for macOS: Dispatch.app (the window) and the terminal tools
# (dispatch-tui, dispatch-station), zipped with the tester notes, licences and source.
#
#   cd ~/Desktop/mfsk64/dispatch && packaging/build-mac.sh
#
# Builds for this Mac's processor. For one package that runs on both Apple Silicon and Intel
# Macs, first run:  rustup target add aarch64-apple-darwin x86_64-apple-darwin
#
# The app is signed ad hoc (no Apple Developer ID), so testers see a Gatekeeper warning the
# first time; README-TESTERS.md says how to open it.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/dispatch-gui/Cargo.toml | head -1)
DIST=$ROOT/dist
NAME=Dispatch-$VER-macos
OUT=$DIST/$NAME
rm -rf "$OUT" "$DIST/$NAME.zip"
mkdir -p "$OUT/bin"

have() { rustup target list --installed 2>/dev/null | grep -qx "$1"; }
TARGETS=()
if have aarch64-apple-darwin && have x86_64-apple-darwin; then
    TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
    ARCH=universal
else
    ARCH=$(uname -m)
    echo "note: building for $ARCH only (see the top of this script for a universal build)"
fi

build() { # crate
    if [ ${#TARGETS[@]} -eq 0 ]; then
        cargo build --release --manifest-path "crates/$1/Cargo.toml"
    else
        for t in "${TARGETS[@]}"; do
            cargo build --release --manifest-path "crates/$1/Cargo.toml" --target "$t"
        done
    fi
}
place() { # crate binary destination
    if [ ${#TARGETS[@]} -eq 0 ]; then
        cp "crates/$1/target/release/$2" "$3"
    else
        lipo -create -output "$3" \
            "crates/$1/target/aarch64-apple-darwin/release/$2" \
            "crates/$1/target/x86_64-apple-darwin/release/$2"
    fi
}

echo "== building $VER ($ARCH)"
build dispatch-radio
build dispatch-gui

echo "== Dispatch.app"
APP=$OUT/Dispatch.app
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
place dispatch-gui dispatch-gui "$APP/Contents/MacOS/dispatch-gui"
sed "s/@VERSION@/$VER/g" packaging/Info.plist.in > "$APP/Contents/Info.plist"
cp packaging/icon/dispatch.icns "$APP/Contents/Resources/"
# ad-hoc signature: required for Apple Silicon, and lets macOS remember the microphone grant
codesign --force --deep --sign - "$APP"

echo "== terminal tools"
place dispatch-radio dispatch-tui "$OUT/bin/dispatch-tui"
place dispatch-radio dispatch-station "$OUT/bin/dispatch-station"
codesign --force --sign - "$OUT/bin/dispatch-tui" "$OUT/bin/dispatch-station"

echo "== documents and source"
cp packaging/README-TESTERS.md "$OUT/README.md"
cp -R docs/manual "$OUT/manual"
cp crates/dispatch-app/LICENSE "$OUT/LICENSE"
cp LICENSE-MIT "$OUT/LICENSE-MIT"
cp crates/dispatch-modes/LICENSE-ft8_lib "$OUT/LICENSE-ft8_lib"
cp crates/dispatch-app/LICENSE-winlink "$OUT/LICENSE-winlink"
cp crates/dispatch-ardop/LICENSE-ardop "$OUT/LICENSE-ardop"
cp packaging/THIRD-PARTY-LICENSES.txt "$OUT/"
[ -f ../SPEC.md ] && cp ../SPEC.md "$OUT/SPEC.md"
# GPL: the source goes with the binaries
tar -czf "$OUT/dispatch-$VER-source.tar.gz" --exclude target --exclude .cargo \
    Cargo.toml Cargo.lock LICENSE-MIT README.md crates docs packaging

(cd "$DIST" && ditto -c -k --sequesterRsrc --keepParent "$NAME" "$NAME.zip")
echo "== $DIST/$NAME.zip"
ls -l "$DIST/$NAME.zip"
