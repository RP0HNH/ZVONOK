use super::*;
use egui::{Align, Layout, ScrollArea};
impl ZvonokApp {
    pub(super) fn chat_view(&mut self, ui: &mut Ui, cid: ChatId) {
        let (view, me, calling, live, joining, compact, other, connected) = {
            let c = self.core.lock();
            let Some(v) = c.chats.get(&cid) else { return };
            let me = c.identity.user_id();
            let other = v
                .info
                .as_ref()
                .filter(|i| i.members.len() == 2)
                .and_then(|i| i.members.iter().find(|m| m.user_id != me))
                .map(|m| m.user_id);
            let connected = other.is_some_and(|o| c.node.is_connected(o));
            (
                v.clone(),
                me,
                c.call.in_chat(cid),
                c.call_rooms
                    .get(&cid)
                    .map(|roster| roster.participants.len()),
                c.joining_call == Some(cid),
                c.settings.compact,
                other,
                connected,
            )
        };
        ui.horizontal(|ui| {
            // Аватар ЧАТА (первая буква названия), не пользователя.
            self.avatar(
                ui,
                view.info.as_ref().map_or("", |i| i.avatar_b64.as_str()),
                &view.name(),
                36.0,
            );
            let reserve = if (live.is_some() || joining) && other.is_some() && connected {
                250.0
            } else {
                192.0
            };
            let width = (ui.available_width() - reserve).max(48.0);
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 0.0;
                let heading = if terminal(ui) {
                    title(view.name().to_uppercase(), 21.0).color(accent(ui))
                } else {
                    title(view.name(), 18.0)
                };
                ui.add(egui::Label::new(heading).truncate());
                if !view.available {
                    ui.small(HOST_UNAVAILABLE);
                } else if let Some(count) = live {
                    ui.label(
                        egui::RichText::new(format!("{LIVE_CALL} · {count}"))
                            .small()
                            .color(accent(ui)),
                    );
                } else if let Some(i) = &view.info {
                    ui.small(format!("Участников: {}", i.members.len()));
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button("\u{e712}", |ui| self.chat_menu(ui, cid))
                    .response
                    .on_hover_text("Управление чатом");
                if icon(ui, "\u{e716}", PARTICIPANTS).clicked() {
                    self.toggle_panel(true, ui.ctx());
                }
                if calling {
                    ui.label(RichText::new(IN_CALL).color(accent(ui)));
                } else if ui
                    .add_enabled(
                        view.available && !joining,
                        primary(
                            ui,
                            if joining {
                                "Подключение…"
                            } else if live.is_some() {
                                "Присоединиться"
                            } else {
                                "\u{e717}  Созвон"
                            },
                        ),
                    )
                    .on_disabled_hover_text(HOST_UNAVAILABLE)
                    .clicked()
                {
                    self.cmd(Cmd::StartCall(cid));
                }
            });
        });
        ui.separator();
        egui::TopBottomPanel::bottom(egui::Id::new(("editor", cid)))
            .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(0.0, 6.0)))
            .show_inside(ui, |ui| {
                self.editor(ui, cid, &view);
            });
        let mut earlier = self.pending_scroll.is_some()
            && self.pending_scroll == view.highlight
            && view.has_more
            && !view
                .messages
                .iter()
                .any(|m| Some(m.message_id) == view.highlight);
        ScrollArea::vertical()
            .id_salt(("history", cid))
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if view.has_more
                    && view.available
                    && !view.loading
                    && ui.button("Показать предыдущие сообщения").clicked()
                {
                    earlier = true;
                }
                if view.loading {
                    ui.spinner();
                }
                if view.messages.is_empty() && !view.loading {
                    ui.add_space((ui.available_height() * 0.32).max(0.0));
                    ui.vertical_centered(|ui| {
                        if terminal(ui) && ui.available_height() > 165.0 {
                            let text = art::resolve(&self.core.lock().settings);
                            let w = ui.available_width().min(320.0);
                            let h = (ui.available_height() - 120.0).max(40.0);
                            art::render(ui, &text, w, h);
                        } else {
                            logo(ui, 46.0);
                        }
                        ui.label(title(
                            if view.available {
                                "Здесь пока тихо"
                            } else {
                                HOST_UNAVAILABLE
                            },
                            20.0,
                        ));
                        ui.label(muted(
                            ui,
                            if view.available {
                                "Напишите первое сообщение или начните созвон."
                            } else {
                                "Переписка загрузится при подключении."
                            },
                        ));
                    });
                }
                for m in view.messages.iter() {
                    let own = m.author_id == me;
                    let highlight = view.highlight == Some(m.message_id);
                    let bg = if highlight {
                        ui.visuals().selection.bg_fill
                    } else if own {
                        if terminal(ui) {
                            ui.visuals().faint_bg_color
                        } else {
                            ui.visuals().panel_fill
                        }
                    } else {
                        Color32::TRANSPARENT
                    };
                    let mut message = md::MessageText::default();
                    let resp = ui
                        .scope_builder(
                            egui::UiBuilder::new()
                                .id_salt(m.message_id)
                                .sense(egui::Sense::click()),
                            |ui| {
                                egui::Frame::none()
                                    .fill(bg)
                                    .rounding(radius(ui, 10.0))
                                    .inner_margin(if compact { 4.0 } else { 10.0 })
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_top(|ui| {
                                            let has_download = m.attachments.iter().any(|a| {
                                                crate::media::media_file(&a.name)
                                                    && !crate::media::voice(a)
                                            });
                                            if !compact || has_download {
                                                ui.allocate_ui_with_layout(
                                                    egui::vec2(32., 32.),
                                                    Layout::top_down(Align::Center),
                                                    |ui| {
                                                        if !compact {
                                                            let (al, aa) =
                                                                self.user_profile(m.author_id);
                                                            self.avatar(ui, &aa, &al, 32.);
                                                        }
                                                        for a in &m.attachments {
                                                            if crate::media::media_file(&a.name)
                                                                && !crate::media::voice(a)
                                                                && icon(
                                                                    ui,
                                                                    "\u{e896}",
                                                                    &format!(
                                                                        "Скачать {} · {} КБ",
                                                                        a.name,
                                                                        a.size.div_ceil(1024)
                                                                    ),
                                                                )
                                                                .clicked()
                                                            {
                                                                self.save_attachment(cid, a);
                                                            }
                                                        }
                                                    },
                                                );
                                            }
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 3.0;
                                                ui.horizontal_wrapped(|ui| {
                                                    ui.label(
                                                        title(
                                                            if own {
                                                                "Вы"
                                                            } else {
                                                                &m.author_login
                                                            },
                                                            if terminal(ui) { 17.0 } else { 14.5 },
                                                        )
                                                        .color(if own {
                                                            accent(ui)
                                                        } else {
                                                            ui.visuals().text_color()
                                                        }),
                                                    );
                                                    ui.label(
                                                        muted(ui, &fmt_time(m.created_utc_ms))
                                                            .small(),
                                                    );
                                                    if m.edited_utc_ms.is_some() {
                                                        ui.small("изменено");
                                                    }
                                                    if own {
                                                        match view.statuses.get(&m.message_id) {
                                                            Some(MsgStatus::Failed(e)) => {
                                                                ui.colored_label(
                                                                    ui.visuals().error_fg_color,
                                                                    e,
                                                                );
                                                            }
                                                            Some(MsgStatus::Sending) => {
                                                                ui.small(SENDING);
                                                            }
                                                            Some(MsgStatus::Saved) => {
                                                                ui.small("\u{e73e}")
                                                                    .on_hover_text(SAVED_ON_HOST);
                                                            }
                                                            Some(MsgStatus::Delivered) => {
                                                                ui.small("\u{e73e}\u{e73e}")
                                                                    .on_hover_text(DELIVERED);
                                                            }
                                                            None => {}
                                                        }
                                                    }
                                                });
                                                if let Some(id) = m.reply_to {
                                                    let label = view
                                                        .messages
                                                        .iter()
                                                        .find(|msg| msg.message_id == id)
                                                        .map(|msg| {
                                                            format!(
                                                                "↳ {}   {}",
                                                                msg.author_login,
                                                                msg.body_md
                                                                    .lines()
                                                                    .next()
                                                                    .unwrap_or("Вложение")
                                                            )
                                                        })
                                                        .unwrap_or_else(|| {
                                                            "↳ Ответ на сообщение".into()
                                                        });
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(label)
                                                                .small()
                                                                .color(accent(ui)),
                                                        )
                                                        .truncate(),
                                                    );
                                                }
                                                if !m.body_md.is_empty() {
                                                    md::render_message(
                                                        ui,
                                                        &m.body_md,
                                                        &mut message,
                                                    );
                                                }
                                                for a in &m.attachments {
                                                    ui.push_id(&a.attachment_id, |ui| {
                                                        self.media.attachment(
                                                            ui,
                                                            cid,
                                                            a,
                                                            &self.cmd_tx,
                                                        );
                                                    });
                                                    if !crate::media::media_file(&a.name)
                                                        && ui
                                                            .add(
                                                                egui::Button::new(format!(
                                                                    "\u{e896}   {}   ·   {} КБ",
                                                                    a.name,
                                                                    a.size.div_ceil(1024)
                                                                ))
                                                                .truncate(),
                                                            )
                                                            .on_hover_text(SAVE_AS)
                                                            .clicked()
                                                    {
                                                        self.save_attachment(cid, a);
                                                    }
                                                }
                                            });
                                        });
                                    });
                                ui.response()
                            },
                        )
                        .inner;
                    if highlight && self.pending_scroll == view.highlight {
                        resp.scroll_to_me(Some(Align::Center));
                        self.pending_scroll = None;
                    }

                    message.menu.as_ref().unwrap_or(&resp).context_menu(|ui| {
                        message.actions(ui);
                        if ui.button(REPLY).clicked() {
                            if let Some(v) = self.core.lock().chats.get_mut(&cid) {
                                if v.editing.take().is_some() {
                                    v.draft = std::mem::take(&mut v.saved_draft);
                                }
                                v.reply_to = Some(m.message_id);
                            }
                            ui.close_menu();
                        }
                        if ui.button(COPY_TEXT).clicked() {
                            ui.ctx().copy_text(md::plain_text(&m.body_md));
                            ui.close_menu();
                        }
                        if ui.button(COPY_MD).clicked() {
                            ui.ctx().copy_text(m.body_md.clone());
                            ui.close_menu();
                        }
                        if m.author_id == me && ui.button(EDIT).clicked() {
                            let mut c = self.core.lock();
                            if let Some(v) = c.chats.get_mut(&cid) {
                                if v.editing.is_none() {
                                    v.saved_draft = std::mem::take(&mut v.draft);
                                }
                                v.editing = Some(m.message_id);
                                v.preview = false;
                                v.reply_to = None;
                                v.draft = m.body_md.clone();
                            }
                            ui.close_menu();
                        }
                        let can_delete =
                            own || view.info.as_ref().is_some_and(|info| info.owner_id == me);
                        if can_delete && ui.button("Удалить у всех").clicked() {
                            self.cmd(Cmd::DeleteMsg {
                                chat_id: cid,
                                message_id: m.message_id,
                            });
                            ui.close_menu();
                        }
                    });
                }
            });
        if earlier && view.available && !view.loading {
            self.cmd(Cmd::LoadHistory {
                chat_id: cid,
                before: view.messages.first().map(|m| m.seq),
            });
        }
    }

    fn save_attachment(&self, chat_id: ChatId, meta: &protocol::AttachmentMeta) {
        if let Some(dest) = rfd::FileDialog::new()
            .set_file_name(messaging::sanitize_file_name(&meta.name))
            .save_file()
        {
            self.cmd(Cmd::DownloadFile {
                chat_id,
                meta: meta.clone(),
                dest,
            });
        }
    }

    fn editor(&mut self, ui: &mut Ui, cid: ChatId, view: &ChatView) {
        let (recording, transfers) = {
            let c = self.core.lock();
            (c.record_started, c.transfers.clone())
        };
        if let Some((destination, t)) = recording {
            if destination != cid {
                if ui.button("К записи в другом чате").clicked() {
                    self.select_chat(destination);
                }
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("● Запись   {}", fmt_timer(t.elapsed())),
                );
                if ui.button("Остановить и отправить").clicked() {
                    self.cmd(Cmd::StopRecord { send_to: Some(cid) });
                }
                if ui.button(CANCEL).clicked() {
                    self.cmd(Cmd::CancelRecord);
                }
            });
            return;
        }
        if !transfers.is_empty() {
            ScrollArea::vertical()
                .id_salt("progress")
                .max_height(52.0)
                .show(ui, |ui| {
                    for t in transfers {
                        if let Some(err) = t.error {
                            if ui.button(format!("{} · {err}   ×", t.name)).clicked() {
                                self.core.lock().transfers.retain(|v| v.id != t.id);
                            }
                        } else {
                            ui.add(
                                egui::ProgressBar::new(t.progress)
                                    .text(t.name)
                                    .show_percentage(),
                            );
                        }
                    }
                });
        }
        if !view.available {
            ui.weak("Отправка станет доступна при подключении к хосту.");
            return;
        }
        let mut draft = view.draft.clone();
        let mut preview = view.preview;
        let mut submit = false;
        let mut cancel = false;
        let height = (ui.ctx().screen_rect().height() * 0.16).clamp(44.0, 126.0);
        let id = egui::Id::new(("message", cid));
        egui::Frame::none()
            .fill(ui.visuals().panel_fill)
            .stroke(if ui.memory(|m| m.has_focus(id)) {
                egui::Stroke::new(1.0_f32, accent(ui))
            } else {
                ui.visuals().window_stroke
            })
            .rounding(radius(ui,13.0))
            .inner_margin(egui::Margin::symmetric(12.0, 8.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if view.editing.is_some() || view.reply_to.is_some() {
                    ui.horizontal(|ui| {
                        if icon(ui, "\u{e711}", CANCEL).clicked() {
                            cancel = true;
                        }
                        let text = if view.editing.is_some() {
                            "Редактирование сообщения".to_string()
                        } else {
                            view.messages
                                .iter()
                                .find(|m| Some(m.message_id) == view.reply_to)
                                .map_or_else(
                                    || REPLY.into(),
                                    |m| format!("Ответ · {}   {}", m.author_login, m.body_md),
                                )
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(text).color(accent(ui)),
                            )
                            .truncate(),
                        );
                    });
                }
                ScrollArea::vertical()
                    .id_salt(("input", cid))
                    .max_height(height)
                    .show(ui, |ui| {
                        if preview {
                            md::render_markdown(ui, &draft);
                        } else {
                            let input = ui.add(
                                egui::TextEdit::multiline(&mut draft)
                                    .id(id)
                                    .frame(false)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(1)
                                    .return_key(egui::KeyboardShortcut::new(
                                        egui::Modifiers::SHIFT,
                                        egui::Key::Enter,
                                    ))
                                    .hint_text(muted(ui, "Напишите сообщение…")),
                            );
                            input.context_menu(|ui|{
                                let range=egui::TextEdit::load_state(ui.ctx(),id).and_then(|state|state.cursor.char_range());
                                let selected=range.is_some_and(|range|range.primary.index!=range.secondary.index);
                                for (label,command,enabled) in [
                                    ("Копировать",egui::ViewportCommand::RequestCopy,selected),
                                    ("Вырезать",egui::ViewportCommand::RequestCut,selected),
                                    ("Вставить",egui::ViewportCommand::RequestPaste,true),
                                ]{
                                    if ui.add_enabled(enabled,egui::Button::new(label)).clicked(){
                                        ui.close_menu();
                                        input.request_focus();
                                        ui.ctx().send_viewport_cmd(command);
                                    }
                                }
                                if ui.button("Выделить всё").clicked(){
                                    let mut state=egui::TextEdit::load_state(ui.ctx(),id).unwrap_or_default();
                                    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0),egui::text::CCursor::new(draft.chars().count()))));
                                    state.store(ui.ctx(),id);
                                    ui.close_menu();
                                    input.request_focus();
                                }
                            });
                            submit = input.has_focus()
                                && ui.input_mut(|i| {
                                    i.events.iter().any(|e|matches!(e,egui::Event::Key{key:egui::Key::Enter,pressed:true,modifiers,repeat:false,..} if modifiers.is_none()))
                                });
                        }
                    });
                ui.horizontal(|ui| {
                    if icon(ui, "\u{e723}", ATTACH).clicked() {
                        if let Some(path) = rfd::FileDialog::new().pick_file() {
                            self.cmd(Cmd::AttachFile { chat_id: cid, path });
                        }
                    }
                    ui.menu_button("Aa", |ui| {
                        for (name, before, placeholder, after) in [
                            ("Полужирный","**","текст","**"),
                            ("Курсив","*","текст","*"),
                            ("Зачёркнутый","~~","текст","~~"),
                            ("Код","`","код","`"),
                            ("Блок кода","\n~~~\n","код","\n~~~\n"),
                            ("Список","\n- ","пункт","\n"),
                            ("Цитата","\n> ","цитата","\n"),
                            ("Ссылка","[","Название","](https://example.org)"),
                            ("Таблица","\n| ","A"," | Б |\n| --- | --- |\n| 1 | 2 |\n"),
                        ] {
                            if ui.button(name).clicked() {
                                let mut state = egui::TextEdit::load_state(ui.ctx(),id).unwrap_or_default();
                                let selection = insert_format(&mut draft,state.cursor.char_range(),before,placeholder,after);
                                state.cursor.set_char_range(Some(selection));
                                state.store(ui.ctx(),id);
                                ui.memory_mut(|m| m.request_focus(id));
                                preview = false;
                                ui.close_menu();
                            }
                        }
                    })
                    .response
                    .on_hover_text("Форматирование Markdown");
                    if ui
                        .selectable_label(preview, if preview { "К тексту" } else { PREVIEW })
                        .clicked()
                    {
                        preview = !preview;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let valid = !draft.trim().is_empty()
                            && draft.len() <= common::limits::MAX_MESSAGE_BYTES;
                        let label = if view.editing.is_some() {
                            "Сохранить"
                        } else if ui.available_width() > 176.0 {
                            "Отправить  \u{e724}"
                        } else {
                            "\u{e724}"
                        };
                        submit = (ui
                            .add_enabled(valid, primary(ui, label))
                            .on_hover_text("Enter — отправить · Shift+Enter — новая строка")
                            .clicked()
                            || submit)
                            && valid;
                        if icon(ui, "\u{e720}", "Записать голосовое сообщение").clicked()
                        {
                            self.cmd(Cmd::StartRecord(cid));
                        }
                    });
                });
                if draft.len() > common::limits::MAX_MESSAGE_BYTES {
                    ui.colored_label(ui.visuals().error_fg_color, "Сообщение длиннее 64 КБ");
                }
            });
        if cancel || draft != view.draft || preview != view.preview || submit {
            let mut c = self.core.lock();
            let Some(v) = c.chats.get_mut(&cid) else {
                return;
            };
            if cancel {
                if v.editing.take().is_some() {
                    v.draft = std::mem::take(&mut v.saved_draft);
                }
                v.reply_to = None;
                v.preview = false;
                return;
            }
            v.preview = preview && !submit;
            v.draft = draft.clone();
            if submit {
                if let Some(mid) = view.editing {
                    self.cmd(Cmd::EditMsg {
                        chat_id: cid,
                        message_id: mid,
                        body: draft,
                    });
                } else {
                    self.cmd(Cmd::Send {
                        chat_id: cid,
                        body: draft,
                        reply_to: view.reply_to,
                        attachments: vec![],
                    });
                }
                ui.memory_mut(|m| m.request_focus(id));
            }
        }
    }
}

fn insert_format(
    text: &mut String,
    range: Option<egui::text::CCursorRange>,
    before: &str,
    placeholder: &str,
    after: &str,
) -> egui::text::CCursorRange {
    use egui::text::{CCursor, CCursorRange};
    let end = CCursor::new(text.chars().count());
    let [start, stop] = range.unwrap_or(CCursorRange::one(end)).sorted();
    let byte = |index| {
        text.char_indices()
            .nth(index)
            .map_or(text.len(), |(pos, _)| pos)
    };
    let span = byte(start.index)..byte(stop.index);
    let selected = if span.is_empty() {
        placeholder
    } else {
        &text[span.clone()]
    };
    let body = if matches!(before, "\n- " | "\n> ") {
        selected.replace('\n', before)
    } else {
        selected.to_owned()
    };
    let first = start.index.min(end.index) + before.chars().count();
    text.replace_range(span, &format!("{before}{body}{after}"));
    CCursorRange::two(
        CCursor::new(first),
        CCursor::new(first + body.chars().count()),
    )
}

#[test]
fn format_selection_and_caret_are_unicode_offsets() {
    use egui::text::{CCursor, CCursorRange};
    let mut text = "Я 🦊 тут".to_owned();
    let range = CCursorRange::two(CCursor::new(7), CCursor::new(4));
    insert_format(&mut text, Some(range), "**", "текст", "**");
    assert_eq!(text, "Я 🦊 **тут**");
    insert_format(
        &mut text,
        Some(CCursorRange::one(CCursor::new(1))),
        "*",
        "здесь",
        "*",
    );
    assert_eq!(text, "Я*здесь* 🦊 **тут**");
}
