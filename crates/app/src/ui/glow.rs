//! Glyph halos share a bounded atlas. The original egui font texture stays read-only.
use super::*;
use egui::{pos2, vec2, ColorImage, FontImage, Mesh, Rect, Shape, TextureHandle, TextureOptions};

const CELL: usize = 16;
const GRID: usize = 32;
const SIDE: usize = CELL * GRID;
const LIMIT: usize = 1500;

#[derive(Default)]
pub(super) struct Glow {
    cache: HashMap<(char, [u16; 2], [u16; 2]), Rect>,
    image: Option<TextureHandle>,
    scale: f32,
}

impl Glow {
    fn glyph(&mut self, src: &FontImage, g: &egui::epaint::text::Glyph) -> Option<Rect> {
        let uv = g.uv_rect;
        let key = (g.chr, uv.min, uv.max);
        if let Some(&tile) = self.cache.get(&key) {
            return Some(tile);
        }
        let slot = self.cache.len();
        if slot >= GRID * GRID {
            return None;
        }
        let [x, y] = uv.min.map(usize::from);
        let w = uv.max[0] as usize - x;
        let h = uv.max[1] as usize - y;
        if w == 0 || h == 0 || w > 128 || h > 128 {
            return None;
        }
        // Sample an 8x8 mask, then convolve with a separable binomial kernel.
        let mut mask = [[0.0; CELL]; CELL];
        let size = w.max(h);
        for j in 0..h {
            for i in 0..w {
                let col = 4 + (size - w + 2 * i + 1) * 4 / size;
                let row = 4 + (size - h + 2 * j + 1) * 4 / size;
                mask[row][col] += src[(x + i, y + j)];
            }
        }
        let mut tmp = [[0.0; CELL]; CELL];
        blur(&mask, &mut tmp);
        blur(&tmp, &mut mask);
        let mut image = ColorImage::new([CELL, CELL], Color32::TRANSPARENT);
        let gain = 64.0 / (size * size) as f32;
        for (pixel, value) in image.pixels.iter_mut().zip(mask.into_iter().flatten()) {
            *pixel = Color32::from_white_alpha(((value * gain).powi(2) * 425.) as u8);
        }
        let origin = [slot % GRID * CELL, slot / GRID * CELL];
        self.image
            .as_mut()?
            .set_partial(origin, image, TextureOptions::LINEAR);
        let min = pos2(origin[0] as f32, origin[1] as f32) / SIDE as f32;
        let tile = Rect::from_min_size(min, vec2(1., 1.) / GRID as f32);
        self.cache.insert(key, tile);
        Some(tile)
    }

    pub(super) fn paint(&mut self, ctx: &egui::Context, strength: u8) {
        let scale = ctx.pixels_per_point();
        if self.scale != scale {
            self.cache.clear();
            self.scale = scale;
        }
        let texture = self
            .image
            .get_or_insert_with(|| {
                ctx.load_texture(
                    "glyph-halos",
                    ColorImage::new([SIDE, SIDE], Color32::TRANSPARENT),
                    TextureOptions::LINEAR,
                )
            })
            .id();
        let layers = ctx.memory(|m| m.layer_ids().collect::<Vec<_>>());
        let screen = ctx.screen_rect();
        let base = ctx.style().visuals.hyperlink_color;
        let atlas = ctx.fonts(|f| f.texture_atlas());
        let mut remaining = LIMIT;
        ctx.graphics_mut(|graphics| {
            let atlas = atlas.lock();
            for id in layers {
                let Some(list) = graphics.get_mut(id) else {
                    continue;
                };
                let mut mesh = Mesh::with_texture(texture);
                for entry in list.all_entries() {
                    let Shape::Text(t) = &entry.shape else {
                        continue;
                    };
                    let clip = entry.clip_rect.intersect(screen);
                    if !clip.is_positive()
                        || t.angle != 0.0
                        || !t.visual_bounding_rect().intersects(clip)
                    {
                        continue;
                    }
                    for row in &t.galley.rows {
                        if !row.rect.translate(t.pos.to_vec2()).intersects(clip) {
                            continue;
                        }
                        for g in &row.glyphs {
                            if remaining == 0 {
                                break;
                            }
                            let uv = g.uv_rect;
                            if uv.is_nothing() {
                                continue;
                            }
                            let color = t.override_text_color.unwrap_or(
                                t.galley.job.sections[g.section_index as usize].format.color,
                            );
                            let color = if color == Color32::PLACEHOLDER {
                                t.fallback_color
                            } else {
                                color
                            };
                            if color.r().max(color.g()).max(color.b()) < 90 {
                                continue;
                            }
                            let d = uv.size.max_elem();
                            let center = t.pos + g.pos.to_vec2() + uv.offset + uv.size * 0.5;
                            if !clip.contains(center) {
                                continue;
                            }
                            let Some(tile) = self.glyph(atlas.image(), g) else {
                                continue;
                            };
                            let intensity = strength.min(100) as f32
                                * 0.01
                                * t.opacity_factor
                                * if g.font_height >= 17.0 { 0.65 } else { 0.32 };
                            let tint = Color32::from_rgb_additive(base.r(), base.g(), base.b())
                                .gamma_multiply(intensity);
                            let r = Rect::from_center_size(center, vec2(2. * d, 2. * d));
                            let crop = r.intersect(clip);
                            let map = egui::emath::RectTransform::from_to(r, tile);
                            mesh.add_rect_with_uv(crop, map.transform_rect(crop), tint);
                            remaining -= 1;
                        }
                    }
                    if remaining == 0 {
                        break;
                    }
                }
                if !mesh.is_empty() {
                    list.add(screen, Shape::mesh(mesh));
                }
                if remaining == 0 {
                    break;
                }
            }
        });
    }
}

// Transpose while filtering so both passes have contiguous reads.
fn blur(src: &[[f32; CELL]; CELL], dst: &mut [[f32; CELL]; CELL]) {
    for (y, row) in src.iter().enumerate() {
        for (x, a) in row.windows(7).enumerate() {
            dst[x + 3][y] =
                (a[0] + a[6] + 6. * (a[1] + a[5]) + 15. * (a[2] + a[4]) + 20. * a[3]) / 64.;
        }
    }
}
