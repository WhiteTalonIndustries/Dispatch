// SPDX-License-Identifier: GPL-3.0-or-later
//! Where recordings go. One test, as the settings folder comes from the environment.

use dispatch_app::rec::usual_folder;
use dispatch_app::session::Session;
use std::path::Path;

fn record(s: &mut Session) -> std::path::PathBuf {
    s.start_rec(None);
    let p = s.rec.as_ref().expect("recording").path().to_path_buf();
    s.stop_rec();
    assert!(p.is_file());
    p
}

#[test]
fn recordings_go_where_the_setting_says() {
    let home = std::env::temp_dir().join(format!("dispatch-recdir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("USERPROFILE", &home);
    let mut s = Session::new(vec![]);
    let up = |p: &Path| p.parent().unwrap().to_path_buf();

    assert_eq!(up(&record(&mut s)), usual_folder());
    // a folder that isn't there yet is made
    s.cfg.set("rec_dir", "~/HF recordings/new");
    assert_eq!(up(&record(&mut s)), home.join("HF recordings/new"));
    // one that can't be made (here a file is in the way): the usual folder, and a word about it
    std::fs::write(home.join("disk"), "x").unwrap();
    s.cfg.set("rec_dir", home.join("disk/hf").display());
    assert_eq!(up(&record(&mut s)), usual_folder());
    assert!(s.lines.iter().any(|l| l.text.contains("using the usual one")));
    let _ = std::fs::remove_dir_all(home);
}
