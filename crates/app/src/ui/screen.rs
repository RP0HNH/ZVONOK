//! Панель зрителя демонстрации экрана: кадр-текстура, курсор, захват ввода.

use super::*;

use protocol::InputEvent;

#[derive(Default)]
pub(super) struct Viewer {
    session: Option<String>,
    pub(super) full: bool,
    compact: bool,
    local_clipboard: bool,
    limit_scale: bool,
    remote_cursor: bool,
    last_position: Option<egui::Pos2>,
    buttons: [bool; 5],
    keys: std::collections::BTreeSet<u16>,
}

impl ZvonokApp {
    fn fullscreen(&mut self, ctx: &egui::Context) {
        self.viewer.full = !self.viewer.full;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.viewer.full));
    }

    pub(super) fn viewer_shortcuts(&mut self, ctx: &egui::Context) {
        let session = self
            .core
            .lock()
            .screen_view
            .as_ref()
            .map(|v| v.session_id.clone());
        if self.viewer.session != session {
            if self.viewer.full {
                self.fullscreen(ctx);
            }
            self.viewer = Viewer {
                session,
                ..Default::default()
            };
            self.screen_tex = None;
        }
        if self.viewer.session.is_none() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F11)) {
            self.fullscreen(ctx);
        }
        if self.viewer.full && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.fullscreen(ctx);
        }
    }

    fn release_input(&mut self) {
        let mut events = Vec::new();
        for (index, held) in self.viewer.buttons.iter_mut().enumerate() {
            if std::mem::take(held) {
                events.push(InputEvent::MouseButton {
                    button: index as u8,
                    down: false,
                });
            }
        }
        for vk in std::mem::take(&mut self.viewer.keys) {
            events.push(InputEvent::Key { vk, down: false });
        }
        self.viewer.last_position = None;
        if !events.is_empty() {
            self.cmd(Cmd::SendScreenInput(events));
        }
    }

    pub(super) fn screen_view(&mut self, ui: &mut Ui) {
        let file_paste = std::mem::take(&mut self.tray.file_paste);
        let info = {
            let c = self.core.lock();
            let Some(v) = &c.screen_view else { return };
            let login = c
                .friends
                .iter()
                .find(|f| f.profile.user_id == v.peer)
                .map(|f| f.profile.login.clone())
                .unwrap_or_else(|| format!("Узел {}", v.peer.short()));
            let frame = v.handle.latest.lock().unwrap().take();
            let cursor = *v.handle.cursor.lock().unwrap();
            let stats = v.handle.stats.lock().unwrap().clone();
            (
                login,
                v.control_allowed,
                v.mouse_only,
                v.capture_input,
                stats,
                frame,
                cursor,
                v.started.elapsed(),
            )
        };
        let (login, control_allowed, mouse_only, capture_input, stats, frame, cursor, elapsed) =
            info;
        let bounds = ui.available_rect_before_wrap();
        let tools = egui::Area::new(egui::Id::new("screen-controls"))
            .order(egui::Order::Foreground)
            .movable(false)
            .pivot(egui::Align2::CENTER_TOP)
            .fixed_pos(bounds.center_top() + egui::vec2(0.0, 6.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::none()
                    .inner_margin(7.0)
                    .fill(Color32::from_black_alpha(212))
                    .stroke(egui::Stroke::new(1.0_f32, accent(ui).gamma_multiply(0.55)))
                    .show(ui, |ui| {
                        ui.set_max_width((bounds.width() - 20.0).clamp(170.0, 540.0));
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .button(if self.viewer.compact {
                                    "Панель"
                                } else {
                                    "−"
                                })
                                .on_hover_text("Свернуть или раскрыть панель")
                                .clicked()
                            {
                                self.viewer.compact = !self.viewer.compact;
                            }
                            if self.viewer.compact {
                                return;
                            }
                            if !control_allowed {
                                if ui.button("Запросить управление").clicked() {
                                    self.cmd(Cmd::AskControl);
                                }
                            } else if ui
                                .button(if capture_input {
                                    "Отпустить · Esc"
                                } else {
                                    "Управлять"
                                })
                                .clicked()
                            {
                                if let Some(v) = self.core.lock().screen_view.as_mut() {
                                    v.capture_input = !capture_input && v.control_allowed;
                                }
                            }
                            if ui
                                .button(if self.viewer.full {
                                    "В окно"
                                } else {
                                    "Во весь экран"
                                })
                                .on_hover_text("F11")
                                .clicked()
                            {
                                self.fullscreen(ui.ctx());
                            }
                            if ui.button("Завершить").clicked() {
                                self.cmd(Cmd::StopScreen);
                            }
                        });
                        if !self.viewer.compact {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(muted(
                                    ui,
                                    &format!(
                                        "{} · {} · {:.0} к/с",
                                        login,
                                        fmt_timer(elapsed),
                                        stats.fps
                                    ),
                                ))
                                .on_hover_text(format!(
                                    "{:.0} кбит/с · потерь {}",
                                    stats.kbps, stats.lost_frames
                                ));
                                if let Some(v) = &self.core.lock().screen_view {
                                    use std::sync::atomic::Ordering;
                                    let mut volume = v.handle.volume.load(Ordering::Relaxed);
                                    if ui.add(egui::Slider::new(&mut volume, 0..=100).text("Звук ПК").suffix("%")).changed() {
                                        v.handle.volume.store(volume, Ordering::Relaxed);
                                    }
                                }
                                ui.toggle_value(&mut self.viewer.limit_scale, "До 100%")
                                    .on_hover_text("Не растягивать маленький кадр");
                                if control_allowed {
                                    ui.weak(if mouse_only {
                                        "Только мышь"
                                    } else {
                                        "Мышь + клавиатура"
                                    });
                                    if !mouse_only{
                                        let mut shared=!self.viewer.local_clipboard;
                                        if ui.checkbox(&mut shared,"Общий буфер").on_hover_text("Ctrl+C с удалённого ПК, Ctrl+V на удалённый ПК. Текст, изображения и файлы.").changed(){self.viewer.local_clipboard = !shared;}
                                        let mut c = self.core.lock();
                                        if let Some(percent) = c.clipboard.progress {
                                            ui.label(format!("{percent}%"));
                                            if !shared || ui.button("Отменить передачу").clicked() {
                                                c.clipboard.cancelled = true;
                                            }
                                        }
                                    }
                                    let mut sync = !self.viewer.remote_cursor;
                                    if ui.checkbox(&mut sync, "Синхронизация курсора").changed()
                                    {
                                        self.viewer.remote_cursor = !sync;
                                    }
                                } else {
                                    ui.label("Только просмотр");
                                }
                            });
                        }
                    })
            })
            .response
            .rect;
        if stats.stalled {
            ui.colored_label(ui.visuals().warn_fg_color, "Восстанавливаем изображение…");
        }
        if let Some(err) = &stats.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Ошибка: {err}"));
        }
        let avail = ui.available_size();
        let (resp, painter) = ui.allocate_painter(avail, egui::Sense::hover());
        let rect = resp.rect;
        // Новый кадр обновляет текстуру; между кадрами показываем предыдущий,
        // чтобы не было мерцания «Ожидание кадров…» на статичном столе.
        if let Some(f) = frame {
            let img = egui::ColorImage {
                size: [f.width, f.height],
                pixels: f
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| Color32::from_rgb(p[2], p[1], p[0]))
                    .collect(),
            };
            if let Some(texture) = self.screen_tex.as_mut() {
                texture.set(img, egui::TextureOptions::LINEAR);
            } else {
                self.screen_tex = Some(ui.ctx().load_texture(
                    "screen-view",
                    img,
                    egui::TextureOptions::LINEAR,
                ));
            }
            self.screen_size = (f.width, f.height);
        }
        if let Some(tex) = &self.screen_tex {
            let (w, h) = self.screen_size;
            let scale = (rect.width() / w as f32).min(rect.height() / h as f32).min(
                if self.viewer.limit_scale {
                    1.0
                } else {
                    f32::INFINITY
                },
            );
            let size = egui::vec2(w as f32 * scale, h as f32 * scale);
            let origin = rect.center() - size / 2.0;
            let img_rect = egui::Rect::from_min_size(origin, size);
            painter.image(
                tex.id(),
                img_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            // Only the visible canvas owns remote input. A click may be followed
            // by another move or PointerGone before egui gets to draw the frame.
            let on_canvas = |p| {
                img_rect.contains(p)
                    && ui.clip_rect().contains(p)
                    && !tools.contains(p)
                    && ui.ctx().layer_id_at(p) == Some(ui.layer_id())
            };
            let inside = ui.ctx().pointer_hover_pos().is_some_and(on_canvas);
            let dialog = {
                let c = self.core.lock();
                c.show_settings
                    || c.exit_dialog
                    || c.desktop.prompt.is_some()
                    || c.connect_dialog
                    || c.create_dialog
                    || c.search.open
                    || c.profile_dialog.is_some()
            };
            let active = capture_input
                && !dialog
                && self.remote.peer.is_none()
                && control_allowed
                && ui.input(|i| i.focused)
                && !ui.ctx().memory(|m| m.any_popup_open());
            if let Some((cx, cy)) =
                cursor.filter(|_| !active || !inside || self.viewer.remote_cursor)
            {
                let p = origin + egui::vec2(cx as f32 * scale, cy as f32 * scale);
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        p,
                        p + egui::vec2(0.0, 14.0),
                        p + egui::vec2(4.0, 10.0),
                        p + egui::vec2(9.0, 9.0),
                    ],
                    Color32::WHITE,
                    egui::Stroke::new(1.0_f32, Color32::BLACK),
                ));
            }
            let mut presses = Vec::new();
            if active {
                ui.input(|i| {
                    for event in &i.events {
                        if let egui::Event::PointerButton {
                            pressed: true, pos, ..
                        } = event
                        {
                            presses.push(*pos);
                        }
                    }
                });
                presses.retain(|&p| on_canvas(p));
            }
            if active && (inside || !presses.is_empty() || self.viewer.buttons.contains(&true)) {
                let keys = inside && !mouse_only && !ui.ctx().wants_keyboard_input();
                self.capture_screen_input(ui, img_rect, &presses, inside, keys, file_paste);
                painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, accent(ui)));
            } else {
                self.release_input();
            }
        } else {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Ожидание кадров…",
                egui::FontId::proportional(16.0),
                ui.visuals().text_color(),
            );
        }
    }

    fn capture_screen_input(
        &mut self,
        ui: &Ui,
        image: egui::Rect,
        presses: &[egui::Pos2],
        inside: bool,
        keys: bool,
        file_paste: bool,
    ) {
        let mut events = Vec::new();
        let viewer = &mut self.viewer;
        let mut clip = None;
        let move_pointer =
            |position: egui::Pos2, viewer: &mut Viewer, events: &mut Vec<InputEvent>| {
                if viewer.last_position != Some(position) {
                    let relative = (position - image.min) / image.size();
                    events.push(InputEvent::MouseMove {
                        x: relative.x.clamp(0.0, 1.0),
                        y: relative.y.clamp(0.0, 1.0),
                    });
                    viewer.last_position = Some(position);
                }
            };
        ui.input(|i| {
            for event in &i.events {
                match *event {
                    egui::Event::PointerButton {
                        button,
                        pressed,
                        pos,
                        ..
                    } if (button as usize) < 5 => {
                        let index = button as usize;
                        if (pressed && presses.contains(&pos))
                            || (!pressed && viewer.buttons[index])
                        {
                            // The host may have moved its own cursor since our last move.
                            viewer.last_position = None;
                            move_pointer(pos, viewer, &mut events);
                            viewer.buttons[index] = pressed;
                            events.push(InputEvent::MouseButton {
                                button: index as u8,
                                down: pressed,
                            });
                        }
                    }
                    egui::Event::Copy | egui::Event::Paste(_)
                        if keys && !viewer.local_clipboard =>
                    {
                        clip = Some(matches!(event, egui::Event::Copy));
                    }
                    _ if keys => keyboard(viewer, event, &mut events),
                    _ => {}
                }
            }
            if file_paste && keys && !i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))) {
                if viewer.local_clipboard {
                    keyboard(viewer, &egui::Event::Paste(String::new()), &mut events);
                } else {
                    clip = Some(false);
                }
            }
            if keys {
                modifiers(viewer, i.modifiers, &mut events);
            } else {
                for vk in std::mem::take(&mut viewer.keys) {
                    events.push(InputEvent::Key { vk, down: false });
                }
            }
            if let Some(pos) = i
                .pointer
                .hover_pos()
                .filter(|_| inside || viewer.buttons.contains(&true))
            {
                move_pointer(pos, viewer, &mut events);
            }
            let scroll = i.raw_scroll_delta;
            if inside && scroll != egui::Vec2::ZERO {
                events.push(InputEvent::Wheel {
                    dx: (scroll.x * 2.4) as i32,
                    dy: (scroll.y * 2.4) as i32,
                });
            }
        });
        if !events.is_empty() {
            self.cmd(Cmd::SendScreenInput(events));
        }
        if let (Some(copy), Some(session)) = (clip, self.viewer.session.clone()) {
            self.cmd(Cmd::Clipboard {
                session,
                copy,
                sequence: clipboard_win::seq_num().map_or(0, |s| s.get()),
            });
        }
    }
}

fn modifiers(viewer: &mut Viewer, mods: egui::Modifiers, out: &mut Vec<InputEvent>) {
    for (vk, down) in [(0x11, mods.ctrl), (0x10, mods.shift), (0x12, mods.alt)] {
        if if down {
            viewer.keys.insert(vk)
        } else {
            viewer.keys.remove(&vk)
        } {
            out.push(InputEvent::Key { vk, down });
        }
    }
}

fn keyboard(viewer: &mut Viewer, event: &egui::Event, out: &mut Vec<InputEvent>) {
    use egui::Event;
    match event {
        Event::Text(text) => out.extend(
            text.encode_utf16()
                .filter(|u| *u >= 32)
                .map(|unit| InputEvent::Unicode { unit }),
        ),
        Event::Copy | Event::Cut | Event::Paste(_) => {
            // Use the remote clipboard. Do not copy local clipboard contents over the network.
            let vk = match event {
                Event::Copy => 0x43,
                Event::Cut => 0x58,
                _ => 0x56,
            };
            let ctrl = viewer.keys.contains(&0x11);
            if !ctrl {
                out.push(InputEvent::Key {
                    vk: 0x11,
                    down: true,
                });
            }
            out.extend([
                InputEvent::Key { vk, down: true },
                InputEvent::Key { vk, down: false },
            ]);
            if !ctrl {
                out.push(InputEvent::Key {
                    vk: 0x11,
                    down: false,
                });
            }
        }
        Event::Key {
            key,
            physical_key,
            pressed,
            modifiers: mods,
            ..
        } => {
            if matches!(key, egui::Key::Escape | egui::Key::F11) {
                return;
            }
            modifiers(viewer, *mods, out);
            let Some(vk) = key_vk(physical_key.unwrap_or(*key)) else {
                return;
            };
            // Printable keys arrive separately as Unicode, including Cyrillic.
            if *pressed && !mods.ctrl && !mods.alt && matches!(vk,0x20|0x30..=0x39|0x41..=0x5a) {
                return;
            }
            if *pressed {
                viewer.keys.insert(vk);
            } else if !viewer.keys.remove(&vk) {
                return;
            }
            out.push(InputEvent::Key { vk, down: *pressed });
        }
        _ => {}
    }
}

fn key_vk(key: egui::Key) -> Option<u16> {
    use egui::Key;
    Some(match key {
        Key::A => 0x41,
        Key::B => 0x42,
        Key::C => 0x43,
        Key::D => 0x44,
        Key::E => 0x45,
        Key::F => 0x46,
        Key::G => 0x47,
        Key::H => 0x48,
        Key::I => 0x49,
        Key::J => 0x4A,
        Key::K => 0x4B,
        Key::L => 0x4C,
        Key::M => 0x4D,
        Key::N => 0x4E,
        Key::O => 0x4F,
        Key::P => 0x50,
        Key::Q => 0x51,
        Key::R => 0x52,
        Key::S => 0x53,
        Key::T => 0x54,
        Key::U => 0x55,
        Key::V => 0x56,
        Key::W => 0x57,
        Key::X => 0x58,
        Key::Y => 0x59,
        Key::Z => 0x5A,
        Key::Num0 => 0x30,
        Key::Num1 => 0x31,
        Key::Num2 => 0x32,
        Key::Num3 => 0x33,
        Key::Num4 => 0x34,
        Key::Num5 => 0x35,
        Key::Num6 => 0x36,
        Key::Num7 => 0x37,
        Key::Num8 => 0x38,
        Key::Num9 => 0x39,
        Key::Space => 0x20,
        Key::Enter => 0x0D,
        Key::Tab => 0x09,
        Key::Backspace => 0x08,
        Key::Delete => 0x2E,
        Key::Insert => 0x2D,
        Key::Home => 0x24,
        Key::End => 0x23,
        Key::PageUp => 0x21,
        Key::PageDown => 0x22,
        Key::ArrowLeft => 0x25,
        Key::ArrowUp => 0x26,
        Key::ArrowRight => 0x27,
        Key::ArrowDown => 0x28,
        Key::Escape => 0x1B,
        Key::F1 => 0x70,
        Key::F2 => 0x71,
        Key::F3 => 0x72,
        Key::F4 => 0x73,
        Key::F5 => 0x74,
        Key::F6 => 0x75,
        Key::F7 => 0x76,
        Key::F8 => 0x77,
        Key::F9 => 0x78,
        Key::F10 => 0x79,
        Key::F11 => 0x7A,
        Key::F12 => 0x7B,
        Key::F13 => 124,
        Key::F14 => 125,
        Key::F15 => 126,
        Key::F16 => 127,
        Key::F17 => 128,
        Key::F18 => 129,
        Key::F19 => 130,
        Key::F20 => 131,
        Key::F21 => 132,
        Key::F22 => 133,
        Key::F23 => 134,
        Key::F24 => 135,

        _ => return None,
    })
}

#[test]
fn russian_text_and_shortcuts() {
    let mut viewer = Viewer::default();
    let mut out = Vec::new();
    keyboard(&mut viewer, &egui::Event::Text("Я".into()), &mut out);
    assert!(matches!(
        out.as_slice(),
        [InputEvent::Unicode { unit: 1071 }]
    ));
    out.clear();
    keyboard(&mut viewer, &egui::Event::Copy, &mut out);
    assert!(matches!(
        out.as_slice(),
        [
            InputEvent::Key { vk: 17, down: true },
            InputEvent::Key { vk: 67, down: true },
            InputEvent::Key {
                vk: 67,
                down: false
            },
            InputEvent::Key {
                vk: 17,
                down: false
            }
        ]
    ));
}
