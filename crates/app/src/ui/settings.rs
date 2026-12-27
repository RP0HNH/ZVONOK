use super::*;
impl ZvonokApp {
    pub(super) fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.core.lock().show_settings;
        if !open {
            return;
        }
        let previous = self.core.lock().settings.clone();
        let mut tab = self.core.lock().settings_tab;
        // egui 0.29 includes the title spacing in both dimensions on side drags.
        // Keep the last content height during that drag, leaving top/bottom handles free.
        let height_id = egui::Id::new("settings-content-height");
        let mut maximum = (ctx.screen_rect().height() - 88.0).max(170.0);
        let rect = ctx.memory(|m| m.area_rect(egui::Id::new(SETTINGS)));
        let pointer = ctx.input(|i| i.pointer.press_origin());
        if let (Some(rect), Some(pos)) = (rect, pointer) {
            if pos.y > rect.top() + 10.0 && pos.y < rect.bottom() - 10.0 {
                if let Some(height) = ctx.data(|d| d.get_temp::<f32>(height_id)) {
                    maximum = maximum.min(height);
                }
            }
        }
        egui::Window::new(SETTINGS)
            .open(&mut open)
            .default_width((ctx.screen_rect().width() - 60.0).clamp(280.0, 510.0))
            .default_pos(
                ctx.screen_rect().center()
                    - egui::vec2(
                        (ctx.screen_rect().width() * 0.5 - 12.0).min(274.0),
                        (ctx.screen_rect().height() * 0.5 - 12.0).min(236.0),
                    ),
            )
            .default_height(420.0)
            .collapsible(false)
            .max_height(maximum)
            .show(ctx, |ui| {
                ctx.data_mut(|d| d.insert_temp(height_id, ui.available_height()));
                ui.horizontal_wrapped(|ui| {
                    for (i, name) in [
                        PROFILE,
                        APPEARANCE,
                        SOUND_TAB,
                        NETWORK,
                        STORAGE_TAB,
                        "Доступ",
                    ]
                    .iter()
                    .enumerate()
                    {
                        if ui.selectable_label(tab == i, *name).clicked() {
                            tab = i;
                        }
                    }
                });
                ui.separator();
                let area = egui::ScrollArea::vertical()
                    .id_salt(("settings", tab))
                    .auto_shrink([false, false]);
                // Демо-скриншоты (feature shots): показать секцию обработки
                // микрофона без ручного скролла.
                #[cfg(feature = "shots")]
                let area = area.vertical_scroll_offset(560.0);
                area.show(ui, |ui| match tab {
                    0 => self.settings_profile(ui),
                    1 => self.settings_appearance(ui, ctx),
                    2 => self.settings_sound(ui),
                    3 => self.settings_network(ui),
                    5 => self.remote_settings(ui),
                    _ => self.settings_storage(ui),
                });
            });
        let mut c = self.core.lock();
        c.show_settings = open;
        c.settings_tab = tab;
        if previous != c.settings {
            self.settings_dirty = Some(std::time::Instant::now());
            let s = &c.settings;
            self.audio_dirty |= previous.input_device != s.input_device
                || previous.output_device != s.output_device
                || previous.mode != s.mode
                || previous.frame_ms != s.frame_ms
                || previous.codec != s.codec
                || previous.bitrate != s.bitrate
                || previous.vad != s.vad
                || previous.vad_sensitivity != s.vad_sensitivity
                || previous.ptt != s.ptt;
            if tab == 2 {
                if let Some(engine) = &c.engine {
                    engine.update_dsp(s.dsp_config());
                }
            }
            if let Some(recorder) = &c.recorder {
                recorder.update_dsp(c.settings.dsp_config());
            }
            if c.mic_test && tab == 2 {
                if previous.input_device != c.settings.input_device
                    || previous.output_device != c.settings.output_device
                {
                    drop(c);
                    self.toggle_mic_test();
                    self.toggle_mic_test();
                } else if let Some(sender) = &self.mic_dsp {
                    let _ = sender.send(c.settings.dsp_config());
                }
            }
        }
    }

    pub(super) fn settings_profile(&mut self, ui: &mut Ui) {
        let mut start = self.tray.startup;
        if ui
            .checkbox(&mut start, "Запускать вместе с системой")
            .on_hover_text("При входе в Windows ZVONOK останется активным в трее")
            .changed()
        {
            let mut c = self.core.lock();
            if crate::tray::startup(&c.data_dir, Some(start)) {
                self.tray.startup = start;
            } else {
                c.toast("Windows не удалось изменить автозапуск", ToastKind::Error);
            }
        }
        ui.separator();
        {
            let mut c = self.core.lock();
            ui.label("Логин");
            ui.add(
                egui::TextEdit::singleline(&mut c.settings.login)
                    .char_limit(common::limits::MAX_LOGIN_CHARS),
            );
            ui.label("Статус");
            egui::ComboBox::from_id_salt("status")
                .selected_text(match c.settings.status.as_str() {
                    "DoNotDisturb" => DND,
                    "Invisible" => INVISIBLE,
                    _ => ONLINE,
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.settings.status, "Online".into(), ONLINE);
                    ui.selectable_value(&mut c.settings.status, "DoNotDisturb".into(), DND);
                    ui.selectable_value(&mut c.settings.status, "Invisible".into(), INVISIBLE);
                });
            let id = c.identity.user_id();
            ui.label(format!("ID: {}", id.to_hex()));
            if ui.button(COPY_ID).clicked() {
                ui.ctx().copy_text(id.to_hex());
            }
        }
        if ui.button("Выбрать аватар (PNG/JPEG)").clicked() {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("Изображения", &["png", "jpg", "jpeg"])
                .pick_file()
            {
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        let small = img.resize_exact(64, 64, image::imageops::FilterType::Lanczos3);
                        let mut png = Vec::new();
                        if small
                            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                            .is_ok()
                        {
                            use base64::Engine;
                            let mut c = self.core.lock();
                            c.settings.avatar_b64 =
                                base64::engine::general_purpose::STANDARD.encode(png);
                        }
                    }
                }
            }
        }
        ui.separator();
        ui.label(EXPORT_PROFILE);
        ui.horizontal(|ui| {
            ui.label("Парольная фраза:");
            ui.add(egui::TextEdit::singleline(&mut self.export_pass).password(true));
            if ui.button("Экспорт…").clicked() && !self.export_pass.is_empty() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name("zvonok-profile.zvx")
                    .save_file()
                {
                    self.cmd(Cmd::ExportProfile {
                        passphrase: self.export_pass.clone(),
                        path,
                    });
                }
            }
        });
        ui.label(IMPORT_PROFILE);
        ui.horizontal(|ui| {
            ui.label("Парольная фраза:");
            ui.add(egui::TextEdit::singleline(&mut self.import_pass).password(true));
            if ui.button("Импорт…").clicked() && !self.import_pass.is_empty() {
                if let Some(path) = rfd::FileDialog::new().pick_file() {
                    self.cmd(Cmd::ImportProfile {
                        passphrase: self.import_pass.clone(),
                        path,
                    });
                }
            }
        });
    }

    pub(super) fn settings_appearance(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let mut c = self.core.lock();
        let s = &mut c.settings;
        let old = (s.theme.clone(), s.custom_color);
        if terminal(ui) {
            ui.horizontal(|ui| display::heading(ui, "Цветовая гамма", 1.0));
        } else {
            ui.label(title("Цветовая гамма", 19.0));
        }
        ui.horizontal_wrapped(|ui| {
            for (id, label, [r, g, b]) in PRESETS {
                let selected = s.theme == id;
                let color = Color32::from_rgb(r, g, b);
                let text = if selected {
                    format!("\u{e73e} {label}")
                } else {
                    format!("  {label}")
                };
                let button = egui::Button::new(RichText::new(text).color(if selected {
                    Color32::BLACK
                } else {
                    color
                }))
                .fill(if selected {
                    color
                } else {
                    Color32::from_rgb(12, 16, 14)
                })
                .stroke(egui::Stroke::new(
                    if selected { 2.0_f32 } else { 1.0 },
                    color,
                ));
                let response = ui.add(button);
                if response.hovered() || response.has_focus() {
                    ui.painter().rect_stroke(
                        response.rect.expand(2.0),
                        radius(ui, 8.0),
                        egui::Stroke::new(1.0_f32, ui.visuals().text_color()),
                    );
                }
                if response.clicked() {
                    s.theme = id.into();
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let changed = ui
                .color_edit_button_srgb(&mut s.custom_color)
                .on_hover_text("Выбрать цвет терминала")
                .changed();
            if ui
                .selectable_label(s.theme == "custom", "Свой цвет")
                .clicked()
                || changed
            {
                s.theme = "custom".into();
            }
            ui.label(muted(ui, "Тёмные оттенки автоматически осветляются.").small());
        });
        if s.theme != old.0 || s.custom_color != old.1 {
            apply_theme(ctx, s);
            ctx.request_repaint();
        }
        ui.separator();
        effects_controls(ui, &mut s.effects, &mut s.scanlines);
        ui.separator();
        ui.horizontal(|ui| display::heading(ui, "Символьная заставка", 1.0));
        ui.horizontal_wrapped(|ui| {
            for (id, label, _) in art::ART_PRESETS {
                ui.selectable_value(&mut s.art_preset, id.into(), label);
            }
            ui.selectable_value(&mut s.art_preset, "custom".into(), "Свой рисунок");
        });
        if s.art_preset == "custom" {
            ui.label(muted(
                ui,
                "Только символы: до 120 строк, до 200 колонок. Рисунок целиком вписывается в отведённую область (масштабируется, не обрезается). Пустой рисунок заменяется пресетом «Радиовышка».",
            ).small());
            ui.add(
                egui::TextEdit::multiline(&mut s.art_custom)
                    .font(egui::TextStyle::Monospace)
                    .desired_rows(8)
                    .desired_width(f32::INFINITY)
                    .char_limit(4200)
                    .hint_text("Например:\n   /\\\n  /__\\\n  |  |"),
            );
        }
        {
            let preview = art::resolve(s);
            let width = ui.available_width().min(340.0);
            ui.vertical_centered(|ui| art::render(ui, &preview, width, 240.0));
        }
        ui.separator();
        ui.add(egui::Slider::new(&mut c.settings.font_scale, 0.8..=1.8).text("Масштаб интерфейса"));
        ui.checkbox(&mut c.settings.compact, "Компактный режим");
        ui.checkbox(&mut c.settings.notifications, "Уведомления");
        ui.label("Сторона панели чатов");
        ui.horizontal(|ui| {
            if ui
                .selectable_label(c.settings.panel_side == "left", "Слева")
                .clicked()
            {
                c.settings.panel_side = "left".into();
            }
            if ui
                .selectable_label(c.settings.panel_side == "right", "Справа")
                .clicked()
            {
                c.settings.panel_side = "right".into();
            }
        });
        drop(c);
    }

    pub(super) fn settings_sound(&mut self, ui: &mut Ui) {
        if ui.button("Обновить список устройств").clicked() {
            let core = self.core.clone();
            std::thread::spawn(move || {
                let result = audio::enumerate_devices();
                let mut c = core.lock();
                match result {
                    Ok(devices) => c.devices = devices,
                    Err(e) => c.toast(format!("Ошибка устройств: {e}"), ToastKind::Error),
                }
            });
        }
        let mut c = self.core.lock();
        let devices = c.devices.clone();
        for (input, label) in [(true, "Микрофон"), (false, "Вывод")] {
            ui.label(label);
            let selected = if input {
                &mut c.settings.input_device
            } else {
                &mut c.settings.output_device
            };
            let current = devices
                .iter()
                .find(|d| d.is_input == input && Some(&d.id) == selected.as_ref())
                .map_or("По умолчанию", |d| d.name.as_str());
            egui::ComboBox::from_id_salt(label)
                .selected_text(current)
                .width(ui.available_width())
                .truncate()
                .show_ui(ui, |ui| {
                    ui.selectable_value(selected, None, "По умолчанию");
                    for d in devices.iter().filter(|d| d.is_input == input) {
                        ui.selectable_value(selected, Some(d.id.clone()), &d.name);
                    }
                });
        }
        ui.label("Режим задержки");
        ui.horizontal(|ui| {
            for (m, label) in [
                ("ull", "Ultra Low Latency"),
                ("gaming", "Gaming"),
                ("quality", "Quality"),
            ] {
                if ui.selectable_label(c.settings.mode == m, label).clicked() {
                    c.settings.mode = m.into();
                }
            }
        });
        ui.label("Кадр");
        ui.horizontal(|ui| {
            for ms in [5u32, 10] {
                if ui
                    .selectable_label(c.settings.frame_ms == ms, format!("{ms} мс"))
                    .clicked()
                {
                    c.settings.frame_ms = ms;
                }
            }
        });
        ui.label("Кодек");
        ui.horizontal(|ui| {
            if ui
                .selectable_label(c.settings.codec == "opus", "Opus")
                .clicked()
            {
                c.settings.codec = "opus".into();
            }
            if ui
                .selectable_label(c.settings.codec == "pcm", "PCM (без сжатия, LAN)")
                .clicked()
            {
                c.settings.codec = "pcm".into();
            }
        });
        ui.add(egui::Slider::new(&mut c.settings.bitrate, 16_000..=128_000).text("Битрейт Opus"));
        ui.checkbox(&mut c.settings.vad, "Голосовая активация");
        ui.add(
            egui::Slider::new(&mut c.settings.vad_sensitivity, 0.001..=0.1)
                .text("Чувствительность")
                .logarithmic(true),
        );
        ui.checkbox(&mut c.settings.ptt, "Push-to-Talk");
        ui.horizontal(|ui| {
            ui.label("Клавиша PTT:");
            egui::ComboBox::from_id_salt("ptt")
                .selected_text(&c.settings.ptt_key)
                .show_ui(ui, |ui| {
                    for key in [
                        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
                        "Space", "V", "B", "M", "T",
                    ] {
                        ui.selectable_value(&mut c.settings.ptt_key, key.into(), key);
                    }
                });
        });
        ui.separator();
        ui.label(title("Обработка микрофона", 16.0));
        ui.checkbox(
            &mut c.settings.noise_suppress,
            "Шумоподавление (RNNoise, как RTX Voice)",
        );
        ui.add_enabled(
            c.settings.noise_suppress,
            egui::Slider::new(&mut c.settings.noise_strength, 0.0..=1.0)
                .text("Сила шумоподавления"),
        );
        ui.checkbox(
            &mut c.settings.noise_gate,
            "Обрезать шум ниже порога (шумовой гейт)",
        )
        .on_hover_text(
            "Ниже порога микрофон передаёт тишину — белый шум обрезается. \
             Ползунок чувствительности сдвигает порог.",
        );
        ui.add_enabled(
            c.settings.noise_gate,
            egui::Slider::new(&mut c.settings.gate_sensitivity, 0.0..=1.0)
                .text("Чувствительность (порог шума)"),
        )
        .on_hover_text(
            "Правее — чувствительнее: проходят тихие звуки. \
             Левее — порог выше: обрезается больше шума.",
        );
        {
            let level = if let Some(e) = &c.engine {
                e.shared.mic_rms()
            } else {
                f32::from_bits(c.mic_test_rms.load(std::sync::atomic::Ordering::Relaxed))
            };
            let th = c.settings.gate_threshold();
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width().min(280.0), 10.0),
                egui::Sense::hover(),
            );
            let frac = |v: f32| ((v.max(0.0001).log10() + 4.0) / 4.0).clamp(0.0, 1.0);
            ui.painter()
                .rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    rect.min,
                    egui::vec2(rect.width() * frac(level), rect.height()),
                ),
                2.0,
                accent(ui).gamma_multiply(0.7),
            );
            if th > 0.0 {
                let x = rect.left() + rect.width() * frac(th);
                ui.painter().vline(
                    x,
                    rect.y_range(),
                    egui::Stroke::new(2.0_f32, ui.visuals().warn_fg_color),
                );
            }
            ui.weak(
                "Полоса — уровень микрофона, черта — порог: всё ниже обрезается. \
                 Включите тест микрофона, чтобы поставить порог выше шума.",
            );
            if c.engine.is_some() || c.mic_test {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        ui.add(egui::Slider::new(&mut c.settings.boost_db, 0.0..=24.0).text("Буст микрофона, дБ"));
        ui.horizontal(|ui| {
            ui.label("Эффект голоса:");
            let cur = audio::dsp::VoiceEffect::from_name(&c.settings.voice_effect);
            egui::ComboBox::from_id_salt("voice_effect")
                .selected_text(cur.label())
                .show_ui(ui, |ui| {
                    for e in [
                        audio::dsp::VoiceEffect::None,
                        audio::dsp::VoiceEffect::Robot,
                        audio::dsp::VoiceEffect::Vampire,
                        audio::dsp::VoiceEffect::Drunk,
                        audio::dsp::VoiceEffect::Alien,
                        audio::dsp::VoiceEffect::Chipmunk,
                        audio::dsp::VoiceEffect::Demon,
                        audio::dsp::VoiceEffect::Telephone,
                        audio::dsp::VoiceEffect::Echo,
                    ] {
                        ui.selectable_value(
                            &mut c.settings.voice_effect,
                            e.as_str().into(),
                            e.label(),
                        );
                    }
                });
        });
        ui.separator();
        if !c.settings.eq_json.is_empty() || !c.settings.audition_name.is_empty() {
            ui.horizontal_wrapped(|ui| {
                let name = if c.settings.audition_name.is_empty() {
                    "Ранее импортированный профиль"
                } else {
                    &c.settings.audition_name
                };
                ui.label(format!("Audition · {name}"));
                if ui.button("Сбросить профиль").clicked() {
                    let defaults = Settings::default();
                    let (enabled, strength) = c
                        .settings
                        .previous_noise
                        .take()
                        .unwrap_or((defaults.noise_suppress, defaults.noise_strength));
                    c.settings.noise_suppress = enabled;
                    c.settings.noise_strength = strength;
                    c.settings.eq_json.clear();
                    c.settings.audition_name.clear();
                }
            });
        }
        if ui
            .button("Загрузить конфиг Adobe Audition (.sesx)")
            .on_hover_text("Импорт параметрического EQ и шумоподавления из сессии Audition")
            .clicked()
        {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("Adobe Audition", &["sesx"])
                .pick_file()
            {
                if let Ok(xml) = std::fs::read_to_string(&path) {
                    let cfg = audio::dsp::parse_sesx(&xml);
                    if cfg.eq.is_empty() && !cfg.noise_suppress {
                        c.toast(
                            "В сессии нет поддерживаемых настроек EQ или шумоподавления",
                            ToastKind::Error,
                        );
                        return;
                    }
                    if c.settings.previous_noise.is_none() && c.settings.eq_json.is_empty() {
                        c.settings.previous_noise =
                            Some((c.settings.noise_suppress, c.settings.noise_strength));
                    }
                    c.settings.audition_name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    c.settings.noise_suppress = cfg.noise_suppress;
                    c.settings.noise_strength = cfg.noise_strength;
                    c.settings.eq_json = serde_json::to_string(
                        &cfg.eq
                            .iter()
                            .map(|b| (b.freq, b.gain_db, b.q))
                            .collect::<Vec<_>>(),
                    )
                    .unwrap_or_default();
                    c.toast("Конфиг Audition импортирован", ToastKind::Info);
                } else {
                    c.toast("Не удалось прочитать профиль Audition", ToastKind::Error);
                }
            }
        }
        let mic_test = c.mic_test;
        drop(c);
        if ui
            .button(if mic_test {
                "Остановить тест микрофона"
            } else {
                "Тест микрофона (прослушивание)"
            })
            .clicked()
        {
            self.toggle_mic_test();
        }
    }

    pub(super) fn toggle_mic_test(&mut self) {
        let mut c = self.core.lock();
        if let Some(stop) = self.mic_test_stop.take().filter(|_| c.mic_test) {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            c.mic_test = false;
            c.mic_test_rms
                .store(0, std::sync::atomic::Ordering::Relaxed);
            self.mic_dsp = None;
            return;
        }
        let test_rms = c.mic_test_rms.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop2 = stop.clone();
        let input = c.settings.input_device.clone();
        let output = c.settings.output_device.clone();
        let config = c.settings.dsp_config();
        let (sender, updates) = crossbeam_channel::unbounded();
        self.mic_dsp = Some(sender);
        c.mic_test = true;
        self.mic_test_stop = Some(stop);
        let shared = self.core.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<()> {
                let mut cap = audio::wasapi::Capture::open(input.as_deref())?;
                let mut render = audio::wasapi::Render::open(output.as_deref())?;
                let mut dsp = audio::dsp::Dsp::new(config, 48000.0);
                let mut buf = Vec::with_capacity(8192);
                let mut queue: std::collections::VecDeque<f32> = std::collections::VecDeque::new();
                while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                    if cap.wait_and_read(&mut buf, 100)? {
                        if let Some(config) = updates.try_iter().last() {
                            dsp.set_config(config);
                        }
                        dsp.process(&mut buf);
                        if !buf.is_empty() {
                            let rms =
                                (buf.iter().map(|s| s * s).sum::<f32>() / buf.len() as f32).sqrt();
                            test_rms.store(rms.to_bits(), std::sync::atomic::Ordering::Relaxed);
                        }
                        queue.extend(buf.iter().copied());
                        let excess = queue.len().saturating_sub(2400);
                        queue.drain(..excess);
                    }
                    render.wait_and_write(&mut |out| {
                        for s in out.iter_mut() {
                            *s = queue.pop_front().unwrap_or(0.0);
                        }
                    })?;
                }
                cap.stop();
                render.stop();
                Ok(())
            })();
            if let Err(e) = result {
                let mut c = shared.lock();
                if !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                    c.mic_test = false;
                    c.toast(format!("Тест звука: {e}"), ToastKind::Error);
                }
            }
        });
    }

    pub(super) fn settings_network(&mut self, ui: &mut Ui) {
        let mut c = self.core.lock();
        ui.label(title("Виртуальная сеть ZVONOK", 17.0));
        let mine = network::vlan::Address::from(c.identity.user_id()).to_string();
        ui.horizontal_wrapped(|ui| {
            ui.label("Мой адрес");
            if ui
                .link(&mine)
                .on_hover_text("Скопировать короткий адрес для знакомых устройств")
                .clicked()
            {
                ui.ctx().copy_text(mine);
            }
            if ui
                .button("Скопировать приглашение")
                .on_hover_text("Для первого подключения друга из любой сети")
                .clicked()
            {
                if !c.settings.internet {
                    c.settings.internet = true;
                    c.save_settings();
                    self.cmd(Cmd::EnableInternet);
                }
                if !c.node.relay_connected() && c.settings.relay_url.trim().is_empty() {
                    c.toast(
                        "Ждём сеть. Скопируйте приглашение после подключения ретранслятора.",
                        ToastKind::Info,
                    );
                    self.cmd(Cmd::EnableInternet);
                    return;
                }
                ui.ctx().copy_text(c.invitation());
                c.toast("Приглашение скопировано", ToastKind::Info);
            }
        });
        ui.weak("Первое подключение по приглашению. Дальше ZVONOK находит друзей автоматически.");
        let mut members: Vec<_> = c
            .friends
            .iter()
            .map(|f| (f.profile.user_id, f.profile.login.clone()))
            .collect();
        for id in c.node.connected() {
            if !members.iter().any(|(user, _)| *user == id) && !c.host.is_blocked(id) {
                members.push((id, c.host.login_of(id)));
            }
        }
        members.sort_by(|a, b| a.1.cmp(&b.1));
        if !members.is_empty() {
            ui.separator();
            egui::Grid::new("virtual-peers")
                .num_columns(3)
                .spacing([12., 6.])
                .show(ui, |ui| {
                    for (id, login) in members {
                        ui.add_sized([108., 22.], egui::Label::new(&login).truncate())
                            .on_hover_text(login);
                        let addr = network::vlan::Address::from(id).to_string();
                        if ui
                            .link(&addr)
                            .on_hover_text("Скопировать виртуальный адрес")
                            .clicked()
                        {
                            ui.ctx().copy_text(addr);
                        }
                        if let Some(route) = c.node.route(id) {
                            let rtt = c.rtt.get(&id).map_or_else(
                                || "Ожидание замера".to_owned(),
                                |r| format!("RTT {r:.0} мс"),
                            );
                            ui.colored_label(accent(ui), route.route_name())
                                .on_hover_text(rtt);
                        } else if c.node.is_dialing(id) {
                            ui.weak("Поиск…");
                        } else {
                            ui.weak("Не в сети");
                        }
                        ui.end_row();
                    }
                });
        }
        ui.separator();
        ui.collapsing("Сеть Windows • Wintun", |ui| {
            windows_network(ui, &mut c)
        });
        ui.collapsing("Диагностика", |ui| {
            let mut lines = vec![
                format!(
                    "ZVONOK {} • протокол {}",
                    common::APP_VERSION,
                    common::PROTOCOL_VERSION
                ),
                format!(
                    "Транспорт iroh {} • связь с ретранслятором {}",
                    if c.node.overlay_enabled() {
                        "запущен"
                    } else {
                        "не запущен"
                    },
                    if c.node.relay_connected() {
                        "есть"
                    } else {
                        "не подтверждена"
                    }
                ),
                format!(
                    "Обнаружено в LAN {} • Wintun {}",
                    c.discovered.len(),
                    if c.adapter.version.is_some() {
                        "активен"
                    } else {
                        "не активен"
                    }
                ),
            ];
            for (i, f) in c.friends.iter().enumerate() {
                let id = f.profile.user_id;
                let state = if let Some(route) = c.node.route(id) {
                    let h = route.health();
                    let timing = match h.rtt {
                        Some(ms) if h.consecutive == 0 => {
                            format!("Pong • RTT {ms:.1} мс • джиттер {:.1} мс", h.jitter)
                        }
                        _ => "Нет свежего Pong".into(),
                    };
                    format!(
                        "{} • {} • пропуски Ping {}/{} • очередь {}",
                        route.route_name(),
                        timing,
                        h.missed,
                        h.samples,
                        route.backlog()
                    )
                } else if c.node.is_dialing(id) {
                    "Идёт поиск маршрута".into()
                } else {
                    "Нет соединения".into()
                };
                ui.label(format!("{} • {state}", f.profile.login));
                lines.push(format!("Узел {} • {state}", i + 1));
            }
            for line in &lines[..3] {
                ui.weak(line);
            }
            if ui.button("Проверить соединение").clicked() {
                self.cmd(Cmd::Diagnose);
            }
            if ui.button("Скопировать отчёт").clicked() {
                ui.ctx().copy_text(lines.join("\n"));
            }
        });
        ui.label(title("Маршрут", 16.0));
        ui.weak("Автоматически   LAN → P2P → ретранслятор");
        ui.checkbox(&mut c.settings.discovery, "Автообнаружение в LAN");
        if ui
            .checkbox(&mut c.settings.internet, "Подключение между сетями")
            .changed()
            && c.settings.internet
        {
            self.cmd(Cmd::EnableInternet);
        }
        let online = c.node.relay_connected();
        if !c.settings.internet {
            ui.weak(if c.node.overlay_enabled() {
                "Режим LAN включится после перезапуска."
            } else {
                "Только локальная сеть."
            });
        } else {
            if online {
                ui.colored_label(accent(ui), "Ретранслятор подключён");
            } else {
                ui.colored_label(ui.visuals().warn_fg_color, "Нет связи с ретранслятором");
                if c.node.overlay_enabled() {
                    ui.weak("Повторяем подключение автоматически. Проверьте доступ к интернету и HTTPS.");
                } else if ui.button("Повторить подключение").clicked() {
                    self.cmd(Cmd::EnableInternet);
                }
            }
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs(2));
        }
        ui.checkbox(&mut c.settings.direct, "Прямое соединение (без зарубежных серверов)")
            .on_hover_text(
                "Обмен свежими приглашениями с endpoint'ами + встречный dial (пробивка NAT). \
                 Трафик РФ→РФ не режется ТСПУ. Симметричный NAT с обеих сторон → авто‑Tor.",
            );
        if c.settings.direct {
            match c.node.direct_public_addr() {
                Some(a) => {
                    ui.weak(format!("Ваш публичный адрес: {a}"));
                }
                None => {
                    ui.weak("Публичный адрес: STUN недоступен. Обмен приглашениями всё равно работает.");
                }
            }
            ui.weak(
                "Отправляйте друзьям свежее приглашение — endpoint в нём актуален на момент \
                 копирования. При симметричном NAT с обеих сторон автоматически включится Tor.",
            );
        }
        if c.tor_active {
            ui.weak("Обход через Tor активен");
        }
        ui.collapsing("STUN‑серверы (необязательно)", |ui| {
            ui.add(egui::TextEdit::singleline(&mut c.settings.stun_servers).hint_text("stun.example.org:3478"));
            ui.weak("Пусто = встроенный набор. Несколько — через запятую или с новой строки.");
        });
        ui.checkbox(&mut c.settings.relay_only, "Только ретранслятор")
            .on_hover_text(
                "Для сетей с недоступным прямым UDP. Перезапустите ZVONOK после изменения.",
            );
        ui.collapsing("Свой ретранслятор (необязательно)", |ui| {
            ui.add(egui::TextEdit::singleline(&mut c.settings.relay_url).hint_text("https://relay.example.org"));
            ui.weak("Оставьте поле пустым для автоматического выбора публичного узла iroh. Изменения вступят в силу после перезапуска.");
        });
        ui.checkbox(&mut c.settings.bypass_tor, "Обход блокировок через Tor (из коробки)")
            .on_hover_text(
                "ZVONOK сам скачает Tor-Portable с GitHub, поднимет HTTP-туннель и пустит \
                 relay-трафик через него (TLS 443). Перезапустите ZVONOK после включения.",
            );
        ui.checkbox(&mut c.settings.two_hop, "Two-hop relay (белый первый хоп)")
            .on_hover_text(
                "Клиент идёт через «белый» CONNECT-прокси (первый хоп) к зарубежному \
                 relay (второй хоп). Первый хоп: zvonok --hop1 0.0.0.0:443 на белом VPS.",
            );
        ui.collapsing("Прокси / обход ограничений (необязательно)", |ui| {
            ui.add(egui::TextEdit::singleline(&mut c.settings.hop1_url).hint_text("http://white-vps:443"));
            ui.weak("Адрес первого хопа (CONNECT-прокси на «белом» IP). Второй хоп — relay выше.");
            ui.add(egui::TextEdit::singleline(&mut c.settings.proxy_url).hint_text("http://127.0.0.1:2080"));
            ui.weak(
                "HTTP/SOCKS‑прокси для relay‑трафика (например локальный Xray/sing‑box). \
                 Включите «Только ретранслятор», чтобы весь трафик шёл через прокси поверх TLS 443. \
                 Перезапустите ZVONOK после изменения.",
            );
        });
        ui.collapsing("Дополнительно (порты вручную)", |ui| {
            ui.label(format!("Сейчас используются TCP {} и UDP {}.",c.actual_tcp_port, c.actual_voice_port));
            ui.weak(
                "Предпочитаемые порты для правил брандмауэра и двух копий на одном ПК. \
                 Если порт занят, берётся следующий свободный. Изменения применяются после перезапуска.",
            );
            ui.label("Предпочитаемый порт TCP (команды)");
            let mut tcp = c.settings.tcp_port as i32;
            if ui
                .add(egui::DragValue::new(&mut tcp).range(1024..=65535))
                .changed()
            {
                c.settings.tcp_port = tcp as u16;
            }
            ui.label("Предпочитаемый порт UDP (голос)");
            let mut udp = c.settings.voice_port as i32;
            if ui
                .add(egui::DragValue::new(&mut udp).range(1024..=65535))
                .changed()
            {
                c.settings.voice_port = udp as u16;
            }
        });
        ui.add(
            egui::Slider::new(&mut c.settings.file_rate_kbps, 0..=100_000)
                .text("Ограничение файлов, Кбит/с (0 — без ограничения)"),
        );
        ui.separator();
        if let Some(call) = &c.call.active {
            ui.label(format!(
                "Голос: UDP порт {}, кодек {}, кадр {} мс",
                call.udp_port, c.settings.codec, c.settings.frame_ms
            ));
        }
        drop(c);

        if ui.button(MANUAL_CONNECT).clicked() {
            self.core.lock().connect_dialog = true;
        }
    }

    pub(super) fn settings_storage(&mut self, ui: &mut Ui) {
        let c = self.core.lock();
        ui.label(format!("Каталог данных: {}", c.data_dir.display()));
        let db_size = std::fs::metadata(&c.storage.db_path)
            .map(|m| m.len())
            .unwrap_or(0);
        ui.label(format!(
            "База: {} ({} байт)",
            c.storage.db_path.display(),
            db_size
        ));
        drop(c);
        if ui.button("Резервная копия БД…").clicked() {
            if let Some(path) = rfd::FileDialog::new()
                .set_file_name("messenger-backup.db")
                .save_file()
            {
                self.cmd(Cmd::BackupDb(path));
            }
        }
        if ui.button("Восстановить из копии…").clicked() {
            if let Some(path) = rfd::FileDialog::new().pick_file() {
                self.cmd(Cmd::RestoreDb(path));
            }
        }
        if ui.button("Очистить кэш").clicked() {
            let c = self.core.lock();
            let _ = std::fs::remove_dir_all(c.data_dir.join("cache"));
            let _ = std::fs::create_dir_all(c.data_dir.join("cache"));
        }
        if ui.button("Экспорт истории своих чатов (JSON)…").clicked() {
            if let Some(path) = rfd::FileDialog::new()
                .set_file_name("zvonok-history.json")
                .save_file()
            {
                let shared = self.core.clone();
                let host = shared.lock().host.clone();
                std::thread::spawn(move || {
                    let result = host.export_history(&path);
                    let mut c = shared.lock();
                    match result {
                        Ok(()) => c.toast("История экспортирована", ToastKind::Info),
                        Err(e) => c.toast(format!("Ошибка экспорта: {e}"), ToastKind::Error),
                    }
                });
            }
        }
    }
}

fn effects_controls(ui: &mut Ui, fx: &mut TerminalEffects, lines: &mut bool) {
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(
            &mut fx.enabled,
            title("ЭФФЕКТЫ ТЕРМИНАЛА", 18.).color(accent(ui)),
        );
        if ui.small_button("По умолчанию").clicked() {
            *fx = TerminalEffects::default();
            *lines = true;
        }
    });
    ui.add_enabled_ui(fx.enabled, |ui| {
        ui.spacing_mut().slider_width = (ui.available_width() - 240.).clamp(55., 185.);
        ui.spacing_mut().item_spacing.y = 2.;
        egui::Grid::new("terminal-effects")
            .spacing([14., 2.])
            .show(ui, |ui| {
                for (name, on, level) in [
                    ("Свечение текста", &mut fx.glow, &mut fx.glow_strength),
                    ("Помехи", &mut fx.noise, &mut fx.noise_strength),
                    ("Полосы экрана ЭЛТ", lines, &mut fx.scan_strength),
                ] {
                    ui.checkbox(on, name);
                    ui.add_enabled(*on, egui::Slider::new(level, 0..=100).suffix(" %"));
                    ui.end_row();
                }
                ui.checkbox(&mut fx.animate, "Анимации").on_hover_text(
                    "Короткая развёртка при запуске и смене чата. Во время звонка она отключается.",
                );
                ui.add_enabled(
                    fx.animate,
                    egui::Slider::new(&mut fx.duration_ms, 160..=700)
                        .suffix(" мс")
                        .step_by(20.0),
                );
                ui.end_row();
            });
    });
}

fn windows_network(ui: &mut Ui, c: &mut Core) {
    use virtual_net::Command::*;
    let send = |action| {
        let _ = c.cmd_tx.send(Cmd::Adapter(action));
    };
    ui.weak("Только между владельцем и принятыми друзьями. Разрешены ICMP echo и UDP 55077 ↔ 55077. При запуске потребуется UAC.");
    let installed = crate::adapter::installed();
    if !installed {
        ui.label("Чтобы включить адаптер, выберите «Сеть Windows» в Install.bat.");
    }
    if let Some(net) = &c.settings.network {
        ui.label(&net.name);
        let ip = std::net::Ipv4Addr::from(net.ip).to_string();
        ui.horizontal_wrapped(|ui| {
            ui.label(if c.adapter.version.is_some() {
                "Мой IP"
            } else {
                "Назначенный IP"
            });
            if ui.link(&ip).clicked() {
                ui.ctx().copy_text(ip);
            }
            if c.adapter.task.is_some() {
                if ui.button("Отключить").clicked() {
                    send(Pause)
                }
            } else if installed && ui.button("Включить").clicked() {
                send(Resume)
            }
            if ui.button("Выйти из сети").clicked() {
                send(Leave)
            }
        });
        ui.label(format!(
            "Передано {} • принято {} пакетов",
            c.adapter.sent, c.adapter.received
        ));
        for &(peer, last) in &net.members {
            let mut ip = net.ip;
            ip[3] = last;
            let name = c
                .friends
                .iter()
                .find(|f| f.profile.user_id == peer)
                .map_or("—", |f| &f.profile.login);
            ui.horizontal_wrapped(|ui| {
                ui.label(name);
                let ip = std::net::Ipv4Addr::from(ip).to_string();
                if ui.link(&ip).clicked() {
                    ui.ctx().copy_text(ip)
                }
                if c.adapter.active(peer) && c.node.is_connected(peer) {
                    ui.label("Связь подтверждена");
                } else {
                    ui.weak("Нет подтверждения");
                    if net.ip[3] == 1
                        && c.node.is_connected(peer)
                        && ui.button("Повторить приглашение").clicked()
                    {
                        send(Invite(peer))
                    }
                }
                if net.ip[3] == 1 && ui.button("Отозвать").clicked() {
                    send(Remove(peer))
                }
            });
        }
        if net.ip[3] == 1 && net.members.len() < 32 {
            for f in &c.friends {
                let peer = f.profile.user_id;
                if c.node.is_connected(peer)
                    && !net.members.iter().any(|m| m.0 == peer)
                    && ui
                        .button(format!("Пригласить • {}", f.profile.login))
                        .clicked()
                {
                    send(Invite(peer))
                }
            }
        }
    } else if let Some((peer, net)) = &c.adapter.invitation {
        ui.label(format!(
            "{} приглашает в «{}»",
            c.host.login_of(*peer),
            net.name
        ));
        if installed && ui.button("Принять и включить").clicked() {
            send(Accept)
        }
        if ui.button("Отказаться").clicked() {
            send(Decline)
        }
    } else if installed {
        ui.add(
            egui::TextEdit::singleline(&mut c.adapter.name)
                .char_limit(40)
                .hint_text("Название сети"),
        );
        if !c.adapter.name.trim().is_empty() && ui.button("Создать и включить").clicked()
        {
            send(Create)
        }
    }
    ui.label(&c.adapter.status);
}
