#!/bin/bash
# Build the Dispatch test package for Windows (x86_64) on a Mac or Linux machine, by cross-
# compiling with MinGW: Dispatch.exe (the window) and dispatch-station.exe (command line) with the
# tester notes, licences and source, as a .zip. The terminal version (dispatch-tui) is Unix-only.
#
# Needs, once:
#   rustup target add x86_64-pc-windows-gnu
#   macOS:          brew install mingw-w64
#   Debian/Ubuntu:  sudo apt install gcc-mingw-w64-x86-64 zip
#   cd ~/Desktop/mfsk64/dispatch && packaging/build-windows.sh
#
# UNTESTED on Windows so far: try it on a Windows machine before handing it out.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
TARGET=x86_64-pc-windows-gnu
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/dispatch-gui/Cargo.toml | head -1)
NAME=Dispatch-$VER-windows-x86_64
OUT=$ROOT/dist/$NAME

if ! rustup target list --installed | grep -qx "$TARGET"; then
    echo "Rust's Windows target is missing: rustup target add $TARGET" >&2
    exit 1
fi
if ! command -v x86_64-w64-mingw32-gcc >/dev/null; then
    echo "The MinGW compiler is missing: brew install mingw-w64 (macOS)," \
         "or sudo apt install gcc-mingw-w64-x86-64 (Debian/Ubuntu)" >&2
    exit 1
fi
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc

rm -rf "$OUT" "$ROOT/dist/$NAME.zip"
mkdir -p "$OUT"

cargo build --release --target $TARGET --manifest-path crates/dispatch-gui/Cargo.toml
cargo build --release --target $TARGET --manifest-path crates/dispatch-radio/Cargo.toml \
    --bin dispatch-station
cp crates/dispatch-gui/target/$TARGET/release/dispatch-gui.exe "$OUT/Dispatch.exe"
cp crates/dispatch-radio/target/$TARGET/release/dispatch-station.exe "$OUT/"
x86_64-w64-mingw32-strip "$OUT"/*.exe || true

# DLLs the programs need beyond Windows' own (there should be none)
if command -v x86_64-w64-mingw32-objdump >/dev/null; then
    for e in "$OUT"/*.exe; do
        extra=$(x86_64-w64-mingw32-objdump -p "$e" | sed -n 's/^\s*DLL Name: //p' \
            | grep -viE '^(kernel32|user32|gdi32|advapi32|shell32|ole32|oleaut32|ws2_32|ntdll|bcrypt|bcryptprimitives|userenv|winmm|opengl32|imm32|comctl32|comdlg32|uxtheme|dwmapi|dxgi|d3d11|d3d12|propsys|shlwapi|setupapi|hid|uiautomationcore|avrt|mmdevapi|api-ms-win-.*|msvcrt|ucrtbase|vcruntime.*|version|crypt32|secur32|ncrypt|powrprof|iphlpapi|dbghelp|synchronization)\.dll$' || true)
        [ -n "$extra" ] && echo "note: $(basename "$e") also needs: $extra" >&2
    done
fi

cp packaging/README-TESTERS.md "$OUT/README.md"
cp -R docs/manual "$OUT/manual"
cp packaging/README-WINDOWS.txt "$OUT/"
cp crates/dispatch-app/LICENSE "$OUT/LICENSE"
cp LICENSE-MIT crates/dispatch-modes/LICENSE-ft8_lib crates/dispatch-app/LICENSE-winlink crates/dispatch-ardop/LICENSE-ardop packaging/THIRD-PARTY-LICENSES.txt "$OUT/"
[ -f ../SPEC.md ] && cp ../SPEC.md "$OUT/SPEC.md"
tar -czf "$OUT/dispatch-$VER-source.tar.gz" --exclude target --exclude .cargo \
    Cargo.toml Cargo.lock LICENSE-MIT README.md crates docs packaging
(cd "$ROOT/dist" && zip -qr "$NAME.zip" "$NAME")
ls -l "$ROOT/dist/$NAME.zip"
