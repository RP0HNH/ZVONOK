use super::*;
use egui::{vec2, Align, Layout};
impl ZvonokApp {
    pub(super) fn find_personal_chat(&self, user: UserId) -> Option<ChatId> {
        let c = self.core.lock();
        c.chats
            .iter()
            .find(|(_, v)| {
                v.info
                    .as_ref()
                    .map(|i| i.members.len() == 2 && i.members.iter().any(|m| m.user_id == user))
                    .unwrap_or(false)
            })
            .map(|(k, _)| *k)
    }

    pub(super) fn open_personal_chat(&mut self, user: UserId) {
        if let Some(cid) = self.find_personal_chat(user) {
            self.select_chat(cid);
            return;
        }
        let login = self.core.lock().host.login_of(user);
        self.cmd(Cmd::CreateChat {
            name: format!("Диалог: {login}"),
            invitees: vec![user],
        });
    }

    pub(super) fn select_chat(&mut self, cid: ChatId) {
        self.drawer = None;
        let mut c = self.core.lock();
        c.open_tab(cid);
        if c.chats
            .get(&cid)
            .is_some_and(|v| v.messages.is_empty() && !v.loading)
        {
            self.cmd(Cmd::LoadHistory {
                chat_id: cid,
                before: None,
            });
        }
    }
    pub(super) fn open_search(&mut self) {
        self.search_focus = true;
        self.core.lock().search.open = true;
    }
    pub(super) fn toggle_panel(&mut self, people: bool, ctx: &egui::Context) {
        if ctx.screen_rect().width() < if people { 940.0 } else { 720.0 } {
            self.drawer = if self.drawer == Some(people) {
                None
            } else {
                Some(people)
            };
        } else {
            let mut c = self.core.lock();
            if people {
                c.show_members = !c.show_members;
                c.settings.hide_people = !c.show_members;
            } else {
                c.show_left = !c.show_left;
                c.settings.hide_chats = !c.show_left;
            }
            self.cmd(Cmd::SaveSettings);
        }
    }
    pub(super) fn header(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top")
            .frame(surface(ctx, false, 14.0, 9.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if icon(ui, "\u{e700}", "Показать или скрыть чаты").clicked()
                    {
                        self.toggle_panel(false, ctx);
                    }
                    if ui.available_width() > 520.0 {
                        logo(ui, 30.0);
                        if terminal(ui) {
                            ui.label(
                                title(APP_TITLE, 23.0)
                                    .color(accent(ui))
                                    .extra_letter_spacing(1.6),
                            );
                        } else {
                            ui.label(title(APP_TITLE, 17.0));
                        }
                    }
                    let space = ui.available_width();
                    let width = (space - 120.0).clamp(96.0, 440.0);
                    ui.add_space(((space - width - 140.0) / 2.0).max(0.0));
                    let open = self.core.lock().search.open;
                    if open {
                        let mut c = self.core.lock();
                        let resp = ui.add_sized(
                            [width - 38.0, 32.0],
                            egui::TextEdit::singleline(&mut c.search.query)
                                .id_salt("global")
                                .hint_text("Чаты, люди, сообщения и файлы")
                                .char_limit(180),
                        );
                        if std::mem::take(&mut self.search_focus) {
                            resp.request_focus();
                        }
                        if resp.changed() {
                            c.search.generation += 1;
                            c.search.hits.clear();
                            c.search.unavailable.clear();
                            c.search.searching = !c.search.query.trim().is_empty();
                            self.search_delay = Some(std::time::Instant::now());
                        }
                        if let Some(t) = self.search_delay {
                            if t.elapsed().as_millis() >= 200 {
                                self.cmd(Cmd::Search(c.search.query.clone()));
                                self.search_delay = None;
                            } else {
                                ctx.request_repaint_after(std::time::Duration::from_millis(210));
                            }
                        }
                        if icon(ui, "\u{e711}", "Закрыть поиск · Esc").clicked() {
                            c.search.open = false;
                        }
                    } else if ui
                        .add_sized(
                            [width, 34.0],
                            egui::Button::new(if width > 280.0 {
                                "\u{e721}    Поиск по чатам и сообщениям      Ctrl+F"
                            } else {
                                "\u{e721}   Поиск"
                            })
                            .truncate(),
                        )
                        .on_hover_text(SEARCH_TIP)
                        .clicked()
                    {
                        self.open_search();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.notifications_menu(ui);
                        if icon(ui, "\u{e716}", "Друзья и участники").clicked() {
                            self.toggle_panel(true, ctx);
                        }
                    });
                });
            });
    }
    pub(super) fn welcome(&mut self, ui: &mut Ui) {
        let has_chats = !self.core.lock().chats.is_empty();
        egui::ScrollArea::vertical().show(ui, |ui| {
            let retro = terminal(ui);
            let art_text = if retro {
                Some(art::resolve(&self.core.lock().settings))
            } else {
                None
            };
            let (art_w, art_h) = if let Some(t) = &art_text {
                let w = ui.available_width().min(560.0);
                let h = (ui.available_height() - 174.0).max(40.0);
                art::layout(ui, t, w, h)
            } else {
                (0.0, 0.0)
            };
            let height = if art_text.is_some() {
                art_h + 174.0
            } else {
                215.0
            };
            ui.add_space(((ui.available_height() - height) * 0.43).max(0.0));
            ui.vertical_centered(|ui| {
                if let Some(t) = &art_text {
                    art::render(ui, t, art_w.max(1.0), art_h.max(1.0));
                } else {
                    logo(ui, 68.0);
                }
                ui.add_space(8.0);
                ui.label(title(
                    if has_chats {
                        "Выберите чат"
                    } else {
                        "Начните общение"
                    },
                    25.0,
                ));
                ui.label(muted(
                    ui,
                    if has_chats {
                        "Откройте переписку в списке чатов или через поиск."
                    } else {
                        "Создайте чат или найдите собеседника в локальной сети."
                    },
                ));
                ui.add_space(12.0);
                if has_chats {
                    if ui.add(primary(ui, "Найти чат")).clicked() {
                        self.open_search();
                    }
                } else if ui
                    .add(primary(ui, " +   Создать чат "))
                    .on_hover_text("Ctrl+N")
                    .clicked()
                {
                    self.core.lock().create_dialog = true;
                }
                if ui.button("Найти собеседника").clicked() {
                    self.core.lock().connect_dialog = true;
                }
            });
        });
    }
    fn side(&self, ctx: &egui::Context, people: bool) -> egui::SidePanel {
        let c = self.core.lock();
        let right = (c.settings.panel_side == "right") != people;
        let id = egui::Id::new(("panel", people, right));
        let panel = if right {
            egui::SidePanel::right(id)
        } else {
            egui::SidePanel::left(id)
        };
        let max = if people {
            (ctx.available_rect().width() - 405.0).clamp(188.0, 350.0)
        } else {
            (ctx.screen_rect().width()
                - if c.show_members && ctx.screen_rect().width() >= 940.0 {
                    610.0
                } else {
                    410.0
                })
            .clamp(188.0, 360.0)
        };
        panel
            .default_width(if people {
                c.settings.people_width
            } else {
                c.settings.panel_width
            })
            .width_range(188.0..=max)
            .frame(surface(ctx, false, 12.0, 12.0))
    }
    pub(super) fn left_panel(&mut self, ctx: &egui::Context) {
        let r = self.side(ctx, false).show(ctx, |ui| self.chats(ui));
        self.core.lock().settings.panel_width = r.response.rect.width();
    }
    pub(super) fn right_panel(&mut self, ctx: &egui::Context) {
        let r = self.side(ctx, true).show(ctx, |ui| self.people(ui));
        self.core.lock().settings.people_width = r.response.rect.width();
    }
    fn section(ui: &mut Ui, label: &str, hint: &str) -> bool {
        ui.horizontal(|ui| {
            if terminal(ui) {
                display::heading(ui, label, 40.0);
            } else {
                ui.label(title(label, 18.0));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                icon(ui, "\u{e710}", hint).clicked()
            })
            .inner
        })
        .inner
    }
    pub(super) fn chats(&mut self, ui: &mut Ui) {
        if Self::section(ui, CHATS, "Создать чат · Ctrl+N") {
            self.core.lock().create_dialog = true;
        }
        let (mut list, active, compact) = {
            let c = self.core.lock();
            let list = c
                .chats
                .iter()
                .map(|(&id, v)| {
                    let pin = c.settings.pinned.contains(&id);
                    let subtitle: String = if !v.available {
                        HOST_UNAVAILABLE.into()
                    } else if c.call_rooms.contains_key(&id) {
                        LIVE_CALL.into()
                    } else if let Some(m) = v.messages.last() {
                        if m.body_md.is_empty() {
                            "Вложение".into()
                        } else {
                            m.body_md
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(80)
                                .collect()
                        }
                    } else if pin {
                        "Закреплён".into()
                    } else {
                        "Нет сообщений".into()
                    };
                    (id, v.name(), subtitle, pin, v.unread, v.available)
                })
                .collect::<Vec<_>>();
            (list, c.active, c.settings.compact)
        };
        list.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.1.cmp(&b.1)));
        egui::ScrollArea::vertical()
            .id_salt("chats")
            // Резерв под удалённую кнопку «Устройства» больше не нужен:
            // рисунок прижимается к самому низу панели, к блоку профиля.
            .max_height(ui.available_height().max(70.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if list.is_empty() {
                    ui.add_space(8.0);
                    ui.label(muted(ui, "Здесь появятся ваши чаты"));
                }
                for (id, name, sub, pin, unread, available) in list {
                    let badge = if unread > 0 {
                        unread.to_string()
                    } else if pin {
                        "\u{e718}".into()
                    } else {
                        String::new()
                    };
                    let label = if compact && sub != LIVE_CALL {
                        ""
                    } else {
                        &sub
                    };
                    let resp = self.row(
                        ui,
                        Row {
                            speaking: false,
                            name: &name,
                            sub: label,
                            avatar: "",
                            badge: &badge,
                            selected: active == Some(id),
                            dot: if available {
                                None
                            } else {
                                Some(ui.visuals().widgets.noninteractive.bg_stroke.color)
                            },
                        },
                    );
                    if resp.clicked() {
                        self.select_chat(id);
                    }
                    resp.context_menu(|ui| {
                        if ui.button(OPEN_CHAT).clicked() {
                            self.select_chat(id);
                            ui.close_menu();
                        }
                        self.chat_menu(ui, id);
                    });
                }
                if terminal(ui) && active.is_some() {
                    let space = ui.clip_rect().bottom() - ui.cursor().top();
                    let width = ui.available_width().min(212.0);
                    let text = art::resolve(&self.core.lock().settings);
                    let budget_h = (space - 12.0).max(1.0);
                    let art_height = art::layout(ui, &text, width, budget_h).1;
                    if space > art_height + 12.0 {
                        // Рисунок прижат к низу панели, вплотную к блоку профиля.
                        ui.add_space(space - art_height - 2.0);
                        ui.vertical_centered(|ui| art::render(ui, &text, width, budget_h));
                    }
                }
            });
    }
    pub(super) fn chat_menu(&mut self, ui: &mut Ui, id: ChatId) {
        let (owner, pin) = {
            let c = self.core.lock();
            (
                c.chats
                    .get(&id)
                    .and_then(|v| v.info.as_ref())
                    .is_some_and(|i| i.owner_id == c.identity.user_id()),
                c.settings.pinned.contains(&id),
            )
        };
        if ui.button(if pin { "Открепить" } else { PIN }).clicked() {
            let mut c = self.core.lock();
            if pin {
                c.settings.pinned.retain(|i| *i != id);
            } else {
                c.settings.pinned.push(id);
            }
            let pins = c.settings.pinned.clone();
            c.tabs.sort_by_key(|i| !pins.contains(i));
            c.persist_tabs();
            ui.close_menu();
        }
        if owner {
            if ui.button("Переименовать").clicked() {
                let mut c = self.core.lock();
                self.rename_buf = c.chats.get(&id).map(ChatView::name).unwrap_or_default();
                c.renaming = Some(id);
                ui.close_menu();
            }
            ui.menu_button(INVITE_TO_CHAT, |ui| {
                let c = self.core.lock();
                let mut found = false;
                for f in &c.friends {
                    if c.chats
                        .get(&id)
                        .and_then(|v| v.info.as_ref())
                        .is_some_and(|i| i.members.iter().any(|m| m.user_id == f.profile.user_id))
                    {
                        continue;
                    }
                    found = true;
                    if ui.button(&f.profile.login).clicked() {
                        self.cmd(Cmd::InviteUser {
                            chat_id: id,
                            user: f.profile.user_id,
                        });
                        ui.close_menu();
                    }
                }
                if !found {
                    ui.weak("Нет друзей для приглашения");
                }
            });
            ui.separator();
            if ui
                .button(RichText::new(DELETE_CHAT).color(ui.visuals().error_fg_color))
                .clicked()
            {
                self.core.lock().delete_dialog = Some(id);
                self.delete_confirm_buf.clear();
                ui.close_menu();
            }
        } else if ui.button(LEAVE).clicked() {
            self.cmd(Cmd::Leave(id));
            ui.close_menu();
        }
    }
    fn row(&mut self, ui: &mut Ui, row: Row<'_>) -> egui::Response {
        let h = if row.sub.is_empty() { 38.0 } else { 54.0 };
        let (rect, resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::click());
        if !ui.is_rect_visible(rect) {
            return resp;
        }
        let v = ui.visuals().clone();
        let bg = if row.selected {
            v.selection.bg_fill
        } else if resp.hovered() || resp.has_focus() {
            v.widgets.hovered.bg_fill
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, radius(ui, 9.0), bg);
        if terminal(ui) && (row.selected || resp.hovered() || resp.has_focus()) {
            ui.painter()
                .rect_stroke(rect.shrink(0.5), 0.0, v.selection.stroke);
            if row.selected {
                ui.painter().rect_filled(
                    egui::Rect::from_center_size(rect.left_center(), vec2(4.0, 16.0)),
                    0.0,
                    accent(ui),
                );
            }
        }
        let mut sub = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(vec2(8.0, 0.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        let size = if h > 40.0 { 34.0 } else { 28.0 };
        let av = self.avatar(&mut sub, row.avatar, row.name, size);
        if row.speaking {
            Self::voice_light(ui, av.rect);
        }
        if let Some(color) = row.dot {
            let pos = rect.left_center() + vec2(8.0 + size * 0.87, size * 0.36);
            ui.painter()
                .circle(pos, 4.6, color, egui::Stroke::new(1.5_f32, v.panel_fill));
        }
        let max = (sub.available_width() - if row.badge.is_empty() { 0.0 } else { 33.0 }).max(35.0);
        let truncated = sub
            .vertical(|ui| {
                ui.set_width(max);
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(if row.sub.is_empty() { 9.0 } else { 10.0 });
                let label = title(row.name, if terminal(ui) { 17.5 } else { 15.0 });
                let name = ui.add(egui::Label::new(label).truncate().selectable(false));
                if !row.sub.is_empty() {
                    let subtitle = if row.sub == LIVE_CALL {
                        RichText::new(row.sub).small().color(accent(ui))
                    } else {
                        muted(ui, row.sub).small()
                    };
                    ui.add(egui::Label::new(subtitle).truncate().selectable(false));
                }
                name.rect.width() >= max - 1.0
            })
            .inner;
        if !row.badge.is_empty() {
            let color = if row.badge == "★" && !terminal(ui) {
                Color32::from_rgb(233, 171, 45)
            } else {
                accent(ui)
            };
            ui.painter().text(
                rect.right_center() - vec2(18.0, 0.0),
                egui::Align2::CENTER_CENTER,
                row.badge,
                egui::FontId::proportional(15.0),
                color,
            );
        }
        if truncated {
            resp.on_hover_text(row.name)
        } else {
            resp
        }
    }
    pub(super) fn people(&mut self, ui: &mut Ui) {
        if Self::section(ui, FRIENDS, ADD_FRIEND) {
            self.core.lock().connect_dialog = true;
        }
        let (friends, info, me, connected, call) = {
            let c = self.core.lock();
            (
                c.friends.clone(),
                c.active
                    .and_then(|id| c.chats.get(&id))
                    .and_then(|v| v.info.clone()),
                c.identity.user_id(),
                c.node.connected(),
                c.call.active.clone(),
            )
        };
        let height = ui.available_height();
        egui::ScrollArea::vertical()
            .id_salt("friends")
            .max_height(if info.is_some() {
                height * 0.42
            } else {
                height
            })
            .show(ui, |ui| {
                if friends.is_empty() {
                    ui.label(muted(ui, "Пока нет друзей"));
                    if ui.link("Добавить друга").clicked() {
                        self.core.lock().connect_dialog = true;
                    }
                }
                for f in &friends {
                    let id = f.profile.user_id;
                    let online = connected.contains(&id);
                    let (fl, fa) = self.user_profile(id);
                    let r = self.row(
                        ui,
                        Row {
                            speaking: self.talking(id),
                            name: &fl,
                            avatar: &fa,
                            sub: status_label(f.profile.status, online),
                            badge: "",
                            selected: false,
                            dot: Some(status_color(ui, f.profile.status, online)),
                        },
                    );
                    if r.clicked() {
                        self.open_personal_chat(id);
                    }
                    r.context_menu(|ui| {
                        if ui.button(VIEW_PROFILE).clicked() {
                            self.core.lock().profile_dialog = Some(id);
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui
                            .add_enabled(online, egui::Button::new("Удалённый рабочий стол…"))
                            .on_disabled_hover_text("Друг не в сети")
                            .clicked()
                        {
                            self.remote.peer = Some(id);
                            ui.close_menu();
                        }
                        if ui.button(REMOVE_FRIEND).clicked() {
                            self.cmd(Cmd::FriendRemove(id));
                            ui.close_menu();
                        }
                        if ui.button(BLOCK).clicked() {
                            self.cmd(Cmd::Block(id, true));
                            ui.close_menu();
                        }
                    });
                }
            });
        let Some(info) = info else { return };
        ui.add_space(10.0);
        ui.separator();
        let label = format!("Участники  ·  {}", info.members.len());
        if terminal(ui) {
            ui.horizontal(|ui| display::heading(ui, &label, 0.0))
                .response
                .on_hover_text(&info.name);
        } else {
            ui.label(title(label, 16.0)).on_hover_text(&info.name);
        }
        egui::ScrollArea::vertical()
            .id_salt("members")
            .show(ui, |ui| {
                for m in &info.members {
                    let id = m.user_id;
                    let online = id == me || connected.contains(&id);
                    let participant = call
                        .as_ref()
                        .filter(|a| a.chat_id == info.chat_id)
                        .and_then(|a| a.participants.iter().find(|p| p.profile.user_id == id));
                    let sub = match participant {
                        Some(p) if p.mic_muted => "Микрофон выключен",
                        Some(_) => IN_CALL,
                        None if id == me => "Вы",
                        None if online => ONLINE,
                        _ => OFFLINE,
                    };
                    let (ul, ua) = self.user_profile(id);
                    let r = self.row(
                        ui,
                        Row {
                            speaking: self.talking(id),
                            name: &ul,
                            avatar: &ua,
                            sub,
                            badge: if info.owner_id == id { "★" } else { "" },
                            selected: false,
                            dot: Some(status_color(ui, PresenceStatus::Online, online)),
                        },
                    );
                    if r.clicked() {
                        if id == me {
                            self.core.lock().show_settings = true;
                        } else {
                            self.core.lock().profile_dialog = Some(id);
                        }
                    }
                    if id == me {
                        continue;
                    }
                    r.context_menu(|ui| {
                        if ui.button(VIEW_PROFILE).clicked() {
                            self.core.lock().profile_dialog = Some(id);
                            ui.close_menu();
                        }
                        let already = friends.iter().any(|f| f.profile.user_id == id);
                        if ui
                            .add_enabled(!already, egui::Button::new(ADD_FRIEND))
                            .on_disabled_hover_text("Уже в друзьях")
                            .clicked()
                        {
                            self.cmd(Cmd::FriendRequestAddr(id.to_hex()));
                            ui.close_menu();
                        }
                        if me == info.owner_id {
                            if ui.button(TRANSFER_OWNER).clicked() {
                                self.core.lock().transfer_dialog =
                                    Some((info.chat_id, id, info.version));
                                ui.close_menu();
                            }
                            if ui.button(KICK).clicked() {
                                self.cmd(Cmd::Kick {
                                    chat_id: info.chat_id,
                                    user: id,
                                });
                                ui.close_menu();
                            }
                        }
                    });
                }
            });
    }
    pub(super) fn tabs_bar(&mut self, ui: &mut Ui) {
        let tabs = self.core.lock().tabs.clone();
        if tabs.is_empty() {
            return;
        }
        egui::ScrollArea::horizontal()
            .id_salt("tabs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for cid in tabs {
                        let (name, active, pin) = {
                            let c = self.core.lock();
                            let Some(v) = c.chats.get(&cid) else { continue };
                            let pin = c.settings.pinned.contains(&cid);
                            let prefix = if v.available && c.call_rooms.contains_key(&cid) {
                                "\u{e717}  "
                            } else if pin {
                                "\u{e718}  "
                            } else {
                                ""
                            };
                            let count = if v.unread == 0 {
                                String::new()
                            } else {
                                format!(" · {}", v.unread)
                            };
                            (
                                format!("{prefix}{}{count}", v.name()),
                                c.active == Some(cid),
                                pin,
                            )
                        };
                        let r = ui
                            .add(
                                egui::Button::new(&name)
                                    .fill(if active {
                                        ui.visuals().selection.bg_fill
                                    } else {
                                        Color32::TRANSPARENT
                                    })
                                    .rounding(radius(ui, 8.0))
                                    .frame(active || !terminal(ui))
                                    .sense(egui::Sense::click_and_drag()),
                            )
                            .on_hover_text(&name);
                        if terminal(ui) && active {
                            ui.painter().hline(
                                r.rect.x_range(),
                                r.rect.bottom() - 0.5,
                                egui::Stroke::new(2.0_f32, accent(ui)),
                            );
                        }
                        if active && self.last_tab != Some(cid) {
                            r.scroll_to_me(None);
                        }
                        if r.clicked() {
                            self.select_chat(cid);
                        }
                        r.dnd_set_drag_payload(cid);
                        if let Some(src) = r.dnd_release_payload::<ChatId>() {
                            let mut c = self.core.lock();
                            if c.settings.pinned.contains(&src) == pin {
                                if let (Some(a), Some(b)) = (
                                    c.tabs.iter().position(|i| i == src.as_ref()),
                                    c.tabs.iter().position(|i| *i == cid),
                                ) {
                                    let old = c.tabs.remove(a);
                                    c.tabs.insert(b, old);
                                    c.persist_tabs();
                                }
                            }
                        }
                        r.context_menu(|ui| self.chat_menu(ui, cid));
                        if r.middle_clicked()
                            || icon(ui, "\u{e711}", "Закрыть вкладку · Ctrl+W").clicked()
                        {
                            self.core.lock().close_tab(cid);
                        }
                    }
                    if icon(ui, "\u{e710}", CREATE_CHAT).clicked() {
                        self.core.lock().create_dialog = true;
                    }
                });
            });
        ui.separator();
    }
    pub(super) fn search_panel(&mut self, ctx: &egui::Context) {
        let (mut hits, searching, unavailable, people) = {
            let c = self.core.lock();
            if !c.search.open || c.search.query.trim().is_empty() {
                return;
            }
            (
                c.search.hits.clone(),
                c.search.searching,
                c.search.unavailable.clone(),
                {
                    let q = c.search.query.to_lowercase();
                    c.friends
                        .iter()
                        .filter(|f| f.profile.login.to_lowercase().contains(&q))
                        .map(|f| (f.profile.user_id, f.profile.login.clone()))
                        .collect::<Vec<_>>()
                },
            )
        };
        hits.sort_by(|a, b| a.chat_name.cmp(&b.chat_name).then(b.seq.cmp(&a.seq)));
        egui::Area::new("results".into())
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 51.0])
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(12.0)
                    .show(ui, |ui| {
                        ui.set_width((ctx.screen_rect().width() - 55.0).min(510.0));
                        if searching {
                            ui.weak("Поиск…");
                        } else if hits.is_empty() && people.is_empty() {
                            ui.weak("Ничего не найдено");
                        }
                        if !unavailable.is_empty() {
                            ui.weak(format!("Недоступны: {}", unavailable.join(", ")));
                        }
                        egui::ScrollArea::vertical()
                            .max_height(ctx.screen_rect().height() * 0.48)
                            .show(ui, |ui| {
                                for (user, name) in people {
                                    if ui.button(format!("{name}  ·  {}", user.short())).clicked()
                                    {
                                        let mut c = self.core.lock();
                                        c.search.open = false;
                                        c.profile_dialog = Some(user);
                                    }
                                }
                                for h in hits {
                                    let text = format!("{}   ·   {}", h.chat_name, h.snippet);
                                    if !ui
                                        .add(egui::Button::new(text).frame(false).truncate())
                                        .clicked()
                                    {
                                        continue;
                                    }
                                    let mut c = self.core.lock();
                                    c.search.open = false;
                                    if c.chats.contains_key(&h.chat_id) {
                                        c.open_tab(h.chat_id);
                                        if h.seq > 0 {
                                            self.pending_scroll = Some(h.message_id);
                                            if let Some(v) = c.chats.get_mut(&h.chat_id) {
                                                v.highlight = self.pending_scroll;
                                            }
                                        }
                                        self.cmd(Cmd::LoadHistory {
                                            chat_id: h.chat_id,
                                            before: None,
                                        });
                                    }
                                }
                            });
                    });
            });
    }
}
struct Row<'a> {
    speaking: bool,
    name: &'a str,
    sub: &'a str,
    avatar: &'a str,
    badge: &'a str,
    selected: bool,
    dot: Option<Color32>,
}
