// SPDX-License-Identifier: GPL-3.0-or-later
//! `dispatch-gui`: the Dispatch station's window. Waterfall, FT8, FT4, JS8, RTTY, CW, Dispatch and
//! SWL (listening, with recording), on a
//! Digirig Mobile (PTT on RTS), Digirig Lite (CM108 GPIO3) or VOX sound card.
//!
//! The radio work happens in `dispatch_app::op::Engine` and the session state (settings, log,
//! the message being composed) in `dispatch_app::session`, shared with the terminal version;
//! this file only draws them. Settings live in ~/.dispatch/gui.conf, every decode and
//! transmission is logged to ~/.dispatch/ALL.TXT, stored messages are in ~/.dispatch/inbox.txt.
//!
//! `dispatch-gui --replay FILE_OR_FOLDER...` plays 15 s WAV recordings (as `dispatch-station
//! record` saves them) in real time instead of using the radio, to try it without one.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). GNU General Public License, version 3 or later.

// Windows release builds: a window only, no console window behind it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod crash;
mod kml;
mod layers;
mod mail;
mod map;
mod night;
mod osm;
mod sched;
mod search;
mod tfrs;
mod waterfall;

use dispatch_app::inbox::State;
use dispatch_app::op::{self, Mode};
use dispatch_app::session::{conf_dir, utc, utc_text, Kind, Session, WfItem, RIGS};
use dispatch_modes::js8::message::command_menu;
use dispatch_modes::{ft4, rtty};
use eframe::egui::{self, Color32, RichText, Sense};
use std::ops::{Deref, DerefMut};
use std::time::Duration;
use waterfall::Waterfall;

/// Ask for a folder with the Mac's own chooser, without holding up the window.
#[cfg(target_os = "macos")]
fn pick_folder() -> std::sync::mpsc::Receiver<Option<String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ask = "POSIX path of (choose folder with prompt \"Save recordings in:\")";
        let out = std::process::Command::new("osascript").args(["-e", ask]).output();
        let path = out.ok().filter(|o| o.status.success()).and_then(|o| {
            let p = String::from_utf8(o.stdout).ok()?;
            let p = p.trim_end_matches('\n');
            Some(if p.len() > 1 { p.trim_end_matches('/') } else { p }.to_string())
        });
        let _ = tx.send(path);
    });
    rx
}

const TX_COLOR: Color32 = Color32::from_rgb(255, 110, 90);
const MY_COLOR: Color32 = Color32::from_rgb(255, 210, 90);
const CQ_COLOR: Color32 = Color32::from_rgb(120, 220, 120);

struct App {
    /// The answer of the folder chooser, while it is open.
    #[cfg(target_os = "macos")]
    rec_pick: Option<std::sync::mpsc::Receiver<Option<String>>>,
    s: Session,
    wf: Waterfall,
    show_radio: bool,
    show_inbox: bool,
    show_map: bool,
    show_mail: bool,
    mail: mail::MailView,
    show_sched: bool,
    sched: sched::SchedView,
    map: map::MapView,
    /// Decode list: select-and-copy text instead of click-to-reply.
    select_text: bool,
    /// Copy the whole decode list on the next frame.
    copy_all: bool,
    /// Serial ports and audio inputs and outputs found, for the Radio panel's lists (`None`:
    /// look again when the panel is next shown).
    found: Option<Found>,
    /// The dial frequency being typed (top bar), while the editor is open.
    freq_edit: Option<String>,
}

#[derive(Default)]
struct Found {
    ports: Vec<String>,
    inputs: Vec<String>,
    outputs: Vec<String>,
}

impl Found {
    fn scan() -> Found {
        Found {
            ports: dispatch_app::ptt::serial::candidates(),
            inputs: dispatch_radio::hw::device_names(true),
            outputs: dispatch_radio::hw::device_names(false),
        }
    }
}

impl Deref for App {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.s
    }
}

impl DerefMut for App {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.s
    }
}

impl App {
    fn new(replay: Vec<String>) -> App {
        let s = Session::new(replay);
        App {
            show_radio: s.cfg.get("call", "").is_empty(),
            show_inbox: false,
            #[cfg(target_os = "macos")]
            rec_pick: None,
            show_map: false,
            show_mail: false,
            mail: mail::MailView::default(),
            show_sched: false,
            sched: sched::SchedView::default(),
            map: map::MapView::new(&conf_dir()),
            select_text: false,
            copy_all: false,
            found: None,
            freq_edit: None,
            s,
            wf: Waterfall::new(),
        }
    }

    fn start(&mut self) {
        if self.s.cat_auto() && self.s.replay.is_empty() {
            self.s.cat_tune();
        }
        let open = dispatch_radio::opener(&self.s.cfg, &self.s.replay);
        self.s.start(open);
    }

    /// The dial readout in the top bar; click it to type a frequency, read the radio's, or go
    /// back to the preset.
    fn dial_editor(&mut self, ui: &mut egui::Ui, dial: Option<u64>) {
        let custom = self.s.custom_freq().is_some();
        let label = match dial {
            Some(hz) => format!(
                "dial {:.4} MHz{}",
                hz as f64 / 1e6,
                if custom { " *" } else { "" }
            ),
            None => "set dial".into(),
        };
        let r = ui
            .add(egui::Button::new(RichText::new(label).monospace().strong()).frame(false))
            .on_hover_text(
                "The radio's dial frequency, in its data mode: DIG with USER-U (upper \
                 sideband), or for SWL in AM/USB/LSB. Click to change it (* = your own, not \
                 the mode's preset). With CAT the radio follows.",
            );
        if r.clicked() {
            self.freq_edit = match self.freq_edit {
                Some(_) => None,
                None => Some(
                    dial.map(|h| format!("{:.4}", h as f64 / 1e6))
                        .unwrap_or_default(),
                ),
            };
        }
        let Some(mut text) = self.freq_edit.take() else {
            return;
        };
        // a small window under the readout, so the top bar keeps its layout
        let mut keep = true;
        egui::Window::new("Dial frequency")
            .collapsible(false)
            .resizable(false)
            .fixed_pos(r.rect.left_bottom() + egui::vec2(0.0, 4.0))
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    let te = ui.add(
                        egui::TextEdit::singleline(&mut text)
                            .desired_width(90.0)
                            .font(egui::TextStyle::Monospace)
                            .hint_text("7.0785"),
                    );
                    if !te.has_focus() && !te.lost_focus() {
                        te.request_focus();
                    }
                    ui.label("MHz");
                    let enter = te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if enter || ui.button("Set").clicked() {
                        match dispatch_app::session::parse_freq(&text) {
                            Ok(hz) => {
                                self.s.set_freq(Some(hz));
                                if self.s.cat_auto() && self.s.replay.is_empty() {
                                    self.with_port(|s| s.cat_tune());
                                }
                                keep = false;
                            }
                            Err(e) => self.status = e,
                        }
                    }
                });
                ui.label(
                    RichText::new("MHz (7.0785), kHz (7078.5, 810) or Hz; Enter to set")
                        .small()
                        .weak(),
                );
                ui.horizontal(|ui| {
                    if custom
                        && ui
                            .button("Preset")
                            .on_hover_text("Back to this mode's preset frequency")
                            .clicked()
                    {
                        self.s.set_freq(None);
                        if self.s.cat_auto() && self.s.replay.is_empty() {
                            self.with_port(|s| s.cat_tune());
                        }
                        keep = false;
                    }
                    if dispatch_app::session::cat_settings(&self.cfg).is_some()
                        && ui
                            .button("From radio")
                            .on_hover_text("Read the radio's frequency by CAT and use it")
                            .clicked()
                    {
                        self.with_port(|s| s.cat_read());
                        keep = false;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                });
            });
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if keep {
            self.freq_edit = Some(text);
        }
    }

    /// SWL tuning: step buttons either side of the dial readout (`down` on the left), with the
    /// step size and the demodulation on the right.
    fn tune_steps(&mut self, ui: &mut egui::Ui, dial: Option<u64>, down: bool) {
        let step: u64 = self.cfg.get("swl_step", "5000").parse().unwrap_or(5000);
        let mut go: Option<u64> = None;
        if down {
            if ui
                .small_button("◀")
                .on_hover_text(format!("Down {} kHz", step as f64 / 1000.0))
                .clicked()
            {
                go = dial.map(|d| d.saturating_sub(step));
            }
        } else {
            if ui
                .small_button("▶")
                .on_hover_text(format!("Up {} kHz", step as f64 / 1000.0))
                .clicked()
            {
                go = dial.map(|d| d + step);
            }
            let mut st = step;
            egui::ComboBox::from_id_salt("swl_step")
                .selected_text(format!("{} kHz", st as f64 / 1000.0))
                .width(64.0)
                .show_ui(ui, |ui| {
                    for (v, l) in [
                        (100, "0.1 kHz"),
                        (1000, "1 kHz"),
                        (5000, "5 kHz (SW)"),
                        (9000, "9 kHz (MW, ITU 1 & 3)"),
                        (10_000, "10 kHz (MW, Americas)"),
                    ] {
                        ui.selectable_value(&mut st, v, l);
                    }
                })
                .response
                .on_hover_text("Tuning step");
            if st != step {
                self.cfg.set("swl_step", st);
                self.cfg.save();
            }
            let was = self.s.swl_demod();
            let mut d = was.clone();
            egui::ComboBox::from_id_salt("swl_demod")
                .selected_text(d.clone())
                .width(52.0)
                .show_ui(ui, |ui| {
                    for m in ["AM", "USB", "LSB"] {
                        ui.selectable_value(&mut d, m.to_string(), m);
                    }
                })
                .response
                .on_hover_text("How the radio demodulates (set by CAT): AM for broadcasts, USB/LSB for utility and amateur voice");
            if d != was {
                self.cfg.set("swl_demod", &d);
                self.cfg.save();
                if self.s.cat_auto() && self.s.replay.is_empty() {
                    self.with_port(|s| s.cat_tune());
                }
            }
        }
        if let Some(hz) = go {
            if let Ok(hz) = dispatch_app::session::parse_freq(&format!("{hz}hz")) {
                self.s.set_freq(Some(hz));
                if self.s.cat_auto() && self.s.replay.is_empty() {
                    self.with_port(|s| s.cat_tune());
                }
            }
        }
    }

    /// Record the received audio: a toggle showing the time recorded.
    /// Where recordings go; true if it was changed.
    fn rec_folder_row(&mut self, ui: &mut egui::Ui) -> bool {
        ui.label("Recordings folder");
        let was = self.cfg.get("rec_dir", "");
        let mut dir = was.clone();
        ui.add(
            egui::TextEdit::singleline(&mut dir)
                .desired_width(300.0)
                .hint_text("~/.dispatch/recordings"),
        )
        .on_hover_text(
            "Where Rec and the SWL schedule save. Empty: the usual folder. Recordings already \
             made stay where they are",
        );
        ui.horizontal(|ui| {
            #[cfg(target_os = "macos")]
            {
                if let Some(rx) = &self.rec_pick {
                    match rx.try_recv() {
                        Ok(p) => {
                            if let Some(p) = p {
                                dir = p;
                            }
                            self.rec_pick = None;
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => self.rec_pick = None,
                        Err(_) => ui.ctx().request_repaint_after(Duration::from_millis(300)),
                    }
                }
                let free = self.rec_pick.is_none();
                if ui.add_enabled(free, egui::Button::new("Choose...")).clicked() {
                    self.rec_pick = Some(pick_folder());
                }
            }
            if ui.add_enabled(!dir.is_empty(), egui::Button::new("Usual folder")).clicked() {
                dir.clear();
            }
        });
        if let Err(e) = dispatch_app::rec::folder(&dir) {
            ui.label(RichText::new(format!("Not usable: {e}")).small().color(TX_COLOR));
        }
        if dir != was {
            self.cfg.set("rec_dir", &dir);
        }
        dir != was
    }

    fn rec_button(&mut self, ui: &mut egui::Ui) {
        let recording = self.s.rec.is_some();
        let label = match &self.s.rec {
            Some(r) => {
                let t = r.seconds() as u64;
                RichText::new(format!("⏺ {:02}:{:02}", t / 60, t % 60))
                    .color(Color32::WHITE)
                    .background_color(Color32::from_rgb(170, 30, 30))
            }
            None => RichText::new("⏺ Rec"),
        };
        let hover = match &self.s.rec {
            Some(r) => format!("Recording to {}; click to stop", r.path().display()),
            None => format!(
                "Record the received audio to a WAV file (12 kHz mono) in {}, named for the \
                 time, frequency and mode. Choose the folder in the Radio panel",
                self.s.rec_folder().display()
            ),
        };
        if ui.selectable_label(recording, label).on_hover_text(hover).clicked() {
            if recording {
                self.s.stop_rec();
            } else {
                self.s.start_rec(None);
            }
        }
        if recording {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }

    /// Run a CAT action with the serial port free: the running engine holds it (PTT), so stop
    /// it for the moment and start it again after.
    fn with_port(&mut self, f: impl FnOnce(&mut Session)) {
        let running = self.engine.is_some();
        if running {
            self.stop();
        }
        f(&mut self.s);
        if running {
            let open = dispatch_radio::opener(&self.s.cfg, &self.s.replay);
            self.s.start(open);
        }
    }

    /// Hand the session's new waterfall rows and marks to the waterfall.
    fn feed_waterfall(&mut self) {
        for it in std::mem::take(&mut self.s.wf_out) {
            match it {
                WfItem::Row(r) => self.wf.push(&r),
                WfItem::Slot => self.wf.mark(Color32::from_gray(90)),
                WfItem::Tx => self.wf.mark(TX_COLOR),
            }
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let running = self.engine.is_some();
            if running {
                if ui.button("⏹ Stop").clicked() {
                    self.stop();
                }
            } else if ui.button("▶ Start").clicked() {
                self.start();
            }
            ui.separator();
            let mut mode = self.cfg.get("mode", "FT8");
            const MODES: [(&str, &str, &str); 7] = [
                ("FT8", "FT8", "15 s slots, WSJT-X compatible"),
                ("FT4", "FT4", "7.5 s slots, for contests and fast QSOs"),
                ("JS8", "JS8", "keyboard chat and messages, JS8Call compatible"),
                ("RTTY", "RTTY", "45.45 Bd, 170 Hz shift"),
                ("CW", "CW", "Morse as a keyed audio tone"),
                ("DISPATCH", "Dispatch", "64-FSK messages over ALE links"),
                (
                    "SWL",
                    "SWL (listen)",
                    "shortwave and medium-wave listening: receive and record only, the radio \
                     in AM (or USB/LSB); never transmits",
                ),
            ];
            let label = MODES
                .iter()
                .find(|m| m.0 == mode)
                .map_or("FT8", |m| m.1);
            egui::ComboBox::from_id_salt("mode")
                .selected_text(RichText::new(label).strong())
                .width(92.0)
                .show_ui(ui, |ui| {
                    for (m, label, hint) in MODES {
                        ui.selectable_value(&mut mode, m.to_string(), label)
                            .on_hover_text(hint);
                    }
                })
                .response
                .on_hover_text("Mode");
            let mut retune = false;
            if mode != self.cfg.get("mode", "FT8") {
                self.cfg.set("mode", &mode);
                self.cfg.save();
                self.js8_partial.clear();
                retune = true;
            }
            ui.separator();
            let was = self.s.band();
            let mut band = was.clone();
            let bands = dispatch_app::cat::bands(&self.mode().name().to_ascii_lowercase());
            let mname = self.mode().name().to_ascii_lowercase();
            egui::ComboBox::from_id_salt("band")
                .selected_text(band.clone())
                .width(64.0)
                .height(440.0)
                .show_ui(ui, |ui| {
                    for b in &bands {
                        let f = dispatch_app::cat::preset(&mname, b).unwrap_or(0);
                        let note = dispatch_app::cat::preset_note(&mname, b);
                        let r = ui.selectable_value(
                            &mut band,
                            b.to_string(),
                            RichText::new(format!("{b:<7}{:>8.4}", f as f64 / 1e6)).monospace(),
                        );
                        if !note.is_empty() {
                            r.on_hover_text(note);
                        }
                    }
                })
                .response
                .on_hover_text(if self.mode() == Mode::Swl {
                    "Broadcast band (the dial goes to its middle)"
                } else {
                    "Band (the dial goes to the mode's usual frequency there)"
                });
            if band != was {
                self.s.set_band(&band);
                retune = true;
            }
            if retune {
                // a mode or band button goes back to that mode's preset frequency
                if self.s.custom_freq().is_some() {
                    self.s.set_freq(None);
                }
                if self.s.cat_auto() && self.s.replay.is_empty() {
                    self.with_port(|s| s.cat_tune());
                }
            }
            let dial = self.dial_hz();
            if self.mode() == Mode::Swl {
                self.tune_steps(ui, dial, true);
            }
            self.dial_editor(ui, dial);
            if self.mode() == Mode::Swl {
                self.tune_steps(ui, dial, false);
            }
            if ui
                .add_enabled(dial.is_some(), egui::Button::new("CAT tune"))
                .on_hover_text(
                    "Set the radio's frequency and data mode by CAT now (needs a CAT connection)",
                )
                .clicked()
            {
                self.with_port(|s| s.cat_tune());
            }
            ui.separator();
            self.rec_button(ui);
            let label = match self.s.sched.running() {
                Some(_) => RichText::new("⏰").color(MY_COLOR),
                None => RichText::new("⏰"),
            };
            ui.toggle_value(&mut self.show_sched, label)
                .on_hover_text("SWL schedule: record shortwave broadcasts at set times, then go back");
            if ui.toggle_value(&mut self.show_radio, "⚙ Radio").clicked() {
                self.found = None; // look for devices again when the panel opens
            }
            let me = self.cfg.get("call", "").to_ascii_uppercase();
            let unread = self.with_inbox(|ib| ib.unread(&me));
            let label = if unread > 0 {
                RichText::new(format!("✉ Messages ({unread})")).color(MY_COLOR)
            } else {
                RichText::new("✉ Messages")
            };
            ui.toggle_value(&mut self.show_inbox, label)
                .on_hover_text("Stored messages");
            let unread = self.s.mail.mailbox.unread();
            let label = if self.s.mail.running() {
                RichText::new("Winlink …").color(CQ_COLOR)
            } else if unread > 0 {
                RichText::new(format!("Winlink ({unread})")).color(MY_COLOR)
            } else {
                RichText::new("Winlink")
            };
            ui.toggle_value(&mut self.show_mail, label)
                .on_hover_text("Winlink e-mail, over the Internet or by radio (ARDOP or Mercury)");
            ui.toggle_value(&mut self.show_map, "Map")
                .on_hover_text("Reports and stations heard, on a map (works offline)");
            if self.transmitting && self.status.contains("[auto]") {
                ui.label(
                    RichText::new(" AUTO TX ")
                        .strong()
                        .color(Color32::BLACK)
                        .background_color(TX_COLOR),
                )
                .on_hover_text("Transmitting under automatic control");
            }
            // level, slot and clock: at the right edge, or on the next row if the window is narrow
            // (measured from the cursor: in a wrapping row the available width is the row's)
            let room = ui.max_rect().right() - ui.cursor().left();
            if room >= if self.mode().slotted() { 264.0 } else { 196.0 } {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.clock(ui, true);
                });
            } else {
                self.clock(ui, false);
            }
        });
    }

    /// Receive level, slot progress and UTC clock; `rtl` when laid out from the right edge.
    fn clock(&self, ui: &mut egui::Ui, rtl: bool) {
        let now = utc();
        let (_, hms) = utc_text(now);
        let mode = self.mode();
        let slot_s = mode.slot_s();
        let into = now.rem_euclid(slot_s);
        let even = op::is_even_in(now - into, slot_s);
        let lv = self.level_dbfs;
        let col = if lv > -10.0 {
            Color32::RED
        } else if lv < -70.0 {
            Color32::GRAY
        } else {
            Color32::from_rgb(90, 200, 90)
        };
        let level = |ui: &mut egui::Ui| {
            ui.label(RichText::new(format!("RX {lv:.0} dBFS")).monospace().color(col))
                .on_hover_text("Receive level (RMS). About -30 dBFS of band noise is right.");
        };
        let slot = |ui: &mut egui::Ui| {
            if mode.slotted() {
                ui.add(
                    egui::ProgressBar::new((into / slot_s) as f32)
                        .desired_width(60.0)
                        .text(if even { "even" } else { "odd" }),
                );
            }
        };
        let time = |ui: &mut egui::Ui| {
            ui.label(RichText::new(format!("{hms} UTC")).monospace().strong());
        };
        if rtl {
            time(ui);
            slot(ui);
            level(ui);
        } else {
            level(ui);
            slot(ui);
            time(ui);
        }
    }

    fn radio_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Station");
        let mut changed = false;
        egui::Grid::new("station").num_columns(2).show(ui, |ui| {
            for (k, label, hint) in [("call", "Callsign", "KQ4TGD"), ("grid", "Grid", "FM16")] {
                ui.label(label);
                let mut v = self.cfg.get(k, "");
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut v)
                            .desired_width(110.0)
                            .hint_text(hint),
                    )
                    .changed()
                {
                    self.cfg.set(k, v.to_ascii_uppercase());
                    changed = true;
                }
                ui.end_row();
            }
        });
        ui.separator();
        ui.heading("Radio");
        ui.label("Changes apply at the next Start.");
        let cur = self.cfg.get("radio", "");
        let cur_name = dispatch_app::radios::find(&cur)
            .map(|r| r.name)
            .unwrap_or("Choose your radio...");
        let mut pick: Option<&str> = None;
        egui::ComboBox::from_id_salt("radio_model")
            .selected_text(cur_name)
            .width(230.0)
            .show_ui(ui, |ui| {
                for r in dispatch_app::radios::RADIOS {
                    if ui.selectable_label(r.id == cur, r.name).clicked() {
                        pick = Some(r.id);
                    }
                }
            })
            .response
            .on_hover_text(
                "Sets keying, CAT protocol and rate for this radio, and shows how to connect it",
            );
        if let Some(id) = pick {
            self.s.set_radio(id);
        }
        if let Some(r) = dispatch_app::radios::find(&self.cfg.get("radio", "")) {
            egui::CollapsingHeader::new(format!("Setting up the {}", r.name))
                .default_open(pick.is_some())
                .show(ui, |ui| {
                    for l in r.instructions() {
                        ui.label(RichText::new(l).small());
                    }
                });
            if r.proto.is_some() {
                ui.horizontal(|ui| {
                    if ui
                        .button("Test CAT")
                        .on_hover_text("Read the radio's frequency through the serial port below")
                        .clicked()
                    {
                        self.with_port(|s| s.cat_test());
                    }
                    let mut auto = self.cfg.get("cat_auto", "0") == "1";
                    if ui
                        .checkbox(&mut auto, "Follow mode and band")
                        .on_hover_text(
                            "Tune the radio by CAT when you change mode or band, and at Start. \
                             Turned on by a successful Test CAT.",
                        )
                        .changed()
                    {
                        self.cfg.set("cat_auto", if auto { "1" } else { "0" });
                        self.cfg.save();
                    }
                });
            }
        }
        let mut rig = self.cfg.get("rig", "auto");
        egui::ComboBox::from_id_salt("rig")
            .selected_text(RIGS.iter().find(|r| r.0 == rig).map(|r| r.1).unwrap_or("?"))
            .show_ui(ui, |ui| {
                for (k, name) in RIGS {
                    ui.selectable_value(&mut rig, k.to_string(), name);
                }
            });
        if rig != self.cfg.get("rig", "auto") {
            self.cfg.set("rig", &rig);
            changed = true;
        }
        let found = self.found.get_or_insert_with(Found::scan);
        let lists: [(&str, &str, &str, Vec<String>); 4] = [
            ("ptt_port", "Serial port", "auto", found.ports.clone()),
            ("input", "Audio in", "auto (first USB device)", found.inputs.clone()),
            ("output", "Audio out", "auto (first USB device)", found.outputs.clone()),
            (
                "cat_baud",
                "CAT baud",
                "radio's default",
                ["4800", "9600", "19200", "38400", "57600", "115200"]
                    .map(String::from)
                    .to_vec(),
            ),
        ];
        let mut rescan = false;
        egui::Grid::new("radio").num_columns(2).show(ui, |ui| {
            for (k, label, auto, options) in lists {
                ui.label(label);
                let mut v = self.cfg.get(k, "");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt(k)
                        .width(200.0)
                        .selected_text(if v.is_empty() { auto.to_string() } else { v.clone() })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut v, String::new(), auto);
                            if !v.is_empty() && !options.contains(&v) {
                                let cur = v.clone();
                                ui.selectable_value(&mut v, cur.clone(), cur);
                            }
                            for o in &options {
                                ui.selectable_value(&mut v, o.clone(), o);
                            }
                        });
                    if k != "cat_baud"
                        && ui
                            .small_button("↻")
                            .on_hover_text("Look for devices again")
                            .clicked()
                    {
                        rescan = true;
                    }
                });
                if v != self.cfg.get(k, "") {
                    self.cfg.set(k, v.trim());
                    changed = true;
                }
                ui.end_row();
            }
            ui.label("TX level");
            let mut db: f64 = self.cfg.get("tx_dbfs", "-10").parse().unwrap_or(-10.0);
            if ui
                .add(egui::Slider::new(&mut db, -30.0..=0.0).suffix(" dBFS"))
                .on_hover_text("Peak audio level to the radio. Set it with no ALC action.")
                .changed()
            {
                self.cfg.set("tx_dbfs", format!("{db:.0}"));
                changed = true;
            }
            ui.end_row();
            ui.label("Waterfall range");
            ui.add(egui::Slider::new(&mut self.wf.range_db, 15.0..=60.0).suffix(" dB"));
            ui.end_row();
        });
        ui.separator();
        ui.label(RichText::new("SWL audio out").strong())
            .on_hover_text("Hear what the radio receives on the computer (speakers or headphones)");
        let tx_out = self.cfg.get("output", "");
        let was = self.cfg.get("listen_out", "");
        let mut lo = was.clone();
        let outputs = self.found.as_ref().map(|f| f.outputs.clone()).unwrap_or_default();
        egui::Grid::new("listen").num_columns(2).show(ui, |ui| {
            ui.label("Play on");
            egui::ComboBox::from_id_salt("listen_out")
                .width(200.0)
                .selected_text(if lo.is_empty() { "off".to_string() } else { lo.clone() })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut lo, String::new(), "off");
                    if !lo.is_empty() && !outputs.contains(&lo) {
                        let cur = lo.clone();
                        ui.selectable_value(&mut lo, cur.clone(), cur);
                    }
                    for o in &outputs {
                        // the radio's own audio device goes to the transmitter, not to you
                        let radio = (!tx_out.is_empty() && o == &tx_out)
                            || (tx_out.is_empty() && o.contains("USB"));
                        ui.add_enabled_ui(!radio, |ui| {
                            ui.selectable_value(&mut lo, o.clone(), o)
                                .on_disabled_hover_text("This is the radio's audio device");
                        });
                    }
                });
            ui.end_row();
            ui.label("Volume");
            let mut db: f64 = self.cfg.get("listen_db", "10").parse().unwrap_or(10.0);
            if ui
                .add(egui::Slider::new(&mut db, -20.0..=30.0).suffix(" dB"))
                .on_hover_text(
                    "Gain on the received audio (the Digirig delivers it at about -30 dBFS, so \
                     +10 to +20 dB is usual)",
                )
                .changed()
            {
                self.cfg.set("listen_db", format!("{db:.0}"));
                changed = true;
            }
            ui.end_row();
        });
        let mut all = self.cfg.get("listen_all", "0") == "1";
        if ui
            .checkbox(&mut all, "Also in the other modes")
            .on_hover_text("Play the received audio in every mode, not only SWL (muted while transmitting)")
            .changed()
        {
            self.cfg.set("listen_all", if all { "1" } else { "0" });
            changed = true;
        }
        if lo != was {
            self.cfg.set("listen_out", lo.trim());
            self.cfg.save();
            // the device opens with the radio: start again to use it
            if self.engine.is_some() {
                self.with_port(|_| {});
            }
        }
        if rescan {
            self.found = None;
        }
        ui.separator();
        changed |= self.rec_folder_row(ui);
        ui.separator();
        ui.label("My JS8 groups");
        let mut g = self.cfg.get("groups", "");
        if ui
            .add(
                egui::TextEdit::singleline(&mut g)
                    .desired_width(230.0)
                    .hint_text("@NORFOLK, @VDF"),
            )
            .on_hover_text(
                "Messages to these groups are highlighted, and SNR? to them is answered by a click",
            )
            .changed()
        {
            self.cfg.set("groups", g.to_ascii_uppercase());
            changed = true;
        }
        ui.label("Saved messages ({DX} = station clicked)");
        let mut saved = self.saved().join("\n");
        if ui
            .add(
                egui::TextEdit::multiline(&mut saved)
                    .desired_width(230.0)
                    .desired_rows(5)
                    .font(egui::TextStyle::Monospace),
            )
            .changed()
        {
            let v: Vec<&str> = saved
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            self.cfg.set("saved", v.join("|").to_ascii_uppercase());
            changed = true;
        }
        ui.separator();
        ui.heading("Automatic operation");
        ui.label(
            RichText::new(
                "Answers to queries may run unattended (97.221(c)). Everything that starts a \
                 transmission (beacons, FT8 auto-sequencing, forwarding) needs you at the \
                 controls, locally or remotely.",
            )
            .small()
            .weak(),
        );
        for (k, label, tip) in [
            (
                "auto_reply",
                "Answer queries (JS8)",
                "SNR?, GRID?, INFO?, STATUS?, HEARING?, AGN?, QUERY MSGS, QUERY MSG, and ACK for MSG / MSG TO:, as JS8Call. Not to @ALLCALL; to your groups, yes.",
            ),
            (
                "hb_net",
                "Acknowledge heartbeats (JS8)",
                "Reply HEARTBEAT SNR to heartbeats, with MSG ID when you hold a message for that station.",
            ),
            (
                "auto_seq",
                "FT8 auto-sequence",
                "Send the next message of a QSO automatically, and answer the strongest caller to your CQ (you must be present).",
            ),
            (
                "answer",
                "Answer Dispatch calls",
                "Answer ALE calls to your callsign (RESP/ACK short frames, under 500 Hz) and receive their messages.",
            ),
            (
                "forward",
                "Forward held Dispatch messages",
                "Deliver messages left with you as \"TO:CALL text\" when CALL is heard. This starts a CALL: you must be present.",
            ),
        ] {
            let mut on = self.cfg.get(k, "0") == "1";
            if ui.checkbox(&mut on, label).on_hover_text(tip).changed() {
                self.cfg.set(k, if on { "1" } else { "0" });
                changed = true;
            }
        }
        ui.horizontal(|ui| {
            ui.label("Beacon every");
            let mut m: u32 = self.cfg.get("beacon_min", "0").parse().unwrap_or(0);
            if ui
                .add(egui::DragValue::new(&mut m).range(0..=240).suffix(" min"))
                .on_hover_text(
                    "0 = off. JS8: heartbeat (in a quiet spot of 500-1000 Hz); FT8 and RTTY: CQ; \
                     Dispatch: SOUND, at most hourly. Held off while someone is working you. \
                     You must be present.",
                )
                .changed()
            {
                self.cfg.set("beacon_min", m);
                changed = true;
            }
        });
        egui::Grid::new("auto_text").num_columns(2).show(ui, |ui| {
            for (k, label, hint) in [
                ("info", "INFO", "QRP 5W EFHW"),
                ("status", "STATUS", "QRV, PORTABLE"),
            ] {
                ui.label(label);
                let mut v = self.cfg.get(k, "");
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut v)
                            .desired_width(170.0)
                            .hint_text(hint),
                    )
                    .changed()
                {
                    self.cfg.set(k, v.to_ascii_uppercase());
                    changed = true;
                }
                ui.end_row();
            }
        });
        changed |= self.tak_section(ui);
        ui.separator();
        ui.label(
            RichText::new(format!("Log: {}", conf_dir().join("ALL.TXT").display()))
                .small()
                .weak(),
        );
        if changed {
            self.cfg.save();
        }
    }

    fn tx_bar(&mut self, ui: &mut egui::Ui) {
        let mode = self.mode();
        if mode == Mode::Swl {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "SWL, receive only: radio in {}{}",
                        self.s.swl_demod(),
                        match self.dial_hz() {
                            Some(h) if h < 1_800_000 => format!(", {} kHz", h / 1000),
                            Some(h) => format!(", {:.3} MHz", h as f64 / 1e6),
                            None => String::new(),
                        }
                    ))
                    .strong(),
                );
                let note = dispatch_app::cat::preset_note("swl", &self.s.band());
                if !note.is_empty() && self.s.custom_freq().is_none() {
                    ui.label(RichText::new(format!("({note})")).weak());
                }
                ui.separator();
                ui.label(&self.status);
            });
            return;
        }
        ui.horizontal(|ui| {
            ui.label("TX");
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.tx_text)
                    .desired_width((ui.available_width() - 600.0).max(200.0))
                    .font(egui::TextStyle::Monospace)
                    .hint_text(match mode {
                        Mode::Ft8 | Mode::Ft4 => "click a decode to answer it, or press CQ",
                        Mode::Js8 => "CQ, HB, \"CALL text\" or free text",
                        Mode::Rtty => "text to send (CQ fills a CQ)",
                        Mode::Cw => "text to send in Morse (<AR> <SK> <KN> <BT> for prosigns)",
                        Mode::Dispatch => {
                            "\"CALL text\": message over an ALE link; other text: bulletin to all"
                        }
                        Mode::Swl => "receive only",
                    }),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.send();
            }
            if mode != Mode::Dispatch && ui.button("CQ").clicked() {
                let call = self.cfg.get("call", "");
                self.tx_text = match mode {
                    Mode::Ft8 | Mode::Ft4 => {
                        format!("CQ {call} {}", op::grid4(&self.cfg.get("grid", "")))
                    },
                    Mode::Js8 => "CQ CQ CQ".into(),
                    Mode::Cw => format!("CQ CQ CQ DE {call} {call} K"),
                    _ => format!("CQ CQ CQ DE {call} {call} {call} PSE K"),
                };
            }
            if mode == Mode::Js8 && ui.button("HB").clicked() {
                self.tx_text = "HB".into();
            }
            if mode == Mode::Js8 {
                self.js8_menus(ui);
            }
            self.saved_menu(ui);
            if matches!(mode, Mode::Js8 | Mode::Dispatch) {
                self.report_menu(ui);
            }
            let tx = ui.add_enabled(
                self.engine.is_some(),
                egui::Button::new(RichText::new("Send").strong()),
            );
            if tx.clicked() {
                self.send();
            }
            let halt = egui::Button::new(RichText::new("Halt TX").color(Color32::WHITE))
                .fill(Color32::from_rgb(150, 30, 30));
            if ui.add(halt).clicked() {
                self.halt();
            }
        });
        ui.horizontal(|ui| {
            if mode == Mode::Dispatch {
                let mut answer = self.cfg.get("answer", "0") == "1";
                if ui
                    .checkbox(&mut answer, "Answer calls")
                    .on_hover_text("Answer ALE calls to your callsign and receive their messages")
                    .changed()
                {
                    self.cfg.set("answer", if answer { "1" } else { "0" });
                    self.cfg.save();
                }
                let mut check = self.cfg.get("check", "1") == "1";
                if ui
                    .checkbox(&mut check, "Channel check")
                    .on_hover_text("Listen for two clear slots before sending (spec 8.5 step 1)")
                    .changed()
                {
                    self.cfg.set("check", if check { "1" } else { "0" });
                    self.cfg.save();
                }
                ui.separator();
                ui.label(RichText::new("signal 1000-1500 Hz above the dial").weak());
            }
            if mode.is_ftx() {
                let (e, o) = if mode == Mode::Ft4 {
                    ("Even :00/:15", "Odd :07.5/:22.5")
                } else {
                    ("Even :00/:30", "Odd :15/:45")
                };
                ui.radio_value(&mut self.tx_even, true, e);
                ui.radio_value(&mut self.tx_even, false, o);
                ui.checkbox(&mut self.repeat, "Repeat").on_hover_text(
                    "Send in each of your periods until Halt (for CQ); the periods between are received.",
                );
                ui.separator();
            }
            if mode == Mode::Dispatch {
                ui.separator();
                let col = if self.transmitting {
                    TX_COLOR
                } else {
                    ui.visuals().text_color()
                };
                ui.label(RichText::new(&self.status).color(col));
                return;
            }
            if mode == Mode::Cw {
                let mut wpm = self.s.cw_wpm();
                ui.label("Speed");
                if ui
                    .add(
                        egui::DragValue::new(&mut wpm)
                            .range(5.0..=50.0)
                            .speed(0.2)
                            .fixed_decimals(0)
                            .suffix(" WPM"),
                    )
                    .on_hover_text("Sending speed")
                    .changed()
                {
                    self.cfg.set("cw_wpm", format!("{wpm:.0}"));
                    self.cfg.save();
                }
                ui.separator();
            }
            ui.label(match mode {
                Mode::Rtty => "Centre",
                Mode::Cw => "Tone",
                _ => "TX offset",
            });
            let r = ui.add(
                egui::DragValue::new(&mut self.tx_hz)
                    .range(200.0..=2900.0)
                    .speed(1.0)
                    .fixed_decimals(0)
                    .suffix(" Hz"),
            );
            if r.changed() {
                let hz = format!("{:.0}", self.tx_hz);
                self.cfg.set("tx_hz", hz);
                self.cfg.save();
            }
            ui.label(RichText::new("(click the waterfall)").weak());
            if !self.dx.is_empty() {
                ui.separator();
                ui.label(
                    RichText::new(format!("DX {}", self.dx))
                        .monospace()
                        .color(MY_COLOR),
                );
            }
            ui.separator();
            let col = if self.transmitting {
                TX_COLOR
            } else {
                ui.visuals().text_color()
            };
            ui.label(RichText::new(&self.status).color(col));
        });
    }

    /// JS8: address the message (callsign or group) and pick a directed command.
    fn js8_menus(&mut self, ui: &mut egui::Ui) {
        let mut pick: Option<String> = None;
        egui::ComboBox::from_id_salt("to")
            .selected_text("To")
            .width(60.0)
            .show_ui(ui, |ui| {
                if !self.dx.is_empty() && ui.selectable_label(false, &self.dx).clicked() {
                    pick = Some(self.dx.clone());
                }
                for g in self.groups() {
                    if ui
                        .selectable_label(false, RichText::new(&g).color(MY_COLOR))
                        .clicked()
                    {
                        pick = Some(g);
                    }
                }
                ui.separator();
                for g in op::JS8_GROUPS {
                    if ui.selectable_label(false, *g).clicked() {
                        pick = Some(g.to_string());
                    }
                }
            })
            .response
            .on_hover_text("Address the message to a station or group");
        if let Some(to) = pick {
            self.set_addressee(&to);
        }
        let mut cmd: Option<&str> = None;
        egui::ComboBox::from_id_salt("cmd")
            .selected_text("Cmd")
            .width(60.0)
            .show_ui(ui, |ui| {
                for c in command_menu() {
                    if ui.selectable_label(false, c).clicked() {
                        cmd = Some(c);
                    }
                }
            })
            .response
            .on_hover_text("Directed command to the addressee (SNR?, HEARING?, INFO?, ...)");
        if let Some(c) = cmd {
            let to = self.addressee();
            self.tx_text = if c == "SNR" {
                // the report for the addressee: what we last heard them at
                let snr = self.last_snr(&to).unwrap_or(0.0);
                format!("{to} SNR {:+03}", snr.round() as i32)
            } else {
                format!("{to} {c}")
            };
            self.tx_text = self.tx_text.trim_start().to_string();
        }
    }

    /// Saved messages ({DX} becomes the last station clicked).
    fn saved_menu(&mut self, ui: &mut egui::Ui) {
        let mut pick: Option<String> = None;
        egui::ComboBox::from_id_salt("saved")
            .selected_text("Saved")
            .width(70.0)
            .show_ui(ui, |ui| {
                for m in self.saved() {
                    if ui.selectable_label(false, &m).clicked() {
                        pick = Some(m);
                    }
                }
            })
            .response
            .on_hover_text("Saved messages (edit them in the Radio panel)");
        if let Some(m) = pick {
            self.tx_text = m.replace("{DX}", &self.dx).trim().to_string();
        }
    }

    /// Structured reports, with our grid and the time filled in.
    fn report_menu(&mut self, ui: &mut egui::Ui) {
        egui::ComboBox::from_id_salt("report")
            .selected_text("Report")
            .width(70.0)
            .show_ui(ui, |ui| {
                for (name, tag, status) in dispatch_app::report::MENU {
                    if ui.selectable_label(false, *name).clicked() {
                        self.s.start_report(tag, status);
                    }
                }
            })
            .response
            .on_hover_text(
                "Start a report with your grid and the time; fill in the rest. Fields left empty \
                 are not sent. A callsign or @group already typed is kept.",
            );
    }

    /// Sending reports heard to a TAK map.
    fn tak_section(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        ui.separator();
        ui.heading("TAK map");
        for (k, label, tip) in [
            (
                "tak",
                "Send reports heard to TAK",
                "Reports (#CHECKIN, #SITREP, #SPOT, ...) heard on JS8 and Dispatch become markers in \
                 ATAK and WinTAK, at the location in the report or the grid the sender last gave on the air.",
            ),
            (
                "tak_stations",
                "Also stations heard",
                "Every station that gives its grid (FT8, FT4, JS8, Dispatch) becomes a white marker. \
                 On a busy band that is hundreds.",
            ),
        ] {
            let mut on = self.cfg.get(k, "0") == "1";
            if ui.checkbox(&mut on, label).on_hover_text(tip).changed() {
                self.cfg.set(k, if on { "1" } else { "0" });
                changed = true;
            }
        }
        ui.horizontal(|ui| {
            ui.label("Send to");
            let mut v = self.cfg.get("tak_addr", "");
            let r = ui
                .add(
                    egui::TextEdit::singleline(&mut v)
                        .desired_width(150.0)
                        .hint_text("everyone on this network"),
                )
                .on_hover_text(
                    "Empty: every TAK device on this network (multicast 239.2.3.1:6969). Or one \
                     device's address, such as 192.168.1.20:4242, with a UDP input on that port.",
                );
            if r.changed() {
                self.cfg.set("tak_addr", v.trim());
                changed = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Markers last");
            let mut h = self.s.tak_settings().hours;
            if ui
                .add(
                    egui::DragValue::new(&mut h)
                        .range(1.0..=168.0)
                        .fixed_decimals(0)
                        .suffix(" h"),
                )
                .changed()
            {
                self.cfg.set("tak_hours", format!("{h:.0}"));
                changed = true;
            }
        });
        ui.horizontal(|ui| {
            if ui
                .button("Test")
                .on_hover_text("Send a marker at your grid; it goes stale after 5 minutes")
                .clicked()
            {
                self.s.tak_test();
            }
            if ui
                .button("Remove my markers")
                .on_hover_text("Delete every marker Dispatch sent, on all the TAK maps that got them")
                .clicked()
            {
                self.s.tak_remove();
            }
        });
        ui.label(RichText::new(self.s.tak.status()).small().weak());
        let mut on = self.cfg.get("tak_in", "0") == "1";
        if ui
            .checkbox(&mut on, "Show TAK devices' markers on my map")
            .on_hover_text(
                "Listens for markers, people and drawings that ATAK and WinTAK send to everyone on \
                 this network (multicast 239.2.3.1), or to this computer, UDP port 6969. They are \
                 only shown here: never transmitted or sent on.",
            )
            .changed()
        {
            self.cfg.set("tak_in", if on { "1" } else { "0" });
            changed = true;
        }
        ui.label(RichText::new(self.s.tak.receive_status()).small().weak());
        changed
    }

    /// The message store: messages for us, and messages held for others.
    fn inbox_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Messages");
        let me = self.cfg.get("call", "").to_ascii_uppercase();
        let msgs = self.with_inbox(|ib| ib.msgs.clone());
        if msgs.is_empty() {
            ui.label(
                RichText::new(
                    "Nothing stored yet. JS8 MSG / MSG TO: and Dispatch messages land here.",
                )
                .weak(),
            );
        }
        let mut act: Option<(u32, &str)> = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for m in msgs.iter().rev() {
                let ours = m.to.eq_ignore_ascii_case(&me);
                let (_, hms) = utc_text(m.t);
                let state = match (ours, m.state) {
                    (true, State::New) => "new",
                    (true, _) => "read",
                    (false, State::Delivered) => "delivered",
                    (false, _) => "held",
                };
                egui::Frame::new()
                    .fill(if ours && m.state == State::New {
                        Color32::from_rgb(60, 50, 10)
                    } else {
                        Color32::from_gray(28)
                    })
                    .inner_margin(4.0)
                    .corner_radius(3.0)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "#{} {hms} {} {} > {}  [{state}]",
                                m.id, m.mode, m.from, m.to
                            ))
                            .monospace()
                            .small(),
                        );
                        ui.label(RichText::new(&m.text).monospace().color(if ours {
                            MY_COLOR
                        } else {
                            ui.visuals().text_color()
                        }));
                        ui.horizontal(|ui| {
                            if ours
                                && m.state == State::New
                                && ui.small_button("Mark read").clicked()
                            {
                                act = Some((m.id, "read"));
                            }
                            if ui.small_button("Reply").clicked() {
                                act = Some((m.id, "reply"));
                            }
                            if ui.small_button("Delete").clicked() {
                                act = Some((m.id, "delete"));
                            }
                        });
                    });
                ui.add_space(3.0);
            }
        });
        if let Some((id, what)) = act {
            match what {
                "read" => self.with_inbox(|ib| ib.set_state(id, State::Read)),
                "delete" => self.with_inbox(|ib| ib.delete(id)),
                _ => {
                    if let Some(m) = msgs.iter().find(|m| m.id == id) {
                        self.s.dx = m.from.clone();
                        self.s.tx_text = format!("{} ", m.from);
                    }
                }
            }
        }
    }

    /// RTTY: the received text, scrolling, plus our transmissions in the log.
    /// RTTY and CW: the text as it arrives.
    fn text_pane(&mut self, ui: &mut egui::Ui) {
        let cw = self.mode() == Mode::Cw;
        ui.horizontal(|ui| {
            let head = if cw {
                format!(
                    "CW at {:.0} Hz{} (click a signal; the radio stays in its data mode, the tone \
                     keys the transmitter)",
                    self.tx_hz,
                    if self.cw_rx_wpm > 0.0 {
                        format!(", receiving about {:.0} WPM", self.cw_rx_wpm)
                    } else {
                        String::new()
                    }
                )
            } else {
                format!(
                    "RTTY 45.45 Bd, 170 Hz shift, centre {:.0} Hz (click a signal between its two tones)",
                    self.tx_hz
                )
            };
            ui.add(egui::Label::new(RichText::new(head).weak()).truncate());
            if ui.small_button("Clear").clicked() {
                self.rtty_text.clear();
            }
            if cw {
                return;
            }
            let mut rev = self.cfg.get("rtty_rev", "0") == "1";
            if ui
                .checkbox(&mut rev, "Reverse")
                .on_hover_text("Swap mark and space, for a station sending inverted (try it if a strong signal prints garbage)")
                .changed()
            {
                self.cfg.set("rtty_rev", if rev { "1" } else { "0" });
                self.cfg.save();
            }
        });
        egui::Frame::new()
            .fill(Color32::from_gray(18))
            .inner_margin(6.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&self.rtty_text)
                                    .monospace()
                                    .size(14.0)
                                    .color(Color32::from_rgb(200, 230, 200)),
                            )
                            .wrap(),
                        );
                    });
            });
    }

    /// The latest messages to us (the last hour), kept in view above the scrolling list.
    fn for_me(&mut self, ui: &mut egui::Ui) {
        let now = utc();
        let idx: Vec<usize> = self
            .lines
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, l)| l.mine && now - l.t < 3600.0)
            .filter(|(_, l)| {
                // a JS8 message shown whole: skip its separate frames
                !matches!(&l.kind, Kind::Rx(h) if h.mode == Mode::Js8
                    && h.itype & dispatch_modes::js8::message::TYPE_LAST == 0)
            })
            .map(|(i, _)| i)
            .take(4)
            .collect();
        if idx.is_empty() {
            return;
        }
        let mut clicked = None;
        egui::Frame::new()
            .fill(Color32::from_rgb(60, 50, 10))
            .inner_margin(4.0)
            .corner_radius(3.0)
            .show(ui, |ui| {
                ui.label(RichText::new("For you").strong().color(MY_COLOR));
                for &i in idx.iter().rev() {
                    let l = &self.lines[i];
                    let (_, hms) = utc_text(l.t);
                    let snr = match &l.kind {
                        Kind::Rx(h) => format!("{:+3.0} dB", h.snr_db),
                        Kind::Dispatch { snr_db, .. } if snr_db.is_finite() => {
                            format!("{snr_db:+3.0} dB")
                        }
                        _ => String::new(),
                    };
                    let r = ui.add(
                        egui::Label::new(
                            RichText::new(format!("{hms} {snr}  {}", l.text))
                                .monospace()
                                .strong()
                                .color(MY_COLOR),
                        )
                        .sense(Sense::click())
                        .selectable(false),
                    );
                    if r.double_clicked() {
                        clicked = Some((i, true));
                    } else if r.clicked() {
                        clicked = Some((i, false));
                    }
                }
            });
        if let Some(c) = clicked {
            self.clicked_line(c);
        }
        ui.add_space(3.0);
    }

    fn decodes(&mut self, ui: &mut egui::Ui) {
        let mut clicked: Option<(usize, bool)> = None;
        let mut all: Vec<String> = Vec::new();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let mut last_t = f64::NAN;
                for (i, l) in self.lines.iter().enumerate() {
                    if l.t != last_t && matches!(l.kind, Kind::Rx(_) | Kind::Tx { .. }) {
                        if !last_t.is_nan() && l.t - last_t >= l.mode.slot_s() - 0.01 {
                            ui.add_space(2.0);
                        }
                        last_t = l.t;
                    }
                    let (_, hms) = utc_text(l.t);
                    let (text, col) = match &l.kind {
                        Kind::Rx(h) => {
                            let col = if l.mine {
                                MY_COLOR
                            } else if h.text.starts_with("CQ") || h.text.contains("@ALLCALL") {
                                CQ_COLOR
                            } else {
                                ui.visuals().text_color()
                            };
                            (
                                format!(
                                    "{hms} {:+3.0} {:+4.1} {:4.0} ~ {}",
                                    h.snr_db, h.dt_s, h.freq_hz, h.text
                                ),
                                col,
                            )
                        }
                        Kind::Tx { hz } => {
                            (format!("{hms}  TX      {hz:4.0} ~ {}", l.text), TX_COLOR)
                        }
                        Kind::Js8Msg => {
                            let col = if l.mine { MY_COLOR } else { CQ_COLOR };
                            (format!("{hms}  » {}", l.text), col)
                        }
                        Kind::Dispatch { snr_db, .. } => {
                            let snr = if snr_db.is_finite() {
                                format!("{snr_db:+3.0}")
                            } else {
                                "   ".into()
                            };
                            (
                                format!("{hms} {snr}            ~ {}", l.text),
                                if l.text.contains("> all") {
                                    CQ_COLOR
                                } else {
                                    ui.visuals().text_color()
                                },
                            )
                        }
                        Kind::Note => (format!("{hms}  -- {}", l.text), Color32::GRAY),
                        Kind::Error => (format!("{hms}  !! {}", l.text), Color32::RED),
                    };
                    let rt = if l.mine {
                        // replies to us stand out: black on gold, like WSJT-X's red bar
                        RichText::new(format!("{text}  ◀"))
                            .monospace()
                            .strong()
                            .color(Color32::BLACK)
                            .background_color(MY_COLOR)
                    } else {
                        RichText::new(text.clone()).monospace().color(col)
                    };
                    all.push(text.clone());
                    if self.select_text {
                        ui.add(egui::Label::new(rt).selectable(true));
                        continue;
                    }
                    let r = ui.add(egui::Label::new(rt).sense(Sense::click()).selectable(false));
                    r.context_menu(|ui| {
                        if ui.button("Copy line").clicked() {
                            ui.ctx().copy_text(text.clone());
                            ui.close();
                        }
                    });
                    if r.double_clicked() {
                        clicked = Some((i, true));
                    } else if r.clicked() {
                        clicked = Some((i, false));
                    }
                }
            });
        if std::mem::take(&mut self.copy_all) {
            ui.ctx().copy_text(all.join("\n"));
            self.status = format!("Copied {} lines", all.len());
        }
        if let Some(c) = clicked {
            self.clicked_line(c);
        }
    }
}
impl eframe::App for App {
    /// Before every frame, and also while the window is hidden or minimized: mail, the SWL
    /// schedule and the log go on then.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.s.poll();
        self.s.schedule_poll(utc());
        if std::mem::take(&mut self.s.restart) {
            self.start(); // a Winlink call is over, or a scheduled slot begins or ends
        }
        dispatch_radio::update_monitor(&self.s);
        ctx.request_repaint_after(Duration::from_millis(60));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.feed_waterfall();
        let home = dispatch_app::geo::maidenhead(&self.s.cfg.get("grid", ""));
        let news = self.map.watch(home);
        for text in &news {
            self.s.note(text);
        }
        if !news.is_empty() {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
        }
        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        if self.map.has_alerts() {
            egui::Panel::top("tfr_alerts").show(ui, |ui| self.show_map |= self.map.alerts(ui));
        }
        egui::Panel::bottom("tx").show(ui, |ui| {
            ui.add_space(3.0);
            self.tx_bar(ui);
            ui.add_space(3.0);
        });
        if self.show_inbox {
            egui::Panel::left("inbox")
                .resizable(true)
                .default_size(330.0)
                .show(ui, |ui| self.inbox_panel(ui));
        }
        if self.show_radio {
            egui::Panel::right("radio")
                .resizable(false)
                .default_size(270.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.radio_panel(ui))
                });
        }
        if self.show_sched {
            self.show_sched = self.sched.show(ui.ctx(), &mut self.s);
        }
        if self.show_mail {
            self.show_mail = self.mail.show(ui.ctx(), &mut self.s);
        }
        if self.show_map {
            let hours = self.s.tak_settings().hours;
            let marks = self.s.tak.marks(hours, utc());
            let most = (ui.available_width() - 360.0).max(300.0);
            let to = egui::Panel::right("map")
                .resizable(true)
                .default_size(480.0f32.min(most))
                .size_range(300.0..=most)
                .show(ui, |ui| self.map.show(ui, marks, home.map(|p| p.at)))
                .inner;
            if let Some(call) = to {
                self.s.address(&call);
            }
        }
        egui::CentralPanel::default().show(ui, |ui| {
            let h = (ui.available_height() * 0.42).clamp(140.0, 420.0);
            let size = egui::vec2(ui.available_width(), h);
            let mode = self.mode();
            let mut markers = match mode {
                Mode::Ft8 | Mode::Js8 => vec![(self.tx_hz, 50.0, TX_COLOR)],
                Mode::Ft4 => vec![(self.tx_hz, 4.0 * ft4::TONE_HZ, TX_COLOR)],
                Mode::Cw => vec![(self.tx_hz - 15.0, 30.0, TX_COLOR)],
                Mode::Swl => vec![],
                // space and mark tones
                Mode::Rtty => vec![
                    (self.tx_hz - rtty::SHIFT_HZ / 2.0 - 4.0, 8.0, TX_COLOR),
                    (self.tx_hz + rtty::SHIFT_HZ / 2.0 - 4.0, 8.0, TX_COLOR),
                ],
                Mode::Dispatch => vec![(1000.0, 500.0, TX_COLOR)],
            };
            if mode.slotted() {
                if let Some(f) = self.dx_freq() {
                    let w = if mode == Mode::Ft4 { 4.0 * ft4::TONE_HZ } else { 50.0 };
                    markers.push((f, w, MY_COLOR));
                }
            }
            if let Some((hz, _)) = self.wf.show(ui, size, &markers) {
                match mode {
                    Mode::Ft8 | Mode::Js8 => {
                        self.tx_hz = (hz - 25.0).clamp(200.0, 2900.0).round()
                    }
                    Mode::Ft4 => {
                        self.tx_hz = (hz - 2.0 * ft4::TONE_HZ).clamp(200.0, 2900.0).round()
                    }
                    Mode::Rtty | Mode::Cw => self.tx_hz = hz.clamp(300.0, 2800.0).round(),
                    Mode::Dispatch => {
                        self.status = "Dispatch always uses 1000-1500 Hz above the dial".into()
                    }
                    Mode::Swl => {
                        self.status = "SWL: tune with the dial (◀ ▶ or click it)".into()
                    }
                }
                let hz = format!("{:.0}", self.tx_hz);
                self.cfg.set("tx_hz", hz);
                self.cfg.save();
            }
            ui.add_space(4.0);
            if matches!(mode, Mode::Rtty | Mode::Cw) {
                self.text_pane(ui);
                return;
            }
            ui.horizontal(|ui| {
                let hint = if self.select_text {
                    "UTC       dB   DT  Freq   Message (drag to select, Cmd/Ctrl-C to copy)"
                } else {
                    "UTC       dB   DT  Freq   Message (click: reply, double-click: reply and send)"
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Clear")
                        .on_hover_text("Clear the decode list")
                        .clicked()
                    {
                        self.s.lines.clear();
                    }
                    if ui
                        .small_button("Copy all")
                        .on_hover_text("Copy the whole decode list to the clipboard")
                        .clicked()
                    {
                        self.copy_all = true;
                    }
                    ui.toggle_value(&mut self.select_text, "Select text")
                        .on_hover_text("Select and copy text; clicking a line no longer replies");
                    // the column heading takes the room left, cut short if the window is narrow
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(hint).monospace().weak()).truncate(),
                        );
                    });
                });
            });
            self.for_me(ui);
            self.decodes(ui);
        });
        if std::mem::take(&mut self.new_for_me) {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
        }
        ui.ctx().request_repaint_after(Duration::from_millis(60));
    }

    fn on_exit(&mut self) {
        self.mail.keep_draft(&mut self.s);
        self.cfg.save();
        if let Some(mut e) = self.engine.take() {
            e.stop();
        }
    }
}

fn main() -> eframe::Result {
    crash::install();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--console") {
        args.remove(i);
        crash::console();
    }
    let replay = match args.first().map(|s| s.as_str()) {
        Some("--replay") => args[1..].to_vec(),
        Some("--version") | Some("-V") => {
            println!("dispatch-gui {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(a) => {
            eprintln!(
                "usage: dispatch-gui [--console] [--replay FILE_OR_FOLDER...]  (unknown argument {a})"
            );
            std::process::exit(2);
        }
        None => Vec::new(),
    };
    // drawn by gen/icon.py; Macs want a margin around theirs
    #[cfg(target_os = "macos")]
    let icon = include_bytes!("../data/icon-mac.png");
    #[cfg(not(target_os = "macos"))]
    let icon = include_bytes!("../data/icon.png");
    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("dispatch") // the name of its .desktop file
            .with_icon(eframe::icon_data::from_png_bytes(icon).unwrap_or_default())
            .with_title(format!("Dispatch {}", env!("CARGO_PKG_VERSION")))
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };
    // Windows: Direct3D 12, then OpenGL; not Vulkan, whose older Intel drivers (HD 6xx,
    // igvk64.dll) crash while the window is being set up. WGPU_BACKEND=vulkan|dx12|gl overrides.
    #[cfg(windows)]
    if std::env::var_os("WGPU_BACKEND").is_none() {
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(c) = &mut options.wgpu_options.wgpu_setup {
            c.instance_descriptor.backends =
                eframe::wgpu::Backends::DX12 | eframe::wgpu::Backends::GL;
        }
    }
    let r = eframe::run_native(
        "Dispatch",
        options,
        Box::new(|_cc| Ok(Box::new(App::new(replay)))),
    );
    if let Err(e) = &r {
        crash::report(&format!(
            "Dispatch could not open its window: {e}. Try another graphics backend: set \
             WGPU_BACKEND to dx12, gl or vulkan (Linux: vulkan or gl) and start it again."
        ));
    }
    r
}
