// SPDX-License-Identifier: GPL-3.0-or-later
//! Puts the icon in Dispatch.exe. Microsoft's linker takes the resource file (gen/icon.py) as it
//! is; MinGW's doesn't, so a program built with that has only its window icon.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=data/icon.res");
    let is = |k: &str, v: &str| std::env::var(k).is_ok_and(|x| x == v);
    if is("CARGO_CFG_TARGET_OS", "windows") && is("CARGO_CFG_TARGET_ENV", "msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        println!("cargo:rustc-link-arg-bins={dir}/data/icon.res");
    }
}
