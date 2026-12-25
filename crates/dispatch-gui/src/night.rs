// SPDX-License-Identifier: GPL-3.0-or-later
//! The night light window: when it is dark, how much moonlight there is and which way shadows
//! fall, for a place on the map. The figures come from `dispatch_app::illum`.

use dispatch_app::geo::{to_maidenhead, LatLon};
use dispatch_app::illum::{
    compass, night, night_of, zone_hours, zone_letter, Cloud, Level, Night, Standard,
};
use dispatch_app::session::{utc, utc_text};
use eframe::egui::{self, Color32, RichText};

const NIGHTS: i64 = 14;
const HOUR: i64 = 3_600_000;

#[derive(Default)]
pub struct NightView {
    pub open: bool,
    /// The place chosen; the operator's grid until then.
    at: Option<LatLon>,
    /// Which night is shown, days from tonight.
    pick: i64,
    /// First night of the list, days from tonight.
    first: i64,
    standard: Standard,
    cloud: Cloud,
    made: Option<(Key, Vec<Night>)>,
}

type Key = (LatLon, i64, Standard, Cloud);

fn colour(l: Level) -> Color32 {
    match l {
        Level::High => Color32::from_rgb(255, 225, 120),
        Level::Mixed => Color32::from_rgb(190, 190, 200),
        Level::Low => Color32::from_rgb(130, 160, 255),
        Level::NoDark => Color32::GRAY,
    }
}

impl NightView {
    /// `middle` is the middle of the map.
    pub fn window(&mut self, ctx: &egui::Context, home: Option<LatLon>, middle: LatLon) {
        let mut open = self.open;
        egui::Window::new("Night light")
            .open(&mut open)
            .default_size([470.0, 520.0])
            .show(ctx, |ui| self.contents(ui, home, middle));
        self.open = open;
    }

    fn contents(&mut self, ui: &mut egui::Ui, home: Option<LatLon>, middle: LatLon) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(home.is_some(), egui::Button::new("Home"))
                .on_hover_text("Use your grid")
                .clicked()
            {
                self.at = None;
            }
            if ui
                .button("Middle of map")
                .on_hover_text("Use the place in the middle of the map now")
                .clicked()
            {
                self.at = Some(middle);
            }
            egui::ComboBox::from_id_salt("night_cloud")
                .selected_text(self.cloud.label())
                .show_ui(ui, |ui| {
                    for c in Cloud::ALL {
                        ui.selectable_value(&mut self.cloud, c, c.label());
                    }
                });
            egui::ComboBox::from_id_salt("night_standard")
                .width(210.0)
                .selected_text(self.standard.label())
                .show_ui(ui, |ui| {
                    for s in Standard::ALL {
                        ui.selectable_value(&mut self.standard, s, s.label());
                    }
                });
        });
        let Some(at) = self.at.or(home) else {
            ui.label("Enter your grid in the Radio panel, or press Middle of map.");
            return;
        };
        let hours = zone_hours(at.lon);
        let tonight = night_of((utc() * 1000.0) as i64, at.lon);
        let key = (at, tonight + self.first, self.standard, self.cloud);
        if self.made.as_ref().is_none_or(|m| m.0 != key) {
            let v = (0..NIGHTS).map(|i| night(at.lat, at.lon, key.1 + i, key.2, key.3));
            self.made = Some((key, v.collect()));
        }
        let nights = &self.made.as_ref().unwrap().1;
        ui.label(format!(
            "{}  {:.2}, {:.2}. Local times ({}) are UTC{hours:+} by longitude, without daylight \
             saving.",
            to_maidenhead(at, 6),
            at.lat,
            at.lon,
            zone_letter(hours),
        ));
        ui.separator();
        let n = &nights[self.pick.clamp(0, NIGHTS - 1) as usize];
        details(ui, n, hours);
        ui.separator();
        let mut step = 0;
        ui.horizontal(|ui| {
            for (label, by) in [("Earlier", -NIGHTS), ("Later", NIGHTS)] {
                if ui.small_button(label).clicked() {
                    step = by;
                }
            }
            if ui.small_button("Tonight").clicked() {
                step = -self.first;
                self.pick = 0;
            }
        });
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("nights").striped(true).show(ui, |ui| {
                    for h in [
                        "Evening of",
                        "Light",
                        "Dark (local)",
                        "Moon",
                        "Moon up, down",
                    ] {
                        ui.label(RichText::new(h).weak());
                    }
                    ui.end_row();
                    for (i, n) in nights.iter().enumerate() {
                        let on = self.pick == i as i64;
                        if ui.selectable_label(on, date(n, hours)).clicked() {
                            self.pick = i as i64;
                        }
                        ui.label(RichText::new(n.level.label()).color(colour(n.level)));
                        ui.label(n.window.map_or("none".into(), |(a, b)| {
                            format!("{} to {}", local(a, hours), local(b, hours))
                        }));
                        ui.label(format!("{:.0}%", n.lit_percent));
                        ui.label(moon_text(n, hours));
                        ui.end_row();
                    }
                });
            });
        self.first += step;
    }
}

fn local(ms: i64, hours: i64) -> String {
    utc_text((ms + hours * HOUR) as f64 / 1000.0).1[..5].to_string()
}

/// "18:42R (23:42Z)"
fn both(ms: i64, hours: i64) -> String {
    let z = local(ms, 0);
    format!("{}{} ({z}Z)", local(ms, hours), zone_letter(hours))
}

fn date(n: &Night, hours: i64) -> String {
    utc_text((n.start + hours * HOUR) as f64 / 1000.0).0
}

fn moon_text(n: &Night, hours: i64) -> String {
    if n.moon.is_empty() {
        return if n.moon_up {
            "up all night"
        } else {
            "down all night"
        }
        .into();
    }
    let v = n.moon.iter().map(|e| {
        let what = if e.rise { "up" } else { "down" };
        format!("{what} {}", local(e.time, hours))
    });
    v.collect::<Vec<_>>().join(", ")
}

fn details(ui: &mut egui::Ui, n: &Night, hours: i64) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("Evening of {}", date(n, hours))).strong());
        let mut s = n.level.label().to_string();
        if n.level == Level::Mixed {
            s += &format!(", high for {:.0}% of the dark", n.high_part * 100.0);
        }
        ui.label(RichText::new(s).strong().color(colour(n.level)));
    });
    ui.label(format!("Moon: {}, {:.0}% lit", n.phase, n.lit_percent));
    let line = |ui: &mut egui::Ui, what: &str, t: Option<i64>| {
        ui.label(what);
        ui.label(t.map_or("none".into(), |t| both(t, hours)));
    };
    egui::Grid::new("night_times").show(ui, |ui| {
        line(ui, "Sunset", n.sunset);
        line(ui, "Sunrise", n.sunrise);
        ui.end_row();
        line(ui, "Civil dusk", n.civil_dusk);
        line(ui, "Civil dawn", n.civil_dawn);
        ui.end_row();
        line(ui, "EENT (dark)", n.eent);
        line(ui, "BMNT (light)", n.bmnt);
        ui.end_row();
        for e in &n.moon {
            line(
                ui,
                if e.rise { "Moonrise" } else { "Moonset" },
                Some(e.time),
            );
            ui.label(format!("{:.0}° ({})", e.az, compass(e.az)));
            ui.end_row();
        }
    });
    if n.sun_never_sets {
        ui.label("The sun doesn't set.");
    } else if n.sun_never_rises {
        ui.label("The sun doesn't rise.");
    }
    for (a, b, twilight) in &n.high {
        let from = if *twilight { "twilight" } else { "moon" };
        ui.label(format!(
            "High light {} to {}, from the {from}",
            both(*a, hours),
            both(*b, hours)
        ));
    }
    for s in &n.shadows {
        let t = format!("{} to {}", local(s.start, hours), local(s.end, hours));
        ui.label(format!("{t}: {}", s.text()));
    }
    ui.label(
        RichText::new(
            "An estimate for flat, open ground and the sky chosen above. Hills, trees, clouds and \
             town lights change it.",
        )
        .small()
        .weak(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_in_the_zone_of_the_place() {
        let n = night(38.89, -77.04, 20_781, Standard::Lux, Cloud::Clear);
        assert_eq!(date(&n, -5), "2026-11-24");
        let t = both(n.sunset.unwrap(), -5);
        assert!(t.starts_with("16:4") && t.contains("R (21:4"), "{t}");
        assert!(moon_text(&n, -5).contains("up 1"), "{}", moon_text(&n, -5));
    }
}
