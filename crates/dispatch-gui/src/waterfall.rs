// SPDX-License-Identifier: GPL-3.0-or-later
//! The waterfall: rows of dB per bin from the engine, scrolled into a texture, newest at the top.

use dispatch_app::op::{WF_BINS, WF_HZ};
use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, Sense, Stroke, TextureHandle};

pub const ROWS: usize = 240; // 30 s at 8 rows/s

pub struct Waterfall {
    px: Vec<Color32>, // ROWS x WF_BINS, row 0 at the top (newest)
    tex: Option<TextureHandle>,
    dirty: bool,
    /// Noise floor estimate, dB (follows the median of recent rows).
    floor: f32,
    /// Displayed range above the floor, dB.
    pub range_db: f32,
}

/// Dark blue -> blue -> cyan -> yellow -> red -> white.
fn palette(v: f32) -> Color32 {
    const STOPS: [(f32, [u8; 3]); 6] = [
        (0.0, [0, 0, 20]),
        (0.25, [0, 30, 160]),
        (0.5, [0, 190, 220]),
        (0.7, [240, 230, 0]),
        (0.88, [240, 40, 0]),
        (1.0, [255, 255, 255]),
    ];
    let v = v.clamp(0.0, 1.0);
    for w in STOPS.windows(2) {
        let ((a, ca), (b, cb)) = (w[0], w[1]);
        if v <= b {
            let f = (v - a) / (b - a);
            let m = |i: usize| (ca[i] as f32 + f * (cb[i] as f32 - ca[i] as f32)) as u8;
            return Color32::from_rgb(m(0), m(1), m(2));
        }
    }
    Color32::WHITE
}

impl Waterfall {
    pub fn new() -> Waterfall {
        Waterfall {
            px: vec![Color32::from_rgb(0, 0, 20); ROWS * WF_BINS],
            tex: None,
            dirty: true,
            floor: -100.0,
            range_db: 35.0,
        }
    }

    pub fn push(&mut self, row: &[f32]) {
        let mut sorted: Vec<f32> = row.iter().copied().filter(|v| v.is_finite()).collect();
        if sorted.is_empty() {
            return;
        }
        sorted.sort_by(|a, b| a.total_cmp(b));
        let med = sorted[sorted.len() / 2];
        self.floor += 0.1 * (med - self.floor);
        if (med - self.floor).abs() > 30.0 {
            self.floor = med;
        }
        let lo = self.floor - 3.0;
        self.px.copy_within(0..(ROWS - 1) * WF_BINS, WF_BINS);
        for (p, &v) in self.px[..WF_BINS].iter_mut().zip(row) {
            *p = palette((v - lo) / self.range_db);
        }
        self.dirty = true;
    }

    /// Draw a separator line across the newest row (a slot boundary or a transmission).
    pub fn mark(&mut self, c: Color32) {
        for p in self.px[..WF_BINS].iter_mut().step_by(2) {
            *p = c;
        }
        self.dirty = true;
    }

    /// Show the waterfall filling `size`, with a frequency scale and markers at the given audio
    /// frequencies (Hz, width Hz, colour). Returns the audio frequency clicked, if any, and
    /// whether it was a secondary (right) click.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        size: egui::Vec2,
        markers: &[(f64, f64, Color32)],
    ) -> Option<(f64, bool)> {
        let opts = egui::TextureOptions::LINEAR;
        let img = || ColorImage::new([WF_BINS, ROWS], self.px.clone());
        match &mut self.tex {
            Some(t) if self.dirty => t.set(img(), opts),
            Some(_) => {}
            None => self.tex = Some(ui.ctx().load_texture("waterfall", img(), opts)),
        }
        self.dirty = false;
        let scale_h = 16.0;
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect);
        let scale = Rect::from_min_size(rect.min, egui::vec2(rect.width(), scale_h));
        let wf = Rect::from_min_max(egui::pos2(rect.min.x, rect.min.y + scale_h), rect.max);
        painter.rect_filled(scale, 0.0, Color32::from_gray(25));
        if let Some(t) = &self.tex {
            let uv = Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0));
            painter.image(t.id(), wf, uv, Color32::WHITE);
        }
        let x_of = |hz: f64| rect.min.x + (hz / WF_HZ) as f32 * rect.width();
        let font = egui::FontId::monospace(10.0);
        for k in 0..=(WF_HZ as i32 / 100) {
            let hz = k as f64 * 100.0;
            let x = x_of(hz);
            let major = k % 5 == 0;
            let h = if major { 6.0 } else { 3.0 };
            painter.vline(
                x,
                egui::Rangef::new(scale.max.y - h, scale.max.y),
                Stroke::new(1.0, Color32::GRAY),
            );
            if major && k > 0 && k < 30 {
                painter.text(
                    egui::pos2(x, scale.min.y + 1.0),
                    egui::Align2::CENTER_TOP,
                    format!("{}", k * 100),
                    font.clone(),
                    Color32::LIGHT_GRAY,
                );
            }
        }
        for &(hz, w, c) in markers {
            let (x0, x1) = (x_of(hz), x_of(hz + w));
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(x0, scale.max.y - 5.0),
                    egui::pos2(x1, scale.max.y),
                ),
                0.0,
                c,
            );
            painter.vline(x0, wf.y_range(), Stroke::new(1.0, c.gamma_multiply(0.6)));
            painter.vline(x1, wf.y_range(), Stroke::new(1.0, c.gamma_multiply(0.6)));
        }
        let pos = resp.interact_pointer_pos()?;
        let hz = ((pos.x - rect.min.x) / rect.width()) as f64 * WF_HZ;
        if resp.clicked() {
            Some((hz, false))
        } else if resp.secondary_clicked() {
            Some((hz, true))
        } else {
            None
        }
    }
}
