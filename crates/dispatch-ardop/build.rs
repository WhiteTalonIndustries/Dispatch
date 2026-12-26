// SPDX-License-Identifier: GPL-3.0-or-later
//! Compile the ARDOP core (csrc, MIT) and the small driver around it.

fn main() {
    let mut b = cc::Build::new();
    b.include("csrc").std("c11").warnings(false);
    for d in ["codec", "modem", "link"] {
        for e in std::fs::read_dir(format!("csrc/{d}")).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "c") {
                b.file(p);
            }
        }
    }
    b.file("csrc/driver.c");
    // the received samples must decode the same on every processor: no fused multiply-add
    b.flag_if_supported("-ffp-contract=off");
    b.compile("dispatch_ardop");
    println!("cargo:rerun-if-changed=csrc");
}
