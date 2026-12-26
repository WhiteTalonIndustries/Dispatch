#!/bin/bash
# Build the Dispatch test package for Linux (this machine's processor: x86_64, or aarch64 on a
# Raspberry Pi 4/5 with a 64-bit OS): dispatch-gui, dispatch-tui and dispatch-station with the
# tester notes, install script, licences and source, as a .tar.gz.
#
# Needs: Rust (rustup), a C compiler and pkg-config, and the ALSA development files
#   Debian/Ubuntu/Raspberry Pi OS:  sudo apt install build-essential pkg-config libasound2-dev
#   Fedora:                         sudo dnf install gcc pkgconf alsa-lib-devel
#   cd dispatch && packaging/build-linux.sh
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/dispatch-gui/Cargo.toml | head -1)
ARCH=$(uname -m)
NAME=dispatch-$VER-linux-$ARCH
OUT=$ROOT/dist/$NAME
rm -rf "$OUT" "$ROOT/dist/$NAME.tar.gz"
mkdir -p "$OUT/bin"

cargo build --release --manifest-path crates/dispatch-radio/Cargo.toml
cargo build --release --manifest-path crates/dispatch-gui/Cargo.toml
cp crates/dispatch-gui/target/release/dispatch-gui "$OUT/bin/"
cp crates/dispatch-radio/target/release/dispatch-tui crates/dispatch-radio/target/release/dispatch-station "$OUT/bin/"
strip "$OUT"/bin/* || true
# Rust's standard library refers (weakly) to pidfd functions of glibc 2.39; mark that version
# weak too so the binaries also start on older systems.
for b in "$OUT"/bin/*; do python3 packaging/glibc-weak.py "$b" GLIBC_2.39 >/dev/null || true; done

cp packaging/README-TESTERS.md "$OUT/README.md"
cp -R docs/manual "$OUT/manual"
cp packaging/install-linux.sh "$OUT/install.sh"
cp packaging/dispatch.desktop packaging/99-dispatch-digirig.rules packaging/icon/dispatch.svg "$OUT/"
cp crates/dispatch-gui/data/icon.png "$OUT/dispatch.png"
cp crates/dispatch-app/LICENSE "$OUT/LICENSE"
cp LICENSE-MIT crates/dispatch-modes/LICENSE-ft8_lib crates/dispatch-app/LICENSE-winlink crates/dispatch-ardop/LICENSE-ardop packaging/THIRD-PARTY-LICENSES.txt "$OUT/"
[ -f ../SPEC.md ] && cp ../SPEC.md "$OUT/SPEC.md"
tar -czf "$OUT/dispatch-$VER-source.tar.gz" --exclude target --exclude .cargo \
    Cargo.toml Cargo.lock LICENSE-MIT README.md crates docs packaging
(cd "$ROOT/dist" && tar -czf "$NAME.tar.gz" "$NAME")
ls -l "$ROOT/dist/$NAME.tar.gz"
