//! Декор терминала. Статические маски и короткие переходы по событиям.
//! Символьная заставка вынесена в модуль `art` (пресеты и свой рисунок).
use super::*;
use egui::{pos2, vec2, ColorImage, Rect, Stroke, TextureHandle, TextureOptions};

pub(super) fn heading(ui: &mut Ui, label: &str, reserve: f32) {
    let a = accent(ui);
    let start = ui.cursor().left();
    let end = start + ui.available_width() - reserve;
    ui.add_space(12.0);
    let r = ui.label(title(label.to_uppercase(), 19.0).color(a)).rect;
    let y = r.center().y;
    let line = Stroke::new(1.25_f32, a);
    let p = ui.painter();
    p.hline(start..=r.left() - 5.0, y, line);
    p.vline(start, y..=y + 11.0, line);
    if end > r.right() + 8.0 {
        p.hline(r.right() + 7.0..=end, y, line);
        p.vline(end, y..=y + 11.0, line);
    }
}

#[derive(Default)]
pub(super) struct Effects {
    glow: glow::Glow,
    grain: Option<TextureHandle>,
    lines: Option<TextureHandle>,
    event: Option<(Option<ChatId>, bool, Color32, u16)>,
    started: Option<f64>,
    layers: Vec<egui::LayerId>,
    panel: Option<(egui::LayerId, f64)>,
    press: Option<(egui::Pos2, f64)>,
}

impl Effects {
    pub(super) fn paint(&mut self, ctx: &egui::Context, core: &Arc<Mutex<Core>>, live: bool) {
        let (fx, lines, active, settings) = {
            let c = core.lock();
            (
                c.settings.effects,
                c.settings.scanlines,
                c.active,
                c.show_settings,
            )
        };
        if !fx.enabled || !terminal_active(ctx) {
            self.event = None;
            self.started = None;
            self.panel = None;
            self.press = None;
            return;
        }
        let (now, visible) =
            ctx.input(|i| (i.time, i.focused && i.viewport().minimized != Some(true)));
        let a = ctx.style().visuals.hyperlink_color;
        let screen = ctx.screen_rect();
        let p = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("crt-screen"),
        ));
        if fx.glow && fx.glow_strength > 0 {
            self.glow.paint(ctx, fx.glow_strength);
        }
        let pixels = screen.size() * ctx.pixels_per_point();
        if lines && fx.scan_strength > 0 {
            let lines = self.lines.get_or_insert_with(|| {
                let mut img = ColorImage::new([1, 4], Color32::TRANSPARENT);
                img.pixels[0] = Color32::WHITE;
                ctx.load_texture("crt-lines", img, TextureOptions::NEAREST_REPEAT)
            });
            let uv = Rect::from_min_size(egui::Pos2::ZERO, vec2(1., pixels.y / 4.));
            p.image(
                lines.id(),
                screen,
                uv,
                Color32::from_black_alpha((fx.scan_strength.min(100) as f32 * 0.42) as u8),
            );
        }
        if fx.noise && fx.noise_strength > 0 {
            let grain = self.grain.get_or_insert_with(|| {
                let mut img = ColorImage::new([128, 128], Color32::TRANSPARENT);
                let mut seed = 413u32;
                for pixel in &mut img.pixels {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    *pixel = Color32::from_white_alpha((seed >> 24) as u8);
                }
                ctx.load_texture("crt-grain", img, TextureOptions::NEAREST_REPEAT)
            });
            // Noise advances on existing redraws only. No wakeups when idle.
            let step = if visible && fx.animate {
                (now * 9.).floor() as u32 % 128
            } else {
                0
            };
            let offset = pos2((step * 53 % 128) as f32, (step * 37 % 128) as f32) / 128.;
            let tint = Color32::from_rgb_additive(a.r(), a.g(), a.b())
                .gamma_multiply(fx.noise_strength.min(100) as f32 * 0.00125);
            p.image(
                grain.id(),
                screen,
                Rect::from_min_size(offset, pixels / 128.),
                tint,
            );
        }
        let event = (active, settings, a, fx.duration_ms);
        let trigger = self.event.replace(event) != Some(event);
        if !fx.animate {
            self.event = None;
        }
        let motion = fx.animate && visible && !live;
        if fx.animate && visible {
            let layers = ctx.memory(|m| {
                m.layer_ids()
                    .filter(|id| {
                        matches!(id.order, egui::Order::Middle | egui::Order::Foreground)
                            && m.areas().is_visible(id)
                    })
                    .collect::<Vec<_>>()
            });
            if let Some(&id) = layers.iter().rev().find(|id| !self.layers.contains(id)) {
                self.panel = Some((id, now));
            }
            self.layers = layers;
            if let Some(pos) = ctx.input(|i| {
                i.pointer
                    .any_pressed()
                    .then(|| i.pointer.interact_pos())
                    .flatten()
            }) {
                self.press = Some((pos, now));
            }
            let duration = fx.duration_ms.clamp(160, 700) as f64 / 1000.;
            let color = Color32::from_rgb_additive(a.r(), a.g(), a.b());
            let overlay = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Tooltip,
                egui::Id::new("terminal-feedback"),
            ));
            if let Some((id, start)) = self.panel {
                let t = ((now - start) / duration) as f32;
                if let Some(rect) = ctx
                    .memory(|m| m.area_rect(id.id))
                    .filter(|_| t < 1. && self.layers.contains(&id))
                {
                    let rect = rect.intersect(screen);
                    let painter = overlay.with_clip_rect(rect);
                    let ink = color.gamma_multiply((1. - t) * 0.84);
                    painter.rect_stroke(rect.shrink(1.), 0., Stroke::new(1.5_f32, ink));
                    let y = rect.top() + rect.height() * t;
                    painter.hline(
                        rect.x_range(),
                        y,
                        Stroke::new(2.0_f32, ink.gamma_multiply(0.6)),
                    );
                    painter.rect_filled(
                        Rect::from_min_max(pos2(rect.left(), y - 16.), pos2(rect.right(), y)),
                        0.,
                        ink.gamma_multiply(0.055),
                    );
                } else {
                    self.panel = None;
                }
            }
            if let Some((pos, start)) = self.press {
                let t = ((now - start) / (duration * 0.68)) as f32;
                if t < 1.0 {
                    let fade = (1. - t).powi(2);
                    overlay.circle(
                        pos,
                        4. + 15. * t,
                        color.gamma_multiply(0.12 * fade),
                        Stroke::new(1.4_f32, color.gamma_multiply(0.74 * fade)),
                    );
                } else {
                    self.press = None;
                }
            }
            if self.press.is_some() || self.panel.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(if live {
                    42
                } else {
                    25
                }));
            }
        } else {
            self.press = None;
            self.panel = None;
        }
        if let Some(t) = progress(&mut self.started, now, trigger, motion, fx.duration_ms) {
            let y = screen.top() + screen.height() * t;
            let peak = (std::f32::consts::PI * t).sin();
            let color = Color32::from_rgb_additive(a.r(), a.g(), a.b());
            // Soft sweep and a short-lived phosphor trace across the title bar.
            let mut beam = egui::Mesh::default();
            for (dy, k) in [(-52., 0.), (0., 0.074), (4., 0.)] {
                for x in [screen.left(), screen.right()] {
                    beam.colored_vertex(pos2(x, y + dy), color.gamma_multiply(k * peak));
                }
            }
            beam.indices.extend([0, 1, 2, 2, 1, 3, 2, 3, 4, 4, 3, 5]);
            p.add(egui::Shape::mesh(beam));
            let x = screen.left() + screen.width() * t;
            let bottom = screen.top() + 51.;
            p.hline(
                (x - 86.).max(screen.left())..=x,
                bottom,
                Stroke::new(1.7_f32, color.gamma_multiply(peak * 0.85)),
            );
            ctx.request_repaint_after(std::time::Duration::from_millis(42));
        }
    }
}

fn progress(
    start: &mut Option<f64>,
    now: f64,
    trigger: bool,
    enabled: bool,
    ms: u16,
) -> Option<f32> {
    if !enabled {
        *start = None;
        return None;
    }
    if trigger {
        *start = Some(now);
    }
    let fraction = (now - (*start)?) * 1000. / ms.clamp(160, 700) as f64;
    if !(0.0..1.0).contains(&fraction) {
        *start = None;
        return None;
    }
    Some(fraction as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sweep_stops_and_does_not_restart_when_idle() {
        let mut start = None;
        assert_eq!(progress(&mut start, 0., true, true, 400), Some(0.));
        assert_eq!(progress(&mut start, 0.2, false, true, 400), Some(0.5));
        assert_eq!(progress(&mut start, 0.401, false, true, 400), None);
        assert_eq!(progress(&mut start, 100., false, true, 400), None);
        assert_eq!(progress(&mut start, 101., true, false, 400), None);
        assert_eq!(progress(&mut start, 102., false, true, 400), None);
        assert!(progress(&mut start, 103., true, true, 400).is_some());
        assert_eq!(progress(&mut start, 103.1, false, false, 400), None);
        assert!(start.is_none());
    }
}
