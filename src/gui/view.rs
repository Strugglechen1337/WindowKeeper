//! The egui application: navigation, pages and small Windows 11 style widgets.

use super::icons::Icons;
use super::theme::{self, palette, Palette};
use crate::config::{SettingsEdit, WATCH_MINUTES_MAX};
use crate::geometry::{self, ShowState};
use crate::icon;
use crate::launcher::is_launchable_exe;
use crate::layout::{Entry, EntryRef};
use crate::layouts::{free_name, name_is_usable, MAX_LAYOUTS, MAX_NAME};
use crate::ui_model::{
    entries_text, exe_file_name, layout_preview, matches_filter, monitor_name, position_text,
    short_monitor_name, state_label, status_sentence, undo_label, Bridge, Snapshot, UiCommand,
    UpdateStatus, NOTICE_SECS,
};
use crate::{APP_NAME, APP_VERSION};
use eframe::egui::{
    self, vec2, Align, Align2, Button, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2,
    Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui,
};
use std::sync::Arc;

const REPO_URL: &str = "https://github.com/Strugglechen1337/WindowKeeper";

/// Smallest size of the window. Everything has to fit into its width.
pub const MIN_SIZE: [f32; 2] = [660.0, 460.0];

/// Titles listed per kind before cleaning up.
const CLEAN_UP_LINES: usize = 5;

/// Resolution of the app icon texture (shown with up to 56 points).
const APP_ICON_PX: u32 = 128;

// Segoe Fluent Icons / MDL2 Assets code points.
const GLYPH_RESTORE: char = '\u{E777}';
const GLYPH_DELETE: char = '\u{E74D}';
const GLYPH_ADD: char = '\u{E710}';
const GLYPH_RENAME: char = '\u{E70F}';

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Windows,
    Settings,
    Info,
}

impl Page {
    pub const ALL: [Page; 4] = [Page::Overview, Page::Windows, Page::Settings, Page::Info];

    fn label(self) -> &'static str {
        match self {
            Page::Overview => "Übersicht",
            Page::Windows => "Fenster",
            Page::Settings => "Einstellungen",
            Page::Info => "Info",
        }
    }

    /// Segoe Fluent Icons / MDL2 Assets code point.
    fn glyph(self) -> char {
        match self {
            Page::Overview => '\u{E80F}',
            Page::Windows => '\u{E7C4}',
            Page::Settings => '\u{E713}',
            Page::Info => '\u{E946}',
        }
    }
}

/// What the user is doing with the list of layouts.
#[derive(Clone)]
enum LayoutEdit {
    New(String),
    Rename(String),
    Delete,
}

pub struct View {
    bridge: Arc<Bridge>,
    set_phase: fn(bool),
    snap: Snapshot,
    snap_version: u64,
    page: Page,
    search: String,
    confirm_delete: Option<EntryRef>,
    layout_edit: Option<LayoutEdit>,
    /// Asking whether to replace a layout that belongs to other monitors.
    confirm_save: bool,
    /// The clean-up panel is open.
    clean_up: bool,
    /// Settings as edited in the UI / last sent / last seen from the tray.
    edit: SettingsEdit,
    last_sent: SettingsEdit,
    seen_settings: SettingsEdit,
    icons: Icons,
    has_icon_font: bool,
    app_icon: TextureHandle,
    notice_seen: u64,
    notice: Option<(String, f64)>,
    first_frame: bool,
    /// Sample-data demo (documentation screenshots only).
    demo: bool,
}

impl View {
    pub fn new(cc: &eframe::CreationContext<'_>, bridge: Arc<Bridge>, set_phase: fn(bool)) -> View {
        let ctx = &cc.egui_ctx;
        let has_icon_font = theme::install_fonts(ctx);
        theme::apply(ctx);
        let repaint_ctx = ctx.clone();
        bridge.set_repaint(Some(Arc::new(move || repaint_ctx.request_repaint())));
        let app_icon = ctx.load_texture(
            "app-icon",
            egui::ColorImage::from_rgba_unmultiplied(
                [APP_ICON_PX as usize; 2],
                &icon::render(APP_ICON_PX),
            ),
            TextureOptions::LINEAR,
        );
        let snap = bridge.snapshot();
        let snap_version = bridge.version();
        let settings = snap.settings;
        // A notice from before the window was opened is old news.
        let notice_seen = snap.notice.as_ref().map_or(0, |n| n.seq);
        set_phase(true);
        View {
            bridge,
            set_phase,
            snap,
            snap_version,
            page: Page::Overview,
            search: String::new(),
            confirm_delete: None,
            layout_edit: None,
            confirm_save: false,
            clean_up: false,
            edit: settings,
            last_sent: settings,
            seen_settings: settings,
            icons: Icons::new(ctx),
            has_icon_font,
            app_icon,
            notice_seen,
            notice: None,
            first_frame: true,
            demo: false,
        }
    }

    /// Mark the view as showing sample data (screenshots only).
    #[cfg(feature = "screenshots")]
    pub fn set_demo(&mut self, demo: bool) {
        self.demo = demo;
    }

    #[cfg(feature = "screenshots")]
    pub fn set_page(&mut self, page: Page) {
        self.page = page;
    }

    fn send(&self, cmd: UiCommand) {
        self.bridge.send(cmd);
    }

    /// Pull a fresh snapshot and keep the settings editor in sync with
    /// changes made elsewhere (tray menu) without fighting active edits.
    fn sync(&mut self, ctx: &egui::Context) {
        let v = self.bridge.version();
        if v != self.snap_version {
            let new = self.bridge.snapshot();
            if new.active != self.snap.active || new.entries != self.snap.entries {
                // The list in the clean-up panel and the question are out of date.
                self.clean_up = false;
                self.confirm_save = false;
            }
            self.snap = new;
            self.snap_version = v;
            if let Some(n) = &self.snap.notice {
                if n.seq != self.notice_seen {
                    self.notice_seen = n.seq;
                    let until = ctx.input(|i| i.time) + NOTICE_SECS;
                    self.notice = Some((n.text.clone(), until));
                }
            }
        }
        let busy = busy(ctx);
        if !busy && self.snap.settings != self.seen_settings {
            self.edit = self.snap.settings;
            self.last_sent = self.snap.settings;
            self.seen_settings = self.snap.settings;
        }
    }

    /// Persist edited settings once the user let go of the control.
    fn commit_settings(&mut self, ctx: &egui::Context) {
        if self.edit != self.last_sent && !busy(ctx) {
            self.last_sent = self.edit;
            self.send(UiCommand::SetSettings(self.edit));
        }
    }
}

fn busy(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.pointer.any_down()) || ctx.egui_wants_keyboard_input()
}

impl eframe::App for View {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.first_frame {
            self.first_frame = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        self.sync(&ctx);
        self.icons.load(
            &ctx,
            self.snap
                .entries
                .iter()
                .map(|e| e.identity.exe_path.as_str()),
        );
        let p = palette(ui.visuals().dark_mode);

        egui::Panel::left("nav")
            .exact_size(224.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(p.nav_bg)
                    .inner_margin(Margin::symmetric(10, 14)),
            )
            .show(ui, |ui| self.nav(ui, &p));

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(p.bg)
                    .inner_margin(Margin::symmetric(28, 22)),
            )
            .show(ui, |ui| match self.page {
                Page::Overview => self.page_overview(ui, &p),
                Page::Windows => self.page_windows(ui, &p),
                Page::Settings => self.page_settings(ui, &p),
                Page::Info => self.page_info(ui, &p),
            });

        self.toast(&ctx, &p);
        self.commit_settings(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.bridge.set_repaint(None);
        (self.set_phase)(false);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }
}

// ----------------------------------------------------------- navigation ----

impl View {
    fn nav(&mut self, ui: &mut Ui, p: &Palette) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.add(egui::Image::new((self.app_icon.id(), vec2(26.0, 26.0))));
            ui.label(semibold(APP_NAME, 17.0));
        });
        ui.add_space(14.0);
        for page in Page::ALL {
            let glyph = self.has_icon_font.then(|| page.glyph());
            if nav_item(ui, p, page.label(), glyph, self.page == page) {
                self.page = page;
            }
        }
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.label(
                    RichText::new(format!("Version {APP_VERSION}"))
                        .small()
                        .color(p.weak),
                );
            });
            if self.demo {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    pill(ui, p, "Beispieldaten");
                });
            }
        });
    }
}

fn nav_item(ui: &mut Ui, p: &Palette, text: &str, glyph: Option<char>, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let painter = ui.painter();
    let fill = if selected {
        p.card
    } else if resp.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    painter.rect_filled(rect, 6, fill);
    if selected {
        let pill = Rect::from_min_size(
            Pos2::new(rect.left() + 3.0, rect.center().y - 8.0),
            vec2(3.0, 16.0),
        );
        painter.rect_filled(pill, 2, p.accent);
    }
    let mut x = rect.left() + 16.0;
    if let Some(g) = glyph {
        let color = if selected { p.accent } else { p.text };
        painter.text(
            Pos2::new(x, rect.center().y),
            Align2::LEFT_CENTER,
            g,
            FontId::new(16.0, theme::icons_family()),
            color,
        );
        x += 30.0;
    }
    let font = if selected {
        FontId::new(14.5, theme::semibold())
    } else {
        FontId::proportional(14.5)
    };
    painter.text(
        Pos2::new(x, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        font,
        p.text,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

// ------------------------------------------------------- small widgets ----

fn semibold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, theme::semibold()))
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).heading());
    ui.add_space(8.0);
}

fn card<R>(ui: &mut Ui, p: &Palette, fill: Color32, add: impl FnOnce(&mut Ui) -> R) -> R {
    card_with(ui, p, fill, Margin::same(16), add)
}

fn card_with<R>(
    ui: &mut Ui,
    p: &Palette,
    fill: Color32,
    margin: Margin,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, p.card_stroke))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Rounded button to choose one of several things.
fn chip(ui: &mut Ui, p: &Palette, text: &str, selected: bool) -> egui::Response {
    let (fill, stroke, text) = if selected {
        (p.window, Stroke::new(1.0, p.accent), semibold(text, 14.0))
    } else {
        (p.control, Stroke::NONE, RichText::new(text))
    };
    ui.add(
        Button::new(text.color(p.text))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(14))
            .min_size(vec2(0.0, 28.0)),
    )
}

fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

fn primary_button(ui: &mut Ui, p: &Palette, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        Button::new(RichText::new(text).color(p.on_accent))
            .fill(p.accent)
            .stroke(Stroke::NONE)
            .min_size(vec2(0.0, 34.0)),
    )
}

fn secondary_button(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(enabled, Button::new(text).min_size(vec2(0.0, 34.0)))
}

/// Windows 11 style on/off switch.
fn toggle(ui: &mut Ui, p: &Palette, on: &mut bool) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(42.0, 22.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let radius = rect.height() / 2.0;
    let (fill, stroke, knob) = if *on {
        (p.accent, Stroke::NONE, p.on_accent)
    } else {
        (Color32::TRANSPARENT, Stroke::new(1.0, p.weak), p.weak)
    };
    let alpha = if ui.is_enabled() { 1.0 } else { 0.4 };
    let painter = ui.painter();
    painter.rect(
        rect.shrink(0.5),
        radius,
        fill.gamma_multiply(alpha),
        stroke,
        StrokeKind::Inside,
    );
    let knob_r = if resp.hovered() { 7.0 } else { 6.0 };
    let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
    painter.circle_filled(
        Pos2::new(x, rect.center().y),
        knob_r,
        knob.gamma_multiply(alpha),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Square button with a symbol; shows the text instead without the icon font.
fn icon_button(ui: &mut Ui, glyph: Option<char>, text: &str) -> egui::Response {
    let button = match glyph {
        Some(g) => Button::new(RichText::new(g).font(FontId::new(15.0, theme::icons_family()))),
        None => Button::new(text),
    };
    // Not in a scope of its own: that would not move to the next line in a row.
    let padding = std::mem::replace(&mut ui.spacing_mut().button_padding, vec2(8.0, 4.0));
    let response = ui.add(button.min_size(vec2(34.0, 30.0)));
    ui.spacing_mut().button_padding = padding;
    response
}

/// One settings line: title + description on the left, control on the right.
fn setting_row(ui: &mut Ui, p: &Palette, name: &str, desc: &str, control: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let left = (ui.available_width() - 100.0).max(160.0);
        ui.vertical(|ui| {
            ui.set_max_width(left);
            ui.label(semibold(name, 15.0));
            ui.add(egui::Label::new(RichText::new(desc).small().color(p.weak)).wrap());
        });
        ui.with_layout(Layout::right_to_left(Align::Center), control);
    });
}

fn separator(ui: &mut Ui) {
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);
}

// ------------------------------------------------------------ overview ----

impl View {
    fn page_overview(&mut self, ui: &mut Ui, p: &Palette) {
        title(ui, "Übersicht");
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card(ui, p, p.card, |ui| {
                    let s = &self.snap;
                    ui.horizontal(|ui| {
                        dot(ui, p.ok);
                        ui.vertical(|ui| {
                            ui.label(semibold("WindowKeeper läuft", 18.0));
                            ui.add(
                                egui::Label::new(
                                    RichText::new(status_sentence(
                                        s.watching,
                                        s.settings.watch_always,
                                    ))
                                    .color(p.weak),
                                )
                                .wrap(),
                            );
                        });
                    });
                });
                ui.add_space(4.0);

                card(ui, p, p.card, |ui| self.layout_card(ui, p));
                ui.add_space(4.0);

                let on_off = |b: bool| if b { "An" } else { "Aus" };
                let state = |on: bool| (on_off(on), if on { p.ok } else { p.weak });
                let mut go_to_settings = false;
                card(ui, p, p.card, |ui| {
                    let s = &self.snap;
                    ui.horizontal_wrapped(|ui| {
                        for (label, on) in [
                            ("Mit Windows starten", s.autostart),
                            ("Apps beim Start öffnen", s.settings.launch_on_start),
                        ] {
                            let (text, color) = state(on);
                            ui.label(RichText::new(label).color(p.weak));
                            ui.label(semibold(text, 14.5).color(color));
                            ui.add_space(18.0);
                        }
                        go_to_settings = ui.link("Ändern").clicked();
                    });
                });
                if go_to_settings {
                    self.page = Page::Settings;
                }
            });
    }

    /// The layouts to choose from, or the question about a name.
    fn layout_list(&mut self, ui: &mut Ui, p: &Palette) {
        let names = self.snap.layouts.clone();
        let active = self.snap.active;
        let Some(edit) = self.layout_edit.take() else {
            let glyph = |g: char| self.has_icon_font.then_some(g);
            let (add, rename, delete) =
                (glyph(GLYPH_ADD), glyph(GLYPH_RENAME), glyph(GLYPH_DELETE));
            ui.horizontal_wrapped(|ui| {
                ui.label(semibold("Layout", 17.0));
                ui.add_space(6.0);
                for (i, name) in names.iter().enumerate() {
                    let r = chip(ui, p, name, i == active);
                    let r = r.on_hover_text("Dieses Layout verwenden und die Fenster anordnen");
                    if r.clicked() && i != active {
                        self.bridge.send(UiCommand::SwitchLayout(name.clone()));
                    }
                }
                ui.add_space(2.0);
                if names.len() < MAX_LAYOUTS
                    && icon_button(ui, add, "Neu")
                        .on_hover_text(
                            "Neues Layout: speichert die aktuellen Fensterpositionen unter \
                             eigenem Namen, z. B. für einen anderen Arbeitsplatz",
                        )
                        .clicked()
                {
                    self.layout_edit = Some(LayoutEdit::New(String::new()));
                }
                if icon_button(ui, rename, "Umbenennen")
                    .on_hover_text("Aktives Layout umbenennen")
                    .clicked()
                {
                    let name = names.get(active).cloned().unwrap_or_default();
                    self.layout_edit = Some(LayoutEdit::Rename(name));
                }
                if names.len() > 1
                    && icon_button(ui, delete, "Löschen")
                        .on_hover_text("Aktives Layout löschen")
                        .clicked()
                {
                    self.layout_edit = Some(LayoutEdit::Delete);
                }
            });
            return;
        };

        let mut done = None;
        let mut cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let mut edit = edit;
        ui.horizontal_wrapped(|ui| {
            let (label, name, except) = match &mut edit {
                LayoutEdit::New(name) => ("Neues Layout", name, None),
                LayoutEdit::Rename(name) => ("Umbenennen", name, Some(active)),
                LayoutEdit::Delete => {
                    let name = names.get(active).cloned().unwrap_or_default();
                    ui.label(RichText::new(format!("Layout „{name}“ löschen?")).color(p.danger));
                    let yes = Button::new(RichText::new("Löschen").color(p.danger))
                        .stroke(Stroke::new(1.0, p.danger));
                    if ui.add(yes).clicked() {
                        done = Some(UiCommand::DeleteLayout);
                    }
                    cancel |= ui.button("Abbrechen").clicked();
                    return;
                }
            };
            ui.label(semibold(label, 15.0));
            let field = egui::TextEdit::singleline(name)
                .hint_text("Name, z. B. Büro")
                .char_limit(MAX_NAME)
                .margin(Margin::symmetric(8, 5))
                .desired_width(170.0);
            let field = ui.add(field);
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if !field.has_focus() && !enter && ui.memory(|m| m.focused().is_none()) {
                field.request_focus();
            }
            let ok = name_is_usable(&names, name, except);
            let save = ui
                .add_enabled(ok, Button::new("Speichern"))
                .on_disabled_hover_text("Bitte einen Namen eingeben, den es noch nicht gibt.");
            if ok && (enter || save.clicked()) {
                let name = name.trim().to_string();
                done = Some(match except {
                    None => UiCommand::AddLayout(name),
                    Some(_) => UiCommand::RenameLayout(name),
                });
            }
            cancel |= ui.button("Abbrechen").clicked();
        });
        if let Some(cmd) = done {
            self.bridge.send(cmd);
        } else if !cancel {
            self.layout_edit = Some(edit);
        }
    }

    /// Button to take back the last change of the layout, if there is one.
    fn undo_button(&self, ui: &mut Ui, height: f32) {
        let Some((change, redo)) = self.snap.undo else {
            return;
        };
        let hint = if redo {
            "Die zurückgenommene Änderung wieder herstellen"
        } else {
            "Den gespeicherten Stand davor zurückholen. Die Fenster werden dabei nicht bewegt."
        };
        let button = Button::new(undo_label(change, redo)).min_size(vec2(0.0, height));
        if ui.add(button).on_hover_text(hint).clicked() {
            self.bridge.send(UiCommand::Undo);
        }
    }

    /// Asks before saving replaces a layout that belongs to other monitors.
    /// Returns whether the question is still open.
    fn save_question(&self, ui: &mut Ui, p: &Palette) -> bool {
        let s = &self.snap;
        let name = s.layouts.get(s.active).map_or("", String::as_str);
        let new = free_name(&s.layouts, s.monitors.len());
        ui.label(format!("„{name}“ gehört zu anderen Monitoren."));
        let own = primary_button(ui, p, "Neues Layout anlegen", true);
        let own = own.on_hover_text(format!(
            "Speichert die Fenster als „{new}“. „{name}“ bleibt, wie es ist."
        ));
        let replace = Button::new(RichText::new("Überschreiben").color(p.danger))
            .stroke(Stroke::new(1.0, p.danger))
            .min_size(vec2(0.0, 34.0));
        if own.clicked() {
            self.bridge.send(UiCommand::AddLayout(new));
        } else if ui.add(replace).clicked() {
            self.bridge.send(UiCommand::SaveLayout);
        } else {
            let cancel = secondary_button(ui, "Abbrechen", true).clicked();
            return !cancel && !ui.input(|i| i.key_pressed(egui::Key::Escape));
        }
        false
    }

    /// Preview of the saved layout with the buttons to save and restore it.
    fn layout_card(&mut self, ui: &mut Ui, p: &Palette) {
        self.layout_list(ui, p);
        let s = &self.snap;
        let empty = s.entries.is_empty();
        ui.add_space(4.0);
        if empty {
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Noch kein Layout gespeichert. Ordnen Sie Ihre Fenster so an, wie Sie sie \
                         haben möchten, und klicken Sie auf „Layout speichern“.",
                    )
                    .color(p.weak),
                )
                .wrap(),
            );
        } else {
            self.layout_map(ui, p);
        }
        ui.add_space(6.0);
        let mut asking = self.confirm_save && s.foreign;
        ui.horizontal_wrapped(|ui| {
            if asking {
                asking = self.save_question(ui, p);
                return;
            }
            if primary_button(ui, p, "Layout speichern", true).clicked() {
                asking = s.foreign;
                if !asking {
                    self.bridge.send(UiCommand::SaveLayout);
                }
            }
            let r = secondary_button(ui, "Layout wiederherstellen", s.restorable_count() > 0);
            let r = r.on_disabled_hover_text(if empty {
                "Es ist noch kein Layout gespeichert."
            } else {
                "Alle Einträge sind ignoriert."
            });
            if r.clicked() {
                self.bridge.send(UiCommand::RestoreAll);
            }
            self.undo_button(ui, 34.0);
        });
        let ignored = match s.ignored_count() {
            0 => String::new(),
            n => format!(" ({n} ignoriert)"),
        };
        ui.label(
            RichText::new(format!(
                "{} Fenster{ignored}  ·  Gespeichert: {}  ·  Wiederhergestellt: {}",
                s.entries.len(),
                super::format_local(s.last_save_at),
                super::format_local(s.last_restore_at)
            ))
            .small()
            .color(p.weak),
        );
        if s.other_monitors {
            ui.label(
                RichText::new(
                    "Dieses Layout wurde mit anderen Monitoren gespeichert. Für die jetzigen \
                     können Sie oben mit „+“ ein eigenes anlegen.",
                )
                .small()
                .color(p.text),
            );
        }
        self.confirm_save = asking;
    }

    /// The attached monitors to scale with the saved windows on them.
    fn layout_map(&self, ui: &mut Ui, p: &Palette) {
        let s = &self.snap;
        let Some(bounds) = s.monitors.iter().map(|m| m.rect).reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            let (r, t) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
            geometry::Rect::new(x, y, r - x, t - y)
        }) else {
            return;
        };
        let width = ui.available_width();
        // Lower in a small window so that the buttons below stay in view.
        let max_height = (ui.ctx().content_rect().height() - 370.0).clamp(80.0, 190.0);
        let scale = (width / bounds.w.max(1) as f32).min(max_height / bounds.h.max(1) as f32);
        let height = bounds.h as f32 * scale;
        let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let left = area.center().x - bounds.w as f32 * scale / 2.0;
        let to_ui = |r: &geometry::Rect| {
            let min = Pos2::new(
                left + (r.x - bounds.x) as f32 * scale,
                area.top() + (r.y - bounds.y) as f32 * scale,
            );
            Rect::from_min_size(min, vec2(r.w as f32, r.h as f32) * scale)
        };
        for m in &s.monitors {
            let r = to_ui(&m.rect).shrink(1.5);
            let painter = ui.painter();
            painter.rect(
                r,
                5,
                p.bg,
                Stroke::new(1.0, p.weak.gamma_multiply(0.6)),
                StrokeKind::Inside,
            );
        }
        for (i, rect) in layout_preview(&s.entries, &s.monitors) {
            let e = &s.entries[i];
            let r = to_ui(&rect).intersect(area).shrink(2.5);
            if !r.is_positive() {
                continue;
            }
            let strength = if e.ignored { 0.35 } else { 1.0 };
            let painter = ui.painter();
            painter.rect(
                r,
                3,
                p.window.gamma_multiply(strength),
                Stroke::new(1.0, p.accent.gamma_multiply(0.7 * strength)),
                StrokeKind::Inside,
            );
            // In the corner like a title bar, where other windows rarely cover it.
            let size = (r.width().min(r.height()) - 8.0).min(20.0);
            if let Some(icon) = self
                .icons
                .icon(&e.identity.exe_path)
                .filter(|_| size >= 8.0)
            {
                painter.image(
                    icon.id(),
                    Rect::from_min_size(r.min + vec2(5.0, 5.0), vec2(size, size)),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE.gamma_multiply(strength),
                );
            }
            ui.interact(r, ui.scope_id().with(("map", i)), Sense::hover())
                .on_hover_text(format!(
                    "{}\n{}",
                    self.program_name(e),
                    e.identity.title.trim()
                ));
        }
        if s.monitors.len() > 1 {
            for m in &s.monitors {
                let at = to_ui(&m.rect).center_bottom() - vec2(0.0, 8.0);
                let name = short_monitor_name(&m.gdi_name);
                let font = FontId::proportional(11.0);
                let text = ui.painter().layout_no_wrap(name, font, p.text);
                let rect = Align2::CENTER_BOTTOM.anchor_size(at, text.size());
                let painter = ui.painter();
                painter.rect_filled(rect.expand2(vec2(7.0, 2.0)), 8, p.card);
                painter.galley(rect.min, text, p.text);
            }
        }
    }

    /// Name of the program as users know it, else the file name.
    fn program_name<'a>(&'a self, e: &'a Entry) -> &'a str {
        let path = &e.identity.exe_path;
        self.icons.name(path).unwrap_or(exe_file_name(path))
    }
}

// ------------------------------------------------------------- windows ----

impl View {
    fn page_windows(&mut self, ui: &mut Ui, p: &Palette) {
        title(ui, "Fenster");
        ui.horizontal(|ui| {
            let mut text = format!(
                "{} gemerkt  ·  {} ignoriert",
                self.snap.entries.len(),
                self.snap.ignored_count()
            );
            if self.snap.layouts.len() > 1 {
                text = format!("{}:  {text}", self.snap.layouts[self.snap.active]);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let r = ui
                    .add_enabled(!self.snap.entries.is_empty(), Button::new("Aufräumen …"))
                    .on_hover_text("Sucht Einträge, zu denen kein Fenster mehr offen ist");
                if r.clicked() {
                    self.clean_up = !self.clean_up;
                    if self.clean_up {
                        self.bridge.update(|s| s.unused = None);
                        self.bridge.send(UiCommand::FindUnused);
                    }
                }
                self.undo_button(ui, 0.0);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(text).color(p.weak)).truncate());
                });
            });
        });
        ui.add_space(4.0);
        if self.clean_up {
            self.clean_up_card(ui, p);
            ui.add_space(4.0);
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .hint_text("Fenster suchen …")
                .margin(Margin::symmetric(10, 7))
                .desired_width(ui.available_width()),
        );
        ui.add_space(6.0);

        let entries = std::mem::take(&mut self.snap.entries);
        let shown: Vec<(usize, &Entry)> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| matches_filter(e, self.program_name(e), &self.search))
            .collect();
        if shown.is_empty() {
            card(ui, p, p.card, |ui| {
                ui.add_space(14.0);
                ui.vertical_centered(|ui| {
                    if entries.is_empty() {
                        ui.label(semibold("Noch keine Fenster gemerkt", 17.0));
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Klicken Sie in der Übersicht oder im Tray-Menü auf \
                                     „Layout speichern“, um die aktuellen Fensterpositionen \
                                     als festen Stand zu sichern.",
                                )
                                .color(p.weak),
                            )
                            .wrap(),
                        );
                    } else {
                        ui.label(semibold("Keine Treffer", 17.0));
                        ui.label(
                            RichText::new(format!("Nichts gefunden für „{}“.", self.search.trim()))
                                .color(p.weak),
                        );
                    }
                });
                ui.add_space(14.0);
            });
        } else {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (i, e) in shown {
                        self.entry_row(ui, p, i, e);
                        ui.add_space(2.0);
                    }
                });
        }
        self.snap.entries = entries;
    }

    /// Entries without an open window and the choice what to remove.
    fn clean_up_card(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(unused) = self.snap.unused.clone() else {
            return;
        };
        let (gone, closed) = (unused.gone, unused.closed);
        let mut remove = None;
        card_with(ui, p, p.card, Margin::symmetric(14, 11), |ui| {
            if gone.is_empty() && closed.is_empty() {
                ui.horizontal(|ui| {
                    ui.label("Nichts aufzuräumen.");
                    if ui.button("Schließen").clicked() {
                        self.clean_up = false;
                    }
                });
                return;
            }
            for (list, text) in [
                (&gone, "ohne Fenster, obwohl die App läuft"),
                (&closed, "von Apps, die gerade nicht laufen"),
            ] {
                if list.is_empty() {
                    continue;
                }
                ui.label(semibold(
                    format!("{} {text}", entries_text(list.len())),
                    14.5,
                ));
                let mut lines: Vec<String> = list
                    .iter()
                    .take(CLEAN_UP_LINES)
                    .map(|r| {
                        let path = &r.identity.exe_path;
                        let name = self.icons.name(path).unwrap_or(exe_file_name(path));
                        format!("{name}:  {}", r.identity.title.trim())
                    })
                    .collect();
                if list.len() > CLEAN_UP_LINES {
                    lines.push(format!("und {} weitere", list.len() - CLEAN_UP_LINES));
                }
                for line in lines {
                    ui.add(egui::Label::new(RichText::new(line).small().color(p.weak)).truncate());
                }
                ui.add_space(4.0);
            }
            ui.horizontal_wrapped(|ui| {
                let danger = |ui: &mut Ui, text: String| {
                    ui.add(
                        Button::new(RichText::new(text).color(p.danger))
                            .stroke(Stroke::new(1.0, p.danger)),
                    )
                    .clicked()
                };
                let all = gone.len() + closed.len();
                if !gone.is_empty() && danger(ui, format!("{} entfernen", entries_text(gone.len())))
                {
                    remove = Some(gone.clone());
                }
                if !closed.is_empty() {
                    let text = match gone.is_empty() {
                        true => format!("{} entfernen", entries_text(all)),
                        false => format!("Alle {all} entfernen"),
                    };
                    if danger(ui, text) {
                        remove = Some(gone.iter().chain(&closed).cloned().collect());
                    }
                }
                if ui.button("Abbrechen").clicked() {
                    self.clean_up = false;
                }
            });
        });
        if let Some(entries) = remove {
            self.clean_up = false;
            self.confirm_delete = None;
            self.bridge.send(UiCommand::CleanUp(entries));
        }
    }

    fn entry_row(&mut self, ui: &mut Ui, p: &Palette, index: usize, e: &Entry) {
        let id = EntryRef {
            index,
            identity: e.identity.clone(),
        };
        let ignored = e.ignored;
        let name = self.program_name(e).to_string();
        let icon = self.icons.icon(&e.identity.exe_path).map(|t| t.id());
        let glyph = |g: char| self.has_icon_font.then_some(g);
        let (restore, delete) = (glyph(GLYPH_RESTORE), glyph(GLYPH_DELETE));
        let fill = if ignored {
            p.card.gamma_multiply(0.55)
        } else {
            p.card
        };
        let text_color = if ignored { p.weak } else { p.text };
        card_with(ui, p, fill, Margin::symmetric(14, 9), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.spacing_mut().interact_size.y = 26.0;
            ui.horizontal(|ui| {
                match icon {
                    Some(tex) => {
                        let tint = Color32::WHITE.gamma_multiply(if ignored { 0.45 } else { 1.0 });
                        ui.add(egui::Image::new((tex, vec2(32.0, 32.0))).tint(tint))
                    }
                    None => placeholder_icon(ui, p, ignored),
                }
                .on_hover_text(&e.identity.exe_path);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.confirm_delete.as_ref() == Some(&id) {
                        if ui.button("Abbrechen").clicked() {
                            self.confirm_delete = None;
                        }
                        let yes = Button::new(RichText::new("Löschen").color(p.danger))
                            .stroke(Stroke::new(1.0, p.danger));
                        if ui.add(yes).clicked() {
                            self.confirm_delete = None;
                            self.bridge.send(UiCommand::DeleteEntry(id.clone()));
                        }
                        ui.label(RichText::new("Entfernen?").color(p.danger));
                    } else {
                        if icon_button(ui, delete, "Löschen")
                            .on_hover_text(
                                "Löschen: entfernt den Eintrag. Ist das Fenster geöffnet, wird es \
                                 beim nächsten Speichern erneut gemerkt – zum dauerhaften \
                                 Ausschließen „Ignorieren“ verwenden.",
                            )
                            .clicked()
                        {
                            self.confirm_delete = Some(id.clone());
                        }
                        if icon_button(ui, restore, "Wiederherstellen")
                            .on_hover_text(
                                "Jetzt wiederherstellen: setzt nur dieses Fenster zurück (auch \
                                 wenn es ignoriert wird). Das Programm wird nicht gestartet.",
                            )
                            .clicked()
                        {
                            self.bridge.send(UiCommand::RestoreEntry(id.clone()));
                        }
                    }
                    ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add(
                            egui::Label::new(semibold(&name, 15.0).color(text_color)).truncate(),
                        )
                        .on_hover_text(&e.identity.exe_path);
                        let t = e.identity.title.trim();
                        let t = if t.is_empty() { "(ohne Titel)" } else { t };
                        ui.add(egui::Label::new(RichText::new(t).color(p.weak)).truncate());
                    });
                });
            });

            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut on = ignored;
                    if toggle(ui, p, &mut on)
                        .on_hover_text(
                            "Dieses Fenster beim Speichern und Wiederherstellen auslassen.",
                        )
                        .changed()
                    {
                        self.bridge.send(UiCommand::SetIgnored(id.clone(), on));
                    }
                    ui.label(RichText::new("Ignorieren").small().color(text_color));
                    if is_launchable_exe(&e.identity.exe_path) {
                        ui.add_space(6.0);
                        ui.add_enabled_ui(!ignored, |ui| {
                            let mut launch = e.launch;
                            if toggle(ui, p, &mut launch)
                                .on_hover_text(
                                    "Startet diese App beim Start von WindowKeeper automatisch, \
                                     wenn „Gespeicherte Apps beim Start öffnen“ aktiv ist. Gilt \
                                     für alle Fenster der App.",
                                )
                                .changed()
                            {
                                self.bridge.send(UiCommand::SetLaunch(id.clone(), launch));
                            }
                        });
                        ui.label(RichText::new("Mitstarten").small().color(text_color));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let mut place = vec![short_monitor_name(&e.placement.monitor.gdi_name)];
                        place.push(match e.placement.state {
                            ShowState::Normal => position_text(&e.placement),
                            state => state_label(state).to_string(),
                        });
                        ui.add(
                            egui::Label::new(
                                RichText::new(place.join("  ·  ")).small().color(p.weak),
                            )
                            .truncate(),
                        )
                        .on_hover_text(monitor_name(&e.placement));
                    });
                });
            });
        });
    }
}

fn pill(ui: &mut Ui, p: &Palette, text: &str) {
    Frame::new()
        .fill(p.control)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().color(p.weak));
        });
}

fn placeholder_icon(ui: &mut Ui, p: &Palette, muted: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
    let a = if muted { 0.5 } else { 1.0 };
    let painter = ui.painter();
    let body = rect.shrink2(vec2(4.0, 6.0));
    painter.rect(
        body,
        4,
        p.control.gamma_multiply(a),
        Stroke::new(1.0, p.weak.gamma_multiply(a)),
        StrokeKind::Inside,
    );
    let bar = Rect::from_min_size(body.min, vec2(body.width(), 6.0));
    painter.rect_filled(
        bar,
        CornerRadius {
            nw: 4,
            ne: 4,
            sw: 0,
            se: 0,
        },
        p.weak.gamma_multiply(a),
    );
    resp
}

// ------------------------------------------------------------ settings ----

impl View {
    fn page_settings(&mut self, ui: &mut Ui, p: &Palette) {
        title(ui, "Einstellungen");
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card(ui, p, p.card, |ui| {
                    setting_row(
                        ui,
                        p,
                        "Mit Windows starten",
                        "WindowKeeper startet automatisch bei der Anmeldung.",
                        |ui| {
                            let mut on = self.snap.autostart;
                            if toggle(ui, p, &mut on).changed() {
                                self.bridge.send(UiCommand::SetAutostart(on));
                            }
                        },
                    );
                    separator(ui);
                    setting_row(
                        ui,
                        p,
                        "Gespeicherte Apps beim Start öffnen",
                        "Startet beim Start von WindowKeeper alle nicht ignorierten Apps aus \
                         dem gespeicherten Layout, die noch nicht laufen (pro App in „Fenster“ \
                         abwählbar).",
                        |ui| {
                            toggle(ui, p, &mut self.edit.launch_on_start);
                        },
                    );
                    separator(ui);
                    setting_row(
                        ui,
                        p,
                        "Beim Start nach Updates suchen",
                        "Höchstens einmal pro Tag. Installiert wird nur nach Rückfrage.",
                        |ui| {
                            toggle(ui, p, &mut self.edit.check_updates_on_start);
                        },
                    );
                });
                ui.add_space(4.0);
                card(ui, p, p.card, |ui| {
                    setting_row(
                        ui,
                        p,
                        "Neue Fenster dauerhaft beobachten",
                        "Platziert gespeicherte Apps jedes Mal automatisch, wenn sie geöffnet \
                         werden – nicht nur direkt nach dem Start.",
                        |ui| {
                            toggle(ui, p, &mut self.edit.watch_always);
                        },
                    );
                    separator(ui);
                    setting_row(
                        ui,
                        p,
                        "Auf Monitorwechsel reagieren",
                        "Ordnet die Fenster beim An- und Abdocken neu an und wählt dafür das \
                         Layout, das mit diesen Monitoren gespeichert wurde. Nach dem Standby \
                         kommen sie dorthin zurück, wo sie waren.",
                        |ui| {
                            toggle(ui, p, &mut self.edit.follow_monitors);
                        },
                    );
                    if self.edit.watch_always {
                        return;
                    }
                    separator(ui);
                    setting_row(
                        ui,
                        p,
                        "Beobachtung nach dem Start",
                        "So lange nach dem Start werden spät erscheinende Fenster noch an ihren \
                         Platz gesetzt (0 = aus).",
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut self.edit.restore_watch_minutes)
                                    .range(0..=WATCH_MINUTES_MAX)
                                    .speed(1)
                                    .suffix(" Min."),
                            );
                        },
                    );
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Änderungen werden sofort in data/config.toml gespeichert.")
                        .small()
                        .color(p.weak),
                );
            });
    }
}

// ---------------------------------------------------------------- info ----

impl View {
    fn page_info(&mut self, ui: &mut Ui, p: &Palette) {
        title(ui, "Info");
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card(ui, p, p.card, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Image::new((self.app_icon.id(), vec2(56.0, 56.0))));
                        ui.vertical(|ui| {
                            ui.label(semibold(APP_NAME, 22.0));
                            ui.label(RichText::new(format!("Version {APP_VERSION}")).color(p.weak));
                        });
                    });
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(
                            "Portable Tray-App, die Position, Größe und Monitor Ihrer Fenster \
                             merkt und sie nach dem Start oder Login wieder dorthin setzt.",
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("GitHub").color(p.weak));
                        if ui.link(REPO_URL).clicked() {
                            super::open_url(REPO_URL);
                        }
                    });
                    ui.label(
                        RichText::new("Lizenz: MIT – © 2026 Strugglechen1337")
                            .small()
                            .color(p.weak),
                    );
                });
                ui.add_space(4.0);
                card(ui, p, p.card, |ui| {
                    ui.label(semibold("Updates", 17.0));
                    ui.add_space(2.0);
                    let (color, text) = update_look(p, &self.snap.update);
                    ui.horizontal(|ui| {
                        dot(ui, color);
                        ui.add(egui::Label::new(text).wrap());
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Zuletzt geprüft").color(p.weak));
                        ui.label(super::format_local(self.snap.last_update_check));
                    });
                    ui.add_space(6.0);
                    let checking = self.snap.update == UpdateStatus::Checking;
                    if primary_button(ui, p, "Nach Updates suchen", !checking).clicked() {
                        self.bridge.send(UiCommand::CheckUpdates);
                    }
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "Updates kommen von GitHub, werden per SHA256 geprüft und nur nach \
                             Ihrer Bestätigung installiert.",
                        )
                        .small()
                        .color(p.weak),
                    );
                });
            });
    }
}

fn update_look(p: &Palette, s: &UpdateStatus) -> (Color32, String) {
    let color = match s {
        UpdateStatus::Unknown => p.weak,
        UpdateStatus::Checking => p.accent,
        UpdateStatus::UpToDate => p.ok,
        UpdateStatus::Available(_) => p.warn,
        UpdateStatus::Failed(_) => p.danger,
    };
    (color, s.label())
}

// --------------------------------------------------------------- toast ----

impl View {
    fn toast(&mut self, ctx: &egui::Context, p: &Palette) {
        let now = ctx.input(|i| i.time);
        let Some((text, until)) = self.notice.clone() else {
            return;
        };
        if now >= until {
            self.notice = None;
            return;
        }
        ctx.request_repaint_after_secs((until - now) as f32 + 0.05);
        egui::Area::new(egui::Id::unique("toast"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_BOTTOM, vec2(112.0, -24.0))
            .interactable(false)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0, p.accent))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(18, 11))
                    .show(ui, |ui| {
                        ui.label(text);
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, Rect, Shape};

    /// The overview without a window: input goes straight to egui.
    struct Gui {
        ctx: egui::Context,
        view: View,
        frame: eframe::Frame,
        bridge: Arc<Bridge>,
        time: f64,
        width: f32,
        texts: Vec<(String, Rect)>,
    }

    fn monitor(x: i32) -> geometry::MonitorDesc {
        let rect = geometry::Rect::new(x, 0, 1920, 1080);
        geometry::MonitorDesc {
            device_id: format!("M{x}"),
            gdi_name: format!(r"\\.\DISPLAY{}", x / 1920 + 2),
            adapter: String::new(),
            rect,
            work: rect,
            dpi: 96,
            primary: x == 0,
        }
    }

    fn collect(shape: &Shape, texts: &mut Vec<(String, Rect)>) {
        match shape {
            Shape::Text(t) => {
                texts.push((t.galley.text().to_string(), t.visual_bounding_rect()));
            }
            Shape::Vec(v) => v.iter().for_each(|s| collect(s, texts)),
            _ => {}
        }
    }

    impl Gui {
        fn new(fill: impl FnOnce(&mut Snapshot)) -> Gui {
            let bridge = Bridge::new(|| {});
            bridge.update(fill);
            let ctx = egui::Context::default();
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut gui = Gui {
                view: View::new(&cc, bridge.clone(), |_| {}),
                ctx,
                frame: eframe::Frame::_new_kittest(),
                bridge,
                time: 0.0,
                width: 1000.0,
                texts: Vec::new(),
            };
            gui.run(vec![]);
            gui
        }

        fn run(&mut self, events: Vec<Event>) {
            // The layout settles with the second frame.
            for events in [events, vec![]] {
                self.time += 0.1;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 680.0))),
                    time: Some(self.time),
                    events,
                    ..Default::default()
                };
                let (view, frame) = (&mut self.view, &mut self.frame);
                let out = self
                    .ctx
                    .run_ui(input, |ui| eframe::App::ui(view, ui, frame));
                self.texts.clear();
                for s in &out.shapes {
                    collect(&s.shape, &mut self.texts);
                }
                out.drop_without_applying_deltas();
            }
        }

        fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|(t, _)| t.contains(text))
        }

        fn click(&mut self, text: &str) {
            let found = self.texts.iter().find(|(t, _)| t == text);
            let pos = found
                .unwrap_or_else(|| panic!("{text} not in {:?}", self.texts))
                .1
                .center();
            self.run(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.run(vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
        }
    }

    #[test]
    fn asks_before_replacing_the_layout_of_other_monitors() {
        let mut g = Gui::new(|s| s.layouts = vec!["Büro".into()]);
        g.click("Layout speichern");
        assert_eq!(g.bridge.take_commands(), [UiCommand::SaveLayout]);

        g.bridge.update(|s| {
            s.foreign = true;
            s.monitors = [0, 1920].map(monitor).to_vec();
        });
        g.click("Layout speichern");
        assert!(g.shows("„Büro“ gehört zu anderen Monitoren."));
        g.click("Abbrechen");
        assert!(g.shows("Layout speichern") && !g.shows("Überschreiben"));
        assert_eq!(g.bridge.take_commands(), []);

        for (answer, command) in [
            ("Überschreiben", UiCommand::SaveLayout),
            (
                "Neues Layout anlegen",
                UiCommand::AddLayout("2 Monitore".into()),
            ),
        ] {
            g.click("Layout speichern");
            g.click(answer);
            assert_eq!(g.bridge.take_commands(), [command]);
            assert!(!g.shows(answer));
        }

        // Docked meanwhile, so there is nothing to ask any more.
        g.click("Layout speichern");
        g.bridge.update(|s| s.foreign = false);
        g.run(vec![]);
        assert!(!g.shows("Überschreiben"));
    }

    #[test]
    fn everything_fits_into_the_smallest_window() {
        let long = "Bericht ".repeat(30);
        let entry = |i: i32| {
            let m = monitor(0);
            crate::layout::Entry {
                identity: crate::matching::Identity {
                    exe_path: format!("C:\\Programme\\{long}\\Programm{i}{}.exe", "x".repeat(80)),
                    class_name: "X".into(),
                    title: format!("{i} {long}"),
                },
                placement: geometry::Placement {
                    state: geometry::ShowState::Normal,
                    restore_maximized: false,
                    rect: geometry::Rect::new(-1900, 10, 1000, 800),
                    monitor: geometry::MonitorRef::from_desc(&m),
                },
                ignored: i == 2,
                launch: true,
            }
        };
        let mut g = Gui::new(|s| {
            s.layouts = (1..MAX_LAYOUTS as i32)
                .map(|i| format!("Arbeitsplatz {i}{}", "0".repeat(i as usize)))
                .collect();
            s.monitors = [-1920, 0, 1920].map(monitor).to_vec();
            s.entries = (1..5).map(entry).collect();
            (s.foreign, s.other_monitors) = (true, true);
            s.undo = Some((crate::layout::Change::CleanUp, false));
        });
        let check = |g: &mut Gui, what: &str| {
            for width in [MIN_SIZE[0], 900.0] {
                g.width = width;
                g.run(vec![]);
                g.run(vec![]);
                let wide: Vec<_> = g
                    .texts
                    .iter()
                    .filter(|t| t.1.right() > width - 28.0)
                    .collect();
                assert!(wide.is_empty(), "{what}, {width}: {wide:?}");
            }
        };
        check(&mut g, "overview");
        g.view.confirm_save = true;
        check(&mut g, "question before saving");
        for edit in [
            LayoutEdit::New("W".repeat(MAX_NAME)),
            LayoutEdit::Rename("W".repeat(MAX_NAME)),
            LayoutEdit::Delete,
        ] {
            g.view.layout_edit = Some(edit);
            check(&mut g, "name of a layout");
        }
        for page in ["Fenster", "Einstellungen", "Info"] {
            g.click(page);
            check(&mut g, page);
        }
    }

    #[test]
    fn all_pages_open_and_settings_are_sent() {
        let mut g = Gui::new(|s| s.layouts = vec!["Büro".into()]);
        for (page, content) in [
            ("Fenster", "Fenster suchen"),
            ("Info", "Nach Updates suchen"),
            ("Einstellungen", "Auf Monitorwechsel reagieren"),
        ] {
            g.click(page);
            assert!(g.shows(content), "{page}: {:?}", g.texts);
        }
        assert!(g.shows("Nach dem Standby"));
        assert_eq!(g.bridge.take_commands(), []);
    }
}
