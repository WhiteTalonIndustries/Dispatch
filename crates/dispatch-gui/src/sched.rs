// SPDX-License-Identifier: GPL-3.0-or-later
//! The SWL schedule window: recordings to make at set times.

use dispatch_app::schedule::{parse_time, time_text, Entry};
use dispatch_app::session::{parse_freq, utc, utc_text, Session};
use eframe::egui::{self, Color32, RichText};

const BAD_COLOR: Color32 = Color32::from_rgb(255, 110, 90);

/// An entry as it is being typed.
struct Edit {
    /// Which one is changed; none for a new one.
    at: Option<usize>,
    e: Entry,
    start: String,
    end: String,
    freq: String,
    error: String,
}

impl Edit {
    fn new(at: Option<usize>, e: Entry) -> Edit {
        Edit {
            at,
            start: time_text(e.start),
            end: time_text(e.start + e.len),
            freq: if e.hz > 0 { format!("{}", e.hz as f64 / 1000.0) } else { String::new() },
            error: String::new(),
            e,
        }
    }

    fn entry(&self) -> Result<Entry, String> {
        let time = |s: &str| parse_time(s).ok_or(format!("not a time: \"{s}\" (like 23:30)"));
        let (a, b) = (time(&self.start)?, time(&self.end)?);
        if a == b {
            return Err("it ends when it starts".into());
        }
        let e = Entry {
            start: a,
            // an end before the start is on the next day
            len: (b + 1440 - a) % 1440,
            hz: parse_freq(&self.freq)?,
            name: self.e.name.trim().into(),
            ..self.e.clone()
        };
        e.check().map(|_| e)
    }
}

#[derive(Default)]
pub struct SchedView {
    edit: Option<Edit>,
    note: String,
}

fn days_label(d: u8) -> String {
    match d {
        0x7f => "daily".into(),
        0x1f => "weekdays".into(),
        0x60 => "weekends".into(),
        _ => {
            let n = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
            let v: Vec<&str> = (0..7).filter(|i| d >> i & 1 == 1).map(|i| n[i]).collect();
            v.join(" ")
        }
    }
}

/// "in 3 h 20 min"
fn until(s: f64) -> String {
    let m = (s / 60.0).ceil().max(0.0) as u64;
    match m {
        0..60 => format!("in {m} min"),
        60..1440 => format!("in {} h {} min", m / 60, m % 60),
        _ => format!("in {} d {} h", m / 1440, m / 60 % 24),
    }
}

impl SchedView {
    /// Draw the window; false once it is closed.
    pub fn show(&mut self, ctx: &egui::Context, s: &mut Session) -> bool {
        let mut open = true;
        egui::Window::new("SWL schedule")
            .open(&mut open)
            .default_pos([40.0, 80.0])
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "At the time set, Dispatch goes to SWL on the frequency, records, and \
                         then goes back to the mode and frequency you were on. Times are UTC. \
                         Dispatch must be running and the computer awake.",
                    )
                    .small()
                    .weak(),
                );
                self.now(ui, s);
                ui.separator();
                self.list(ui, s);
                ui.separator();
                self.form(ui, s);
                if !self.note.is_empty() {
                    ui.label(RichText::new(&self.note).color(BAD_COLOR));
                }
            });
        open
    }

    fn now(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        let t = utc();
        if let Some((e, end)) = s.sched.running() {
            let text = format!("Now: {} until {} UTC", e.title(), &utc_text(end).1[..5]);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(text).strong());
                if ui.button("End it and go back").clicked() {
                    s.schedule_stop();
                }
            });
        } else if let Some((e, at)) = s.sched.next(t) {
            ui.label(format!("Next: {}, {}", e.title(), until(at - t)));
        }
    }

    fn list(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        let (mut changed, mut gone) = (false, None);
        if s.sched.entries.is_empty() {
            ui.label(RichText::new("Nothing scheduled yet").weak());
        }
        // the one being recorded stays as it is until it is over
        let busy = s.sched.running().map(|r| r.0.clone());
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            egui::Grid::new("sched").num_columns(6).min_col_width(18.0).striped(true).show(ui, |ui| {
                for (i, e) in s.sched.entries.iter_mut().enumerate() {
                    let free = busy.as_ref() != Some(e);
                    ui.add_enabled_ui(free, |ui| {
                        changed |= ui.checkbox(&mut e.on, "").on_hover_text("On or off").changed();
                    });
                    ui.label(
                        RichText::new(format!("{}-{}", time_text(e.start), time_text(e.start + e.len)))
                            .monospace(),
                    );
                    ui.label(if e.once { format!("{}, once", days_label(e.days)) } else { days_label(e.days) });
                    ui.label(format!("{} kHz {}", e.hz as f64 / 1000.0, e.demod));
                    ui.label(e.name.chars().take(32).collect::<String>());
                    ui.add_enabled_ui(free, |ui| {
                        ui.horizontal(|ui| {
                            if ui.small_button("Edit").clicked() {
                                self.edit = Some(Edit::new(Some(i), e.clone()));
                            }
                            if ui.small_button("Delete").clicked() {
                                gone = Some(i);
                            }
                        });
                    });
                    ui.end_row();
                }
            });
        });
        if let Some(i) = gone {
            s.sched.entries.remove(i);
            // the one being edited may have moved
            self.edit = None;
            changed = true;
        }
        if changed {
            self.note = s.sched.save().err().unwrap_or_default();
        }
    }

    fn form(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        let Some(mut d) = self.edit.take() else {
            if ui.button("Add a recording").clicked() {
                // the next full hour, on the frequency being listened to
                let t = utc();
                let hz = (s.mode() == dispatch_app::op::Mode::Swl).then(|| s.dial_hz()).flatten();
                self.edit = Some(Edit::new(
                    None,
                    Entry {
                        start: ((t / 3600.0) as u32 % 24 + 1) % 24 * 60,
                        hz: hz.unwrap_or(0),
                        demod: s.swl_demod(),
                        ..Entry::default()
                    },
                ));
            }
            return;
        };
        ui.horizontal_wrapped(|ui| {
            let mut field = |label: &str, v: &mut String, w: f32, hint: &str| {
                ui.label(label);
                ui.add(egui::TextEdit::singleline(v).desired_width(w).hint_text(hint));
            };
            field("From", &mut d.start, 48.0, "23:30");
            field("to", &mut d.end, 48.0, "00:00");
            field("UTC on", &mut d.freq, 76.0, "9650 kHz");
            for m in ["AM", "USB", "LSB"] {
                ui.selectable_value(&mut d.e.demod, m.to_string(), m);
            }
        });
        ui.horizontal_wrapped(|ui| {
            for (i, n) in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].iter().enumerate() {
                let mut on = d.e.days >> i & 1 == 1;
                if ui.toggle_value(&mut on, *n).changed() {
                    d.e.days ^= 1 << i;
                }
            }
            ui.checkbox(&mut d.e.once, "once").on_hover_text("Turn it off after it has run");
        });
        let mut keep = true;
        ui.horizontal_wrapped(|ui| {
            ui.label("Name");
            ui.add(
                egui::TextEdit::singleline(&mut d.e.name)
                    .desired_width(200.0)
                    .hint_text("the station; goes in the file's name"),
            );
            if ui.button(if d.at.is_some() { "Save" } else { "Add" }).clicked() {
                match d.entry() {
                    Ok(e) => {
                        match d.at.and_then(|i| s.sched.entries.get_mut(i)) {
                            Some(old) => *old = e,
                            None => s.sched.entries.push(e),
                        }
                        s.sched.entries.sort_by_key(|e| e.start);
                        self.note = s.sched.save().err().unwrap_or_default();
                        keep = false;
                    }
                    Err(e) => d.error = e,
                }
            }
            if ui.button("Cancel").clicked() {
                keep = false;
            }
        });
        if !d.error.is_empty() {
            ui.label(RichText::new(&d.error).color(BAD_COLOR));
        }
        if keep {
            self.edit = Some(d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_entries() {
        let mut d = Edit::new(None, Entry { hz: 9_650_000, ..Entry::default() });
        (d.start, d.end) = ("23:30".into(), "0015".into());
        let e = d.entry().unwrap();
        assert_eq!((e.start, e.len, e.hz), (1410, 45, 9_650_000));
        let again = Edit::new(Some(0), e.clone());
        assert_eq!((again.end.as_str(), again.freq.as_str()), ("00:15", "9650"));
        assert_eq!(again.entry().unwrap(), e);
        d.end = "23:30".into();
        assert!(d.entry().is_err());
        (d.end, d.freq) = ("23:40".into(), "".into());
        assert!(d.entry().is_err());
    }

    #[test]
    fn words() {
        assert_eq!((days_label(0x7f).as_str(), days_label(0b1000001).as_str()), ("daily", "Mon Sun"));
        assert_eq!((until(61.0), until(7500.0)), ("in 2 min".into(), "in 2 h 5 min".into()));
    }
}
