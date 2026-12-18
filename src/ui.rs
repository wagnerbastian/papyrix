//! Desktop window (egui).

use ablage::engine::{self, ensure_thumb, Core, Shared};
use ablage::remote::{self, Client, Connection, Remote};
use ablage::model::{render_template, Document, MatchMode, OcrMode, Provider, Rule, Settings, Status, User};
use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, TextEdit, TextureHandle, Vec2,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SIDE: Color32 = Color32::from_rgb(29, 58, 44);
const SIDE_HOVER: Color32 = Color32::from_rgb(40, 79, 60);
const SIDE_ON: Color32 = Color32::from_rgb(58, 107, 82);
const ACC: Color32 = Color32::from_rgb(46, 125, 80);
const ACC_LIGHT: Color32 = Color32::from_rgb(232, 243, 236);
const BG: Color32 = Color32::from_rgb(243, 245, 244);
const LINE: Color32 = Color32::from_rgb(222, 228, 224);
const TXT: Color32 = Color32::from_rgb(29, 36, 33);
const MUT: Color32 = Color32::from_rgb(104, 115, 109);
const RED: Color32 = Color32::from_rgb(192, 57, 43);
const ORANGE: Color32 = Color32::from_rgb(214, 120, 20);

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    Docs,
    Inbox,
    Categories,
    Rules,
    Settings,
    Server,
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Untagged,
    Failed,
}

pub fn run(screenshot: Option<String>) {
    let shot = screenshot.is_some();
    let mut vp = egui::ViewportBuilder::default()
        .with_title("Papyrix – Dokumentenarchiv")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([980.0, 620.0]);
    if shot {
        vp = vp.with_active(false);
        #[cfg(target_os = "windows")]
        {
            vp = vp.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }
    #[allow(unused_mut)]
    let mut opts = eframe::NativeOptions { viewport: vp, ..Default::default() };
    #[cfg(target_os = "macos")]
    if shot {
        opts.event_loop_builder = Some(Box::new(|b| {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            b.with_activate_ignoring_other_apps(false);
        }));
    }
    let r = eframe::run_native(
        "Ablage",
        opts,
        Box::new(move |cc| {
            setup_style(&cc.egui_ctx);
            Ok(Box::new(App::new(&cc.egui_ctx, screenshot)))
        }),
    );
    if let Err(e) = r {
        eprintln!("Fenster konnte nicht geöffnet werden: {e}");
        std::process::exit(1);
    }
}

fn setup_style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Light);
    let mut v = egui::Visuals::light();
    v.panel_fill = BG;
    v.window_fill = Color32::WHITE;
    v.extreme_bg_color = Color32::WHITE;
    v.selection.bg_fill = Color32::from_rgb(190, 225, 203);
    v.selection.stroke = Stroke::new(1.0, ACC);
    v.hyperlink_color = ACC;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
    v.widgets.inactive.weak_bg_fill = Color32::WHITE;
    v.widgets.inactive.bg_fill = Color32::WHITE;
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(236, 242, 238);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(160, 190, 172));
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.noninteractive] {
        w.corner_radius = CornerRadius::same(6);
    }
    ctx.set_visuals_of(egui::Theme::Light, v);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 7.0);
        s.spacing.button_padding = Vec2::new(12.0, 5.0);
        s.spacing.interact_size.y = 28.0;
    });
}

type LoginResult = Arc<Mutex<Option<Result<(Connection, bool), String>>>>;

struct App {
    shared: Shared,
    /// The "connect to server" screen is showing.
    show_connect: bool,
    conn_url: String,
    conn_name: String,
    conn_pass: String,
    login_result: LoginResult,
    connecting: bool,
    want_disconnect: bool,
    page: Page,
    search: String,
    f_tag: String,
    f_corr: String,
    f_type: String,
    filter: Filter,
    selected: Option<u64>,
    thumbs: HashMap<u64, TextureHandle>,
    thumb_req: HashSet<u64>,
    thumb_tx: Sender<(u64, Option<ColorImage>)>,
    thumb_rx: Receiver<(u64, Option<ColorImage>)>,
    dirty: Option<Instant>,
    dirty_refile: Option<u64>,
    new_tag: String,
    new_corr: String,
    new_type: String,
    tag_input: String,
    confirm_delete: Option<u64>,
    test_msg: Arc<Mutex<String>>,
    model_choices: Arc<Mutex<ablage::ai::ModelChoices>>,
    new_user: (String, String, bool),
    toast: Option<(String, Instant, bool)>,
    want_upload: bool,
    want_folder: Option<&'static str>,
    screenshot: Option<String>,
    frames: u32,
    shot_img: Arc<Mutex<Option<Arc<ColorImage>>>>,
    shot_requested: bool,
    demo: bool,
}

impl App {
    fn new(ctx: &egui::Context, screenshot: Option<String>) -> App {
        let conn = Connection::load();
        // optional start page (ABLAGE_PAGE=docs|inbox|categories|rules|settings|server, ABLAGE_SELECT=id)
        let page = match std::env::var("ABLAGE_PAGE").unwrap_or_default().as_str() {
            "docs" => Page::Docs,
            "inbox" => Page::Inbox,
            "categories" => Page::Categories,
            "rules" => Page::Rules,
            "settings" => Page::Settings,
            "server" => Page::Server,
            _ => Page::Home,
        };
        let selected = std::env::var("ABLAGE_SELECT").ok().and_then(|s| s.parse().ok());
        let (thumb_tx, thumb_rx) = channel();
        let mut app = App {
            shared: Core::new_remote(Remote::new(&Connection::default(), false)).shared(),
            show_connect: true,
            conn_url: if conn.url.is_empty() { "http://".into() } else { conn.url.clone() },
            conn_name: conn.user.clone(),
            conn_pass: String::new(),
            login_result: Arc::new(Mutex::new(None)),
            connecting: false,
            want_disconnect: false,
            page,
            search: String::new(),
            f_tag: String::new(),
            f_corr: String::new(),
            f_type: String::new(),
            filter: Filter::All,
            selected,
            thumbs: HashMap::new(),
            thumb_req: HashSet::new(),
            thumb_tx,
            thumb_rx,
            dirty: None,
            dirty_refile: None,
            new_tag: String::new(),
            new_corr: String::new(),
            new_type: String::new(),
            tag_input: String::new(),
            confirm_delete: None,
            test_msg: Arc::new(Mutex::new(String::new())),
            model_choices: Arc::default(),
            new_user: (String::new(), String::new(), false),
            toast: None,
            want_upload: false,
            want_folder: None,
            screenshot,
            frames: 0,
            shot_img: Arc::new(Mutex::new(None)),
            shot_requested: false,
            demo: false,
        };
        if std::env::var("ABLAGE_DEMO").is_ok() && app.screenshot.is_some() {
            // demo content for pictures of the main window
            let mut core = Core::new_remote(Remote::new(
                &Connection { mode: "server".into(), url: "http://ablage-server:8800".into(), user: "Anna".into(), token: String::new() },
                true,
            ));
            core.lib = engine::demo_library();
            if let Some(r) = core.remote.as_mut() {
                r.snapshot = core.lib.clone();
                r.online = true;
                r.status = "verbunden".into();
            }
            core.busy = Some((9, "Texterkennung über OCR-Endpunkt".into()));
            core.log("E-Mail: 1 neue Nachricht, 1 Anhang übernommen", false);
            core.log("Fertig: „Stromrechnung November“ (OCR) → Stadtwerke Nord/2026/2026-11-28 Stromrechnung November.pdf", false);
            let c2 = ctx.clone();
            core.repaint = Some(Arc::new(move || c2.request_repaint()));
            app.shared = core.shared();
            app.show_connect = false;
            app.demo = true;
        } else if conn.mode == "server" && !conn.token.is_empty() {
            app.start_remote(ctx, conn, false);
        } else if conn.mode == "local" {
            app.start_local(ctx);
        }
        app
    }

    fn stop_current(&mut self) {
        let mut core = self.shared.lock().unwrap();
        core.stopped = true;
        if let Some(r) = &core.remote {
            r.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn reset_view(&mut self) {
        self.thumbs.clear();
        self.thumb_req.clear();
        self.selected = None;
        self.dirty = None;
        self.test_msg = Arc::default();
        self.model_choices = Arc::default();
        self.page = Page::Home;
    }

    /// Connects the window to an Ablage server.
    fn start_remote(&mut self, ctx: &egui::Context, conn: Connection, admin: bool) {
        self.stop_current();
        let mut core = Core::new_remote(Remote::new(&conn, admin));
        let c2 = ctx.clone();
        core.repaint = Some(Arc::new(move || c2.request_repaint()));
        self.shared = core.shared();
        remote::start_sync(self.shared.clone());
        self.show_connect = false;
        self.reset_view();
    }

    /// Works with a local folder on this computer (no server).
    fn start_local(&mut self, ctx: &egui::Context) {
        self.stop_current();
        let mut core = Core::new(Settings::load());
        let c2 = ctx.clone();
        core.repaint = Some(Arc::new(move || c2.request_repaint()));
        self.shared = core.shared();
        if self.screenshot.is_none() {
            engine::start_worker(self.shared.clone());
            ablage::mail::start_poller(self.shared.clone());
        }
        self.show_connect = false;
        self.reset_view();
    }

    fn disconnect(&mut self) {
        let client = self.shared.lock().unwrap().remote.as_ref().map(|r| r.client.clone());
        if let Some(c) = client {
            std::thread::spawn(move || {
                let _ = c.send("POST", "/api/logout", &serde_json::json!({}));
            });
        }
        self.stop_current();
        let old = Connection::load();
        Connection { mode: String::new(), url: old.url, user: old.user, token: String::new() }.save();
        self.shared = Core::new_remote(Remote::new(&Connection::default(), false)).shared();
        self.show_connect = true;
        self.reset_view();
    }

    fn connect_screen(&mut self, ui: &mut egui::Ui) {
        // pick up a finished login
        let done = self.login_result.lock().unwrap().take();
        if let Some(r) = done {
            self.connecting = false;
            match r {
                Ok((conn, admin)) => {
                    conn.save();
                    let ctx = ui.ctx().clone();
                    self.conn_pass.clear();
                    self.start_remote(&ctx, conn, admin);
                    self.toast("Verbunden", false);
                    return;
                }
                Err(e) => self.toast(e, true),
            }
        }
        let full = ui.max_rect();
        let left_w = (full.width() * 0.42).max(380.0);
        egui::Panel::left("brand")
            .exact_size(left_w)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(SIDE).inner_margin(Margin::symmetric(44, 48)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
                    ui.painter().rect_filled(r, 10, Color32::from_rgb(95, 191, 134));
                    ui.painter().rect_filled(Rect::from_min_size(r.min + Vec2::new(11.0, 9.0), Vec2::new(18.0, 23.0)), 2, Color32::WHITE);
                    for y in [15.0, 20.0, 25.0] {
                        ui.painter().rect_filled(Rect::from_min_size(r.min + Vec2::new(14.0, y), Vec2::new(12.0, 2.0)), 1, ACC);
                    }
                    ui.label(RichText::new("Papyrix").size(28.0).strong().color(Color32::WHITE));
                });
                ui.add_space(36.0);
                ui.label(RichText::new("Dein Dokumentenarchiv\nauf dem eigenen Server").size(26.0).color(Color32::WHITE));
                ui.add_space(18.0);
                let points = [
                    ("Server", "Dokumente, Texterkennung und KI laufen auf deinem Linux-Server."),
                    ("Überall", "Diese App, der Browser und das Netzlaufwerk greifen auf dieselbe Ablage zu."),
                    ("Familie", "Jedes Familienmitglied hat ein eigenes Konto, private Dokumente bleiben privat."),
                    ("MCP", "KI-Assistenten suchen, lesen und ordnen – mit deinen Rechten."),
                ];
                for (t, d) in points {
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(r.center() + Vec2::new(0.0, 2.0), 4.0, Color32::from_rgb(95, 191, 134));
                        ui.vertical(|ui| {
                            ui.label(RichText::new(t).strong().size(15.0).color(Color32::WHITE));
                            ui.label(RichText::new(d).size(13.5).color(Color32::from_rgb(196, 218, 205)));
                        });
                    });
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.label(
                        RichText::new("Server installieren: das Programm „ablage-server“ auf den Linux-Rechner kopieren und starten.")
                            .size(12.0)
                            .color(Color32::from_rgb(150, 180, 163)),
                    );
                });
            });
        egui::CentralPanel::default().frame(Frame::new().fill(BG)).show(ui, |ui| {
            let w = 420.0_f32.min(ui.available_width() - 40.0);
            let h = 430.0;
            let area = ui.max_rect();
            let rect = Rect::from_center_size(area.center(), Vec2::new(w, h));
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                card_frame().inner_margin(Margin::same(28)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Mit Server verbinden").size(22.0).strong().color(TXT));
                    ui.label(RichText::new("Melde dich bei deinem Papyrix-Server an.").color(MUT));
                    ui.add_space(14.0);
                    field(ui, "Server-Adresse");
                    ui.add(TextEdit::singleline(&mut self.conn_url).hint_text("http://192.168.1.10:8800").desired_width(f32::INFINITY));
                    ui.add_space(4.0);
                    field(ui, "Name");
                    ui.add(TextEdit::singleline(&mut self.conn_name).hint_text("z. B. Anna").desired_width(f32::INFINITY));
                    ui.add_space(4.0);
                    field(ui, "Passwort");
                    let pw = ui.add(
                        TextEdit::singleline(&mut self.conn_pass)
                            .password(true)
                            .hint_text("bei SSO: persönlicher Schlüssel")
                            .desired_width(f32::INFINITY),
                    );
                    let enter = pw.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        let label = if self.connecting { "Verbinde …" } else { "Verbinden" };
                        let go = ui.add_enabled(!self.connecting, primary(label).min_size(Vec2::new(130.0, 34.0))).clicked() || enter;
                        if self.connecting {
                            ui.spinner();
                        }
                        if go && !self.connecting {
                            self.connecting = true;
                            let (url, name, pass) = (remote::normalize_url(&self.conn_url), self.conn_name.trim().to_string(), self.conn_pass.clone());
                            let slot = self.login_result.clone();
                            let ctx = ui.ctx().clone();
                            std::thread::spawn(move || {
                                let r = remote::login(&url, &name, &pass).map(|(token, user, admin)| {
                                    (Connection { mode: "server".into(), url: url.clone(), user, token }, admin)
                                });
                                *slot.lock().unwrap() = Some(r);
                                ctx.request_repaint();
                            });
                        }
                    });
                    ui.add_space(18.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Noch kein Server?").color(MUT));
                        if ui.link("Ohne Server mit einem Ordner auf diesem PC arbeiten").clicked() {
                            Connection { mode: "local".into(), url: self.conn_url.clone(), user: self.conn_name.clone(), token: String::new() }.save();
                            let ctx = ui.ctx().clone();
                            self.start_local(&ctx);
                        }
                    });
                });
            });
        });
    }
    fn toast(&mut self, msg: impl Into<String>, err: bool) {
        self.toast = Some((msg.into(), Instant::now(), err));
    }

    fn mark_dirty(&mut self, id: u64) {
        self.dirty = Some(Instant::now());
        self.dirty_refile = Some(id);
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else { return };
        self.frames += 1;
        ctx.request_repaint();
        if self.frames >= 120 && !self.shot_requested {
            self.shot_requested = true;
            let slot = self.shot_img.clone();
            ctx.request_screenshot(move |img| {
                *slot.lock().unwrap() = Some(img);
            });
        }
        let img = self.shot_img.lock().unwrap().take();
        if let Some(img) = img {
            let [w, h] = img.resolution();
            let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
            if let Some(p) = PathBuf::from(&path).parent() {
                let _ = std::fs::create_dir_all(p);
            }
            match image::RgbaImage::from_raw(w as u32, h as u32, raw) {
                Some(buf) => {
                    if let Err(e) = buf.save(&path) {
                        eprintln!("Bild konnte nicht gespeichert werden: {e}");
                    }
                }
                None => eprintln!("Bilddaten unvollständig"),
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.frames > 1200 {
            eprintln!("Kein Bildschirmfoto erhalten");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn request_thumb(&mut self, ctx: &egui::Context, storage: PathBuf, client: Option<Client>, doc: &Document) {
        if self.demo || self.thumbs.contains_key(&doc.id) || !self.thumb_req.insert(doc.id) {
            return;
        }
        let tx = self.thumb_tx.clone();
        let ctx = ctx.clone();
        let doc = doc.clone();
        std::thread::spawn(move || {
            let bytes = match client {
                Some(c) => c.bytes(&format!("/api/documents/{}/thumb", doc.id)).ok(),
                None => ensure_thumb(&storage, &doc).and_then(|p| std::fs::read(p).ok()),
            };
            let img = bytes.and_then(|b| image::load_from_memory(&b).ok()).map(|i| {
                let r = i.to_rgba8();
                ColorImage::from_rgba_unmultiplied([r.width() as usize, r.height() as usize], r.as_raw())
            });
            let _ = tx.send((doc.id, img));
            ctx.request_repaint();
        });
    }

    fn paint_toast(&mut self, ctx: &egui::Context) {
        if let Some((msg, t, err)) = &self.toast {
            if t.elapsed() < Duration::from_secs(5) {
                let rect = ctx.content_rect();
                let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("toast")));
                let galley = p.layout(msg.clone(), FontId::proportional(14.0), Color32::WHITE, 520.0);
                let size = galley.size() + Vec2::new(28.0, 18.0);
                let r = Rect::from_center_size(Pos2::new(rect.center().x + 100.0, rect.bottom() - 40.0), size);
                p.rect_filled(r, 8, if *err { RED } else { Color32::from_rgb(35, 70, 52) });
                p.galley(r.min + Vec2::new(14.0, 9.0), galley, Color32::WHITE);
            } else {
                self.toast = None;
            }
        }
    }

    /// Opens a document: locally, or downloaded from the server first.
    fn open_document(&mut self, core: &Core, doc: &Document) {
        match core.remote.as_ref().map(|r| r.client.clone()) {
            Some(c) => {
                let (id, file) = (doc.id, doc.file.clone());
                std::thread::spawn(move || {
                    if let Ok(p) = c.download(id, &file) {
                        open_path(&p);
                    }
                });
                self.toast("Lade Datei vom Server …", false);
            }
            None => open_path(&core.storage().join(&doc.file)),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_screenshot(&ctx);
        ctx.request_repaint_after(Duration::from_millis(1500));
        if self.show_connect {
            self.connect_screen(ui);
            self.paint_toast(&ctx);
            return;
        }
        if !self.demo && self.shared.lock().unwrap().remote.as_ref().map(|r| r.status.starts_with("Anmeldung abgelaufen")).unwrap_or(false) {
            self.disconnect();
            self.toast("Anmeldung abgelaufen – bitte neu verbinden", true);
            return;
        }

        while let Ok((id, img)) = self.thumb_rx.try_recv() {
            if let Some(img) = img {
                let t = ctx.load_texture(format!("thumb{id}"), img, egui::TextureOptions::LINEAR);
                self.thumbs.insert(id, t);
            }
        }

        // files dropped onto the window
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());

        let shared = self.shared.clone();
        {
            let mut core = shared.lock().unwrap();
            let mut n_ok = 0;
            let mut n_skip = 0;
            let mut last_err = String::new();
            for p in dropped {
                // folders with all sub folders, ZIP archives and single files
                let (ids, skipped) = core.import_many(&p, false);
                n_ok += ids.len();
                n_skip += skipped.len();
                if let Some((_, e)) = skipped.last() {
                    last_err = e.clone();
                }
            }
            if n_ok + n_skip > 1 {
                self.toast(format!("{n_ok} Dokument(e) aufgenommen{}", if n_skip > 0 { format!(", {n_skip} übersprungen") } else { String::new() }), false);
            } else if n_skip == 1 {
                self.toast(last_err, true);
            }
            if let Some(t) = self.dirty {
                if t.elapsed() > Duration::from_millis(700) {
                    self.dirty = None;
                    core.save();
                    if let Some(id) = self.dirty_refile.take() {
                        core.refile(id);
                    }
                }
            }
            core.editing = self.dirty.is_some();

            egui::Panel::left("nav")
                .exact_size(214.0)
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::new().fill(SIDE).inner_margin(Margin::symmetric(12, 16)))
                .show(ui, |ui| self.nav(ui, &core));

            let show_detail = matches!(self.page, Page::Docs | Page::Home | Page::Inbox)
                && self.selected.map(|id| core.lib.doc(id).is_some()).unwrap_or(false);
            if show_detail {
                egui::Panel::right("detail")
                    .default_size(400.0)
                    .min_size(340.0)
                    .resizable(true)
                    .frame(Frame::new().fill(Color32::WHITE).inner_margin(Margin::same(16)).stroke(Stroke::new(1.0, LINE)))
                    .show(ui, |ui| self.detail(ui, &mut core));
            }

            egui::CentralPanel::default()
                .frame(Frame::new().fill(BG).inner_margin(Margin { left: 26, right: 22, top: 20, bottom: 12 }))
                .show(ui, |ui| match self.page {
                    Page::Home => self.page_home(ui, &mut core),
                    Page::Docs => self.page_docs(ui, &mut core),
                    Page::Inbox => self.page_inbox(ui, &mut core),
                    Page::Categories => self.page_categories(ui, &mut core),
                    Page::Rules => self.page_rules(ui, &mut core),
                    Page::Settings => self.page_settings(ui, &mut core),
                    Page::Server => self.page_server(ui, &mut core),
                });
        }

        if hovering {
            let rect = ctx.content_rect();
            let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            p.rect_filled(rect, 0, Color32::from_rgba_unmultiplied(20, 60, 40, 150));
            p.text(rect.center(), Align2::CENTER_CENTER, "Loslassen zum Aufnehmen", FontId::proportional(28.0), Color32::WHITE);
        }

        self.paint_toast(&ctx);
        if self.want_disconnect {
            self.want_disconnect = false;
            self.disconnect();
            return;
        }

        // actions that open blocking dialogs: run without holding the lock
        if self.want_upload {
            self.want_upload = false;
            if let Some(files) = rfd::FileDialog::new()
                .add_filter("Dokumente und ZIP", &["pdf", "png", "jpg", "jpeg", "tif", "tiff", "webp", "txt", "md", "zip"])
                .pick_files()
            {
                let mut core = shared.lock().unwrap();
                let mut n = 0;
                for f in files {
                    n += core.import_many(&f, false).0.len();
                }
                drop(core);
                self.toast(format!("{n} Dokument(e) aufgenommen"), false);
            }
        }
        if let Some(which) = self.want_folder.take() {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                let dir = dir.to_string_lossy().to_string();
                let mut core = shared.lock().unwrap();
                if which == "storage" {
                    core.switch_storage(&dir);
                    self.thumbs.clear();
                    self.thumb_req.clear();
                    self.selected = None;
                } else {
                    core.settings.inbox_dir = dir;
                    let _ = core.settings.save();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// helpers

fn color(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).color(Color32::WHITE).strong()).fill(ACC).stroke(Stroke::NONE)
}

fn card_frame() -> Frame {
    Frame::new()
        .fill(Color32::WHITE)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(10)
        .inner_margin(Margin::same(16))
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(22.0).strong().color(TXT));
    ui.add_space(6.0);
}

fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(15.5).strong().color(TXT));
}

fn chip(ui: &mut egui::Ui, text: &str, fill: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.0), Color32::WHITE);
    let size = galley.size() + Vec2::new(14.0, 5.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    ui.painter().rect_filled(rect, 9, fill);
    ui.painter().galley(rect.min + Vec2::new(7.0, 2.5), galley, Color32::WHITE);
    resp
}

fn paint_chip(p: &egui::Painter, pos: Pos2, text: &str, fill: Color32) -> f32 {
    let galley = p.layout_no_wrap(text.to_string(), FontId::proportional(11.5), Color32::WHITE);
    let size = galley.size() + Vec2::new(12.0, 4.0);
    let rect = Rect::from_min_size(pos, size);
    p.rect_filled(rect, 8, fill);
    p.galley(rect.min + Vec2::new(6.0, 2.0), galley, Color32::WHITE);
    size.x
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>())
    }
}

fn type_color(t: &str) -> Color32 {
    let h = t.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    color(ablage::model::TAG_COLORS[(h as usize) % ablage::model::TAG_COLORS.len()])
}

/// A neutral "paper" placeholder for documents without a preview picture.
fn paint_paper(p: &egui::Painter, area: Rect, accent: Color32) {
    p.rect_filled(area, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, Color32::from_rgb(232, 238, 234));
    let paper = Rect::from_center_size(area.center() + Vec2::new(0.0, 6.0), Vec2::new(area.height() * 0.58, area.height() * 0.78));
    p.rect_filled(paper.translate(Vec2::new(2.0, 3.0)), 3, Color32::from_black_alpha(18));
    p.rect_filled(paper, 3, Color32::WHITE);
    p.rect_filled(Rect::from_min_size(paper.min + Vec2::new(9.0, 10.0), Vec2::new(paper.width() * 0.45, 6.0)), 3, accent.gamma_multiply(0.75));
    let mut y = paper.min.y + 26.0;
    let mut i = 0;
    while y < paper.max.y - 10.0 {
        let w = if i % 4 == 3 { 0.55 } else { 0.82 };
        p.rect_filled(Rect::from_min_size(Pos2::new(paper.min.x + 9.0, y), Vec2::new((paper.width() - 18.0) * w, 4.0)), 2, Color32::from_rgb(222, 228, 224));
        y += 10.0;
        i += 1;
    }
}

fn status_label(s: &Status) -> (&'static str, Color32) {
    match s {
        Status::Done => ("fertig", ACC),
        Status::Pending => ("wartet", ORANGE),
        Status::Processing => ("in Arbeit", ORANGE),
        Status::Failed(_) => ("Fehler", RED),
    }
}

fn open_path(p: &std::path::Path) {
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(p).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(p).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd").args(["/C", "start", ""]).arg(p).spawn();
}

fn field(ui: &mut egui::Ui, label: &str) {
    ui.label(RichText::new(label).color(MUT));
}

fn model_dropdown(ui: &mut egui::Ui, name: &str, value: &mut String, choices: &[String], default: &str, empty: &str) {
    let id = ui.make_persistent_id(name);
    let mut custom = ui.data_mut(|d| d.get_temp::<bool>(id).unwrap_or(false));
    let mut options = choices.to_vec();
    options.extend([value.clone(), default.to_string()]);
    options.retain(|name| !name.is_empty());
    options.sort_unstable();
    options.dedup();
    ui.vertical(|ui| {
        let label = if custom { "Eigene Modell-ID" } else if value.is_empty() { empty } else { value.as_str() };
        egui::ComboBox::from_id_salt(name).selected_text(label).width(260.0).show_ui(ui, |ui| {
            if ui.selectable_label(!custom && value.is_empty(), empty).clicked() {
                value.clear();
                custom = false;
            }
            for option in options {
                if ui.selectable_label(!custom && *value == option, &option).clicked() {
                    *value = option;
                    custom = false;
                }
            }
            if ui.selectable_label(custom, "Eigene Modell-ID …").clicked() {
                custom = true;
            }
        });
        if custom {
            ui.add(TextEdit::singleline(value).hint_text("Modell-ID eingeben").desired_width(260.0));
        }
    });
    ui.data_mut(|d| d.insert_temp(id, custom));
}

// ---------------------------------------------------------------------------
// pages

impl App {
    fn nav(&mut self, ui: &mut egui::Ui, core: &Core) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
            ui.painter().rect_filled(r, 8, Color32::from_rgb(95, 191, 134));
            ui.painter().rect_filled(Rect::from_min_size(r.min + Vec2::new(8.0, 7.0), Vec2::new(14.0, 17.0)), 2, Color32::WHITE);
            ui.painter().rect_filled(Rect::from_min_size(r.min + Vec2::new(11.0, 11.0), Vec2::new(8.0, 2.0)), 1, ACC);
            ui.painter().rect_filled(Rect::from_min_size(r.min + Vec2::new(11.0, 15.0), Vec2::new(8.0, 2.0)), 1, ACC);
            ui.label(RichText::new("Papyrix").size(20.0).strong().color(Color32::WHITE));
        });
        ui.add_space(18.0);
        let (total, pending, failed, _) = core.counts();
        let items: [(Page, &str, usize); 7] = [
            (Page::Home, "Übersicht", 0),
            (Page::Docs, "Dokumente", total),
            (Page::Inbox, "Eingang", pending + failed),
            (Page::Categories, "Kategorien", 0),
            (Page::Rules, "Regeln", 0),
            (Page::Settings, "Einstellungen", 0),
            (Page::Server, "Verbindung, Familie & MCP", 0),
        ];
        // family members without admin rights don't manage server settings
        let can_settings = core.remote.as_ref().map(|r| r.admin).unwrap_or(true);
        for (i, (page, label, badge)) in items.iter().enumerate() {
            if (*page == Page::Settings || *page == Page::Rules) && !can_settings {
                continue;
            }
            if i == 5 {
                ui.add_space(6.0);
                let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                ui.painter().rect_filled(r, 0, Color32::from_rgb(52, 88, 72));
                ui.add_space(6.0);
            }
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::click());
            let on = self.page == *page;
            if on || resp.hovered() {
                ui.painter().rect_filled(rect, 7, if on { SIDE_ON } else { SIDE_HOVER });
            }
            ui.painter().text(
                rect.left_center() + Vec2::new(11.0, 0.0),
                Align2::LEFT_CENTER,
                *label,
                FontId::proportional(14.5),
                if on { Color32::WHITE } else { Color32::from_rgb(206, 224, 213) },
            );
            if *badge > 0 {
                let accent = *page == Page::Inbox;
                let g = ui.painter().layout_no_wrap(badge.to_string(), FontId::proportional(11.5), Color32::WHITE);
                let br = Rect::from_center_size(rect.right_center() - Vec2::new(10.0 + g.size().x / 2.0, 0.0), g.size() + Vec2::new(12.0, 3.0));
                ui.painter().rect_filled(br, 9, if accent { ORANGE } else { Color32::from_rgb(64, 110, 86) });
                ui.painter().galley(br.min + Vec2::new(6.0, 1.5), g, Color32::WHITE);
            }
            if resp.clicked() {
                self.page = *page;
                if *page == Page::Docs {
                    self.filter = Filter::All;
                }
            }
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(4.0);
            match &core.remote {
                Some(r) => {
                    let who = if r.user.is_empty() { String::new() } else { format!(" · {}", r.user) };
                    let host = r.url.trim_start_matches("http://").trim_start_matches("https://").to_string();
                    ui.label(RichText::new(format!("{}{}", truncate(&host, 24), who)).size(11.5).color(Color32::from_rgb(150, 180, 163)))
                        .on_hover_text(&r.url);
                    let (txt, col) = if r.online {
                        ("● Mit Server verbunden".to_string(), Color32::from_rgb(120, 214, 156))
                    } else {
                        (format!("● {}", truncate(&r.status, 26)), Color32::from_rgb(240, 160, 120))
                    };
                    ui.label(RichText::new(txt).size(12.0).color(col)).on_hover_text(&r.status);
                    if r.quota_bytes > 0 {
                        let frac = (r.used_bytes as f32 / r.quota_bytes as f32).clamp(0.0, 1.0);
                        ui.label(
                            RichText::new(format!("Speicher: {} von {}", size_text(r.used_bytes), size_text(r.quota_bytes)))
                                .size(11.5)
                                .color(Color32::from_rgb(190, 214, 200)),
                        );
                        let (bar, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
                        ui.painter().rect_filled(bar, 3, Color32::from_rgb(52, 88, 72));
                        let mut fill = bar;
                        fill.set_width(bar.width() * frac);
                        ui.painter().rect_filled(fill, 3, if frac > 0.9 { ORANGE } else { Color32::from_rgb(95, 191, 134) });
                    }
                }
                None => {
                    let st = core.storage();
                    ui.label(RichText::new(truncate(&st.to_string_lossy(), 30)).size(11.0).color(Color32::from_rgb(130, 160, 143)))
                        .on_hover_text(st.to_string_lossy());
                    ui.label(RichText::new("Lokal – ohne Server").size(12.0).color(Color32::from_rgb(190, 214, 200)));
                }
            }
            let busy = match &core.busy {
                Some((_, s)) => format!("⏳ {}", truncate(s, 26)),
                None if core.paused => "Verarbeitung pausiert".into(),
                None => "✔ Bereit".into(),
            };
            ui.label(RichText::new(busy).size(12.0).color(Color32::from_rgb(190, 214, 200)));
        });
    }

    fn stat(ui: &mut egui::Ui, w: f32, label: &str, value: String, accent: Color32) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 84.0), Sense::click());
        let p = ui.painter();
        p.rect_filled(rect, 10, Color32::WHITE);
        p.rect_stroke(rect, 10, Stroke::new(1.0, if resp.hovered() { accent } else { LINE }), StrokeKind::Inside);
        p.rect_filled(Rect::from_min_size(rect.min + Vec2::new(0.0, 14.0), Vec2::new(4.0, 56.0)), 2, accent);
        p.text(rect.min + Vec2::new(18.0, 14.0), Align2::LEFT_TOP, label, FontId::proportional(13.0), MUT);
        p.text(rect.min + Vec2::new(18.0, 36.0), Align2::LEFT_TOP, value, FontId::proportional(28.0), TXT);
        resp
    }

    fn drop_zone(&mut self, ui: &mut egui::Ui, h: f32) {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
        let p = ui.painter();
        p.rect_filled(rect, 12, if resp.hovered() { Color32::from_rgb(214, 236, 222) } else { ACC_LIGHT });
        // dashed border
        let dash = 9.0;
        let col = Color32::from_rgb(140, 192, 162);
        let mut x = rect.min.x + 10.0;
        while x < rect.max.x - 10.0 {
            p.line_segment([Pos2::new(x, rect.min.y), Pos2::new((x + dash * 0.6).min(rect.max.x - 10.0), rect.min.y)], Stroke::new(2.0, col));
            p.line_segment([Pos2::new(x, rect.max.y), Pos2::new((x + dash * 0.6).min(rect.max.x - 10.0), rect.max.y)], Stroke::new(2.0, col));
            x += dash;
        }
        let mut y = rect.min.y + 10.0;
        while y < rect.max.y - 10.0 {
            p.line_segment([Pos2::new(rect.min.x, y), Pos2::new(rect.min.x, (y + dash * 0.6).min(rect.max.y - 10.0))], Stroke::new(2.0, col));
            p.line_segment([Pos2::new(rect.max.x, y), Pos2::new(rect.max.x, (y + dash * 0.6).min(rect.max.y - 10.0))], Stroke::new(2.0, col));
            y += dash;
        }
        // arrow icon
        let c = rect.center() - Vec2::new(0.0, 14.0);
        p.line_segment([c + Vec2::new(0.0, 9.0), c - Vec2::new(0.0, 9.0)], Stroke::new(3.0, ACC));
        p.line_segment([c - Vec2::new(0.0, 9.0), c + Vec2::new(-7.0, -2.0)], Stroke::new(3.0, ACC));
        p.line_segment([c - Vec2::new(0.0, 9.0), c + Vec2::new(7.0, -2.0)], Stroke::new(3.0, ACC));
        p.text(rect.center() + Vec2::new(0.0, 10.0), Align2::CENTER_CENTER, "Dateien hierher ziehen oder klicken zum Hochladen", FontId::proportional(15.0), Color32::from_rgb(38, 88, 60));
        p.text(rect.center() + Vec2::new(0.0, 30.0), Align2::CENTER_CENTER, "PDF, Bilder, Text, ganze Ordner oder ZIP – Texterkennung und Einsortieren laufen automatisch", FontId::proportional(12.0), MUT);
        if resp.clicked() {
            self.want_upload = true;
        }
    }

    /// Paints one document card; returns true when clicked.
    fn doc_card(&mut self, ui: &mut egui::Ui, core: &Core, d: &Document, size: Vec2) -> bool {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        if !ui.is_rect_visible(rect) {
            return resp.clicked();
        }
        if matches!(d.status, Status::Done | Status::Failed(_)) {
            let client = core.remote.as_ref().map(|r| r.client.clone());
            self.request_thumb(ui.ctx(), core.storage(), client, d);
        }
        let selected = self.selected == Some(d.id);
        let p = ui.painter().clone();
        if resp.hovered() || selected {
            p.rect_filled(rect.translate(Vec2::new(0.0, 3.0)), 10, Color32::from_black_alpha(14));
        }
        p.rect_filled(rect, 10, Color32::WHITE);
        let thumb = Rect::from_min_size(rect.min, Vec2::new(size.x, 132.0));
        match self.thumbs.get(&d.id) {
            Some(t) => {
                let ts = t.resolution_vec2();
                let ar = thumb.width() / thumb.height();
                let uv_h = ((ts.x / ar) / ts.y).min(1.0);
                p.rect_filled(thumb, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, Color32::from_rgb(232, 238, 234));
                p.image(t.id(), thumb.shrink(1.0), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, uv_h)), Color32::WHITE);
            }
            None => paint_paper(&p, thumb, type_color(&d.doc_type)),
        }
        p.line_segment([thumb.left_bottom(), thumb.right_bottom()], Stroke::new(1.0, LINE));
        p.rect_stroke(rect, 10, Stroke::new(if selected { 2.0 } else { 1.0 }, if selected { ACC } else { LINE }), StrokeKind::Inside);
        // type badge
        if !d.doc_type.is_empty() {
            let g = p.layout_no_wrap(d.doc_type.clone(), FontId::proportional(11.0), TXT);
            let r = Rect::from_min_size(thumb.min + Vec2::new(8.0, 8.0), g.size() + Vec2::new(12.0, 4.0));
            p.rect_filled(r, 8, Color32::from_white_alpha(235));
            p.galley(r.min + Vec2::new(6.0, 2.0), g, TXT);
        }
        let (sl, sc) = status_label(&d.status);
        if d.status != Status::Done {
            let g = p.layout_no_wrap(sl.to_string(), FontId::proportional(11.0), Color32::WHITE);
            let r = Rect::from_min_size(Pos2::new(thumb.max.x - g.size().x - 20.0, thumb.min.y + 8.0), g.size() + Vec2::new(12.0, 4.0));
            p.rect_filled(r, 8, sc);
            p.galley(r.min + Vec2::new(6.0, 2.0), g, Color32::WHITE);
        }
        let x = rect.min.x + 12.0;
        let max_chars = ((size.x - 24.0) / 7.6) as usize;
        p.text(Pos2::new(x, thumb.max.y + 10.0), Align2::LEFT_TOP, truncate(&d.title, max_chars), FontId::proportional(14.0), TXT);
        let corr = if d.correspondent.is_empty() { "—".to_string() } else { d.correspondent.clone() };
        let meta = format!("{} · {}", truncate(&corr, max_chars.saturating_sub(13)), d.created);
        p.text(Pos2::new(x, thumb.max.y + 31.0), Align2::LEFT_TOP, meta, FontId::proportional(12.0), MUT);
        let mut cx = x;
        let cy = thumb.max.y + 54.0;
        if d.private {
            cx += paint_chip(&p, Pos2::new(cx, cy), "privat", Color32::from_rgb(85, 85, 85)) + 4.0;
        }
        for t in &d.tags {
            if cx > rect.max.x - 50.0 {
                p.text(Pos2::new(cx, cy + 1.0), Align2::LEFT_TOP, "…", FontId::proportional(12.0), MUT);
                break;
            }
            cx += paint_chip(&p, Pos2::new(cx, cy), &truncate(t, 14), color(core.lib.tag_color(t))) + 4.0;
        }
        resp.clicked()
    }

    fn card_grid(&mut self, ui: &mut egui::Ui, core: &Core, docs: &[Document]) {
        let gap = 14.0;
        let min_w = 196.0;
        let avail = ui.available_width();
        let cols = ((avail + gap) / (min_w + gap)).floor().max(1.0) as usize;
        let w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor();
        let size = Vec2::new(w, 214.0);
        for row in docs.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for d in row {
                    if self.doc_card(ui, core, d, size) {
                        self.selected = if self.selected == Some(d.id) { None } else { Some(d.id) };
                        self.confirm_delete = None;
                    }
                }
            });
            ui.add_space(gap - 7.0);
        }
    }

    fn page_home(&mut self, ui: &mut egui::Ui, core: &mut Core) {
        heading(ui, "Übersicht");
        let (total, pending, failed, untagged) = core.counts();
        let gap = 14.0;
        let w = ((ui.available_width() - gap * 3.0) / 4.0).floor();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            if Self::stat(ui, w, "Dokumente", total.to_string(), ACC).clicked() {
                self.page = Page::Docs;
                self.filter = Filter::All;
            }
            if Self::stat(ui, w, "Im Eingang", pending.to_string(), ORANGE).clicked() {
                self.page = Page::Inbox;
            }
            if Self::stat(ui, w, "Ohne Tags", untagged.to_string(), Color32::from_rgb(33, 150, 243)).clicked() {
                self.page = Page::Docs;
                self.filter = Filter::Untagged;
            }
            if Self::stat(ui, w, "Fehler", failed.to_string(), RED).clicked() {
                self.page = Page::Docs;
                self.filter = Filter::Failed;
            }
        });
        ui.add_space(12.0);
        self.drop_zone(ui, 104.0);
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            section(ui, "Zuletzt hinzugefügt");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.link("Alle Dokumente →").clicked() {
                    self.page = Page::Docs;
                }
            });
        });
        ui.add_space(4.0);
        let mut recent: Vec<Document> = core.lib.documents.clone();
        recent.sort_by(|a, b| b.added.cmp(&a.added).then(b.id.cmp(&a.id)));
        let avail_h = ui.available_height();
        let activity_h = 120.0;
        egui::ScrollArea::vertical()
            .id_salt("recent")
            .max_height((avail_h - activity_h - 30.0).max(230.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if recent.is_empty() {
                    ui.label(RichText::new("Noch keine Dokumente – zieh einfach Dateien in das Fenster.").color(MUT));
                }
                recent.truncate(12);
                self.card_grid(ui, core, &recent);
            });
        ui.add_space(6.0);
        section(ui, "Aktivität");
        card_frame().inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if core.log.is_empty() {
                ui.label(RichText::new("Noch keine Aktivität.").color(MUT));
            }
            for l in core.log.iter().take(4) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&l.time).color(MUT).size(12.0));
                    ui.label(RichText::new(truncate(&l.text, 140)).size(12.5).color(if l.error { RED } else { TXT }));
                });
            }
        });
    }

    fn filtered_docs(&self, core: &Core) -> Vec<Document> {
        let mut hits: Vec<(u32, Document)> = core
            .lib
            .documents
            .iter()
            .filter(|d| self.f_tag.is_empty() || d.tags.contains(&self.f_tag))
            .filter(|d| self.f_corr.is_empty() || d.correspondent == self.f_corr)
            .filter(|d| self.f_type.is_empty() || d.doc_type == self.f_type)
            .filter(|d| match self.filter {
                Filter::All => true,
                Filter::Untagged => d.tags.is_empty(),
                Filter::Failed => matches!(d.status, Status::Failed(_)),
            })
            .filter_map(|d| ablage::model::search_score(d, &self.search).map(|s| (s, d.clone())))
            .collect();
        if self.search.trim().is_empty() {
            hits.sort_by(|a, b| b.1.created.cmp(&a.1.created).then(b.1.id.cmp(&a.1.id)));
        } else {
            hits.sort_by(|a, b| b.0.cmp(&a.0));
        }
        hits.into_iter().map(|(_, d)| d).collect()
    }

    fn filter_combo(ui: &mut egui::Ui, id: &str, label: &str, value: &mut String, options: &[String]) {
        let text = if value.is_empty() { format!("{label}: alle") } else { format!("{label}: {}", truncate(value, 16)) };
        egui::ComboBox::from_id_salt(id).selected_text(text).width(160.0).show_ui(ui, |ui| {
            ui.selectable_value(value, String::new(), "alle");
            for o in options {
                ui.selectable_value(value, o.clone(), o.as_str());
            }
        });
    }

    fn page_docs(&mut self, ui: &mut egui::Ui, core: &mut Core) {
        let docs = self.filtered_docs(core);
        ui.horizontal(|ui| {
            heading(ui, "Dokumente");
            ui.label(RichText::new(format!("{} von {}", docs.len(), core.lib.documents.len())).color(MUT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(primary("＋ Hochladen")).clicked() {
                    self.want_upload = true;
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            let w = ui.available_width();
            let search_w = if w > 900.0 { w - 3.0 * 166.0 - 8.0 } else { (w - 8.0).min(w * 0.98) };
            ui.add(
                TextEdit::singleline(&mut self.search)
                    .hint_text("🔍  Suchen in Titel, Text, Tags, Korrespondent …")
                    .desired_width(search_w.max(160.0)),
            );
            let tags: Vec<String> = core.lib.tags.iter().map(|t| t.name.clone()).collect();
            Self::filter_combo(ui, "ft", "Tag", &mut self.f_tag, &tags);
            Self::filter_combo(ui, "fc", "Korrespondent", &mut self.f_corr, &core.lib.correspondents);
            Self::filter_combo(ui, "fy", "Typ", &mut self.f_type, &core.lib.doc_types);
        });
        if self.filter != Filter::All || !self.f_tag.is_empty() || !self.f_corr.is_empty() || !self.f_type.is_empty() || !self.search.is_empty() {
            ui.horizontal(|ui| {
                match self.filter {
                    Filter::Untagged => {
                        chip(ui, "nur ohne Tags", Color32::from_rgb(33, 150, 243));
                    }
                    Filter::Failed => {
                        chip(ui, "nur mit Fehler", RED);
                    }
                    Filter::All => {}
                }
                if ui.small_button("Filter zurücksetzen").clicked() {
                    self.filter = Filter::All;
                    self.f_tag.clear();
                    self.f_corr.clear();
                    self.f_type.clear();
                    self.search.clear();
                }
            });
        }
        ui.add_space(6.0);
        egui::ScrollArea::vertical().id_salt("docs").auto_shrink([false, false]).show(ui, |ui| {
            if docs.is_empty() {
                ui.add_space(30.0);
                ui.label(RichText::new("Keine Dokumente gefunden.").color(MUT));
            }
            self.card_grid(ui, core, &docs);
        });
    }

    fn detail(&mut self, ui: &mut egui::Ui, core: &mut Core) {
        let Some(id) = self.selected else { return };
        let Some(doc) = core.lib.doc(id).cloned() else { return };
        let storage = core.storage();
        let tags_all: Vec<String> = core.lib.tags.iter().map(|t| t.name.clone()).collect();
        let tag_colors: HashMap<String, Color32> = core.lib.tags.iter().map(|t| (t.name.clone(), color(t.color))).collect();
        let corrs = core.lib.correspondents.clone();
        let remote_mode = core.is_remote();
        let me_name = core.remote.as_ref().map(|r| r.user.clone()).unwrap_or_default();
        let is_admin = core.remote.as_ref().map(|r| r.admin).unwrap_or(true);
        let family: Vec<String> = match &core.remote {
            Some(r) => r.family.clone(),
            None => core.settings.users.iter().map(|u| u.name.clone()).collect(),
        };
        let types = core.lib.doc_types.clone();
        let can_manage_doc = !remote_mode || doc.manageable_by(Some(&me_name), is_admin);
        let mut changed = false;
        let mut action: Option<&str> = None;

        ui.horizontal(|ui| {
            let (sl, sc) = status_label(&doc.status);
            chip(ui, sl, sc);
            ui.label(RichText::new(format!("Nr. {}", doc.id)).color(MUT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("✕").on_hover_text("Schließen").clicked() {
                    action = Some("close");
                }
            });
        });
        egui::ScrollArea::vertical().id_salt("detail").auto_shrink([false, false]).show(ui, |ui| {
            let Some(d) = core.lib.doc_mut(id) else { return };
            ui.add_space(4.0);
            changed |= ui
                .add(TextEdit::singleline(&mut d.title).font(FontId::proportional(18.0)).desired_width(f32::INFINITY))
                .changed();
            if let Status::Failed(e) = &d.status {
                ui.label(RichText::new(e).color(RED));
            }
            ui.add_space(6.0);
            // preview
            let w = ui.available_width();
            let h = (w * 0.62).min(260.0);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
            let p = ui.painter();
            p.rect_filled(rect, 8, Color32::from_rgb(236, 241, 238));
            if let Some(t) = self.thumbs.get(&id) {
                let ts = t.resolution_vec2();
                let scale = (rect.width() / ts.x).min(rect.height() / ts.y);
                let r = Rect::from_center_size(rect.center(), ts * scale);
                p.image(t.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            } else {
                paint_paper(p, rect, type_color(&d.doc_type));
            }
            if resp.on_hover_text("Doppelklick öffnet die Datei").double_clicked() {
                action = Some("open");
            }
            ui.horizontal(|ui| {
                if ui.button("Datei öffnen").clicked() {
                    action = Some("open");
                }
                if !remote_mode && ui.button("Ordner zeigen").clicked() {
                    action = Some("folder");
                }
            });
            ui.add_space(6.0);
            egui::Grid::new("meta").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                field(ui, "Datum");
                changed |= ui.add(TextEdit::singleline(&mut d.created).hint_text("JJJJ-MM-TT").desired_width(140.0)).changed();
                ui.end_row();
                field(ui, "Korrespondent");
                ui.horizontal(|ui| {
                    changed |= ui.add(TextEdit::singleline(&mut d.correspondent).desired_width(170.0)).changed();
                    egui::ComboBox::from_id_salt("pick_corr").selected_text("").width(14.0).show_ui(ui, |ui| {
                        for c in &corrs {
                            if ui.selectable_label(d.correspondent == *c, c.as_str()).clicked() {
                                d.correspondent = c.clone();
                                changed = true;
                            }
                        }
                    });
                });
                ui.end_row();
                field(ui, "Dokumenttyp");
                ui.horizontal(|ui| {
                    changed |= ui.add(TextEdit::singleline(&mut d.doc_type).desired_width(170.0)).changed();
                    egui::ComboBox::from_id_salt("pick_type").selected_text("").width(14.0).show_ui(ui, |ui| {
                        for c in &types {
                            if ui.selectable_label(d.doc_type == *c, c.as_str()).clicked() {
                                d.doc_type = c.clone();
                                changed = true;
                            }
                        }
                    });
                });
                ui.end_row();
                field(ui, "Besitzer");
                ui.horizontal(|ui| {
                    if remote_mode {
                        ui.label(if d.owner.is_empty() { "alle".to_string() } else { d.owner.clone() });
                    } else {
                        changed |= ui.add(TextEdit::singleline(&mut d.owner).hint_text("alle").desired_width(110.0)).changed();
                    }
                });
                ui.end_row();
                field(ui, "Sichtbar für");
                let can_manage = !remote_mode || d.manageable_by(Some(&me_name), is_admin);
                ui.add_enabled_ui(can_manage, |ui| {
                    ui.horizontal(|ui| {
                        if ui.selectable_label(d.private, "🔒 Privat").clicked() && !d.private {
                            d.private = true;
                            changed = true;
                        }
                        if ui.selectable_label(!d.private, "👪 Ganze Familie").clicked() && d.private {
                            d.private = false;
                            d.shared_with.clear();
                            changed = true;
                        }
                    });
                });
                ui.end_row();
                if d.private {
                    field(ui, "Teilen mit");
                    ui.add_enabled_ui(can_manage, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let others: Vec<&String> = family.iter().filter(|n| !n.eq_ignore_ascii_case(&d.owner)).collect();
                            if others.is_empty() {
                                ui.label(RichText::new("niemand sonst im Konto").color(MUT));
                            }
                            for n in others {
                                let mut on = d.shared_with.iter().any(|s| s.eq_ignore_ascii_case(n));
                                if ui.checkbox(&mut on, n.as_str()).changed() {
                                    if on {
                                        d.shared_with.push(n.clone());
                                    } else {
                                        d.shared_with.retain(|s| !s.eq_ignore_ascii_case(n));
                                    }
                                    changed = true;
                                }
                            }
                        });
                    });
                    ui.end_row();
                }
                if !can_manage {
                    field(ui, "");
                    ui.label(RichText::new("Nur der Besitzer kann die Sichtbarkeit ändern.").size(11.5).color(MUT));
                    ui.end_row();
                }
            });
            ui.add_space(4.0);
            field(ui, "Tags");
            let mut remove = None;
            ui.horizontal_wrapped(|ui| {
                for (i, t) in d.tags.iter().enumerate() {
                    if chip(ui, &format!("{t}  ✕"), tag_colors.get(t).copied().unwrap_or(MUT)).on_hover_text("Klicken zum Entfernen").clicked() {
                        remove = Some(i);
                    }
                }
            });
            if let Some(i) = remove {
                d.tags.remove(i);
                changed = true;
            }
            ui.horizontal(|ui| {
                let r = ui.add(TextEdit::singleline(&mut self.tag_input).hint_text("Tag hinzufügen …").desired_width(150.0));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                egui::ComboBox::from_id_salt("pick_tag").selected_text("vorhandene").width(110.0).show_ui(ui, |ui| {
                    for t in &tags_all {
                        if !d.tags.contains(t) && ui.selectable_label(false, t.as_str()).clicked() {
                            d.tags.push(t.clone());
                            changed = true;
                        }
                    }
                });
                if (enter || ui.button("＋").clicked()) && !self.tag_input.trim().is_empty() {
                    let t = self.tag_input.trim().to_string();
                    if !d.tags.contains(&t) {
                        d.tags.push(t);
                    }
                    self.tag_input.clear();
                    changed = true;
                }
            });
            if !d.summary.is_empty() {
                ui.add_space(6.0);
                field(ui, "Zusammenfassung (KI)");
                Frame::new().fill(ACC_LIGHT).corner_radius(8).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(&d.summary).color(TXT));
                });
            }
            ui.add_space(6.0);
            field(ui, "Notizen");
            changed |= ui.add(TextEdit::multiline(&mut d.notes).desired_rows(3).desired_width(f32::INFINITY)).changed();
            ui.add_space(4.0);
            ui.label(RichText::new(format!("Ablage: {}", d.file)).size(11.5).color(MUT));
            let src = if d.source.is_empty() { String::new() } else { format!(" · {}", d.source) };
            ui.label(RichText::new(format!("Hinzugefügt {} · {}{}", d.added, d.original_name, src)).size(11.5).color(MUT));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Neu verarbeiten").on_hover_text("Texterkennung und KI-Zuordnung erneut ausführen").clicked() {
                    action = Some("reprocess");
                }
                if !can_manage_doc {
                    // only the owner may delete
                } else if self.confirm_delete == Some(id) {
                    if ui.add(egui::Button::new(RichText::new("Wirklich löschen").color(Color32::WHITE)).fill(RED)).clicked() {
                        action = Some("delete");
                    }
                    if ui.button("Abbrechen").clicked() {
                        self.confirm_delete = None;
                    }
                } else if ui.button(RichText::new("Löschen").color(RED)).clicked() {
                    self.confirm_delete = Some(id);
                }
            });
            ui.add_space(8.0);
            egui::CollapsingHeader::new(format!("Erkannter Text ({} Zeichen)", d.content.chars().count()))
                .id_salt("content")
                .show(ui, |ui| {
                    let mut c = d.content.clone();
                    ui.add(TextEdit::multiline(&mut c).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace).interactive(true));
                });
        });
        if changed {
            if let Some(d) = core.lib.doc(id).cloned() {
                for t in &d.tags {
                    core.lib.ensure_tag(t);
                }
            }
            self.mark_dirty(id);
        }
        match action {
            Some("close") => self.selected = None,
            Some("open") => self.open_document(core, &doc),
            Some("folder") => {
                if let Some(p) = storage.join(&doc.file).parent() {
                    open_path(p)
                }
            }
            Some("reprocess") => {
                core.process_now(id);
                self.thumbs.remove(&id);
                self.thumb_req.remove(&id);
                let _ = std::fs::remove_file(engine::thumb_path(&storage, id));
            }
            Some("delete") => {
                core.delete(id);
                self.selected = None;
                self.confirm_delete = None;
            }
            _ => {}
        }
    }

    fn page_inbox(&mut self, ui: &mut egui::Ui, core: &mut Core) {
        ui.horizontal(|ui| {
            heading(ui, "Eingang");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(primary("＋ Hochladen")).clicked() {
                    self.want_upload = true;
                }
                let admin = core.remote.as_ref().map(|r| r.admin).unwrap_or(true);
                if admin && ui.button("E-Mail jetzt abrufen").clicked() {
                    if let Some(r) = core.remote.as_mut() {
                        r.ops.push_back(remote::Op::MailFetch);
                    } else {
                        let sh = self.shared.clone();
                        std::thread::spawn(move || ablage::mail::run_and_log(&sh));
                    }
                    self.toast("E-Mail-Abruf gestartet", false);
                }
                if !core.is_remote() {
                    let label = if core.paused { "▶ Fortsetzen" } else { "⏸ Pausieren" };
                    if ui.button(label).clicked() {
                        core.paused = !core.paused;
                    }
                }
            });
        });
        if let Some((id, stage)) = core.busy.clone() {
            card_frame().fill(Color32::from_rgb(255, 247, 234)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spinner();
                    let name = core.lib.doc(id).map(|d| d.original_name.clone()).unwrap_or_default();
                    ui.label(RichText::new(format!("Verarbeite „{name}“ – {stage}")).color(TXT));
                });
            });
            ui.add_space(6.0);
        }
        let waiting: Vec<Document> = core.lib.documents.iter().filter(|d| d.status != Status::Done).cloned().collect();
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            if waiting.is_empty() {
                ui.label(RichText::new("✔ Alles erledigt – keine offenen Dokumente.").color(ACC));
            }
            egui::Grid::new("inbox").num_columns(4).striped(true).spacing([16.0, 8.0]).show(ui, |ui| {
                if !waiting.is_empty() {
                    for h in ["Datei", "Hinzugefügt", "Status", ""] {
                        ui.label(RichText::new(h).color(MUT).size(12.0));
                    }
                    ui.end_row();
                }
                for d in &waiting {
                    ui.vertical(|ui| {
                        if ui.link(truncate(&d.original_name, 46)).clicked() {
                            self.selected = Some(d.id);
                        }
                        if !d.source.is_empty() {
                            ui.label(RichText::new(truncate(&d.source, 60)).size(11.5).color(MUT));
                        }
                    });
                    ui.label(&d.added);
                    let (sl, sc) = status_label(&d.status);
                    ui.horizontal(|ui| {
                        chip(ui, sl, sc);
                        if let Status::Failed(e) = &d.status {
                            ui.label(RichText::new(truncate(e, 60)).color(RED).size(12.0)).on_hover_text(e);
                        }
                    });
                    if d.status != Status::Processing && ui.button("Jetzt verarbeiten").clicked() {
                        core.process_now(d.id);
                    }
                    ui.end_row();
                }
            });
        });
        ui.add_space(10.0);
        let tip = if core.settings.inbox_dir.is_empty() {
            "Tipp: In den Einstellungen kannst du einen Eingangsordner festlegen (z. B. den Scan-Ordner deines Scanners). Neue Dateien werden dann automatisch übernommen.".to_string()
        } else {
            format!("Eingangsordner wird überwacht: {}", core.settings.inbox_dir)
        };
        ui.label(RichText::new(tip).color(MUT).size(12.5));
        ui.add_space(8.0);
        section(ui, "Protokoll");
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical().id_salt("log").auto_shrink([false, false]).show(ui, |ui| {
                if core.log.is_empty() {
                    ui.label(RichText::new("Noch keine Einträge.").color(MUT));
                }
                for l in &core.log {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&l.time).color(MUT).size(12.0));
                        ui.label(RichText::new(&l.text).size(12.5).color(if l.error { RED } else { TXT }));
                    });
                }
            });
        });
    }

    fn page_categories(&mut self, ui: &mut egui::Ui, core: &mut Core) {
        heading(ui, "Kategorien");
        ui.label(RichText::new("Die KI ordnet neue Dokumente bevorzugt diesen Tags, Korrespondenten und Dokumenttypen zu.").color(MUT));
        ui.add_space(8.0);
        let mut changed = false;
        let mut show: Option<(u8, String)> = None;
        ui.columns(3, |cols| {
            // tags
            card_frame().show(&mut cols[0], |ui| {
                ui.set_width(ui.available_width());
                section(ui, &format!("Tags ({})", core.lib.tags.len()));
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.new_tag).hint_text("Neuer Tag").desired_width(ui.available_width() - 40.0));
                    if ui.button("＋").clicked() && !self.new_tag.trim().is_empty() {
                        core.lib.ensure_tag(&self.new_tag);
                        self.new_tag.clear();
                        changed = true;
                    }
                });
                let mut del = None;
                egui::ScrollArea::vertical().id_salt("tags").max_height(ui.available_height() - 10.0).show(ui, |ui| {
                    for (i, t) in core.lib.tags.iter_mut().enumerate() {
                        let n = core.lib.documents.iter().filter(|d| d.tags.contains(&t.name)).count();
                        ui.horizontal(|ui| {
                            let mut c = color(t.color);
                            if ui.color_edit_button_srgba(&mut c).changed() {
                                t.color = [c.r(), c.g(), c.b()];
                                changed = true;
                            }
                            if chip(ui, &t.name, color(t.color)).clicked() {
                                show = Some((0, t.name.clone()));
                            }
                            ui.label(RichText::new(n.to_string()).color(MUT));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("🗑").on_hover_text("Löschen").clicked() {
                                    del = Some(i);
                                }
                            });
                        });
                    }
                });
                if let Some(i) = del {
                    let name = core.lib.tags.remove(i).name;
                    for d in core.lib.documents.iter_mut() {
                        d.tags.retain(|t| t != &name);
                    }
                    changed = true;
                }
            });
            for (col, kind) in [(1usize, 1u8), (2, 2)] {
                let ui = &mut cols[col];
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let (title, list_len) = if kind == 1 {
                        ("Korrespondenten", core.lib.correspondents.len())
                    } else {
                        ("Dokumenttypen", core.lib.doc_types.len())
                    };
                    section(ui, &format!("{title} ({list_len})"));
                    ui.horizontal(|ui| {
                        let buf = if kind == 1 { &mut self.new_corr } else { &mut self.new_type };
                        ui.add(TextEdit::singleline(buf).hint_text("Neu").desired_width(ui.available_width() - 40.0));
                        if ui.button("＋").clicked() && !buf.trim().is_empty() {
                            if kind == 1 {
                                core.lib.ensure_correspondent(buf);
                            } else {
                                core.lib.ensure_doc_type(buf);
                            }
                            buf.clear();
                            changed = true;
                        }
                    });
                    let list = if kind == 1 { core.lib.correspondents.clone() } else { core.lib.doc_types.clone() };
                    let mut del = None;
                    egui::ScrollArea::vertical().id_salt(("cat", kind)).max_height(ui.available_height() - 10.0).show(ui, |ui| {
                        for (i, name) in list.iter().enumerate() {
                            let n = core
                                .lib
                                .documents
                                .iter()
                                .filter(|d| if kind == 1 { &d.correspondent == name } else { &d.doc_type == name })
                                .count();
                            ui.horizontal(|ui| {
                                if ui.link(name).clicked() {
                                    show = Some((kind, name.clone()));
                                }
                                ui.label(RichText::new(n.to_string()).color(MUT));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("🗑").on_hover_text("Löschen").clicked() {
                                        del = Some(i);
                                    }
                                });
                            });
                        }
                    });
                    if let Some(i) = del {
                        if kind == 1 {
                            core.lib.correspondents.remove(i);
                        } else {
                            core.lib.doc_types.remove(i);
                        }
                        changed = true;
                    }
                });
            }
        });
        if changed {
            core.save();
        }
        if let Some((kind, name)) = show {
            self.f_tag.clear();
            self.f_corr.clear();
            self.f_type.clear();
            match kind {
                0 => self.f_tag = name,
                1 => self.f_corr = name,
                _ => self.f_type = name,
            }
            self.filter = Filter::All;
            self.page = Page::Docs;
        }
    }

    fn page_rules(&mut self, ui: &mut egui::Ui, core: &mut Core) {
        ui.horizontal(|ui| {
            heading(ui, "Regeln");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(primary("＋ Regel hinzufügen")).clicked() {
                    core.lib.rules.push(Rule { name: "Neue Regel".into(), enabled: true, ..Default::default() });
                    self.dirty = Some(Instant::now());
                }
            });
        });
        ui.label(RichText::new("Feste Regeln werden nach der KI angewendet und haben Vorrang – z. B. „enthält Kfz-Kennzeichen → Tag Auto“.").color(MUT));
        ui.add_space(8.0);
        let mut changed = false;
        let mut del = None;
        let tags: Vec<String> = core.lib.tags.iter().map(|t| t.name.clone()).collect();
        egui::ScrollArea::vertical().id_salt("rules").auto_shrink([false, false]).show(ui, |ui| {
            if core.lib.rules.is_empty() {
                ui.label(RichText::new("Noch keine Regeln. Ohne Regeln entscheidet allein die KI.").color(MUT));
            }
            for (i, r) in core.lib.rules.iter_mut().enumerate() {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        changed |= ui.checkbox(&mut r.enabled, "").changed();
                        changed |= ui.add(TextEdit::singleline(&mut r.name).font(FontId::proportional(15.0)).desired_width(260.0)).changed();
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button(RichText::new("Löschen").color(RED)).clicked() {
                                del = Some(i);
                            }
                        });
                    });
                    egui::Grid::new(("rule", i)).num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                        field(ui, "Wenn der Text");
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt(("mode", i)).selected_text(r.mode.label()).width(200.0).show_ui(ui, |ui| {
                                for m in [MatchMode::AnyWord, MatchMode::AllWords, MatchMode::Phrase] {
                                    let l = m.label();
                                    changed |= ui.selectable_value(&mut r.mode, m, l).changed();
                                }
                            });
                            changed |= ui.add(TextEdit::singleline(&mut r.words).hint_text("z. B. Kfz Kennzeichen").desired_width(260.0)).changed();
                        });
                        ui.end_row();
                        field(ui, "dann Tags");
                        let mut s = r.add_tags.join(", ");
                        ui.horizontal(|ui| {
                            if ui.add(TextEdit::singleline(&mut s).hint_text("mit Komma getrennt").desired_width(260.0)).changed() {
                                r.add_tags = s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
                                changed = true;
                            }
                            egui::ComboBox::from_id_salt(("rt", i)).selected_text("").width(14.0).show_ui(ui, |ui| {
                                for t in &tags {
                                    if ui.selectable_label(r.add_tags.contains(t), t.as_str()).clicked() && !r.add_tags.contains(t) {
                                        r.add_tags.push(t.clone());
                                        changed = true;
                                    }
                                }
                            });
                        });
                        ui.end_row();
                        field(ui, "Korrespondent");
                        changed |= ui.add(TextEdit::singleline(&mut r.correspondent).hint_text("unverändert").desired_width(260.0)).changed();
                        ui.end_row();
                        field(ui, "Dokumenttyp");
                        changed |= ui.add(TextEdit::singleline(&mut r.doc_type).hint_text("unverändert").desired_width(260.0)).changed();
                        ui.end_row();
                    });
                });
                ui.add_space(8.0);
            }
        });
        if let Some(i) = del {
            core.lib.rules.remove(i);
            changed = true;
        }
        if changed {
            self.dirty = Some(Instant::now());
        }
    }

    fn page_settings(&mut self, ui: &mut egui::Ui, core: &mut Core) {
        ui.horizontal(|ui| {
            heading(ui, "Einstellungen");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(primary("Speichern")).clicked() {
                    match core.save_settings() {
                        Ok(()) if core.is_remote() => self.toast("Wird auf dem Server gespeichert …", false),
                        Ok(()) => self.toast("Einstellungen gespeichert", false),
                        Err(e) => self.toast(format!("Fehler: {e}"), true),
                    }
                }
            });
        });
        let remote_mode = core.is_remote();
        let client = core.remote.as_ref().map(|r| r.client.clone());
        let models = self.model_choices.lock().unwrap().clone();
        if remote_mode {
            ui.label(RichText::new("Diese Einstellungen gelten für den Server – Texterkennung, KI und E-Mail-Abruf laufen dort. Gespeicherte Schlüssel und Passwörter werden als •••••• angezeigt.").color(MUT));
            ui.add_space(4.0);
        }
        egui::ScrollArea::vertical().id_salt("settings").auto_shrink([false, false]).show(ui, |ui| {
            let s = &mut core.settings;
            ui.columns(2, |cols| {
                // left column
                let ui = &mut cols[0];
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    section(ui, "Ablage");
                    egui::Grid::new("g_store").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                        field(ui, "Ablage-Ordner");
                        ui.horizontal(|ui| {
                            ui.label(truncate(&s.storage_dir, 36)).on_hover_text(&s.storage_dir);
                            if remote_mode {
                                ui.label(RichText::new("(auf dem Server)").color(MUT));
                            } else if ui.button("Wählen …").clicked() {
                                self.want_folder = Some("storage");
                            }
                        });
                        ui.end_row();
                        field(ui, "Eingangsordner");
                        ui.horizontal(|ui| {
                            ui.add(TextEdit::singleline(&mut s.inbox_dir).hint_text("z. B. Scan-Ordner").desired_width(200.0));
                            if !remote_mode && ui.button("Wählen …").clicked() {
                                self.want_folder = Some("inbox");
                            }
                        });
                        ui.end_row();
                        field(ui, "");
                        ui.checkbox(&mut s.auto_process, "Neue Dokumente sofort verarbeiten");
                        ui.end_row();
                        field(ui, "");
                        ui.checkbox(&mut s.filing_enabled, "Dateien automatisch einsortieren");
                        ui.end_row();
                        field(ui, "Ablage-Schema");
                        ui.add(TextEdit::singleline(&mut s.filing_template).desired_width(260.0));
                        ui.end_row();
                    });
                    let example = Document {
                        id: 42,
                        title: "Stromrechnung November".into(),
                        created: "2026-11-28".into(),
                        correspondent: "Stadtwerke Nord".into(),
                        doc_type: "Rechnung".into(),
                        tags: vec!["Wohnung".into()],
                        ..Default::default()
                    };
                    ui.label(RichText::new(format!("Beispiel: {}.pdf", render_template(&s.filing_template, &example))).color(ACC).size(12.5));
                    ui.label(RichText::new("Platzhalter: {korrespondent} {typ} {jahr} {monat} {datum} {titel} {tag} {id}").color(MUT).size(12.0));
                    ui.label(RichText::new("Der Ablage-Ordner kann ein Netzlaufwerk sein (z. B. Samba/NFS-Freigabe deines Servers).").color(MUT).size(12.0));
                });
                ui.add_space(10.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    section(ui, "Texterkennung (OCR)");
                    egui::Grid::new("g_ocr").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                        field(ui, "Verfahren");
                        egui::ComboBox::from_id_salt("ocrmode").selected_text(s.ocr_mode.label()).width(260.0).show_ui(ui, |ui| {
                            for m in OcrMode::ALL {
                                ui.selectable_value(&mut s.ocr_mode, m, m.label());
                            }
                        });
                        ui.end_row();
                        match s.ocr_mode {
                            OcrMode::MistralOcr => {
                                field(ui, "OCR-Adresse");
                                ui.add(TextEdit::singleline(&mut s.ocr_url).desired_width(260.0));
                                ui.end_row();
                                field(ui, "OCR-Schlüssel");
                                ui.add(TextEdit::singleline(&mut s.ocr_key).password(true).hint_text("leer = wie KI-Schlüssel").desired_width(260.0));
                                ui.end_row();
                                field(ui, "OCR-Modell");
                                let choices = if s.ocr_url.trim() == models.ocr_url { models.ocr.as_slice() } else { &[] };
                                model_dropdown(ui, "ocr_model", &mut s.ocr_model, choices, "mistral-ocr-latest", "Modell auswählen");
                                ui.end_row();
                            }
                            OcrMode::VisionChat => {
                                field(ui, "Bildmodell");
                                let choices = if s.base_url.trim() == models.base_url { models.vision.as_slice() } else { &[] };
                                model_dropdown(ui, "vision_model", &mut s.vision_model, choices, "", "Modell auswählen");
                                ui.end_row();
                            }
                            OcrMode::Local => {}
                        }
                        field(ui, "");
                        ui.checkbox(&mut s.prefer_text_layer, "Vorhandene PDF-Textebene bevorzugen (spart API-Kosten)");
                        ui.end_row();
                    });
                    let ok = |b: bool| if b { "✔" } else { "✘" };
                    if !remote_mode { ui.label(
                        RichText::new(format!(
                            "Lokal verfügbar: pdftotext {}  ·  pdftoppm {}  ·  tesseract {}",
                            ok(ablage::ai::has_tool("pdftotext")),
                            ok(ablage::ai::has_tool("pdftoppm")),
                            ok(ablage::ai::has_tool("tesseract"))
                        ))
                        .color(MUT)
                        .size(12.0),
                    ); }
                });
                ui.add_space(10.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    section(ui, "E-Mail-Abruf");
                    egui::Grid::new("g_mail").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                        field(ui, "");
                        ui.checkbox(&mut s.mail_enabled, "Postfach regelmäßig abrufen (Anhänge übernehmen)");
                        ui.end_row();
                        field(ui, "IMAP-Server");
                        ui.horizontal(|ui| {
                            ui.add(TextEdit::singleline(&mut s.mail_host).hint_text("imap.example.de").desired_width(180.0));
                            ui.add(egui::DragValue::new(&mut s.mail_port).range(1..=65535));
                        });
                        ui.end_row();
                        field(ui, "Benutzer");
                        ui.add(TextEdit::singleline(&mut s.mail_user).desired_width(260.0));
                        ui.end_row();
                        field(ui, "Passwort");
                        ui.add(TextEdit::singleline(&mut s.mail_pass).password(true).desired_width(260.0));
                        ui.end_row();
                        field(ui, "Ordner");
                        ui.add(TextEdit::singleline(&mut s.mail_folder).desired_width(160.0));
                        ui.end_row();
                        field(ui, "Abstand");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut s.mail_interval_min).range(1..=1440));
                            ui.label("Minuten");
                        });
                        ui.end_row();
                        field(ui, "Ersatzbesitzer");
                        ui.add(TextEdit::singleline(&mut s.mail_owner).hint_text("leer = für alle").desired_width(160.0));
                        ui.end_row();
                    });
                    ui.label(RichText::new("PDF- und Bildanhänge gehen an das Konto mit passender Absenderadresse. E-Mail-Adressen kannst du im Browser unter Familie & Speicher hinterlegen.").color(MUT).size(12.0));
                });

                // right column
                let ui = &mut cols[1];
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    section(ui, "KI-Anbieter");
                    egui::Grid::new("g_ai").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                        field(ui, "Anbieter");
                        let before = s.provider;
                        egui::ComboBox::from_id_salt("prov").selected_text(s.provider.label()).width(260.0).show_ui(ui, |ui| {
                            for p in Provider::ALL {
                                ui.selectable_value(&mut s.provider, p, p.label());
                            }
                        });
                        if before != s.provider {
                            s.base_url = s.provider.default_url().into();
                            s.model = s.provider.default_model().into();
                            if s.provider != Provider::Mistral && s.ocr_mode == OcrMode::MistralOcr {
                                s.ocr_mode = OcrMode::VisionChat;
                            }
                        }
                        ui.end_row();
                        field(ui, "Adresse");
                        ui.add(TextEdit::singleline(&mut s.base_url).desired_width(260.0));
                        ui.end_row();
                        field(ui, "API-Schlüssel");
                        ui.add(TextEdit::singleline(&mut s.api_key).password(true).hint_text("nicht nötig bei Ollama").desired_width(260.0));
                        ui.end_row();
                        field(ui, "Modell");
                        let choices = if s.base_url.trim() == models.base_url { models.chat.as_slice() } else { &[] };
                        model_dropdown(ui, "model", &mut s.model, choices, s.provider.default_model(), "Modell auswählen");
                        ui.end_row();
                        field(ui, "Assistent-Modell");
                        model_dropdown(ui, "chat_model", &mut s.chat_model, choices, "", "Wie Zuordnung");
                        ui.end_row();
                        field(ui, "Sprache");
                        ui.add(TextEdit::singleline(&mut s.language).desired_width(160.0));
                        ui.end_row();
                    });
                    ui.checkbox(&mut s.ai_enabled, "KI ordnet Titel, Datum, Korrespondent, Typ und Tags zu");
                    ui.checkbox(&mut s.allow_new_tags, "KI darf neue Tags anlegen");
                    ui.checkbox(&mut s.allow_new_correspondents, "KI darf neue Korrespondenten anlegen");
                    field(ui, "Zusätzliche Anweisung an die KI");
                    ui.add(
                        TextEdit::multiline(&mut s.extra_prompt)
                            .hint_text("z. B. „Belege von Amazon immer mit Tag Online-Kauf“")
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                    ui.horizontal(|ui| {
                        let loading = self.test_msg.lock().unwrap().as_str() == "Lade Modelle …";
                        let button = ui.add_enabled(!loading, egui::Button::new("Modelle laden"));
                        if remote_mode {
                            button.clone().on_hover_text("Änderungen an Adresse und Schlüssel zuerst speichern.");
                        }
                        if button.clicked() {
                            let settings = s.clone();
                            let msg = self.test_msg.clone();
                            let choices = self.model_choices.clone();
                            *msg.lock().unwrap() = "Lade Modelle …".into();
                            let ctx = ui.ctx().clone();
                            let client = client.clone();
                            std::thread::spawn(move || {
                                let r = match client {
                                    Some(c) => c.get("/api/ai/models").and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string())),
                                    None => Ok(ablage::ai::model_choices(&settings)),
                                };
                                *msg.lock().unwrap() = match r {
                                    Ok(m) => {
                                        let status = if m.errors.is_empty() { "✔ Modellliste geladen".into() } else { format!("✘ {}", m.errors.join(" · ")) };
                                        *choices.lock().unwrap() = m;
                                        status
                                    }
                                    Err(e) => format!("✘ {e}"),
                                };
                                ctx.request_repaint();
                            });
                        }
                        let m = self.test_msg.lock().unwrap().clone();
                        ui.label(RichText::new(m.clone()).color(if m.starts_with('✘') { RED } else { ACC }));
                    });
                    ui.label(
                        RichText::new("Jeder OpenAI-kompatible Endpunkt funktioniert: Mistral, OpenAI, Ollama, LM Studio, vLLM, OpenRouter …")
                            .color(MUT)
                            .size(12.0),
                    );
                });
            });
        });
    }

    fn page_server(&mut self, ui: &mut egui::Ui, core: &mut Core) {
        heading(ui, "Verbindung, Familie & MCP");
        let remote_info = core.remote.as_ref().map(|r| (r.url.clone(), r.user.clone(), r.admin, r.online, r.status.clone(), r.my_token.clone()));
        let server_url = remote_info.as_ref().map(|r| r.0.clone()).unwrap_or_else(|| "http://dein-server:8800".into());
        egui::ScrollArea::vertical().id_salt("server").auto_shrink([false, false]).show(ui, |ui| {
            ui.columns(2, |cols| {
                let ui = &mut cols[0];
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    section(ui, "Server-Verbindung");
                    match &remote_info {
                        Some((url, user, admin, online, status, _)) => {
                            egui::Grid::new("g_conn").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                                field(ui, "Server");
                                ui.label(RichText::new(url).strong());
                                ui.end_row();
                                field(ui, "Angemeldet als");
                                let who = if user.is_empty() { "ohne Benutzerkonto".to_string() } else { user.clone() };
                                ui.label(format!("{who} ({})", if *admin { "Verwalter" } else { "Mitglied" }));
                                ui.end_row();
                                field(ui, "Status");
                                if *online {
                                    ui.label(RichText::new("● verbunden").color(ACC));
                                } else {
                                    ui.label(RichText::new(format!("● {status}")).color(RED));
                                }
                                ui.end_row();
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if ui.add(primary("Im Browser öffnen")).clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(url.clone()));
                                }
                                if ui.button("Trennen / anderes Konto").clicked() {
                                    self.want_disconnect = true;
                                }
                            });
                            ui.label(
                                RichText::new("Dokumente, Texterkennung, KI und E-Mail-Abruf laufen auf dem Server. Diese App zeigt und bearbeitet sie nur.")
                                    .color(MUT)
                                    .size(12.0),
                            );
                        }
                        None => {
                            ui.label(RichText::new("Diese App arbeitet gerade ohne Server mit einem Ordner auf diesem PC.").color(TXT));
                            ui.add_space(4.0);
                            if ui.add(primary("Mit Server verbinden")).clicked() {
                                self.want_disconnect = true;
                            }
                        }
                    }
                });
                ui.add_space(10.0);
                let is_admin = remote_info.as_ref().map(|r| r.2).unwrap_or(true);
                if remote_info.is_some() && is_admin {
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        section(ui, "Familie");
                        ui.label(RichText::new("Jedes Familienmitglied meldet sich mit eigenem Namen an – in dieser App oder im Browser. Dokumente sind für alle sichtbar, außer sie sind privat.").color(MUT));
                        let mut del = None;
                        let mut quota_change: Option<(String, u64)> = None;
                        let default_mb = core.settings.default_quota_mb.max(1);
                        egui::Grid::new("users").num_columns(4).striped(true).spacing([14.0, 6.0]).show(ui, |ui| {
                            for h in ["Name", "Rolle", "Speicher", ""] {
                                ui.label(RichText::new(h).size(12.0).color(MUT));
                            }
                            ui.end_row();
                            for u in core.settings.users.iter() {
                                ui.vertical(|ui| {
                                    let shown = u.shown_name();
                                    let r = ui.label(RichText::new(&shown).strong());
                                    let mut sub = vec![];
                                    if shown != u.name {
                                        sub.push(format!("Anmeldename {}", u.name));
                                    }
                                    if !u.email.is_empty() {
                                        sub.push(u.email.clone());
                                    }
                                    if !sub.is_empty() {
                                        ui.label(RichText::new(sub.join(" · ")).size(11.5).color(MUT));
                                    }
                                    let mut lines = vec![];
                                    for (l, v) in [("Vorname", &u.given_name), ("Nachname", &u.family_name), ("E-Mail", &u.email)] {
                                        if !v.is_empty() {
                                            lines.push(format!("{l}: {v}"));
                                        }
                                    }
                                    for (k, v) in &u.profile {
                                        lines.push(format!("{}: {v}", profile_label(k)));
                                    }
                                    if !u.groups.is_empty() {
                                        lines.push(format!("Gruppen: {}", u.groups.join(", ")));
                                    }
                                    if !lines.is_empty() {
                                        r.on_hover_text(lines.join("\n"));
                                    }
                                });
                                ui.label(if u.admin { "Verwalter" } else if u.reader { "Leser" } else { "Mitglied" });
                                ui.horizontal(|ui| {
                                    let quota = u.quota_bytes(default_mb);
                                    let frac = if quota > 0 { (u.used_bytes as f32 / quota as f32).clamp(0.0, 1.0) } else { 0.0 };
                                    let (bar, _) = ui.allocate_exact_size(Vec2::new(70.0, 6.0), Sense::hover());
                                    ui.painter().rect_filled(bar, 3, LINE);
                                    let mut f = bar;
                                    f.set_width(bar.width() * frac);
                                    ui.painter().rect_filled(f, 3, if frac > 0.9 { ORANGE } else { ACC });
                                    ui.label(RichText::new(format!("{} /", size_text(u.used_bytes))).size(12.0));
                                    let mut q = (if u.quota_mb == 0 { default_mb } else { u.quota_mb }) as f64 / 1024.0;
                                    let r = ui.add(egui::DragValue::new(&mut q).range(0.5..=10_000.0).speed(0.5).suffix(" GB").max_decimals(1));
                                    if r.changed() {
                                        quota_change = Some((u.name.clone(), (q * 1024.0).round() as u64));
                                    }
                                });
                                if ui.small_button("Entfernen").clicked() {
                                    del = Some(u.name.clone());
                                }
                                ui.end_row();
                            }
                        });
                        if let Some((n, mb)) = quota_change {
                            if let Some(u) = core.settings.users.iter_mut().find(|u| u.name == n) {
                                u.quota_mb = mb;
                            }
                            // collect quick drags into one request per person
                            if let Some(r) = core.remote.as_mut() {
                                r.ops.retain(|o| !matches!(o, remote::Op::PutUser(x, _) if *x == n));
                                r.ops.push_back(remote::Op::PutUser(n, serde_json::json!({"quota_mb": mb})));
                            }
                        }
                        ui.horizontal(|ui| {
                            let mut dq = default_mb as f64 / 1024.0;
                            ui.label(RichText::new("Vorgabe für neue Personen:").color(MUT));
                            if ui.add(egui::DragValue::new(&mut dq).range(0.5..=10_000.0).speed(0.5).suffix(" GB").max_decimals(1)).changed() {
                                core.settings.default_quota_mb = (dq * 1024.0).round() as u64;
                                let v = serde_json::json!({"default_quota_mb": core.settings.default_quota_mb});
                                if let Some(r) = core.remote.as_mut() {
                                    r.ops.retain(|o| !matches!(o, remote::Op::PutFamilyDefaults(_)));
                                    r.ops.push_back(remote::Op::PutFamilyDefaults(v));
                                }
                            }
                            let mut p = core.settings.default_private;
                            if ui.checkbox(&mut p, "Neue Dokumente privat").changed() {
                                core.settings.default_private = p;
                                if let Some(r) = core.remote.as_mut() {
                                    r.ops.push_back(remote::Op::PutFamilyDefaults(serde_json::json!({"default_private": p})));
                                }
                            }
                        });
                        if core.settings.users.is_empty() {
                            ui.label(RichText::new("Noch keine Benutzer – der Server ist offen. Leg zuerst dich selbst als Verwalter an.").color(ORANGE).size(12.5));
                        }
                        if let Some(n) = del {
                            core.settings.users.retain(|u| u.name != n);
                            if let Some(r) = core.remote.as_mut() {
                                r.ops.push_back(remote::Op::DelUser(n));
                            }
                        }
                        ui.horizontal(|ui| {
                            ui.add(TextEdit::singleline(&mut self.new_user.0).hint_text("Name").desired_width(110.0));
                            ui.add(TextEdit::singleline(&mut self.new_user.1).hint_text("Passwort").password(true).desired_width(110.0));
                            ui.checkbox(&mut self.new_user.2, "Verwalter");
                            if ui.button("Anlegen").clicked() {
                                let (n, p, a) = self.new_user.clone();
                                if n.trim().is_empty() || p.len() < 6 {
                                    self.toast("Name und Passwort (mind. 6 Zeichen) angeben", true);
                                } else {
                                    let admin = a || core.settings.users.is_empty();
                                    core.settings.users.retain(|u| !u.name.eq_ignore_ascii_case(n.trim()));
                                    core.settings.users.push(User { name: n.trim().to_string(), admin, ..Default::default() });
                                    if let Some(r) = core.remote.as_mut() {
                                        r.ops.push_back(remote::Op::AddUser(n.trim().to_string(), p, admin));
                                    }
                                    self.new_user = (String::new(), String::new(), false);
                                }
                            }
                        });
                    });
                    ui.add_space(10.0);
                }

                let ui = &mut cols[1];
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    section(ui, "MCP – KI-Assistenten");
                    ui.label(RichText::new("Werkzeuge zum Lesen: search_documents, get_document, list_metadata, list_open_documents. Zum Bearbeiten: update_document, tag_documents, set_visibility, create_category, reprocess_document. Löschen ist nicht möglich; Leser dürfen nur lesen. Im Browser gibt es zusätzlich den eingebauten Assistenten.").color(MUT));
                    ui.add_space(4.0);
                    ui.label(RichText::new("MCP-Adresse auf deinem Server:").strong());
                    let key = remote_info.as_ref().map(|r| r.5.clone()).filter(|k| !k.is_empty()).unwrap_or_else(|| "<persönlicher MCP-Schlüssel>".into());
                    code_box(ui, &format!("URL:    {server_url}/mcp\nHeader: Authorization: Bearer {key}"));
                    ui.label(RichText::new("Der Schlüssel gehört zu deinem Konto: der Assistent sieht nur, was du auch siehst.").color(MUT).size(12.0));
                });
                ui.add_space(10.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    section(ui, "Server auf Linux einrichten");
                    ui.label(RichText::new("1. Das Server-Programm „ablage-server“ auf den Linux-Rechner kopieren, z. B. nach /usr/local/bin/\n2. Dich selbst als Verwalter anlegen:").color(TXT));
                    code_box(ui, "ablage-server --add-user Name Passwort --admin");
                    ui.label(RichText::new("3. Als Dienst starten (Datei /etc/systemd/system/ablage.service):").color(TXT));
                    code_box(
                        ui,
                        "[Unit]\nDescription=Ablage Dokumentenarchiv\nAfter=network-online.target\n\n[Service]\nExecStart=/usr/local/bin/ablage-server --storage /srv/ablage --addr 0.0.0.0:8800\nRestart=always\nUser=ablage\n\n[Install]\nWantedBy=multi-user.target",
                    );
                    ui.label(RichText::new("4. In dieser App „Mit Server verbinden“: Adresse http://<server>:8800, Name und Passwort.\n5. Netzlaufwerk: den Ordner /srv/ablage per Samba freigeben.\n6. In deine Website einbinden:").color(TXT));
                    code_box(ui, &format!("<iframe src=\"{server_url}/\" style=\"width:100%;height:800px;border:0\"></iframe>"));
                    ui.label(RichText::new("Für Zugriff von außen einen Reverse-Proxy mit HTTPS (z. B. Caddy oder nginx) davorschalten.").color(MUT).size(12.0));
                });
            });
        });
    }
}

fn code_box(ui: &mut egui::Ui, text: &str) {
    Frame::new().fill(Color32::from_rgb(244, 247, 245)).stroke(Stroke::new(1.0, LINE)).corner_radius(6).inner_margin(Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if ui.small_button("Kopieren").clicked() {
                ui.ctx().copy_text(text.to_string());
            }
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.add(egui::Label::new(RichText::new(text).monospace().size(12.0).color(TXT)).wrap());
            });
        });
    });
}

/// Storage amount in a readable unit: "350 KB", "2,4 MB", "1,2 GB".
fn size_text(b: u64) -> String {
    let f = b as f64;
    let t = if b >= 1_073_741_824 {
        format!("{:.1} GB", f / 1_073_741_824.0)
    } else if b >= 1_048_576 {
        format!("{:.1} MB", f / 1_048_576.0)
    } else if b > 0 {
        format!("{} KB", ((f / 1024.0).round() as u64).max(1))
    } else {
        "0 MB".to_string()
    };
    t.replace('.', ",")
}

/// German label for a detail the sign-in provider shares.
fn profile_label(key: &str) -> String {
    match key {
        "preferred_username" => "Benutzername",
        "nickname" => "Spitzname",
        "middle_name" => "Zweiter Vorname",
        "locale" => "Sprache",
        "zoneinfo" => "Zeitzone",
        "phone_number" => "Telefon",
        "phone_number_verified" => "Telefon bestätigt",
        "email_verified" => "E-Mail bestätigt",
        "address" => "Adresse",
        "birthdate" => "Geburtstag",
        "gender" => "Geschlecht",
        "website" => "Webseite",
        "profile" => "Profilseite",
        "updated_at" => "Zuletzt geändert",
        other => other,
    }
    .to_string()
}
