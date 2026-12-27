use super::*;
fn call_rows(width: f32, host: bool) -> usize {
    if host && width < 670. {
        3
    } else if width < if host { 1080. } else { 940. } {
        2
    } else {
        1
    }
}
fn call_row(ui: &mut Ui, index: usize, actions: bool) -> Ui {
    let start = ui.max_rect().min + egui::vec2(0., 5. + 40. * index as f32);
    let rect = egui::Rect::from_min_size(start, egui::vec2(ui.max_rect().width(), 36.));
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("call-row", actions, index))
            .max_rect(rect)
            .layout(if actions {
                egui::Layout::right_to_left(egui::Align::Center)
            } else {
                egui::Layout::left_to_right(egui::Align::Center)
            }),
    );
    row.spacing_mut().interact_size.y = 30.;
    row.spacing_mut().item_spacing.x = 8.;
    row
}
fn center_caption(ui: &mut Ui) {
    let title_height = ui.fonts(|f| {
        f.row_height(&egui::FontId::new(
            15.,
            egui::FontFamily::Name("title".into()),
        ))
    });
    let height = title_height + ui.text_style_height(&egui::TextStyle::Small);
    ui.add_space(((36. - height) * 0.5).max(0.));
}

impl ZvonokApp {
    pub(super) fn bottom_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("bottom")
            .frame(surface(ctx, false, 16.0, 4.0))
            .show(ctx, |ui| {
                let in_call = self.core.lock().call.active.is_some();
                let fx = self.core.lock().settings.effects;
                let duration = if fx.enabled && fx.animate {
                    fx.duration_ms.clamp(120, 500) as f32 / 1000.
                } else {
                    0.
                };
                let t = if duration > 0. {
                    ctx.animate_bool_with_time(ui.id().with("call-strip"), in_call, duration)
                } else {
                    f32::from(in_call)
                };
                let t = t * t * (3. - 2. * t);
                if t > 0. {
                    let width = ui.available_width();
                    let rows = call_rows(width, self.core.lock().screen_host.is_some());
                    let height = rows as f32 * 40. + 6.;
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(width, height * t), egui::Sense::hover());
                    let mut strip = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(egui::Rect::from_min_size(
                                rect.min,
                                egui::vec2(width, height),
                            ))
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                    );
                    strip.set_clip_rect(rect.intersect(ui.clip_rect()));
                    strip.set_opacity(t);
                    if t < 0.7 {
                        strip.disable();
                    }
                    self.call_bar(&mut strip, rows);
                    ui.painter().hline(
                        rect.x_range(),
                        rect.bottom(),
                        egui::Stroke::new(1_f32, accent(ui).gamma_multiply(0.45 * t)),
                    );
                }
                self.profile_bar(ui);
            });
    }

    fn screen_controls(&mut self, ui: &mut Ui) {
        let (host, view, pending, targets, blocked) = {
            let c = self.core.lock();
            let targets = c
                .call
                .active
                .iter()
                .flat_map(|call| call.participants.iter())
                .filter(|p| {
                    p.profile.user_id != c.identity.user_id()
                        && c.node.is_connected(p.profile.user_id)
                })
                .map(|p| (p.profile.user_id, p.profile.login.clone()))
                .collect::<Vec<_>>();
            (
                c.screen_host.as_ref().map(|h| {
                    (
                        h.viewers.first().map(|v| v.peer),
                        h.controller.is_some(),
                        h.started.elapsed(),
                        h.viewers.len(),
                    )
                }),
                c.screen_view.is_some(),
                c.pending_screen.is_some(),
                targets,
                c.screen_input_blocked,
            )
        };
        if let Some((peer, allowed, elapsed, viewers)) = host {
            let label = peer
                .map(|p| self.user_profile(p).0)
                .unwrap_or_else(|| "зрители".into());
            if ui
                .button(RichText::new("■ Стоп").color(ui.visuals().error_fg_color))
                .on_hover_text(format!(
                    "Завершить показ · {label} · {}",
                    fmt_timer(elapsed)
                ))
                .clicked()
            {
                self.cmd(Cmd::StopScreen);
            }
            if allowed && ui.button("Отозвать ввод").clicked() {
                self.cmd(Cmd::SetScreenControl(false));
            }
            if allowed
                && blocked
                && ui
                    .button(RichText::new("От администратора").color(ui.visuals().warn_fg_color))
                    .on_hover_text(
                        "Windows блокирует ввод в окна с правами администратора. \
                         Перезапустить ZVONOK на этом ПК от имени администратора (UAC).",
                    )
                    .clicked()
            {
                self.cmd(Cmd::RestartElevated);
            }
            if allowed {
                let hotkey_failed = self
                    .core
                    .lock()
                    .ctrl_esc
                    .as_ref()
                    .is_some_and(|g| g.failed());
                if hotkey_failed {
                    ui.weak("Ctrl+Esc занят другим приложением");
                } else {
                    ui.weak("Ctrl+Esc — прервать управление").on_hover_text(
                        "Горячая клавиша работает только на этом ПК: прерывает \
                         удалённое управление, показ экрана продолжается.",
                    );
                }
            }
            if let Some(h) = &self.core.lock().screen_host {
                if h.handle.sound_capable() {
                    let mut enabled = h.handle.system_audio();
                    if ui.checkbox(&mut enabled,"Звук ПК").on_hover_text("Передавать звук других программ. Windows исключает этот процесс ZVONOK и дочерние процессы.").changed(){h.handle.set_system_audio(enabled);}
                    if let Some(e) = &h.handle.stats.lock().unwrap().audio_error {
                        ui.weak("Ошибка звука").on_hover_text(e);
                    }
                }
            }
            let caption = if viewers > 1 {
                format!("Экран → {label} +{}", viewers - 1)
            } else {
                format!("Экран → {label}")
            };
            ui.add_sized([105., 26.], egui::Label::new(caption).truncate())
                .on_hover_text(format!(
                    "{label} · зрителей: {viewers} · управление: {}",
                    if allowed { "да" } else { "нет" }
                ));
        } else if view {
            if ui.button("■ Завершить просмотр").clicked() {
                self.cmd(Cmd::StopScreen);
            }
        } else if pending {
            ui.weak("Ожидание…");
        } else {
            let color = accent(ui);
            let button = egui::Button::new(RichText::new(SCREEN).strong())
                .stroke(egui::Stroke::new(1.0_f32, color))
                .fill(color.gamma_multiply(0.16));
            match targets.as_slice() {
                [] => {
                    let hint = "Показ экрана станет доступен, когда в звонке появится собеседник.";
                    if ui.add(button).on_hover_text(hint).clicked() {
                        self.core.lock().toast(hint, ToastKind::Info);
                    }
                }
                _ => {
                    // Групповой показ: все участники звонка получают видео,
                    // управление берёт один, остальные наблюдают.
                    if ui
                        .add(button)
                        .on_hover_text("Показать рабочий стол всем в звонке")
                        .clicked()
                    {
                        self.cmd(Cmd::StartScreenCall);
                    }
                }
            }
        }
    }

    pub(super) fn profile_bar(&mut self, ui: &mut Ui) {
        let (profile, count, test, internet, mic_muted) = {
            let c = self.core.lock();
            (
                c.self_profile(),
                c.node.connected().len(),
                c.mic_test,
                c.settings.internet,
                c.settings.mic_muted,
            )
        };
        let hint = if internet {
            "Клик — скопировать приглашение в сеть ZVONOK. ПКМ — меню."
        } else {
            "Клик — скопировать адрес LAN. ПКМ — меню."
        };
        ui.horizontal(|ui| {
            let av = self.avatar(ui, &profile.avatar_b64, &profile.login, 36.0);
            if self.talking(profile.user_id) {
                Self::voice_light(ui, av.rect);
            }
            let name = ui
                .vertical(|ui| {
                    center_caption(ui);
                    ui.set_max_width((ui.available_width() - 128.0).clamp(100.0, 260.0));
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(
                        egui::Label::new(title(&profile.login, 15.0))
                            .truncate()
                            .selectable(false),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(if test {
                                "Тест микрофона"
                            } else {
                                status_label(profile.status, true)
                            })
                            .small(),
                        )
                        .selectable(false),
                    );
                })
                .response;
            // Кликабельный блок поверх меток: копирование адреса для друга.
            let block = ui.interact(
                av.rect.union(name.rect),
                ui.id().with("profile_block"),
                egui::Sense::click(),
            );
            let block = block.on_hover_text(hint);
            if block.clicked() {
                if internet {
                    self.copy_contact_code(ui);
                } else {
                    self.copy_lan_address(ui);
                }
            }
            block.context_menu(|ui| {
                if ui.button(PROFILE).clicked() {
                    let mut c = self.core.lock();
                    c.settings_tab = 0;
                    c.show_settings = true;
                    ui.close_menu();
                }
                if internet && ui.button("Скопировать приглашение").clicked()
                {
                    self.copy_contact_code(ui);
                    ui.close_menu();
                }
                if internet && ui.button("Скопировать код zv1").clicked() {
                    let key = self.core.lock().identity.public_key().to_bytes();
                    ui.ctx().copy_text(network::overlay::contact_code(&key));
                    ui.close_menu();
                }
                if ui.button("Скопировать адрес LAN").clicked() {
                    self.copy_lan_address(ui);
                    ui.close_menu();
                }
                if ui.button(COPY_ID).clicked() {
                    ui.ctx().copy_text(profile.user_id.to_hex());
                    ui.close_menu();
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon(ui, "\u{e713}", SETTINGS).clicked() {
                    self.core.lock().show_settings = true;
                }
                if ui.available_width() > 195.0
                    && ui
                        .button(format!(
                            "\u{e701}   {} · {count}",
                            if internet { "Сеть" } else { "LAN" }
                        ))
                        .on_hover_text("Подключённые узлы. Клик открывает настройки сети.")
                        .clicked()
                {
                    let mut c = self.core.lock();
                    c.settings_tab = 3;
                    c.show_settings = true;
                }
                if ui
                    .button(if mic_muted {
                        "Микр. выкл"
                    } else {
                        "Микр. вкл"
                    })
                    .on_hover_text(MIC)
                    .clicked()
                {
                    self.cmd(Cmd::ToggleMic);
                }
                if self.tray.active && icon(ui, "\u{e921}", "Свернуть в трей").clicked()
                {
                    self.hide_to_tray();
                }
                let show = {
                    let c = self.core.lock();
                    c.call.active.is_none()
                        && (c.screen_host.is_some()
                            || c.screen_view.is_some()
                            || c.pending_screen.is_some())
                };
                if show {
                    self.screen_controls(ui);
                }
            });
        });
    }

    fn copy_contact_code(&self, ui: &Ui) {
        let mut c = self.core.lock();
        if c.settings.internet
            && !c.node.relay_connected()
            && c.settings.relay_url.trim().is_empty()
        {
            c.toast(
                "Ждём сеть. Скопируйте приглашение после подключения ретранслятора.",
                ToastKind::Info,
            );
            self.cmd(Cmd::EnableInternet);
            return;
        }
        ui.ctx().copy_text(c.node.invitation());
        c.toast(
            "Приглашение скопировано. Отправьте его другу.",
            ToastKind::Info,
        );
    }

    /// Прямой адрес для использования внутри LAN.
    fn copy_lan_address(&mut self, ui: &mut Ui) {
        let port = self.core.lock().actual_tcp_port;
        match discovery::local_ipv4_addresses().first() {
            Some(ip) => {
                let addr = format!("{ip}:{port}");
                ui.ctx().copy_text(addr.clone());
                self.core.lock().toast(
                    format!("Адрес скопирован: {addr} — отправьте другу для добавления"),
                    ToastKind::Info,
                );
            }
            None => {
                self.core.lock().toast(
                    "LAN-адрес не найден — проверьте подключение к сети",
                    ToastKind::Error,
                );
            }
        }
    }

    pub(super) fn talking(&self, id: UserId) -> bool {
        let c = self.core.lock();
        if c.call.active.is_none() {
            return false;
        }
        if id == c.identity.user_id() {
            return c.engine.as_ref().is_some_and(|e| {
                e.shared.speaking.load(std::sync::atomic::Ordering::Relaxed)
                    && !e
                        .shared
                        .mic_muted
                        .load(std::sync::atomic::Ordering::Relaxed)
            });
        }
        c.voice_stats
            .iter()
            .any(|s| s.ssrc == ssrc_of(id) && s.speaking)
    }

    pub(super) fn voice_light(ui: &Ui, rect: egui::Rect) {
        let pulse = ui.input(|i| (i.time * 8.0).sin() as f32 * 0.5 + 0.5);
        let color = Color32::from_rgb(103, 255, 152);
        ui.painter().rect_stroke(
            rect.expand(2.0),
            radius(ui, 12.0),
            egui::Stroke::new(1.6 + pulse, color),
        );
        ui.painter().rect_stroke(
            rect.expand(4.0),
            radius(ui, 14.0),
            egui::Stroke::new(2.0_f32, color.gamma_multiply(0.18 + pulse * 0.22)),
        );
    }

    fn call_bar(&mut self, panel: &mut Ui, rows: usize) {
        let (call, stats, rtt_map, self_profile, voice_port) = {
            let c = self.core.lock();
            (
                c.call.active.clone(),
                c.voice_stats.clone(),
                c.rtt.clone(),
                c.self_profile(),
                c.actual_voice_port,
            )
        };
        let Some(call) = call else { return };
        // Place the actions first, then give the participant list the exact
        // remaining width. Changes in names or network status never move buttons.
        let mut actions = call_row(panel, rows - 1, true);
        let ui = &mut actions;
        if ui
            .button(RichText::new(LEAVE_CALL).color(ui.visuals().error_fg_color))
            .on_hover_text("Выйти из звонка")
            .clicked()
        {
            self.cmd(Cmd::LeaveCall);
        }
        ui.menu_button("Устройства ▾", |ui| {
            let devices = self.core.lock().devices.clone();
            let (inp, out) = {
                let c = self.core.lock();
                (
                    c.settings.input_device.clone(),
                    c.settings.output_device.clone(),
                )
            };
            ui.label("Микрофон");
            for d in devices.iter().filter(|d| d.is_input) {
                let selected = inp.as_deref() == Some(d.id.as_str());
                if ui.selectable_label(selected, &d.name).clicked() {
                    self.core.lock().settings.input_device = Some(d.id.clone());
                    self.cmd(Cmd::SaveSettings);
                    self.cmd(Cmd::RestartAudio);
                    ui.close_menu();
                }
            }
            ui.separator();
            ui.label("Вывод");
            for d in devices.iter().filter(|d| !d.is_input) {
                let selected = out.as_deref() == Some(d.id.as_str());
                if ui.selectable_label(selected, &d.name).clicked() {
                    self.core.lock().settings.output_device = Some(d.id.clone());
                    self.cmd(Cmd::SaveSettings);
                    self.cmd(Cmd::RestartAudio);
                    ui.close_menu();
                }
            }
        });
        let snd_label = if call.deafened {
            "Звук выкл"
        } else {
            "Звук вкл"
        };
        if ui.button(snd_label).on_hover_text(SOUND).clicked() {
            self.cmd(Cmd::ToggleDeafen);
        }
        if rows == 3 {
            self.screen_controls(&mut call_row(panel, 1, false));
        } else {
            self.screen_controls(ui);
        }
        let mut info = call_row(panel, 0, false);
        if rows == 1 {
            info.set_max_width(actions.available_width().max(0.));
        }
        let ui = &mut info;
        let (badge, _) = ui.allocate_exact_size(egui::vec2(36., 36.), egui::Sense::hover());
        let color = accent(ui);
        ui.painter().rect(
            badge,
            0.,
            color.gamma_multiply(0.10),
            egui::Stroke::new(1.0_f32, color.gamma_multiply(0.48)),
        );
        ui.painter().text(
            badge.center(),
            egui::Align2::CENTER_CENTER,
            "\u{e717}",
            egui::FontId::proportional(17.),
            color,
        );
        let caption = ui
            .vertical(|ui| {
                center_caption(ui);
                ui.set_max_width(136.);
                ui.spacing_mut().item_spacing.y = 0.;
                ui.add(
                    egui::Label::new(title(&call.chat_name, 15.))
                        .truncate()
                        .selectable(false),
                );
                ui.add(
                    egui::Label::new(RichText::new(fmt_timer(call.started.elapsed())).small())
                        .selectable(false),
                );
            })
            .response;
        if ui
            .interact(
                badge.union(caption.rect),
                ui.id().with("call-chat"),
                egui::Sense::click(),
            )
            .on_hover_text(format!("Открыть чат «{}»", call.chat_name))
            .clicked()
        {
            self.select_chat(call.chat_id);
        }
        ui.add_space(8.);
        let phase_txt = match call.phase {
            calls::CallPhase::Connecting => "подключение…",
            calls::CallPhase::Active => "",
            calls::CallPhase::Reconnecting => "переподключение…",
        };

        let rtt_txt = call
            .participants
            .iter()
            .filter_map(|p| rtt_map.get(&p.profile.user_id))
            .max_by(|a, b| a.total_cmp(b))
            .map(|v| format!("RTT {v:.0} мс"))
            .unwrap_or_else(|| "RTT —".into());
        let no_packets = stats.iter().any(|s| s.link == audio::VoiceLink::NoPackets);
        let count = call.participants.len();
        let resp = if !phase_txt.is_empty() {
            ui.colored_label(ui.visuals().warn_fg_color, phase_txt)
        } else if no_packets {
            ui.colored_label(ui.visuals().warn_fg_color, "Нет аудиопакетов")
        } else if count <= 1 {
            ui.weak("Вы одни в звонке")
        } else {
            ui.label(format!("В звонке · {count}"))
        };
        resp.on_hover_ui(|ui| {
            ui.strong(format!("{rtt_txt} · локальный UDP-порт {voice_port}"));
            for s in &stats {
                let name = call
                    .participants
                    .iter()
                    .find(|p| ssrc_of(p.profile.user_id) == s.ssrc)
                    .map_or("Участник", |p| p.profile.login.as_str());
                let link = match s.link {
                    audio::VoiceLink::Waiting => "ожидание UDP",
                    audio::VoiceLink::Receiving => "UDP доступен",
                    audio::VoiceLink::NoPackets => "входящий UDP недоступен",
                };
                ui.label(format!("{name} · {link} · аудиопакетов {}", s.received));
                ui.label(format!(
                    "Буфер {:.0} мс · потери {:.1}% · поздние {} · выпадения {}",
                    s.buffer_ms, s.loss_pct, s.late, s.underruns
                ));
            }
            ui.weak("Задержка речи не вычисляется из RTT; методика — docs/ИЗМЕРЕНИЯ.md");
        });
        let list_width = ui.available_width().max(0.);
        if call
            .participants
            .iter()
            .any(|p| p.profile.user_id != self_profile.user_id)
        {
            ui.allocate_ui_with_layout(
                egui::vec2(list_width, 32.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt("call-participants")
                        .auto_shrink([true, true])
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                for p in &call.participants {
                                    if p.profile.user_id == self_profile.user_id {
                                        continue;
                                    }
                                    let speaking = stats
                                        .iter()
                                        .find(|s| s.ssrc == ssrc_of(p.profile.user_id))
                                        .map(|s| s.speaking)
                                        .unwrap_or(false);
                                    let badge = ui.horizontal(|ui| {
                                        let (rect, _) = ui.allocate_exact_size(
                                            egui::vec2(26.0, 26.0),
                                            egui::Sense::hover(),
                                        );
                                        let mut sub = ui.new_child(
                                            egui::UiBuilder::new().max_rect(rect.shrink(2.0)),
                                        );
                                        let (pl, pa) = self.user_profile(p.profile.user_id);
                                        self.avatar(&mut sub, &pa, &pl, 22.0);
                                        if speaking {
                                            Self::voice_light(ui, rect.shrink(2.0));
                                        }
                                        ui.add_sized(
                                            [85.0, 26.0],
                                            egui::Label::new(&p.profile.login)
                                                .truncate()
                                                .selectable(false),
                                        );
                                    });
                                    let resp = badge.response.interact(egui::Sense::click());
                                    resp.clone().on_hover_text(format!(
                                        "{}{}",
                                        p.profile.login,
                                        if p.mic_muted {
                                            " — микрофон выключен"
                                        } else if speaking {
                                            " — говорит"
                                        } else {
                                            ""
                                        }
                                    ));
                                    resp.context_menu(|ui| {
                                        let ssrc = ssrc_of(p.profile.user_id);
                                        let mut vol = stats
                                            .iter()
                                            .find(|s| s.ssrc == ssrc)
                                            .map(|s| s.volume)
                                            .unwrap_or(1.0);
                                        ui.label(format!("Громкость: {}", p.profile.login));
                                        if ui.add(egui::Slider::new(&mut vol, 0.0..=2.0)).changed()
                                        {
                                            self.cmd(Cmd::PeerVolume { ssrc, volume: vol });
                                        }
                                        let muted = stats
                                            .iter()
                                            .find(|s| s.ssrc == ssrc)
                                            .map(|s| s.muted)
                                            .unwrap_or(false);
                                        if ui
                                            .button(if muted {
                                                "Включить звук у себя"
                                            } else {
                                                "Отключить звук у себя"
                                            })
                                            .clicked()
                                        {
                                            self.cmd(Cmd::PeerMute {
                                                ssrc,
                                                muted: !muted,
                                            });
                                            ui.close_menu();
                                        }
                                        if ui.button(VIEW_PROFILE).clicked() {
                                            self.core.lock().profile_dialog =
                                                Some(p.profile.user_id);
                                            ui.close_menu();
                                        }
                                    });
                                }
                            });
                        });
                },
            );
        }
    }
}

#[test]
fn call_strip_centers_labels_and_buttons() {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let identity = Arc::new(crypto::Identity::load_or_create(dir.path()).unwrap());
    let (core, _backend) = build_core(
        dir.path().into(),
        identity,
        storage::Storage::open_memory().unwrap(),
        Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        },
        [0; 32],
        &rt,
    )
    .unwrap();
    let ctx = egui::Context::default();
    let tx = {
        let mut c = core.lock();
        let profile = c.self_profile();
        c.call
            .begin(
                "test".into(),
                ChatId::new(),
                "Тест".into(),
                [1; 32],
                1,
                profile,
            )
            .unwrap();
        c.call.mark_active();
        c.cmd_tx.clone()
    };
    let mut app = ZvonokApp::new(core, tx, &ctx);
    for width in [1512., 1080., 940., 740., 540.] {
        let rows = call_rows(width, false);
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 480.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.call_bar(ui, rows));
            },
        );
        let center = |label: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with(label) => {
                        assert!(t.pos.x + t.galley.size().x < width, "{label} {width}");
                        Some(t.pos.y + t.galley.size().y * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let top = center("Вы одни");
        assert!(center("Тест") < top && center("00:") > top);
        assert!(((center("Тест") + center("00:")) * 0.5 - top).abs() <= 1.5);
        let x = |label: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with(label) => {
                        Some((t.pos.x, t.pos.x + t.galley.size().x))
                    }
                    _ => None,
                })
                .unwrap()
        };
        for (a, b) in [
            (SCREEN, "Звук вкл"),
            ("Звук вкл", "Устройства"),
            ("Устройства", LEAVE_CALL),
        ] {
            assert!(x(a).1 < x(b).0, "{a} / {b} width={width}");
        }
        for (label, index) in [
            (SCREEN, rows - 1),
            (LEAVE_CALL, rows - 1),
            ("Звук вкл", rows - 1),
            ("Устройства", rows - 1),
        ] {
            let error = center(label) - top - index as f32 * 40.;
            assert!(error.abs() <= 1.5, "{label} offset={error} width={width}");
        }
    }
}
