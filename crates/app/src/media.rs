//! Inline media. Keep only the latest decoded frame for each visible attachment.
use anyhow::{ensure, Result};
use egui::{ColorImage, Context};
use parking_lot::Mutex;
use std::{
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
mod foundation;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Photo,
    Gif,
    Video,
    Audio,
}

fn kind(ext: &str) -> Option<Kind> {
    Some(match ext {
        "png" | "jpg" | "jpeg" | "webp" => Kind::Photo,
        "gif" => Kind::Gif,
        "mp4" | "mov" | "m4v" | "avi" | "wmv" | "webm" => Kind::Video,
        "wav" | "mp3" | "aac" | "m4a" | "flac" | "ogg" => Kind::Audio,
        _ => return None,
    })
}

pub fn voice(meta: &protocol::AttachmentMeta) -> bool {
    meta.name
        .strip_prefix("rec-")
        .and_then(|n| n.strip_suffix(".wav"))
        .is_some_and(|stamp| stamp.parse::<u64>().is_ok())
}

pub fn media_file(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .and_then(|ext| kind(&ext.to_ascii_lowercase()))
        .is_some()
}

#[derive(Default)]
struct State {
    frame: Option<ColorImage>,
    error: Option<String>,
    paused: bool,
    stopped: bool,
    done: bool,
    repeat: bool,
    progress: u8,
    duration: Duration,
    seek: Option<Duration>,
    scrub: Option<f32>,
    buffering: bool,
    volume: f32,
    elapsed: Duration,
    started: Option<Instant>,
}

impl State {
    fn time(&self) -> Duration {
        self.elapsed + self.started.map_or(Duration::ZERO, |start| start.elapsed())
    }
    fn pause(&mut self, pause: bool) {
        self.elapsed = self.time();
        self.started = (!pause && !self.buffering).then(Instant::now);
        self.paused = pause;
    }
}

pub struct Player {
    pub extension: String,
    kind: Kind,
    state: Arc<Mutex<State>>,
    ctx: Context,
}

struct Preview {
    kind: Kind,
    visible: bool,
    requested: bool,
    state: Arc<Mutex<State>>,
    texture: Option<egui::TextureHandle>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.state.lock().stopped = true;
    }
}

#[derive(Default)]
pub struct Feed {
    chat: Option<common::ChatId>,
    items: std::collections::HashMap<String, Preview>,
    expanded: Option<String>,
}

impl Feed {
    pub fn collapse(&mut self, ctx: &Context) {
        if self.expanded.take().is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
    }

    pub fn expanded_id(&self) -> Option<&str> {
        self.expanded.as_deref()
    }

    pub fn fullscreen(&self) -> bool {
        self.expanded.is_some()
    }

    pub fn begin(&mut self, ctx: &Context, chat: Option<common::ChatId>) -> bool {
        if self.chat != chat {
            self.items.clear();
            self.chat = chat;
        }
        if let Some(id) = &self.expanded {
            let mut close =
                ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            if let Some(item) = self.items.get_mut(id) {
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::none()
                            .fill(egui::Color32::BLACK)
                            .inner_margin(12.0),
                    )
                    .show(ctx, |ui| {
                        if ui.button("Закрыть · Esc").clicked() {
                            close = true;
                        }
                        if let Some(message) = item.state.lock().error.clone() {
                            ui.label(message);
                            return;
                        }
                        let size = ui.available_size();
                        close |=
                            item.picture(ui, egui::vec2(size.x, (size.y - 48.0).max(1.0)), true);
                        if item.kind == Kind::Video {
                            item.controls(ui);
                        }
                    });
            } else {
                close = true;
            }
            if close {
                self.collapse(ctx);
            }
            return true;
        }
        for item in self.items.values_mut() {
            item.visible = false;
        }
        false
    }

    pub fn finish(&mut self) {
        self.items.retain(|_, item| item.visible);
    }

    pub fn attachment(
        &mut self,
        ui: &mut egui::Ui,
        chat_id: common::ChatId,
        meta: &protocol::AttachmentMeta,
        tx: &crossbeam_channel::Sender<crate::core::Cmd>,
    ) {
        let Some(ext) = Path::new(&meta.name)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
        else {
            return;
        };
        let Some(kind) = kind(&ext) else { return };
        let id = &meta.attachment_id;
        let width = ui.available_width().clamp(1.0, 420.0);
        let size = egui::vec2(width, width * 0.56);
        let visible =
            ui.is_rect_visible(egui::Rect::from_min_size(ui.next_widget_position(), size));
        if kind != Kind::Audio && !visible {
            ui.allocate_space(size);
            if kind == Kind::Video {
                ui.allocate_space(egui::vec2(width, 30.0));
            }
            return;
        }
        if !self.items.contains_key(id) {
            let state = Arc::new(Mutex::new(State {
                volume: 1.0,
                paused: matches!(kind, Kind::Video | Kind::Audio),
                duration: if voice(meta) {
                    Duration::from_secs_f64(meta.size.saturating_sub(44) as f64 / 96000.0)
                } else {
                    Duration::ZERO
                },
                ..Default::default()
            }));
            self.items.insert(
                id.clone(),
                Preview {
                    kind,
                    visible: true,
                    requested: false,
                    state,
                    texture: None,
                },
            );
        }
        let item = self.items.get_mut(id).unwrap();
        item.visible = true;
        let error = item.state.lock().error.clone();
        if let Some(error) = error {
            ui.label(error);
            if ui.button("Повторить").clicked() {
                self.items.remove(id);
            }
            return;
        }
        if kind != Kind::Audio && item.picture(ui, size, false) {
            self.expanded = Some(id.clone());
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            if kind == Kind::Video {
                let mut state = item.state.lock();
                if state.done {
                    state.repeat = true;
                } else if state.paused {
                    state.pause(false);
                }
            }
        }
        if matches!(kind, Kind::Video | Kind::Audio) {
            item.controls(ui);
        }
        if !item.requested && (kind != Kind::Audio || !item.state.lock().paused) {
            item.requested = true;
            if kind == Kind::Audio {
                let mut state = item.state.lock();
                state.buffering = true;
                state.started = None;
            }
            let player = Player {
                extension: ext,
                kind,
                state: item.state.clone(),
                ctx: ui.ctx().clone(),
            };
            let _ = tx.send(crate::core::Cmd::Preview {
                chat_id,
                meta: meta.clone(),
                player,
            });
            if kind == Kind::Audio {
                self.items.retain(|other, entry| {
                    other == id || entry.kind != Kind::Audio || !entry.requested
                });
            }
        }
    }
}

fn stamp(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

impl Preview {
    fn picture(&mut self, ui: &mut egui::Ui, size: egui::Vec2, full: bool) -> bool {
        let frame = self.state.lock().frame.take();
        if let Some(image) = frame {
            if let Some(texture) = &mut self.texture {
                texture.set(image, egui::TextureOptions::LINEAR);
            } else {
                self.texture = Some(ui.ctx().load_texture(
                    "attachment",
                    image,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        let painter = ui.painter();
        painter.rect_filled(rect, 4.0, egui::Color32::from_black_alpha(100));
        let Some(texture) = &self.texture else {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("Загрузка · {}%", self.state.lock().progress),
                egui::FontId::proportional(15.0),
                ui.visuals().text_color(),
            );
            return false;
        };
        let scale = (size / texture.size_vec2()).min_elem();
        let image = egui::Rect::from_center_size(rect.center(), texture.size_vec2() * scale);
        painter.image(
            texture.id(),
            image,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
            egui::Color32::WHITE,
        );
        if !full && self.kind == Kind::Video && self.state.lock().paused {
            let c = rect.center();
            painter.circle_filled(c, 22., egui::Color32::from_black_alpha(174));
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(-6., -10.),
                    c + egui::vec2(10., 0.),
                    c + egui::vec2(-6., 10.),
                ],
                egui::Color32::WHITE,
                egui::Stroke::NONE,
            ));
        }
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }

    fn controls(&self, ui: &mut egui::Ui) {
        let mut state = self.state.lock();
        ui.horizontal_wrapped(|ui| {
            let paused = state.paused;
            let play = paused || state.done;
            let response = ui
                .add_sized([32.0, 30.0], egui::Button::new(""))
                .on_hover_text(if play {
                    "Воспроизвести"
                } else {
                    "Пауза"
                });
            let center = response.rect.center();
            let ink = ui.visuals().text_color();
            if play {
                ui.painter().add(egui::Shape::convex_polygon(
                    vec![
                        center + egui::vec2(-4., -7.),
                        center + egui::vec2(7., 0.),
                        center + egui::vec2(-4., 7.),
                    ],
                    ink,
                    egui::Stroke::NONE,
                ));
            } else {
                for offset in [-3.5, 3.5] {
                    ui.painter().rect_filled(
                        egui::Rect::from_center_size(
                            center + egui::vec2(offset, 0.),
                            egui::vec2(3.0, 13.0),
                        ),
                        0.5,
                        ink,
                    );
                }
            }
            if response.clicked() {
                if state.done {
                    state.repeat = true;
                } else {
                    state.pause(!paused);
                }
            }
            let mut position = state.time().min(state.duration).as_secs_f32();
            let duration = state.duration.as_secs_f32();
            if self.kind == Kind::Audio && duration > 0.0 {
                ui.spacing_mut().slider_width = (ui.available_width() - 240.0).clamp(75.0, 235.0);
                position = state.scrub.unwrap_or(position);
                let slider = ui.add(
                    egui::Slider::new(&mut position, 0.0..=duration)
                        .smart_aim(false)
                        .show_value(false)
                        .trailing_fill(true),
                );
                if slider.dragged() {
                    state.scrub = Some(position);
                } else if slider.changed() || slider.drag_stopped() || state.scrub.is_some() {
                    state.scrub = None;
                    let time = Duration::from_secs_f32(position);
                    state.seek = Some(time);
                    state.elapsed = time;
                    state.buffering = self.kind == Kind::Audio;
                    state.started = (!state.paused && !state.buffering).then(Instant::now);
                    state.repeat = state.done;
                }
                ui.label(format!(
                    "{} / {}",
                    stamp(Duration::from_secs_f32(position)),
                    stamp(state.duration)
                ));
            } else {
                ui.label(stamp(state.time()));
            }
            ui.spacing_mut().slider_width = 64.0;
            ui.label("Звук");
            ui.add(egui::Slider::new(&mut state.volume, 0.0..=1.0).show_value(false))
                .on_hover_text("Громкость");
            if self.requested && state.progress < 100 && !state.done {
                ui.weak(format!("{}%", state.progress));
            }
            if state.started.is_some() && !state.done && ui.is_rect_visible(response.rect) {
                ui.ctx().request_repaint_after(Duration::from_millis(16));
            }
        });
    }
}

impl Player {
    pub fn progress(&self, done: u64, total: u64) {
        let percent = ((done.saturating_mul(100)) / total.max(1)).min(100) as u8;
        let mut state = self.state.lock();
        if percent != state.progress {
            state.progress = percent;
            drop(state);
            self.ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub fn stopped(&self) -> bool {
        self.state.lock().stopped
    }
    pub fn error(&self, message: &str) {
        self.state.lock().error = Some(message.to_owned());
        self.ctx.request_repaint();
    }
    fn frame(&self, frame: ColorImage) {
        self.state.lock().frame = Some(frame);
        self.ctx.request_repaint();
    }
    fn wait(&self, timestamp: Duration) -> bool {
        loop {
            let state = self.state.lock();
            if state.stopped || state.seek.is_some() {
                return false;
            }
            let remaining = timestamp.saturating_sub(state.time());
            if !state.paused && remaining.is_zero() {
                return true;
            }
            let delay = if state.paused {
                Duration::from_millis(30)
            } else {
                remaining.min(Duration::from_millis(20))
            };
            drop(state);
            thread::sleep(delay);
        }
    }
    fn start(&self) {
        let mut state = self.state.lock();
        state.elapsed = state.seek.unwrap_or_default();
        state.buffering = self.kind == Kind::Audio;
        state.started = (!state.paused && !state.buffering).then(Instant::now);
        state.done = false;
        state.repeat = false;
        self.ctx.request_repaint();
    }
    pub fn play(&self, path: &Path, output: Option<&str>) {
        while !self.state.lock().stopped {
            let result = match self.kind {
                Kind::Gif => self.gif(path),
                Kind::Photo => self.photo(path),
                _ => foundation::play(self, path, output),
            };
            if let Err(e) = result {
                self.error(&format!("Не удалось открыть файл: {e}"));
                return;
            }
            if self.state.lock().stopped {
                return;
            }
            {
                let mut state = self.state.lock();
                if state.seek.is_some() {
                    continue;
                }
                state.elapsed = if self.kind == Kind::Audio && !state.duration.is_zero() {
                    state.duration
                } else {
                    state.time()
                };
                state.started = None;
                state.done = true;
            }
            self.ctx.request_repaint();
            loop {
                let state = self.state.lock();
                if state.stopped {
                    return;
                }
                if state.repeat {
                    break;
                }
                drop(state);
                thread::sleep(Duration::from_millis(60));
            }
        }
    }

    fn photo(&self, path: &Path) -> Result<()> {
        let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(192 * 1024 * 1024);
        limits.max_image_width = Some(12000);
        limits.max_image_height = Some(12000);
        reader.limits(limits);
        let mut photo = reader.decode()?;
        if photo.width() > 2048 || photo.height() > 2048 {
            photo = photo.thumbnail(2048, 2048);
        }
        let rgba = photo.into_rgba8();
        self.frame(ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            &rgba,
        ));
        let mut state = self.state.lock();
        state.done = true;
        state.stopped = true;
        Ok(())
    }

    fn gif(&self, path: &Path) -> Result<()> {
        use image::{AnimationDecoder, ImageDecoder};
        self.start();
        let mut time = Duration::ZERO;
        loop {
            let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(
                std::fs::File::open(path)?,
            ))?;
            let (w, h) = decoder.dimensions();
            ensure!(
                u64::from(w) * u64::from(h) <= 8_388_608,
                "Слишком большой GIF"
            );
            let mut count = 0;
            for frame in decoder.into_frames() {
                let frame = frame?;
                if !self.wait(time) {
                    return Ok(());
                }
                let (n, d) = frame.delay().numer_denom_ms();
                time = self.state.lock().time()
                    + Duration::from_millis(u64::from((n / d.max(1)).max(20)));
                self.frame(ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    frame.buffer(),
                ));
                count += 1;
            }
            ensure!(count > 0, "В GIF нет кадров");
            if count == 1 {
                return Ok(());
            }
        }
    }
}

#[test]
fn inline_picture_opens_fullscreen_and_esc_restores_feed() {
    let ctx = Context::default();
    let mut feed = Feed::default();
    let chat = common::ChatId::new();
    let (tx, rx) = crossbeam_channel::unbounded();
    let file = protocol::AttachmentMeta {
        attachment_id: "sample".into(),
        name: "pic.png".into(),
        size: 1,
        sha256_hex: String::new(),
    };
    let mut draw = |events| {
        ctx.run(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(820., 620.),
                )),
                ..Default::default()
            },
            |ctx| {
                if feed.begin(ctx, Some(chat)) {
                    return;
                }
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.scope_builder(egui::UiBuilder::new().sense(egui::Sense::click()), |ui| {
                        ui.push_id("media", |ui| feed.attachment(ui, chat, &file, &tx));
                    });
                });
                feed.finish();
            },
        )
    };
    draw(vec![]);
    let crate::core::Cmd::Preview { player, .. } = rx.try_recv().unwrap() else {
        panic!("preview command")
    };
    player.frame(ColorImage::new([64, 48], egui::Color32::WHITE));
    draw(vec![]);
    let pos = egui::pos2(100., 100.);
    let click = |pressed| {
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
    draw(click(true));
    let out = draw(click(false));
    assert!(out.viewport_output[&egui::ViewportId::ROOT]
        .commands
        .contains(&egui::ViewportCommand::Fullscreen(true)));
    let out = draw(vec![egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(out.viewport_output[&egui::ViewportId::ROOT]
        .commands
        .contains(&egui::ViewportCommand::Fullscreen(false)));
    draw(vec![]);
    assert!(rx.is_empty());
}

#[test]
fn voice_has_controls_before_transfer_and_stops_on_deletion() {
    let ctx = Context::default();
    let mut feed = Feed::default();
    let chat = common::ChatId::new();
    let (tx, rx) = crossbeam_channel::unbounded();
    let file = protocol::AttachmentMeta {
        attachment_id: "voice".into(),
        name: "rec-123456.wav".into(),
        size: 192044,
        sha256_hex: String::new(),
    };
    let mut draw = |events| {
        ctx.run(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                feed.begin(ctx, Some(chat));
                egui::CentralPanel::default().show(ctx, |ui| feed.attachment(ui, chat, &file, &tx));
                feed.finish();
            },
        )
    };
    let out = draw(vec![]);
    assert!(out.shapes.iter().any(
        |entry| matches!(&entry.shape,egui::Shape::Text(t) if t.galley.text()=="00:00 / 00:02")
    ));
    assert!(rx.is_empty());
    let pos = egui::pos2(22., 22.);
    for pressed in [true, false] {
        draw(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
    }
    let crate::core::Cmd::Preview { player, .. } = rx.try_recv().unwrap() else {
        panic!("missing player")
    };
    assert!(!player.stopped());
    assert_eq!(player.state.lock().time(), Duration::ZERO);
    let point = |x| egui::pos2(x, 22.);
    let button = |x, pressed| egui::Event::PointerButton {
        pos: point(x),
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    draw(vec![
        egui::Event::PointerMoved(point(90.)),
        button(90., true),
    ]);
    draw(vec![egui::Event::PointerMoved(point(170.))]);
    assert!(player.state.lock().scrub.is_some());
    assert!(player.state.lock().seek.is_none());
    draw(vec![button(170., false)]);
    assert!(player.state.lock().seek.is_some());
    feed.begin(&ctx, Some(chat));
    feed.finish();
    assert!(player.stopped());
}
