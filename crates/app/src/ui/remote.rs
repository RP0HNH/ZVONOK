use super::*;
use protocol::DesktopMode::{self, *};
const PROFILES: [DesktopMode; 3] = [View, Mouse, Full];
fn name(mode: DesktopMode) -> &'static str {
    match mode {
        View => "Просмотр",
        Mouse => "Только мышь",
        Full => "Полный доступ",
    }
}
fn permissions(mode: DesktopMode) -> &'static str {
    match mode {
        View => "Виден экран. Ввод отключён.",
        Mouse => "Просмотр и мышь без клавиатуры.",
        Full => "Экран, мышь, клавиатура и буфер обмена (текст, изображения и файлы).",
    }
}
fn choices(ui: &mut Ui, mode: &mut DesktopMode) {
    ui.horizontal_wrapped(|ui| {
        for item in PROFILES {
            ui.selectable_value(mode, item, name(item));
        }
    });
    ui.weak(permissions(*mode));
}
pub(super) struct Remote {
    pub peer: Option<UserId>,
    mode: DesktopMode,
    pass: String,
    settings_mode: DesktopMode,
    new_pass: String,
    confirm: String,
    displays: Vec<String>,
}
impl Default for Remote {
    fn default() -> Self {
        Self {
            peer: None,
            mode: View,
            pass: String::new(),
            settings_mode: View,
            new_pass: String::new(),
            confirm: String::new(),
            displays: Vec::new(),
        }
    }
}
fn password(ui: &mut Ui, text: &mut String, hint: &str) {
    ui.add(
        egui::TextEdit::singleline(text)
            .password(true)
            .hint_text(hint)
            .char_limit(128)
            .desired_width(310.),
    );
}
impl ZvonokApp {
    pub(super) fn remote_settings(&mut self, ui: &mut Ui) {
        ui.collapsing("Общий буфер обмена", |ui| {
            let mut c = self.core.lock();
            let p = &mut c.settings.clip_policy;
            let previous = *p;
            ui.checkbox(&mut p.enabled, "Разрешить при полном управлении");
            ui.add_enabled_ui(p.enabled, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut p.text, "Текст");
                    ui.checkbox(&mut p.images, "Изображения");
                    ui.checkbox(&mut p.files, "Файлы");
                });
                ui.checkbox(&mut p.send, "Отправлять с этого ПК");
                ui.checkbox(&mut p.receive, "Принимать на этот ПК");
            });
            if *p != previous {
                c.clipboard.cancelled = true;
                if let Some(h) = c.screen_host.as_mut() {
                    h.clipboard = Default::default();
                }
            }
        });
        ui.collapsing("Видео • источник и качество", |ui| {
            if ui.button("Найти мониторы").clicked() {
                match ::screen::capture::Capture::monitors() {
                    Ok(names) => self.remote.displays = names,
                    Err(e) => self.core.lock().toast(e.to_string(), ToastKind::Error),
                }
            }
            let mut c = self.core.lock();
            let video = &mut c.settings.video;
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut video.monitor, String::new(), "Основной");
                for name in &self.remote.displays {
                    ui.selectable_value(&mut video.monitor, name.clone(), name);
                }
            });
            if !video.monitor.is_empty() {
                ui.label(&video.monitor);
            }
            ui.horizontal_wrapped(|ui| {
                for (i, label) in [
                    "Авто",
                    "Экономичный",
                    "Сбалансированный",
                    "Игровой",
                    "Высокое качество",
                    "Максимальный",
                    "Вручную",
                ]
                .iter()
                .enumerate()
                {
                    ui.selectable_value(&mut video.preset, i, *label);
                }
            });
            if video.preset == 6 {
                ui.add(egui::Slider::new(&mut video.height, 360..=2160).text("Высота"));
                ui.add(egui::Slider::new(&mut video.fps, 15..=120).text("Кадров/с"));
                ui.add(egui::Slider::new(&mut video.mbps, 1..=80).text("Мбит/с"));
            }
            let (w, h, f, b) = video.limits();
            ui.weak(format!(
                "Пределы следующего показа • {w}×{h} • {f} к/с • {} Мбит/с",
                b / 1_000_000
            ));
            ui.checkbox(&mut video.hevc, "Разрешить HEVC для одного зрителя");
            ui.checkbox(&mut video.adaptive, "Адаптировать битрейт");
            if let Some(host) = &c.screen_host {
                let s = host.handle.stats.lock().unwrap();
                ui.label(format!(
                    "{} • {}×{} • {:.1} к/с • {:.0} кбит/с • NV12 на {}",
                    s.encoder,
                    s.width,
                    s.height,
                    s.fps,
                    s.kbps,
                    if s.gpu_conversion { "GPU" } else { "CPU" }
                ));
            }
        });
        ui.separator();
        ui.strong("Доступ по паролю");
        ui.label("Только для друзей. После проверки пароля сеанс начнётся через 10 секунд, если вы его не отмените.");
        ui.add_space(8.);
        let remote = &mut self.remote;
        let old = remote.settings_mode;
        choices(ui, &mut remote.settings_mode);
        if remote.settings_mode != old {
            remote.new_pass.clear();
            remote.confirm.clear();
        }
        let mode = remote.settings_mode;
        let c = self.core.lock();
        let enabled = !c.settings.desktop_passwords[mode as usize].is_empty();
        let busy = desktop::busy(&c);
        drop(c);
        ui.separator();
        ui.strong(if mode == Full {
            "Мастер-пароль полного доступа"
        } else {
            "Пароль профиля"
        });
        ui.label(if enabled {
            "Вход по паролю включён"
        } else {
            "Требуется подтверждение владельца"
        });
        if busy {
            ui.weak("Завершите сеанс или запрос для смены пароля.");
            return;
        }
        password(ui, &mut remote.new_pass, "Новый пароль · от 12 символов");
        password(ui, &mut remote.confirm, "Повторите пароль");
        let valid =
            remote.new_pass.trim().chars().count() >= 12 && remote.new_pass == remote.confirm;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(valid, egui::Button::new("Сохранить пароль"))
                .clicked()
            {
                remote.confirm.clear();
                let _ = self.cmd_tx.send(Cmd::DesktopPassword(
                    mode,
                    std::mem::take(&mut remote.new_pass),
                ));
            }
            if enabled && ui.button("Отключить вход по паролю").clicked() {
                remote.new_pass.clear();
                remote.confirm.clear();
                let _ = self.cmd_tx.send(Cmd::DesktopPassword(mode, String::new()));
            }
        });
    }
    pub(super) fn remote_windows(&mut self, ctx: &egui::Context) {
        let (prompt, outgoing, settings) = {
            let c = self.core.lock();
            (
                c.desktop.prompt.clone(),
                c.desktop.outgoing.clone(),
                c.show_settings && c.settings_tab == 5,
            )
        };
        if !settings {
            self.remote.new_pass.clear();
            self.remote.confirm.clear();
        }
        if let Some(peer) = self.remote.peer {
            let login = self.user_profile(peer).0;
            let mut open = true;
            egui::Window::new("Удалённый рабочий стол")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.strong(format!("{} · {}", login, peer.short()));
                    choices(ui, &mut self.remote.mode);
                    ui.separator();
                    if ui.button("Запросить доступ у друга").clicked() {
                        self.cmd(Cmd::DesktopConnect(peer, self.remote.mode, None));
                        self.remote.peer = None;
                    }
                    ui.add_space(6.);
                    password(ui, &mut self.remote.pass, "Пароль выбранного профиля");
                    if ui
                        .add_enabled(
                            !self.remote.pass.is_empty(),
                            egui::Button::new("Подключиться по паролю"),
                        )
                        .clicked()
                    {
                        let pass = std::mem::take(&mut self.remote.pass);
                        self.cmd(Cmd::DesktopConnect(peer, self.remote.mode, Some(pass)));
                        self.remote.peer = None;
                    }
                });
            if !open || self.remote.peer.is_none() {
                self.remote.peer = None;
                self.remote.pass.clear();
            }
        }
        let incoming = prompt.is_some();
        let Some(p) = prompt.or(outgoing) else { return };
        let login = self.user_profile(p.peer).0;
        let left = p
            .until
            .saturating_duration_since(std::time::Instant::now())
            .as_secs_f32();
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        egui::Window::new(if p.control {
            "Запрос управления"
        } else if incoming {
            "Доступ к вашему экрану"
        } else {
            "Ожидание подключения"
        })
        .id(egui::Id::new(("remote", &p.id)))
        .anchor(egui::Align2::CENTER_CENTER, [0., 0.])
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            ui.strong(format!("{} · {}", login, p.peer.short()));
            ui.label(format!("{} · {}", name(p.mode), permissions(p.mode)));
            let seconds = if !incoming {
                45.
            } else if p.automatic {
                10.
            } else {
                30.
            };
            let text = if !incoming {
                "Ожидание ответа"
            } else if p.automatic {
                "Пароль верен. Автоподключение"
            } else {
                "Автоматический отказ"
            };
            ui.add(
                egui::ProgressBar::new((left / seconds).min(1.))
                    .text(format!("{text} · {:.0} с", left.ceil())),
            );
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(if incoming {
                        "Отклонить"
                    } else {
                        "Отменить"
                    })
                    .clicked()
                {
                    self.cmd(if incoming {
                        Cmd::DesktopDecide(p.id.clone(), None)
                    } else {
                        Cmd::DesktopCancel
                    });
                }
                if incoming {
                    if !p.control
                        && !p.automatic
                        && p.mode != View
                        && ui.button("Только просмотр").clicked()
                    {
                        self.cmd(Cmd::DesktopDecide(p.id.clone(), Some(View)));
                    }
                    if ui.button("Разрешить").clicked() {
                        self.cmd(Cmd::DesktopDecide(p.id.clone(), Some(p.mode)));
                    }
                }
            });
        });
    }
}
