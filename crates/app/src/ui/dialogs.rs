use super::*;
impl ZvonokApp {
    pub(super) fn toasts(&mut self, ctx: &egui::Context) {
        let toasts = self.core.lock().toasts.clone();
        if toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::new("toasts"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -75.0])
            .show(ctx, |ui| {
                ui.set_max_width(320.0);
                for t in toasts.iter().rev() {
                    let color = match t.kind {
                        ToastKind::Error => ui.visuals().error_fg_color,
                        _ => ui.visuals().text_color(),
                    };
                    egui::Frame::none()
                        .fill(ui.visuals().window_fill)
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            ui.visuals().widgets.noninteractive.bg_stroke.color,
                        ))
                        .inner_margin(8.0)
                        .rounding(radius(ui, 6.0))
                        .show(ui, |ui| {
                            ui.colored_label(color, &t.text);
                            if t.kind == ToastKind::IncomingScreen {
                                ui.horizontal(|ui| {
                                    if ui.button(ACCEPT).clicked() {
                                        self.cmd(Cmd::AcceptScreen);
                                    }
                                    if ui.button(DECLINE).clicked() {
                                        self.cmd(Cmd::DeclineScreen);
                                    }
                                });
                            }
                        });
                    ui.add_space(4.0);
                }
            });
    }

    pub(super) fn notifications_menu(&self, ui: &mut Ui) {
        let (friends, invites, busy) = {
            let c = self.core.lock();
            (
                c.friend_requests.clone(),
                c.invites.clone(),
                c.processing_invites.clone(),
            )
        };
        let count = friends.len() + invites.len();
        let label = if count == 0 {
            "\u{e7ed}".into()
        } else {
            format!("\u{e7ed} {count}")
        };
        ui.menu_button(label, |ui| {
            ui.set_min_width(240.0);
            ui.label(title("Уведомления", 18.0).color(accent(ui)));
            if count == 0 {
                ui.label(muted(ui, "Нет необработанных уведомлений"));
                return;
            }
            egui::ScrollArea::vertical()
                .max_height(ui.ctx().screen_rect().height() * 0.55)
                .show(ui, |ui| {
                    if !friends.is_empty() {
                        ui.label(muted(ui, "Заявки в друзья"));
                        for person in &friends {
                            ui.push_id(person.user_id, |ui| {
                                ui.label(egui::RichText::new(&person.login).strong());
                                ui.horizontal(|ui| {
                                    if ui.button(ACCEPT).clicked() {
                                        self.cmd(Cmd::FriendAccept(person.user_id));
                                    }
                                    if ui.button(DECLINE).clicked() {
                                        self.cmd(Cmd::FriendDecline(person.user_id));
                                    }
                                });
                            });
                        }
                    }
                    if !invites.is_empty() {
                        if !friends.is_empty() {
                            ui.separator();
                        }
                        ui.label(muted(ui, "Приглашения в чаты"));
                        for (chat, token) in &invites {
                            ui.push_id(chat.chat_id, |ui| {
                                ui.label(egui::RichText::new(&chat.name).strong());
                                ui.add_enabled_ui(!busy.contains(&chat.chat_id), |ui| {
                                    ui.horizontal(|ui| {
                                        if ui.button(ACCEPT).clicked() {
                                            self.cmd(Cmd::AcceptInvite {
                                                chat_id: chat.chat_id,
                                                token: token.clone(),
                                            });
                                        }
                                        if ui.button(DECLINE).clicked() {
                                            self.cmd(Cmd::DeclineInvite {
                                                chat_id: chat.chat_id,
                                                token: token.clone(),
                                            });
                                        }
                                    });
                                });
                            });
                        }
                    }
                });
        })
        .response
        .on_hover_text("Уведомления");
    }

    pub(super) fn dialogs(&mut self, ctx: &egui::Context) {
        self.settings_window(ctx);
        self.create_chat_dialog(ctx);
        self.connect_dialog(ctx);
        self.profile_dialog(ctx);
        self.transfer_dialog(ctx);
        self.delete_dialog(ctx);
        self.second_call_dialog(ctx);
        self.exit_dialog(ctx);
        self.rename_dialog(ctx);
    }

    pub(super) fn rename_dialog(&mut self, ctx: &egui::Context) {
        let cid = self.core.lock().renaming;
        let Some(cid) = cid else { return };
        let mut open = true;
        egui::Window::new("Переименовать чат")
            .resize(|resize| dialog_size(ctx, resize, 86.0))
            .vscroll(true)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.text_edit_singleline(&mut self.rename_buf);
                ui.horizontal(|ui| {
                    if ui.button(CONFIRM).clicked() && !self.rename_buf.trim().is_empty() {
                        self.cmd(Cmd::Rename {
                            chat_id: cid,
                            name: self.rename_buf.clone(),
                        });
                        self.core.lock().renaming = None;
                    }
                    if ui.button(CANCEL).clicked() {
                        self.core.lock().renaming = None;
                    }
                });
            });
        if !open {
            self.core.lock().renaming = None;
        }
    }

    pub(super) fn create_chat_dialog(&mut self, ctx: &egui::Context) {
        let mut open = self.core.lock().create_dialog;
        if !open {
            return;
        }
        let mut close = false;
        egui::Window::new(CREATE_CHAT)
            .resize(|resize| dialog_size(ctx, resize, 345.0))
            .vscroll(true)
            .default_width(350.0)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.label("Название");
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.new_chat_name)
                        .desired_width(f32::INFINITY)
                        .char_limit(common::limits::MAX_CHAT_NAME_CHARS)
                        .hint_text("Например, Общий чат"),
                );
                let mut candidates = {
                    let c = self.core.lock();
                    let mut map = std::collections::BTreeMap::new();
                    for p in c.discovered.values() {
                        if let Some(id) = UserId::from_hex(&p.user_id_hex) {
                            map.insert(id, p.login.clone());
                        }
                    }
                    for f in &c.friends {
                        map.insert(f.profile.user_id, f.profile.login.clone());
                    }
                    for id in c.node.connected() {
                        map.entry(id).or_insert_with(|| c.host.login_of(id));
                    }
                    map
                };
                for &id in &self.invitees {
                    candidates.entry(id).or_insert_with(|| id.short());
                }
                if candidates.is_empty() {
                    ui.weak("Участников можно пригласить позже.");
                } else {
                    ui.label(format!("Пригласить  ·  {}", self.invitees.len()));
                    egui::ScrollArea::vertical()
                        .max_height(170.0)
                        .show(ui, |ui| {
                            for (id, name) in candidates {
                                let mut checked = self.invitees.contains(&id);
                                if ui
                                    .checkbox(&mut checked, name)
                                    .on_hover_text(id.short())
                                    .changed()
                                {
                                    if checked {
                                        self.invitees.insert(id);
                                    } else {
                                        self.invitees.remove(&id);
                                    }
                                }
                            }
                        });
                }
                ui.separator();
                ui.horizontal(|ui| {
                    let valid = !self.new_chat_name.trim().is_empty()
                        && self.invitees.len() < common::limits::MAX_MEMBERS;
                    if ui.add_enabled(valid, primary(ui, CREATE_CHAT)).clicked()
                        || (valid
                            && input.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        self.cmd(Cmd::CreateChat {
                            name: self.new_chat_name.clone(),
                            invitees: self.invitees.iter().copied().collect(),
                        });
                        close = true;
                    }
                    if ui.button(CANCEL).clicked() {
                        close = true;
                    }
                });
            });
        if !open || close {
            self.core.lock().create_dialog = false;
            self.invitees.clear();
            self.new_chat_name.clear();
        }
    }
    fn connect_dialog(&mut self, ctx: &egui::Context) {
        let mut open = self.core.lock().connect_dialog;
        if !open {
            return;
        }
        let mut close = false;
        egui::Window::new("Подключение")
            .resize(|resize| dialog_size(ctx, resize, 346.0))
            .vscroll(true)
            .default_width(388.0)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                let (mut peers, on) = {
                    let c = self.core.lock();
                    (
                        c.discovered.values().cloned().collect::<Vec<_>>(),
                        c.settings.discovery,
                    )
                };
                peers.sort_by(|a, b| a.login.cmp(&b.login));
                ui.label(title("Виртуальная сеть ZVONOK",16.));
                ui.weak("В другом городе? Попросите друга нажать на свой профиль внизу окна и прислать приглашение.");
                ui.add(egui::TextEdit::singleline(&mut self.connect_addr)
                    .hint_text("Приглашение zv://, код zv1 или IP:порт").desired_width(f32::INFINITY));
                ui.separator();
                ui.label(title("Рядом в LAN",16.));
                if peers.is_empty() {
                    ui.weak(if on {
                        "В локальной сети никого нет."
                    } else {
                        "Автообнаружение выключено в настройках."
                    });
                }
                egui::ScrollArea::vertical()
                    .max_height(164.0)
                    .show(ui, |ui| {
                        for p in peers {
                            let addr =
                                std::net::SocketAddr::new(p.addr.ip(), p.tcp_port).to_string();
                            if ui
                                .selectable_label(
                                    self.connect_addr == addr,
                                    format!("{}   ·   {addr}", p.login),
                                )
                                .clicked()
                            {
                                self.connect_addr = addr;
                            }
                        }
                    });
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    let ready = !self.connect_addr.trim().is_empty();
                    if ui.add_enabled(ready, primary(ui, ADD_FRIEND)).clicked() {
                        self.cmd(Cmd::FriendRequestAddr(self.connect_addr.clone()));
                        close = true;
                    }
                    if ui
                        .add_enabled(ready, egui::Button::new("Подключиться"))
                        .clicked()
                    {
                        self.cmd(Cmd::Connect(self.connect_addr.clone()));
                        close = true;
                    }
                    if ui.button(CANCEL).clicked() {
                        close = true;
                    }
                });
            });
        if !open || close {
            self.core.lock().connect_dialog = false;
        }
    }

    pub(super) fn profile_dialog(&mut self, ctx: &egui::Context) {
        let user = self.core.lock().profile_dialog;
        let Some(user) = user else { return };
        let mut open = true;
        let (login, avatar, online, status) = {
            let c = self.core.lock();
            let me = c.identity.user_id();
            let p = if user == me {
                Some(c.self_profile())
            } else {
                c.host.profile_of(user)
            };
            let (l, a, st) = match p {
                Some(p) => (p.login, p.avatar_b64, p.status),
                None => (c.host.login_of(user), String::new(), PresenceStatus::Online),
            };
            (l, a, c.node.is_connected(user), st)
        };
        egui::Window::new(format!("{VIEW_PROFILE}: {login}"))
            .resize(|resize| dialog_size(ctx, resize, 146.0))
            .vscroll(true)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    self.avatar(ui, &avatar, &login, 64.0);
                    ui.vertical(|ui| {
                        ui.label(title(&login, 18.0));
                        ui.label(status_label(status, online));
                        ui.label(muted(ui, &format!("ID: {}", user.short())));
                        let addr = network::vlan::Address::from(user).to_string();
                        if ui
                            .link(&addr)
                            .on_hover_text("Скопировать адрес внутри ZVONOK")
                            .clicked()
                        {
                            ui.ctx().copy_text(addr);
                        }
                    });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(COPY_ID).clicked() {
                        ui.ctx().copy_text(user.to_hex());
                    }
                    if ui.button(OPEN_CHAT).clicked() {
                        self.open_personal_chat(user);
                        self.core.lock().profile_dialog = None;
                    }
                });
            });
        if !open {
            self.core.lock().profile_dialog = None;
        }
    }

    pub(super) fn transfer_dialog(&mut self, ctx: &egui::Context) {
        let data = self.core.lock().transfer_dialog;
        let Some((cid, new_owner, version)) = data else {
            return;
        };
        let mut open = true;
        let login = self.core.lock().host.login_of(new_owner);
        egui::Window::new(TRANSFER_OWNER)
            .resize(|resize| dialog_size(ctx, resize, 94.0))
            .vscroll(true)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.label(format!("Получатель: {login}"));
                ui.colored_label(ui.visuals().warn_fg_color, TRANSFER_WARN);
                ui.horizontal(|ui| {
                    if ui.button(CONFIRM).clicked() {
                        self.cmd(Cmd::TransferOwner {
                            chat_id: cid,
                            new_owner,
                            version,
                        });
                    }
                    if ui.button(CANCEL).clicked() {
                        self.core.lock().transfer_dialog = None;
                    }
                });
            });
        if !open {
            self.core.lock().transfer_dialog = None;
        }
    }

    pub(super) fn delete_dialog(&mut self, ctx: &egui::Context) {
        let cid = self.core.lock().delete_dialog;
        let Some(cid) = cid else { return };
        let mut open = true;
        let name = self
            .core
            .lock()
            .chats
            .get(&cid)
            .map(|v| v.name())
            .unwrap_or_default();
        egui::Window::new(DELETE_CHAT)
            .resize(|resize| dialog_size(ctx, resize, 152.0))
            .vscroll(true)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.label(format!("Чат: «{name}»"));
                ui.colored_label(ui.visuals().error_fg_color, DELETE_CHAT_WARN);
                ui.label("Введите название чата для подтверждения:");
                ui.text_edit_singleline(&mut self.delete_confirm_buf);
                ui.horizontal(|ui| {
                    let ok = self.delete_confirm_buf == name;
                    if ui.add_enabled(ok, egui::Button::new(DELETE)).clicked() {
                        self.cmd(Cmd::DeleteChat {
                            chat_id: cid,
                            name: self.delete_confirm_buf.clone(),
                        });
                    }
                    if ui.button(CANCEL).clicked() {
                        self.core.lock().delete_dialog = None;
                    }
                });
            });
        if !open {
            self.core.lock().delete_dialog = None;
        }
    }

    pub(super) fn second_call_dialog(&mut self, ctx: &egui::Context) {
        let target = self.core.lock().second_call_dialog;
        let Some(target) = target else { return };
        let mut open = true;
        egui::Window::new(SECOND_CALL)
            .resize(|resize| dialog_size(ctx, resize, 98.0))
            .vscroll(true)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.label(SECOND_CALL);
                ui.horizontal(|ui| {
                    if ui.button("Завершить и перейти").clicked() {
                        self.cmd(Cmd::SwitchCall(target));
                    }
                    if ui.button(CANCEL).clicked() {
                        self.core.lock().second_call_dialog = None;
                    }
                });
            });
        if !open {
            self.core.lock().second_call_dialog = None;
        }
    }

    pub(super) fn exit_dialog(&mut self, ctx: &egui::Context) {
        let mut open = self.core.lock().exit_dialog;
        if !open {
            return;
        }
        let (hosted, pending) = {
            let c = self.core.lock();
            (
                c.host
                    .hosted_chats()
                    .iter()
                    .map(|i| i.name.clone())
                    .collect::<Vec<_>>(),
                c.chats
                    .values()
                    .flat_map(|v| v.pending.iter().map(|p| p.label.clone()))
                    .collect::<Vec<_>>(),
            )
        };
        egui::Window::new("Завершение работы")
            .resize(|resize| dialog_size(ctx, resize, 178.0))
            .vscroll(true)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                if hosted.is_empty() && pending.is_empty() {
                    ui.label("Завершить голосовую сессию и выйти?");
                }
                if !hosted.is_empty() {
                    ui.colored_label(ui.visuals().warn_fg_color, EXIT_WARN_HOST);
                    for n in &hosted {
                        ui.label(format!("• {n}"));
                    }
                }
                if !pending.is_empty() {
                    ui.colored_label(ui.visuals().warn_fg_color, EXIT_WARN_PENDING);
                    for n in &pending {
                        ui.label(format!("• {n}"));
                    }
                }
                ui.horizontal(|ui| {
                    if self.tray.active && ui.button("В трей").clicked() {
                        self.core.lock().exit_dialog = false;
                        self.hide_to_tray();
                    }
                    if ui.button("Выйти").clicked() {
                        self.cmd(Cmd::Shutdown);
                    }
                    if ui.button(CANCEL).clicked() {
                        self.core.lock().exit_dialog = false;
                    }
                });
            });
        if !open {
            self.core.lock().exit_dialog = false;
        }
    }
}
