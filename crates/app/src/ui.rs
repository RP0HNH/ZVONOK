//! Интерфейс ZVONOK (egui). Янтарный терминал по умолчанию, системные шрифты,
//! видимый фокус клавиатуры, состояния читаются не только цветом.

use crate::core::*;
use crate::md;
use crate::strings::*;
use common::{ChatId, UserId};
use eframe::egui;
use egui::{Color32, RichText, Ui};
use parking_lot::Mutex;
use protocol::PresenceStatus;
use std::collections::HashMap;
use std::sync::Arc;

mod art;
mod chat;
mod dialogs;
mod display;
mod glow;
mod navigation;
mod remote;
mod screen;
mod settings;
mod theme;
mod toolbar;
use theme::*;

pub struct ZvonokApp {
    pub tray: crate::tray::Tray,
    remote: remote::Remote,
    effects: display::Effects,
    invitees: std::collections::BTreeSet<UserId>,
    drawer: Option<bool>,
    search_focus: bool,
    search_delay: Option<std::time::Instant>,
    pending_scroll: Option<common::MessageId>,
    last_tab: Option<ChatId>,
    settings_dirty: Option<std::time::Instant>,
    audio_dirty: bool,
    pub core: Arc<Mutex<Core>>,
    pub cmd_tx: crossbeam_channel::Sender<Cmd>,
    avatars: HashMap<u64, egui::TextureHandle>,
    media: crate::media::Feed,
    devices_requested: bool,
    viewer: screen::Viewer,
    screen_tex: Option<egui::TextureHandle>,
    screen_size: (usize, usize),
    mic_dsp: Option<crossbeam_channel::Sender<audio::dsp::DspConfig>>,
    mic_test_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    export_pass: String,
    import_pass: String,
    connect_addr: String,
    new_chat_name: String,
    rename_buf: String,
    delete_confirm_buf: String,
    last_window_save: std::time::Instant,
}

impl ZvonokApp {
    pub fn new(
        core: Arc<Mutex<Core>>,
        cmd_tx: crossbeam_channel::Sender<Cmd>,
        ctx: &egui::Context,
    ) -> Self {
        let wake = ctx.clone();
        core.lock().wake = Some(Arc::new(move || wake.request_repaint()));
        apply_theme(ctx, &core.lock().settings);
        ZvonokApp {
            tray: Default::default(),
            remote: Default::default(),
            effects: display::Effects::default(),
            core,
            cmd_tx,
            invitees: Default::default(),
            drawer: None,
            search_focus: false,
            search_delay: None,
            pending_scroll: None,
            last_tab: None,
            settings_dirty: None,
            audio_dirty: false,
            avatars: HashMap::new(),
            media: Default::default(),
            devices_requested: false,
            viewer: Default::default(),
            screen_tex: None,
            screen_size: (0, 0),
            mic_dsp: None,
            mic_test_stop: None,
            export_pass: String::new(),
            import_pass: String::new(),
            connect_addr: String::new(),
            new_chat_name: String::new(),
            rename_buf: String::new(),
            delete_confirm_buf: String::new(),
            last_window_save: std::time::Instant::now(),
        }
    }

    fn cmd(&self, cmd: Cmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Единый источник данных пользователя для всех компонентов: свой профиль,
    /// иначе таблица users (обновляется при Hello/GetProfile/принятии дружбы).
    fn user_profile(&self, id: UserId) -> (String, String) {
        let c = self.core.lock();
        if id == c.identity.user_id() {
            let p = c.self_profile();
            return (p.login, p.avatar_b64);
        }
        if let Some(p) = c.host.profile_of(id) {
            return (p.login, p.avatar_b64);
        }
        if let Some(f) = c.friends.iter().find(|f| f.profile.user_id == id) {
            return (f.profile.login.clone(), f.profile.avatar_b64.clone());
        }
        (c.host.login_of(id), String::new())
    }

    fn avatar(&mut self, ui: &mut Ui, b64: &str, login: &str, size: f32) -> egui::Response {
        if b64.is_empty() {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
            let letter = login
                .chars()
                .next()
                .unwrap_or('?')
                .to_uppercase()
                .to_string();
            if terminal(ui) {
                let ink = accent(ui);
                ui.painter().rect(
                    rect.shrink(0.5),
                    0.0,
                    ink.gamma_multiply(0.08),
                    egui::Stroke::new(1.0_f32, ink.gamma_multiply(0.55)),
                );
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    letter,
                    egui::FontId::new(size * 0.63, egui::FontFamily::Name("title".into())),
                    ink,
                );
                return resp;
            }
            ui.painter()
                .circle_filled(rect.center(), size / 2.0, avatar_color(login));
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                letter,
                egui::FontId::proportional(size * 0.55),
                Color32::WHITE,
            );
            return resp;
        }
        let key = egui::util::hash(b64);
        if self.avatars.len() > 128 {
            self.avatars.clear();
        }
        let tex: &egui::TextureHandle = self.avatars.entry(key).or_insert_with(|| {
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap_or_default();
            let img = image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .ok()
                .and_then(|mut reader| {
                    let mut limits = image::Limits::default();
                    limits.max_image_width = Some(512);
                    limits.max_image_height = Some(512);
                    reader.limits(limits);
                    reader.decode().ok()
                })
                .map(|i| {
                    i.resize_exact(64, 64, image::imageops::FilterType::Lanczos3)
                        .to_rgba8()
                });
            let color = match img {
                Some(i) => egui::ColorImage::from_rgba_unmultiplied([64, 64], i.as_raw()),
                None => egui::ColorImage::new([1, 1], Color32::GRAY),
            };
            ui.ctx()
                .load_texture(format!("av-{key}"), color, egui::TextureOptions::LINEAR)
        });
        ui.add(
            egui::Image::new(tex)
                .fit_to_exact_size(egui::vec2(size, size))
                .rounding(radius(ui, size / 2.0)),
        )
    }
}

fn status_color(ui: &Ui, status: PresenceStatus, online: bool) -> Color32 {
    if terminal(ui) {
        return match (online, status) {
            (true, PresenceStatus::Online) => accent(ui),
            (true, PresenceStatus::DoNotDisturb) => ui.visuals().error_fg_color,
            _ => ui.visuals().widgets.noninteractive.bg_stroke.color,
        };
    }
    if !online {
        return Color32::GRAY;
    }
    match status {
        PresenceStatus::Online => Color32::from_rgb(80, 200, 120),
        PresenceStatus::DoNotDisturb => Color32::from_rgb(230, 80, 80),
        PresenceStatus::Invisible => Color32::GRAY,
    }
}

fn dialog_size(ctx: &egui::Context, resize: egui::Resize, desired: f32) -> egui::Resize {
    let height = desired.min((ctx.screen_rect().height() - 88.0).max(80.0));
    resize
        .resizable([true, false])
        .min_height(height)
        .max_height(height)
}

fn status_label(status: PresenceStatus, online: bool) -> &'static str {
    if !online {
        return OFFLINE;
    }
    match status {
        PresenceStatus::Online => ONLINE,
        PresenceStatus::DoNotDisturb => DND,
        PresenceStatus::Invisible => INVISIBLE,
    }
}

fn fmt_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%d.%m %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn fmt_timer(d: std::time::Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

impl eframe::App for ZvonokApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tray_update(_frame);
        self.draw(ctx);
    }
}
impl ZvonokApp {
    fn draw(&mut self, ctx: &egui::Context) {
        use std::time::Duration;
        if !self.devices_requested {
            let c = self.core.lock();
            if c.call.active.is_some() || (c.show_settings && c.settings_tab == 2) {
                self.devices_requested = true;
                let shared = self.core.clone();
                std::thread::spawn(move || {
                    let devices = audio::enumerate_devices().unwrap_or_default();
                    let mut core = shared.lock();
                    core.devices = devices;
                    core.repaint();
                });
            }
        }
        let (live, scale) = {
            let mut c = self.core.lock();
            if let (Some(call), Some(e)) = (&c.call.active, &c.engine) {
                let held = parse_key(&c.settings.ptt_key)
                    .is_some_and(|k| ctx.input(|i| i.focused && i.key_down(k)));
                e.shared.mic_muted.store(
                    call.mic_muted || (c.settings.ptt && !held),
                    std::sync::atomic::Ordering::Relaxed,
                );
                c.voice_stats = e.shared.stats();
            }
            (
                c.call.active.is_some()
                    || c.recorder.is_some()
                    || !c.transfers.is_empty()
                    || c.mic_test
                    || c.screen_host.is_some()
                    || c.screen_view.is_some(),
                c.settings.font_scale,
            )
        };
        ctx.set_zoom_factor(scale.clamp(0.8, 1.8));
        if live {
            ctx.request_repaint_after(Duration::from_millis(80));
        } else {
            ctx.request_repaint_after(Duration::from_secs(2));
        }
        let close = ctx.input(|i| i.viewport().close_requested());
        if close || self.last_window_save.elapsed() > Duration::from_secs(2) {
            self.last_window_save = std::time::Instant::now();
            let mut c = self.core.lock();
            ctx.input(|i| {
                let v = i.viewport();
                if !self.viewer.full
                    && !self.media.fullscreen()
                    && v.fullscreen != Some(true)
                    && v.maximized != Some(true)
                    && v.minimized != Some(true)
                {
                    if let Some(r) = v.outer_rect {
                        c.settings.window_pos = Some((r.left() * scale, r.top() * scale));
                    }
                    if let Some(r) = v.inner_rect {
                        c.settings.window_size = Some((r.width() * scale, r.height() * scale));
                    }
                }
            });
            if close {
                self.media.collapse(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if c.chats
                    .values()
                    .any(|v| v.host == c.identity.user_id() || !v.pending.is_empty())
                    || c.call.active.is_some()
                    || c.recorder.is_some()
                    || c.screen_host.is_some()
                {
                    c.exit_dialog = true;
                } else {
                    self.cmd(Cmd::Shutdown);
                }
            }
        }
        let width = ctx.screen_rect().width();
        let chat = {
            let c = self.core.lock();
            if let Some(id) = self.media.expanded_id() {
                let present = c.active.and_then(|cid| c.chats.get(&cid)).is_some_and(|v| {
                    v.messages
                        .iter()
                        .any(|m| m.attachments.iter().any(|a| a.attachment_id == id))
                });
                if !present {
                    self.media.collapse(ctx);
                }
            }
            c.active.filter(|_| c.screen_view.is_none())
        };
        if self.core.lock().desktop.prompt.is_some() {
            self.media.collapse(ctx);
        }
        if self.media.begin(ctx, chat) {
            return;
        }
        self.viewer_shortcuts(ctx);
        let capturing = self
            .core
            .lock()
            .screen_view
            .as_ref()
            .is_some_and(|v| v.capture_input);
        if !capturing && ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::F)) {
            self.open_search();
        }
        if !capturing && ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::N)) {
            self.core.lock().create_dialog = true;
        }
        if !capturing && ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::W)) {
            let mut c = self.core.lock();
            if let Some(id) = c.active {
                c.close_tab(id);
            }
        }
        if capturing && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if let Some(v) = &mut self.core.lock().screen_view {
                v.capture_input = false;
            }
        } else if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.drawer = None;
            let mut c = self.core.lock();
            if c.search.open {
                c.search.open = false;
            } else if c.exit_dialog {
                c.exit_dialog = false;
            } else if c.create_dialog {
                c.create_dialog = false;
                self.invitees.clear();
            } else if c.connect_dialog {
                c.connect_dialog = false;
            } else if c.delete_dialog.is_some() {
                c.delete_dialog = None;
            } else if c.transfer_dialog.is_some() {
                c.transfer_dialog = None;
            } else if c.renaming.is_some() {
                c.renaming = None;
            } else if c.profile_dialog.is_some() {
                c.profile_dialog = None;
            } else if c.second_call_dialog.is_some() {
                c.second_call_dialog = None;
            } else {
                c.show_settings = false;
            }
        }
        if !self.viewer.full {
            self.header(ctx);
            self.bottom_bar(ctx);
            if width >= 940.0 {
                self.drawer = None;
            }
            let (left, right) = {
                let c = self.core.lock();
                (c.show_left, c.show_members)
            };
            if left && width >= 720.0 {
                self.left_panel(ctx);
            }
            if right && width >= 940.0 {
                self.right_panel(ctx);
            }
        }
        egui::CentralPanel::default()
            .frame(if self.viewer.full {
                egui::Frame::none().fill(Color32::BLACK)
            } else {
                surface(ctx, true, 14.0, 10.0)
            })
            .show(ctx, |ui| {
                if !self.viewer.full {
                    self.tabs_bar(ui);
                }
                let active = self.core.lock().active;
                if self.core.lock().screen_view.is_some() {
                    self.screen_view(ui);
                } else if let Some(cid) = active {
                    self.chat_view(ui, cid);
                } else {
                    self.welcome(ui);
                }
                self.last_tab = active;
            });
        if let Some(people) = self.drawer {
            let mut open = true;
            egui::Window::new(if people { FRIENDS } else { CHATS })
                .resize(|resize| dialog_size(ctx, resize, 520.0))
                .vscroll(true)
                .id(egui::Id::new("drawer"))
                .collapsible(false)
                .open(&mut open)
                .default_width(260.0)
                .show(ctx, |ui| {
                    if people {
                        self.people(ui);
                    } else {
                        self.chats(ui);
                    }
                });
            if !open {
                self.drawer = None;
            }
        }
        self.search_panel(ctx);
        self.dialogs(ctx);
        self.remote_windows(ctx);
        self.media.finish();
        let testing = {
            let c = self.core.lock();
            c.mic_test && (!c.show_settings || c.settings_tab != 2)
        };
        if testing {
            self.toggle_mic_test();
        }
        self.toasts(ctx);
        self.effects.paint(ctx, &self.core, live);
        if let Some(t) = self.settings_dirty {
            if t.elapsed() > Duration::from_millis(350) || !self.core.lock().show_settings {
                self.cmd(Cmd::SaveSettings);
                if std::mem::take(&mut self.audio_dirty) {
                    self.cmd(Cmd::RestartAudio);
                }
                self.settings_dirty = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
    }
}

fn parse_key(name: &str) -> Option<egui::Key> {
    use egui::Key;
    Some(match name.to_ascii_uppercase().as_str() {
        "F1" => Key::F1,
        "F2" => Key::F2,
        "F3" => Key::F3,
        "F4" => Key::F4,
        "F5" => Key::F5,
        "F6" => Key::F6,
        "F7" => Key::F7,
        "F8" => Key::F8,
        "F9" => Key::F9,
        "F10" => Key::F10,
        "F11" => Key::F11,
        "F12" => Key::F12,
        "SPACE" => Key::Space,
        "V" => Key::V,
        "B" => Key::B,
        "M" => Key::M,
        "T" => Key::T,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_keyboard_and_idle_sound_settings() {
        let path = std::env::temp_dir().join(format!("zvonok-ui-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            login: "Елена".into(),
            ..Default::default()
        };
        let (shared, backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let cid = ChatId::new();
        let tx = {
            let mut c = shared.lock();
            let me = c.identity.user_id();
            let mut v = ChatView::new_ref(me, String::new());
            v.available = true;
            c.chats.insert(cid, v);
            c.active = Some(cid);
            c.tabs.push(cid);
            c.show_settings = true;
            c.settings_tab = 2;
            c.cmd_tx.clone()
        };
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut draw = |events: Vec<egui::Event>, modifiers: egui::Modifiers| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 560.0),
                )),
                events,
                modifiers,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.draw(ctx));
        };
        for _ in 0..5 {
            draw(vec![], egui::Modifiers::NONE);
        }
        assert!(backend.cmd_rx.is_empty(), "idle settings issued a command");
        let rect = || {
            ctx.memory(|m| m.area_rect(egui::Id::new(SETTINGS)))
                .unwrap()
        };
        let initial = rect();
        let edge = initial.right_center();
        let drag = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        draw(
            vec![egui::Event::PointerMoved(edge), drag(edge, true)],
            egui::Modifiers::NONE,
        );
        for n in 1..=8 {
            draw(
                vec![egui::Event::PointerMoved(
                    edge + egui::vec2(n as f32 * 6.0, 0.0),
                )],
                egui::Modifiers::NONE,
            );
        }
        draw(
            vec![drag(edge + egui::vec2(48.0, 0.0), false)],
            egui::Modifiers::NONE,
        );
        assert!(
            rect().width() > initial.width() + 24.0,
            "{initial:?} {:?}",
            rect()
        );
        assert!(
            (rect().height() - initial.height()).abs() < 2.0,
            "{initial:?} {:?}",
            rect()
        );
        shared.lock().show_settings = false;
        let editor = egui::Id::new(("message", cid));
        ctx.memory_mut(|m| m.request_focus(editor));
        draw(
            vec![egui::Event::Text("Один".into())],
            egui::Modifiers::NONE,
        );
        let key = |modifiers| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        draw(vec![key(egui::Modifiers::SHIFT)], egui::Modifiers::SHIFT);
        draw(
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            egui::Modifiers::NONE,
        );
        assert!(backend.cmd_rx.is_empty());
        assert_eq!(shared.lock().chats[&cid].draft, "Один\n");
        draw(
            vec![egui::Event::Text("Два".into()), key(egui::Modifiers::NONE)],
            egui::Modifiers::NONE,
        );
        assert!(matches!(backend.cmd_rx.try_recv(),Ok(Cmd::Send{body,..}) if body=="Один\nДва"));
        assert!(backend.cmd_rx.is_empty());
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn header_opens_pending_notifications_and_shows_active_call() {
        let path =
            std::env::temp_dir().join(format!("zvonok-notifications-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let (cid, tx) = {
            let mut c = shared.lock();
            let person = protocol::ProfileInfo {
                user_id: UserId([32; 32]),
                login: "Собеседник".into(),
                avatar_b64: String::new(),
                status: PresenceStatus::Online,
            };
            let cid = ChatId::new();
            let me = c.identity.user_id();
            let mut view = ChatView::new_ref(me, String::new());
            view.available = true;
            c.chats.insert(cid, view);
            c.active = Some(cid);
            c.tabs.push(cid);
            c.call_rooms.insert(
                cid,
                protocol::CallRoster {
                    session_id: "test".into(),
                    revision: 1,
                    participants: vec![protocol::CallParticipant {
                        profile: person.clone(),
                        network_key: None,
                        address: None,
                        udp_port: 47900,
                        mic_muted: false,
                        speaking: false,
                    }],
                },
            );
            c.friend_requests.push(person);
            c.invites.push((
                protocol::ChatInfo {
                    deletions: vec![],
                    chat_id: ChatId::new(),
                    creator_id: me,
                    owner_id: me,
                    name: "Другой чат".into(),
                    avatar_b64: String::new(),
                    version: 1,
                    members: vec![],
                    host_user_id: me,
                },
                "token".into(),
            ));
            (cid, c.cmd_tx.clone())
        };
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut render = |events| {
            ctx.run(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000., 650.),
                    )),
                    ..Default::default()
                },
                |ctx| app.draw(ctx),
            )
        };
        let find = |out: &egui::FullOutput, label: &str| {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().trim().contains(label) => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
        };
        let event = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        render(vec![]);
        let main = render(vec![]);
        assert!(find(&main, LIVE_CALL).is_some());
        assert!(find(&main, "Заявки в друзья").is_none());
        let join = find(&main, "ПРИСОЕДИНИТЬСЯ").expect("кнопка входа");
        render(vec![egui::Event::PointerMoved(join), event(join, true)]);
        render(vec![event(join, false)]);
        assert!(matches!(backend.cmd_rx.try_recv(),Ok(Cmd::StartCall(id)) if id==cid));

        let bell = find(&render(vec![]), "\u{e7ed} 2").expect("кнопка уведомлений");
        render(vec![egui::Event::PointerMoved(bell), event(bell, true)]);
        render(vec![event(bell, false)]);
        let menu = render(vec![]);
        assert!(find(&menu, "Заявки в друзья").is_some());
        assert!(find(&menu, "Другой чат").is_some());
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn host_control_hint_and_elevate_button_render() {
        let _desktop = crate::core::tests::DESKTOP.lock();
        if !crate::core::tests::wait_capture() {
            eprintln!("пропущено: захват экрана недоступен (UAC/secure desktop)");
            return;
        }
        let path = std::env::temp_dir().join(format!("zvonok-host-hint-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _enter = rt.enter();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, _backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let handle = ::screen::host::start(::screen::host::HostConfig {
            dest: std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
            key: [5; 32],
            fps: 10,
            bitrate: 1_000_000,
            max_width: 640,
            max_height: 360,
        })
        .unwrap();
        let tx = shared.lock().cmd_tx.clone();
        {
            let mut c = shared.lock();
            c.screen_host = Some(crate::core::screen_session::ScreenHost {
                clipboard: Default::default(),
                mode: protocol::DesktopMode::Full,
                session_id: "s".into(),
                viewers: vec![crate::core::screen_session::ViewerLink {
                    peer: UserId([9; 32]),
                    dest: std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
                }],
                controller: None,
                handle,
                started: std::time::Instant::now(),
            });
            crate::core::screen_session::set_control(&mut c, true);
            c.screen_input_blocked = true;
        }
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut render = || {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280., 700.),
                    )),
                    ..Default::default()
                },
                |ctx| app.draw(ctx),
            )
        };
        let has = |out: &egui::FullOutput, label: &str| {
            out.shapes.iter().any(|s| match &s.shape {
                egui::Shape::Text(t) => t.galley.text().contains(label),
                _ => false,
            })
        };
        let out = render();
        assert!(
            has(&out, "Ctrl+Esc"),
            "подсказка горячей клавиши на раздающей стороне"
        );
        assert!(
            has(&out, "От администратора"),
            "кнопка перезапуска от администратора при блокировке ввода"
        );
        {
            let mut c = shared.lock();
            crate::core::screen_session::set_control(&mut c, false);
        }
        let out = render();
        assert!(!has(&out, "Ctrl+Esc"));
        assert!(!has(&out, "От администратора"));
        crate::core::screen_session::stop_all(&mut shared.lock());
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn screen_view_renders_frame_and_uploads_texture() {
        let path = std::env::temp_dir().join(format!("zvonok-screen-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let handle = ::screen::viewer::start(
            0,
            [7u8; 32],
            64,
            32,
            std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
        )
        .unwrap();
        handle
            .latest
            .lock()
            .unwrap()
            .replace(::screen::decode::DecodedFrame {
                bgra: vec![128u8; 64 * 32 * 4],
                width: 64,
                height: 32,
            });
        let tx = shared.lock().cmd_tx.clone();
        shared.lock().screen_view = Some(crate::core::screen_session::ScreenView {
            session_id: "s".into(),
            peer: UserId([9; 32]),
            handle,
            control_allowed: true,
            mouse_only: false,
            capture_input: false,
            started: std::time::Instant::now(),
        });
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.draw(ctx));
        }
        assert!(
            app.screen_tex.is_some(),
            "кадр должен загрузиться в текстуру"
        );
        assert!(backend.cmd_rx.is_empty());
        shared.lock().screen_view.as_mut().unwrap().capture_input = true;
        let input = egui::RawInput {
            focused: true,
            events: vec![
                egui::Event::PointerMoved(egui::pos2(535., 310.)),
                egui::Event::Text("Я".into()),
            ],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.draw(ctx));
        assert!(backend.cmd_rx.try_iter().any(|cmd|matches!(cmd,Cmd::SendScreenInput(events) if events.iter().any(|event| matches!(event,protocol::InputEvent::Unicode{unit:1071})))));
        for (button, number) in [
            (egui::PointerButton::Primary, 0),
            (egui::PointerButton::Secondary, 1),
        ] {
            let pos = egui::pos2(535., 310.);
            for pressed in [true, false] {
                let input = egui::RawInput {
                    focused: true,
                    events: vec![egui::Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                };
                let _ = ctx.run(input, |ctx| app.draw(ctx));
                let sent: Vec<_> = backend
                    .cmd_rx
                    .try_iter()
                    .filter_map(|cmd| match cmd {
                        Cmd::SendScreenInput(e) => Some(e),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                assert!(sent.iter().any(|e|matches!(*e,protocol::InputEvent::MouseButton{button,down} if button==number && down==pressed)),"button {number}, pressed={pressed}: {sent:?}");
            }
        }
        // A fast click and departure from the canvas in the same repaint.
        let pos = egui::pos2(535., 310.);
        let click = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = ctx.run(
            egui::RawInput {
                focused: true,
                events: vec![click(true), click(false), egui::Event::PointerGone],
                ..Default::default()
            },
            |ctx| app.draw(ctx),
        );
        let sent: Vec<_> = backend
            .cmd_rx
            .try_iter()
            .filter_map(|cmd| match cmd {
                Cmd::SendScreenInput(e) => Some(e),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            matches!(
                sent.as_slice(),
                [
                    protocol::InputEvent::MouseMove { x:x1,y:y1 },
                    protocol::InputEvent::MouseButton {
                        button: 1,
                        down: true
                    },
                    protocol::InputEvent::MouseMove { x:x2,y:y2 },
                    protocol::InputEvent::MouseButton {
                        button: 1,
                        down: false
                    }
                ] if x1==x2 && y1==y2
            ),
            "{sent:?}"
        );
        let _ = ctx.run(
            egui::RawInput {
                focused: true,
                events: vec![egui::Event::PointerMoved(pos)],
                ..Default::default()
            },
            |ctx| app.draw(ctx),
        );
        for (events, file_paste, copy) in [
            (vec![egui::Event::Copy], false, true),
            (vec![egui::Event::Paste("пример".into())], false, false),
            (vec![], true, false),
            (vec![egui::Event::Paste("пример".into())], true, false),
        ] {
            app.tray.file_paste = file_paste;
            let _ = ctx.run(
                egui::RawInput {
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ctx| app.draw(ctx),
            );
            let commands = backend
                .cmd_rx
                .try_iter()
                .filter_map(|cmd| match cmd {
                    Cmd::Clipboard { copy, session, .. } => Some((copy, session)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(commands, vec![(copy, "s".to_owned())]);
        }
        shared.lock().screen_view.as_mut().unwrap().mouse_only = true;
        // A held button must be released even if focus is lost mid-drag.
        for focused in [true, false] {
            let _ = ctx.run(
                egui::RawInput {
                    focused,
                    events: if focused { vec![click(true)] } else { vec![] },
                    ..Default::default()
                },
                |ctx| app.draw(ctx),
            );
            let buttons: Vec<_> = backend
                .cmd_rx
                .try_iter()
                .filter_map(|cmd| match cmd {
                    Cmd::SendScreenInput(e) => Some(e),
                    _ => None,
                })
                .flatten()
                .filter_map(|event| match event {
                    protocol::InputEvent::MouseButton { button, down } => Some((button, down)),
                    _ => None,
                })
                .collect();
            assert_eq!(buttons, vec![(1, focused)]);
        }
        app.tray.file_paste = true;
        let _ = ctx.run(
            egui::RawInput {
                focused: true,
                events: vec![egui::Event::Text("Я".into()), egui::Event::Copy],
                ..Default::default()
            },
            |ctx| app.draw(ctx),
        );
        assert!(backend.cmd_rx.try_iter().all(|cmd| match cmd {
            Cmd::Clipboard { .. } => false,
            Cmd::SendScreenInput(events) => !events.iter().any(|e| matches!(
                e,
                protocol::InputEvent::Unicode { .. } | protocol::InputEvent::Key { .. }
            )),
            _ => true,
        }));
        if let Some(v) = shared.lock().screen_view.take() {
            v.handle.stop();
        }
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn profile_dialog_renders_without_deadlock() {
        let path = std::env::temp_dir().join(format!("zvonok-prof-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let other = UserId([9; 32]);
        shared.lock().profile_dialog = Some(other);
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.draw(ctx));
        }
        assert!(shared.lock().profile_dialog.is_some());
        let _ = backend.cmd_rx.is_empty();
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn switch_palettes_live_and_restore_from_disk() {
        let path = std::env::temp_dir().join(format!("zvonok-theme-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut render = |events| {
            let input = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(650.0, 600.0),
                )),
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.settings_appearance(ui, ctx));
            })
        };
        for (label, id) in [
            ("Фосфор", "green"),
            ("Лёд", "ice"),
            ("Белый", "white"),
            ("Янтарь", "amber"),
            ("Свой цвет", "custom"),
            ("Полосы экрана ЭЛТ", "custom"),
            ("Свечение текста", "custom"),
            ("Помехи", "custom"),
            ("Анимации", "custom"),
            ("ЭФФЕКТЫ ТЕРМИНАЛА", "custom"),
        ] {
            render(vec![]);
            let pos = render(vec![])
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text().trim() == label => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing control {label}"));
            for pressed in [true, false] {
                render(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            assert_eq!(shared.lock().settings.theme, id);
            assert!(terminal_active(&ctx));
            assert!(ctx.style().visuals.dark_mode);
        }
        assert!(!shared.lock().settings.scanlines);
        let fx = shared.lock().settings.effects;
        assert!(!fx.enabled && !fx.glow && !fx.noise && !fx.animate);
        assert!(backend.cmd_rx.is_empty());
        shared.lock().save_settings();
        let saved: Settings =
            toml::from_str(&std::fs::read_to_string(path.join("config.toml")).unwrap()).unwrap();
        assert_eq!(saved, shared.lock().settings);
        let fresh = egui::Context::default();
        apply_theme(&fresh, &saved);
        assert_eq!(
            fresh.style().visuals.hyperlink_color,
            ctx.style().visuals.hyperlink_color
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn art_presets_switch_and_persist() {
        let path = std::env::temp_dir().join(format!("zvonok-art-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut render = |events| {
            let input = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(650.0, 900.0),
                )),
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.settings_appearance(ui, ctx));
            })
        };
        let click = |render: &mut dyn FnMut(Vec<egui::Event>) -> egui::FullOutput, label: &str| {
            render(vec![]);
            let pos = render(vec![])
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text().trim() == label => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing control {label}"));
            for pressed in [true, false] {
                render(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
        };
        assert_eq!(shared.lock().settings.art_preset, "tower");
        click(&mut render, "Антенна");
        assert_eq!(shared.lock().settings.art_preset, "antenna");
        click(&mut render, "Свой рисунок");
        assert_eq!(shared.lock().settings.art_preset, "custom");
        shared.lock().settings.art_custom = "  /\\\n /__\\".into();
        render(vec![]);
        assert!(backend.cmd_rx.is_empty());
        shared.lock().save_settings();
        let saved: Settings =
            toml::from_str(&std::fs::read_to_string(path.join("config.toml")).unwrap()).unwrap();
        assert_eq!(saved.art_preset, "custom");
        assert_eq!(saved.art_custom, "  /\\\n /__\\");
        assert_eq!(art::resolve(&saved), "  /\\\n /__\\");
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn idle_effects_do_not_schedule_frames_or_upload_textures() {
        let path = std::env::temp_dir().join(format!("zvonok-idle-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, _backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut elapsed = 0.0;
        for enabled in [false, true] {
            shared.lock().settings.effects.enabled = enabled;
            for n in 0..15 {
                elapsed += 0.1;
                let input = egui::RawInput {
                    time: Some(elapsed),
                    focused: true,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1200., 760.),
                    )),
                    ..Default::default()
                };
                // egui subtracts one predicted frame from each requested delay.
                let reserve = std::time::Duration::from_secs(2)
                    - std::time::Duration::from_secs_f32(input.predicted_dt);
                let out = ctx.run(input, |ctx| app.draw(ctx));
                if n >= 12 {
                    assert!(out.textures_delta.set.is_empty());
                    assert_eq!(
                        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
                        reserve
                    );
                    let textures = out
                        .shapes
                        .iter()
                        .filter_map(|s| match s.shape.texture_id() {
                            egui::TextureId::User(_) => None,
                            egui::TextureId::Managed(0) => None,
                            other => Some(other),
                        })
                        .collect::<std::collections::HashSet<_>>();
                    // Заставка рисуется galley-текстом (без отдельной текстуры):
                    // при выключенных эффектах управляемых текстур нет, при включённых — три.
                    assert_eq!(textures.len(), if enabled { 3 } else { 0 });
                }
            }
        }
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    #[ignore = "Local CPU timing, run with --release --ignored --nocapture"]
    fn terminal_frame_cost() {
        let path = std::env::temp_dir().join(format!("zvonok-fx-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            login: "Ирина".into(),
            ..Default::default()
        };
        let (shared, _backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut tick = 0;
        for count in [0, 100] {
            if count > 0 {
                let mut c = shared.lock();
                let me = c.identity.user_id();
                let chat_id = ChatId::new();
                let mut view = ChatView::new_ref(me, String::new());
                view.available = true;
                view.messages=Arc::new((1..=count).map(|seq|protocol::Message {
                    message_id:common::MessageId::new(), chat_id,seq,author_id:me,author_login:"Ирина".into(),
                    body_md:format!("Сообщение {seq}. Проверяем видимость текста при работе со списком."),
                    created_utc_ms:seq*1000, edited_utc_ms:None,reply_to:None,attachments:vec![]
                }).collect());
                c.chats.insert(chat_id, view);
                c.active = Some(chat_id);
                c.tabs.push(chat_id);
            }
            for on in [false, true, true, false] {
                shared.lock().settings.effects.enabled = on;
                let mut times = Vec::new();
                let mut vertices = 0;
                let mut batches = 0;
                for frame in 0..1060 {
                    tick += 1;
                    let input = egui::RawInput {
                        time: Some(tick as f64 / 60.0),
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1200.0, 760.0),
                        )),
                        ..Default::default()
                    };
                    let start = std::time::Instant::now();
                    let out = ctx.run(input, |ctx| app.draw(ctx));
                    let primitives = ctx.tessellate(out.shapes, out.pixels_per_point);
                    if frame >= 60 {
                        times.push(start.elapsed().as_nanos());
                        batches = primitives.len();
                        vertices = primitives
                            .iter()
                            .map(|p| match &p.primitive {
                                egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                                _ => 0,
                            })
                            .sum::<usize>();
                    }
                }
                times.sort_unstable();
                println!(
                "messages={count} effects={on}, median={}ns p95={}ns vertices={vertices} batches={batches}",
                times[500], times[950]
            );
            }
        }
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn network_settings_render_idle() {
        let path = std::env::temp_dir().join(format!("zvonok-net-ui-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        {
            let mut c = shared.lock();
            c.show_settings = true;
            c.settings_tab = 3;
        }
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 700.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.draw(ctx));
        }
        assert!(
            backend.cmd_rx.is_empty(),
            "вкладка Сеть не шлёт команды в простое"
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn profile_click_copies_lan_address() {
        if discovery::local_ipv4_addresses().is_empty() {
            return; // нет LAN-интерфейса в среде теста
        }
        let path = std::env::temp_dir().join(format!("zvonok-copy-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 47999,
            discovery: false,
            internet: false,
            login: "Елена".into(),
            ..Default::default()
        };
        let (shared, _backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut render = |events| {
            let input = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 560.0),
                )),
                ..Default::default()
            };
            ctx.run(input, |ctx| app.draw(ctx))
        };
        render(vec![]);
        let pos = render(vec![])
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().trim() == "Елена" => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
            .expect("блок профиля должен быть виден");
        let out = render(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        let _ = out;
        let out = render(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        let copied = out.platform_output.copied_text;
        assert!(
            !copied.is_empty(),
            "клик по профилю должен копировать адрес"
        );
        assert!(copied.ends_with(":47999"), "адрес с портом TCP: {copied}");
        assert!(copied.parse::<std::net::SocketAddr>().is_ok());
        assert!(
            !shared.lock().show_settings,
            "клик больше не открывает настройки"
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn no_classic_themes_in_settings() {
        let path = std::env::temp_dir().join(format!("zvonok-notheme-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, _backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 900.0),
            )),
            ..Default::default()
        };
        let out = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.settings_appearance(ui, ctx));
        });
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().trim().to_string()),
                _ => None,
            })
            .collect();
        for banned in ["Классические темы", "Тёмная", "Светлая"] {
            assert!(
                !texts.iter().any(|t| t == banned),
                "классические темы вырезаны: {banned}"
            );
        }
        assert!(
            texts.iter().any(|t| t.contains("Янтарь")),
            "палитры на месте"
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn left_art_bottom_anchored_to_profile() {
        let path = std::env::temp_dir().join(format!("zvonok-anchor-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, _backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let cid = ChatId::new();
        {
            let mut c = shared.lock();
            let id = c.identity.user_id();
            c.host
                .create_chat(id, common::OpId::new(), cid, "Тест".into(), vec![])
                .unwrap();
            let info = c.host.chat_info(cid).unwrap();
            let v = c
                .chats
                .entry(cid)
                .or_insert_with(|| ChatView::new_ref(id, String::new()));
            v.info = Some(info);
            v.available = true;
            c.open_tab(cid);
        }
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut out = None;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 760.0),
                )),
                ..Default::default()
            };
            out = Some(ctx.run(input, |ctx| app.draw(ctx)));
        }
        let out = out.unwrap();
        let texts: Vec<(egui::Rect, String)> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.rect.translate(t.pos.to_vec2()),
                    t.galley.text().to_string(),
                )),
                _ => None,
            })
            .collect();
        let profile_top = texts
            .iter()
            .find(|(_, t)| t.starts_with("Пользователь"))
            .map(|(r, _)| r.top())
            .expect("блок профиля виден");
        let left_art = texts
            .iter()
            .filter(|(r, t)| {
                r.left() < 300.0 && r.width() <= 230.0 && t.contains('\n') && t.len() > 50
            })
            .map(|(r, _)| *r)
            .next()
            .expect("рисунок в левой панели виден");
        let gap = profile_top - left_art.bottom();
        assert!(
            (0.0..=16.0).contains(&gap),
            "рисунок прижат к блоку профиля, зазор {gap}px"
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn format_menu_without_dictation() {
        let path = std::env::temp_dir().join(format!("zvonok-menu-{}", uuid::Uuid::new_v4()));
        let identity = Arc::new(crypto::Identity::load_or_create(&path).unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let settings = Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        let (shared, _backend) = build_core(
            path.clone(),
            identity,
            storage::Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap();
        let cid = ChatId::new();
        {
            let mut c = shared.lock();
            let id = c.identity.user_id();
            c.host
                .create_chat(id, common::OpId::new(), cid, "Тест".into(), vec![])
                .unwrap();
            let info = c.host.chat_info(cid).unwrap();
            let v = c
                .chats
                .entry(cid)
                .or_insert_with(|| ChatView::new_ref(id, String::new()));
            v.info = Some(info);
            v.available = true;
            v.messages = Arc::new(vec![protocol::Message {
                message_id: common::MessageId::new(),
                chat_id: cid,
                seq: 1,
                author_id: id,
                author_login: "Автор".into(),
                body_md: "~~~\nстрока 1\nстрока 2\n~~~\n\n| А | Б |\n| --- | --- |\n| 1 | 2 |"
                    .into(),
                reply_to: None,
                created_utc_ms: 0,
                edited_utc_ms: None,
                attachments: vec![],
            }]);
            v.draft = "до слова после".into();
            c.open_tab(cid);
        }
        let tx = shared.lock().cmd_tx.clone();
        let ctx = egui::Context::default();
        let mut app = ZvonokApp::new(shared.clone(), tx, &ctx);
        let mut render = |events| {
            let input = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 760.0),
                )),
                ..Default::default()
            };
            ctx.run(input, |ctx| app.draw(ctx))
        };
        render(vec![]);
        let locate = |out: &egui::FullOutput, label: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text().trim() == label => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let click = |pos, pressed| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let copy = locate(&render(vec![]), COPY_CODE);
        render(click(copy, true));
        assert_eq!(
            render(click(copy, false)).platform_output.copied_text,
            "строка 1\nстрока 2\n"
        );
        let editor = egui::Id::new(("message", cid));
        let mut state = egui::TextEdit::load_state(&ctx, editor).unwrap();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(3),
                egui::text::CCursor::new(8),
            )));
        state.store(&ctx, editor);
        let pos = render(vec![])
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().trim() == "Aa" => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
            .expect("кнопка меню форматирования видна");
        for pressed in [true, false] {
            render(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        let out = render(vec![]);
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().trim().to_string()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t == "Полужирный"), "меню открылось");
        let bold = locate(&out, "Полужирный");
        render(click(bold, true));
        render(click(bold, false));
        assert_eq!(shared.lock().chats[&cid].draft, "до **слова** после");
        assert!(
            !texts.iter().any(|t| t.contains("Диктовка")),
            "неработающая диктовка убрана из меню"
        );
        let _ = std::fs::remove_dir_all(path);
    }
}
