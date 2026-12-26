// SPDX-License-Identifier: GPL-3.0-or-later
//! The Winlink window: folders, reading, writing, and connecting.

use dispatch_app::mercury::WIDTHS;
use dispatch_app::session::{conf_dir, parse_freq, utc, Session};
use dispatch_app::winlink::message::{self, addresses, safe_name};
use dispatch_app::winlink::{Attachment, Folder, Message};
use eframe::egui::{self, Color32, RichText};
use std::path::{Path, PathBuf};

const NEW_COLOR: Color32 = Color32::from_rgb(255, 210, 90);
const BAD_COLOR: Color32 = Color32::from_rgb(255, 110, 90);
/// Over HF a large message takes a very long time.
const LARGE: usize = 20_000;

/// A message being written.
#[derive(Clone, Default)]
struct Draft {
    /// The saved draft this came from.
    mid: Option<String>,
    to: String,
    cc: String,
    subject: String,
    body: String,
    files: Vec<Attachment>,
    file: String,
    error: String,
}

impl Draft {
    fn is_empty(&self) -> bool {
        [&self.to, &self.cc, &self.subject, &self.body].iter().all(|s| s.trim().is_empty())
            && self.files.is_empty()
    }

    fn attach(&mut self, p: &Path) {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.error.clear();
        // look before reading, so a huge file is not read in
        match std::fs::metadata(p) {
            Ok(m) if m.len() > 5_000_000 => {
                self.error = format!("{name} is too large for Winlink ({:.1} MB)", m.len() as f64 / 1e6)
            }
            Ok(m) if !m.is_file() => self.error = format!("{name} is not a file"),
            Ok(_) => match std::fs::read(p) {
                Ok(data) => self.files.push(Attachment { name, data }),
                Err(e) => self.error = format!("{name}: {e}"),
            },
            Err(e) => self.error = format!("{}: {e}", p.display()),
        }
    }

    fn from_message(m: &Message) -> Draft {
        let plain = |v: &[String]| {
            let v: Vec<&str> = v.iter().map(|a| a.trim_start_matches("SMTP:")).collect();
            v.join(", ")
        };
        Draft {
            to: plain(&m.to),
            cc: plain(&m.cc),
            subject: m.subject.clone(),
            body: m.body.clone(),
            files: m.files.clone(),
            ..Draft::default()
        }
    }

    fn message(&self, me: &str) -> Result<Message, String> {
        let mut m = Message::new(me, addresses(&self.to)?, &self.subject, &self.body, utc());
        m.cc = addresses(&self.cc)?;
        m.files = self.files.clone();
        m.check()?;
        Ok(m)
    }
}

/// "Re: x", once.
fn prefixed(p: &str, subject: &str) -> String {
    let has = subject.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p));
    if has { subject.into() } else { format!("{p} {subject}") }
}

fn quoted(m: &Message) -> String {
    let body: String = m.body.trim_end().lines().map(|l| format!("> {l}\n")).collect();
    let from = m.from.trim_start_matches("SMTP:");
    format!("\n\n{} UTC, {from} wrote:\n{body}", message::date(m.t))
}

/// Save an attachment in the Downloads folder (or Dispatch's), never over another file.
fn save(a: &Attachment) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let dir = home
        .map(|h| Path::new(&h).join("Downloads"))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| conf_dir().join("winlink").join("files"));
    save_in(&dir, a)
}

fn save_in(dir: &Path, a: &Attachment) -> Result<PathBuf, String> {
    use std::io::Write;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let name = safe_name(&a.name);
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    for n in 1..1000 {
        let p = dir.join(if n == 1 { name.clone() } else { format!("{stem} {n}{ext}") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => return f.write_all(&a.data).map(|_| p).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Err("too many files of that name".into())
}

/// A message in the list: when and who, and under it the subject.
fn row(ui: &mut egui::Ui, here: bool, unread: bool, top: &str, subject: &str) -> egui::Response {
    let size = egui::vec2(ui.available_width(), 38.0);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
    r.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, true, here, format!("{top} {subject}"))
    });
    let v = ui.style().interact_selectable(&r, here);
    if here || r.hovered() {
        ui.painter().rect_filled(rect, 3.0, v.bg_fill);
    }
    let color = if unread { NEW_COLOR } else { v.text_color() };
    let paint = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let at = rect.left_top() + egui::vec2(6.0, 3.0);
    let (left, small) = (egui::Align2::LEFT_TOP, egui::FontId::proportional(11.0));
    paint.text(at, left, top, small, color.gamma_multiply(0.8));
    let body = egui::TextStyle::Body.resolve(ui.style());
    paint.text(at + egui::vec2(0.0, 14.0), left, subject, body, color);
    r
}

pub struct MailView {
    folder: Folder,
    open: Option<String>,
    draft: Option<Draft>,
    password: String,
    keep: bool,
    ask_password: bool,
    show_log: bool,
    /// The gateway's dial as typed, MHz.
    dial: Option<String>,
    note: String,
    /// Asked once whether to delete this message for good.
    sure: Option<String>,
}

impl Default for MailView {
    fn default() -> MailView {
        MailView {
            folder: Folder::In,
            open: None,
            draft: None,
            password: String::new(),
            keep: true,
            ask_password: false,
            show_log: false,
            dial: None,
            note: String::new(),
            sure: None,
        }
    }
}

impl MailView {
    /// Draw the window; false once it is closed.
    pub fn show(&mut self, ctx: &egui::Context, s: &mut Session) -> bool {
        let mut open = true;
        egui::Window::new("Winlink")
            .open(&mut open)
            .default_pos([40.0, 80.0])
            .default_size([780.0, 540.0])
            .min_size([560.0, 340.0])
            .show(ctx, |ui| {
                self.connection(ui, s);
                ui.separator();
                self.bar(ui, s);
                ui.separator();
                if self.draft.is_some() {
                    self.write(ui, s);
                    return;
                }
                egui::Panel::left("mail_list")
                    .resizable(true)
                    .default_size(290.0)
                    .size_range(180.0..=480.0)
                    .show(ui, |ui| self.list(ui, s));
                egui::CentralPanel::default().show(ui, |ui| self.read(ui, s));
            });
        open
    }

    /// How to connect, and the button that does.
    fn connection(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        let running = s.mail.running();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!running, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let mut via = s.cfg.get("wl_via", "internet");
                    let was = via.clone();
                    ui.selectable_value(&mut via, "internet".into(), "Internet")
                        .on_hover_text("Winlink's servers, over your Internet connection");
                    ui.selectable_value(&mut via, "ardop".into(), "Radio (ARDOP)").on_hover_text(
                        "A gateway or station on HF, by ARDOP: built in, with the radio, sound \
                         and keying set in the Radio panel",
                    );
                    ui.selectable_value(&mut via, "mercury".into(), "Radio (Mercury)").on_hover_text(
                        "A gateway or station on HF, through the Mercury modem: a separate \
                         program, which must be running and set up for your radio",
                    );
                    if via != was {
                        s.cfg.set("wl_via", &via);
                        changed = true;
                    }
                    if via != "internet" {
                        ui.separator();
                        changed |= self.by_radio(ui, s, via == "ardop");
                    } else {
                        let mut test = s.cfg.get("wl_test", "0") == "1";
                        let r = ui.checkbox(&mut test, "test server").on_hover_text(
                            "Winlink's server for programs it hasn't approved yet, such as \
                             Dispatch. Use it only for tests: don't count on mail sent there \
                             being delivered",
                        );
                        if r.changed() {
                            s.cfg.set("wl_test", if test { "1" } else { "0" });
                            changed = true;
                        }
                    }
                });
            });
            ui.separator();
            if running {
                if ui.button("⏹ Disconnect").clicked() {
                    s.mail.stop();
                }
            } else {
                let n = s.mail.offers(&s.mail_call()).len();
                let label = match n {
                    0 => "Connect".to_string(),
                    n => format!("Connect ({n} to send)"),
                };
                if ui
                    .button(RichText::new(label).strong())
                    .on_hover_text("Send what is in the outbox and fetch new messages")
                    .clicked()
                {
                    let call = s.mail_call();
                    if !s.mail.has_password() && !call.direct {
                        self.ask_password = true;
                    } else {
                        s.mail_start(dispatch_radio::opener(&s.cfg, &s.replay));
                        self.note = if s.mail.running() { String::new() } else { s.status.clone() };
                    }
                }
            }
            ui.toggle_value(&mut self.ask_password, "Password");
            ui.toggle_value(&mut self.show_log, "Log");
        });
        if changed {
            s.cfg.save();
        }
        if self.ask_password {
            self.password_row(ui, s);
        }
        let status = if running || self.note.is_empty() { &s.mail.status } else { &self.note };
        if !status.is_empty() {
            let bad = !running && (status == &self.note || status.contains("ended:"));
            let t = RichText::new(status).small();
            ui.label(if bad { t.color(BAD_COLOR) } else { t.weak() });
        }
        if self.show_log {
            egui::ScrollArea::vertical()
                .id_salt("mail_log")
                .max_height(110.0)
                .stick_to_bottom(true)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for l in &s.mail.log {
                        ui.label(RichText::new(l).monospace().small());
                    }
                });
        }
    }

    /// Who to call by radio, where and how; true if something changed.
    fn by_radio(&mut self, ui: &mut egui::Ui, s: &mut Session, ardop: bool) -> bool {
        let mut changed = false;
        let mut field = |ui: &mut egui::Ui, s: &mut Session, key: &str, width: f32, hint: &str, tip: &str| {
            let mut v = s.cfg.get(key, "");
            let r = ui
                .add(egui::TextEdit::singleline(&mut v).desired_width(width).hint_text(hint))
                .on_hover_text(tip);
            if r.changed() {
                s.cfg.set(key, v);
            }
            changed |= r.lost_focus();
        };
        ui.label("Call");
        field(ui, s, "wl_them", 80.0, "W1AW-10", "The gateway's or station's callsign, with its number if it has one");
        let mut text = self.dial.take().unwrap_or_else(|| {
            s.mail_dial().map(|h| format!("{:.4}", h as f64 / 1e6)).unwrap_or_default()
        });
        let parsed = parse_freq(&text);
        let bad = !text.trim().is_empty() && parsed.is_err();
        let mut te = egui::TextEdit::singleline(&mut text).desired_width(70.0).hint_text("dial MHz");
        if bad {
            te = te.text_color(BAD_COLOR);
        }
        let r = ui.add(te).on_hover_text(
            "The dial frequency (upper sideband), set by CAT if your radio has it; otherwise \
             set it by hand. Winlink's lists give the centre: the dial is 1.5 kHz lower",
        );
        if r.changed() {
            s.cfg.set("wl_dial", parsed.map(|h| h.to_string()).unwrap_or_default());
        }
        if r.lost_focus() {
            s.cfg.save();
        }
        if r.has_focus() || bad {
            self.dial = Some(text);
        }
        let key = if ardop { "ardop_hz" } else { "merc_hz" };
        let widths: &[u32] = if ardop { &dispatch_app::ardop::WIDTHS } else { &WIDTHS };
        let mut hz = s.cfg.get(key, "500");
        let was = hz.clone();
        egui::ComboBox::from_id_salt(key)
            .selected_text(format!("{hz} Hz"))
            .width(76.0)
            .show_ui(ui, |ui| {
                for w in widths {
                    ui.selectable_value(&mut hz, w.to_string(), format!("{w} Hz"));
                }
            })
            .response
            .on_hover_text("How wide a signal to use; the gateway may settle on less");
        if hz != was {
            s.cfg.set(key, hz);
            s.cfg.save();
        }
        let mut direct = s.cfg.get("wl_direct", "0") == "1";
        if ui
            .checkbox(&mut direct, "direct")
            .on_hover_text(
                "The station called is not a gateway: only messages addressed to it alone are \
                 sent, and no password is used",
            )
            .changed()
        {
            s.cfg.set("wl_direct", if direct { "1" } else { "0" });
            s.cfg.save();
        }
        if ardop {
            let mut wait = s.cfg.get("ardop_busy", "1") == "1";
            let r = ui.checkbox(&mut wait, "if clear").on_hover_text(
                "Listen first, and don't call while somebody uses the frequency. Untick it only \
                 if a steady noise at your station keeps it from calling",
            );
            if r.changed() {
                s.cfg.set("ardop_busy", if wait { "1" } else { "0" });
                s.cfg.save();
            }
        } else {
            field(ui, s, "merc_at", 110.0, "127.0.0.1:8300", "Where Mercury runs: leave empty for this computer");
        }
        changed
    }

    fn password_row(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Winlink password");
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.password).password(true).desired_width(150.0),
            );
            ui.checkbox(&mut self.keep, "keep").on_hover_text(
                "Save it in a file on this computer that only your user account can read; \
                 otherwise it is forgotten when Dispatch closes",
            );
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (enter || ui.button("Set").clicked()) && !self.password.is_empty() {
                let r = s.mail.set_password(&self.password, self.keep);
                self.note = r.err().unwrap_or_default();
                self.password.clear();
                self.ask_password = false;
            }
            if s.mail.has_password() && ui.button("Forget").clicked() {
                self.note = s.mail.set_password("", false).err().unwrap_or_default();
            }
            ui.label(
                RichText::new(if s.mail.has_password() {
                    "One is set."
                } else {
                    "That of your account at winlink.org. It is never sent, on the air or over the Internet."
                })
                .small()
                .weak(),
            );
        });
    }

    /// Folders and "New message".
    fn bar(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("✏ New message").clicked() && self.draft.is_none() {
                self.draft = Some(Draft::default());
            }
            ui.separator();
            for f in Folder::ALL {
                let name = match f {
                    Folder::In => "Inbox",
                    Folder::Out => "Outbox",
                    Folder::Sent => "Sent",
                    Folder::Archive => "Archive",
                    Folder::Draft => "Drafts",
                };
                let l = &s.mail.mailbox.list;
                let n = match f {
                    Folder::In => l.iter().filter(|e| e.unread).count(),
                    Folder::Out | Folder::Draft => l.iter().filter(|e| e.folder == f).count(),
                    _ => 0,
                };
                let label = if n > 0 { format!("{name} ({n})") } else { name.into() };
                if ui.selectable_label(self.folder == f && self.draft.is_none(), label).clicked() {
                    self.keep_draft(s);
                    self.folder = f;
                    self.open = None;
                    self.sure = None;
                }
            }
        });
    }

    fn list(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        let mut pick = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let mut any = false;
            for e in s.mail.mailbox.list.iter().filter(|e| e.folder == self.folder) {
                any = true;
                let m = &e.msg;
                let who = match self.folder {
                    Folder::In | Folder::Archive => m.from.clone(),
                    _ => m.to.join(", "),
                };
                let who = who.replace("SMTP:", "");
                let clip = if m.files.is_empty() { "" } else { " 📎" };
                let here = self.open.as_deref() == Some(&m.mid);
                let line = format!("{}  {who}{clip}", message::date(m.t));
                if row(ui, here, e.unread, &line, &m.subject).clicked() {
                    pick = Some(m.mid.clone());
                }
            }
            if !any {
                ui.label(RichText::new("No messages").weak());
            }
        });
        if let Some(mid) = pick {
            s.mail.mailbox.set_read(self.folder, &mid);
            self.open = Some(mid);
            self.sure = None;
            self.note.clear();
        }
    }

    fn read(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        let Some(e) = self.open.as_ref().and_then(|m| s.mail.mailbox.get(self.folder, m)) else {
            ui.label(RichText::new("Choose a message on the left").weak());
            return;
        };
        let m = e.msg.clone();
        let mut act = "";
        ui.horizontal_wrapped(|ui| {
            let busy = s.mail.running();
            match self.folder {
                Folder::In | Folder::Archive => {
                    for (a, l) in [("reply", "Reply"), ("all", "Reply all"), ("forward", "Forward")] {
                        if ui.button(l).clicked() {
                            act = a;
                        }
                    }
                    if self.folder == Folder::In && ui.button("Archive").clicked() {
                        act = "archive";
                    }
                }
                // not while it may be going out
                Folder::Out => {
                    if ui.add_enabled(!busy, egui::Button::new("Edit")).clicked() {
                        act = "edit";
                    }
                }
                Folder::Draft => {
                    if ui.button("Edit").clicked() {
                        act = "edit";
                    }
                }
                Folder::Sent => {
                    if ui.button("Forward").clicked() {
                        act = "forward";
                    }
                }
            }
            let sure = self.sure.as_deref() == Some(&m.mid);
            let label = if sure { "Delete for good?" } else { "Delete" };
            let can = !(busy && self.folder == Folder::Out);
            if ui.add_enabled(can, egui::Button::new(label)).clicked() {
                if sure {
                    act = "delete";
                } else {
                    self.sure = Some(m.mid.clone());
                }
            }
        });
        ui.add_space(4.0);
        let plain = |v: &[String]| v.join(", ").replace("SMTP:", "");
        ui.label(RichText::new(&m.subject).strong().size(15.0));
        let mut head = format!("{} UTC   {} to {}", message::date(m.t), plain(std::slice::from_ref(&m.from)), plain(&m.to));
        if !m.cc.is_empty() {
            head += &format!("   cc {}", plain(&m.cc));
        }
        ui.label(RichText::new(head).small().weak());
        for a in &m.files {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("📎 {} ({} bytes)", a.name, a.data.len()));
                if ui
                    .small_button("Save")
                    .on_hover_text("Save it in your Downloads folder. Open only what you expected")
                    .clicked()
                {
                    self.note = match save(a) {
                        Ok(p) => format!("Saved as {}", p.display()),
                        Err(e) => format!("Not saved: {e}"),
                    };
                }
            });
        }
        ui.separator();
        egui::ScrollArea::vertical().id_salt("mail_body").auto_shrink([false, false]).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(&m.body).monospace()).selectable(true).wrap());
        });
        let b = &mut s.mail.mailbox;
        let r = match act {
            "archive" => b.move_to(Folder::In, &m.mid, Folder::Archive),
            "delete" => b.delete(self.folder, &m.mid),
            "reply" | "all" | "forward" => {
                let mut d = Draft::from_message(&m);
                let me = s.cfg.get("call", "").to_ascii_uppercase();
                if act == "forward" {
                    (d.to, d.cc) = Default::default();
                    d.subject = prefixed("Fwd:", &m.subject);
                } else {
                    d.files.clear();
                    d.subject = prefixed("Re:", &m.subject);
                    if act == "all" {
                        let mut to: Vec<String> = vec![m.from.clone()];
                        to.extend(m.to.iter().filter(|a| **a != me && **a != m.from).cloned());
                        d.to = plain(&to);
                    } else {
                        d.to = plain(std::slice::from_ref(&m.from));
                        d.cc.clear();
                    }
                }
                d.body = quoted(&m);
                self.draft = Some(d);
                Ok(())
            }
            "edit" => {
                // it waits among the drafts meanwhile, so nothing is lost and nothing is sent
                let r = b.move_to(self.folder, &m.mid, Folder::Draft);
                if r.is_ok() {
                    self.draft = Some(Draft { mid: Some(m.mid.clone()), ..Draft::from_message(&m) });
                }
                r
            }
            _ => return,
        };
        if act != "reply" && act != "all" && act != "forward" {
            self.open = None;
        }
        self.note = r.err().map(|e| format!("Not done: {e}")).unwrap_or_default();
    }

    fn write(&mut self, ui: &mut egui::Ui, s: &mut Session) {
        let Some(mut d) = self.draft.take() else { return };
        // taken, so that the map does not try them as layers
        for f in ui.ctx().input_mut(|i| std::mem::take(&mut i.raw.dropped_files)) {
            d.attach(f.path());
        }
        let mut done = false;
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(RichText::new("Put in outbox").strong())
                .on_hover_text("It is sent the next time you connect")
                .clicked()
            {
                let r = d.message(&s.cfg.get("call", "")).and_then(|m| {
                    s.mail.mailbox.add(Folder::Out, m).map_err(|e| format!("not saved: {e}"))
                });
                match r {
                    Ok(()) => {
                        if let Some(old) = &d.mid {
                            let _ = s.mail.mailbox.delete(Folder::Draft, old);
                        }
                        self.folder = Folder::Out;
                        done = true;
                    }
                    Err(e) => d.error = e,
                }
            }
            if ui.button("Save draft").clicked() {
                self.draft = Some(d.clone());
                self.keep_draft(s);
                self.folder = Folder::Draft;
                done = true;
            }
            if ui.button("Discard").on_hover_text("Throw away what you wrote").clicked() {
                // a draft saved before stays as it was
                done = true;
            }
            let n = d.body.len() + d.files.iter().map(|f| f.data.len()).sum::<usize>();
            let t = RichText::new(format!("{n} bytes")).small();
            ui.label(if n > LARGE { t.color(NEW_COLOR) } else { t.weak() }).on_hover_text(
                "Before compression. On HF, a few thousand bytes can take many minutes",
            );
        });
        if done {
            self.open = None;
            return;
        }
        if !d.error.is_empty() {
            ui.label(RichText::new(&d.error).color(BAD_COLOR));
        }
        let w = (ui.available_width() - 80.0).max(200.0);
        egui::Grid::new("mail_head").num_columns(2).show(ui, |ui| {
            for (l, v, hint) in [
                ("To", &mut d.to, "callsigns or e-mail addresses, with commas between"),
                ("Cc", &mut d.cc, ""),
                ("Subject", &mut d.subject, ""),
            ] {
                ui.label(l);
                ui.add(egui::TextEdit::singleline(v).desired_width(w).hint_text(hint));
                ui.end_row();
            }
            ui.label("Attach");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut d.file)
                        .desired_width(w - 60.0)
                        .hint_text("drop a file on the window, or type its path"),
                );
                if ui.button("Add").clicked() && !d.file.trim().is_empty() {
                    let p = PathBuf::from(d.file.trim());
                    d.attach(&p);
                    if d.error.is_empty() {
                        d.file.clear();
                    }
                }
            });
            ui.end_row();
        });
        let mut out = None;
        for (i, f) in d.files.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(format!("📎 {} ({} bytes)", f.name, f.data.len()));
                if ui.small_button("Remove").clicked() {
                    out = Some(i);
                }
            });
        }
        if let Some(i) = out {
            d.files.remove(i);
        }
        egui::ScrollArea::vertical().id_salt("mail_text").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_sized(
                ui.available_size(),
                egui::TextEdit::multiline(&mut d.body).font(egui::TextStyle::Monospace),
            );
        });
        self.draft = Some(d);
    }

    /// Put what is being written among the drafts (also when Dispatch closes).
    pub fn keep_draft(&mut self, s: &mut Session) {
        let Some(d) = self.draft.take().filter(|d| !d.is_empty()) else { return };
        // addresses not finished yet are kept as they are
        let list = |t: &str| -> Vec<String> {
            t.split([',', ';']).map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect()
        };
        let mut m = Message::new(&s.cfg.get("call", ""), list(&d.to), &d.subject, &d.body, utc());
        m.cc = list(&d.cc);
        m.files = d.files.clone();
        match s.mail.mailbox.add(Folder::Draft, m) {
            Ok(()) => {
                if let Some(old) = &d.mid {
                    let _ = s.mail.mailbox.delete(Folder::Draft, old);
                }
                self.note.clear();
            }
            Err(e) => {
                self.note = format!("The draft was not saved: {e}");
                self.draft = Some(d);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_never_overwrite_or_escape() {
        let dir = std::env::temp_dir().join(format!("dispatch-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = Attachment { name: "../a.txt".into(), data: b"1".to_vec() };
        assert_eq!(save_in(&dir, &a).unwrap(), dir.join("a.txt"));
        assert_eq!(save_in(&dir, &a).unwrap(), dir.join("a 2.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replies() {
        assert_eq!(prefixed("Re:", "Hi"), "Re: Hi");
        assert_eq!(prefixed("Re:", "RE: Hi"), "RE: Hi");
        assert_eq!(prefixed("Re:", "é"), "Re: é");
        let mut m = Message::new("W1AW", vec!["N0AAA".into()], "Hi", "a\nb\n", 0.0);
        m.from = "SMTP:x@y.z".into();
        assert_eq!(quoted(&m), "\n\n1970/01/01 00:00 UTC, x@y.z wrote:\n> a\n> b\n");
        let d = Draft::from_message(&Message { to: vec!["SMTP:x@y.z".into(), "K1A".into()], ..m });
        assert_eq!(d.to, "x@y.z, K1A");
        assert!(d.message("N0AAA").is_ok());
    }
}
