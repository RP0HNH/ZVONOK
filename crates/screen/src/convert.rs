//! Пиксельные конверсии конвейера: BGRA <-> NV12 (BT.601 limited) и
//! уменьшение кадра до целевого разрешения усреднением по области.

/// BGRA -> NV12: плоскость Y, затем чередующиеся U/V на 2x2.
pub fn bgra_to_nv12(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    debug_assert_eq!(bgra.len(), w * h * 4);
    let mut out = vec![0u8; w * h + w * h / 2];
    let (y, uv) = out.split_at_mut(w * h);
    for py in 0..h {
        for px in 0..w {
            let i = (py * w + px) * 4;
            let b = bgra[i] as i32;
            let g = bgra[i + 1] as i32;
            let r = bgra[i + 2] as i32;
            y[py * w + px] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
            if py % 2 == 0 && px % 2 == 0 {
                // среднее по блоку 2x2 (края кадра — по доступным пикселям)
                let mut sr = 0i32;
                let mut sg = 0i32;
                let mut sb = 0i32;
                let mut n = 0i32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let yy = py + dy;
                        let xx = px + dx;
                        if yy < h && xx < w {
                            let j = (yy * w + xx) * 4;
                            sb += bgra[j] as i32;
                            sg += bgra[j + 1] as i32;
                            sr += bgra[j + 2] as i32;
                            n += 1;
                        }
                    }
                }
                let r = sr / n;
                let g = sg / n;
                let b = sb / n;
                let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                let o = (py / 2) * w + (px & !1);
                uv[o] = u;
                uv[o + 1] = v;
            }
        }
    }
    out
}

/// NV12 -> BGRA (для текстуры egui). Буфер может быть выровнен (stride_w,
/// stride_h больше кадра) — лишние строки/столбцы отбрасываются.
pub fn nv12_to_bgra(nv12: &[u8], stride_w: usize, stride_h: usize, w: usize, h: usize) -> Vec<u8> {
    debug_assert!(nv12.len() >= stride_w * stride_h * 3 / 2);
    debug_assert!(w <= stride_w && h <= stride_h);
    let (y, uv) = nv12.split_at(stride_w * stride_h);
    let mut out = vec![0u8; w * h * 4];
    for py in 0..h {
        for px in 0..w {
            let yy = y[py * stride_w + px] as i32;
            let o = (py / 2) * stride_w + (px & !1);
            let u = uv[o] as i32 - 128;
            let v = uv[o + 1] as i32 - 128;
            let c = yy - 16;
            let r = (298 * c + 409 * v + 128) >> 8;
            let g = (298 * c - 100 * u - 208 * v + 128) >> 8;
            let b = (298 * c + 516 * u + 128) >> 8;
            let i = (py * w + px) * 4;
            out[i] = b.clamp(0, 255) as u8;
            out[i + 1] = g.clamp(0, 255) as u8;
            out[i + 2] = r.clamp(0, 255) as u8;
            out[i + 3] = 255;
        }
    }
    out
}

/// Уменьшение BGRA усреднением по области (для мониторов больше 1080p).
pub fn downscale_bgra(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let sy0 = dy * sh / dh;
        let sy1 = ((dy + 1) * sh / dh).max(sy0 + 1);
        for dx in 0..dw {
            let sx0 = dx * sw / dw;
            let sx1 = ((dx + 1) * sw / dw).max(sx0 + 1);
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let i = (sy * sw + sx) * 4;
                    for k in 0..4 {
                        acc[k] += src[i + k] as u64;
                    }
                    n += 1;
                }
            }
            let o = (dy * dw + dx) * 4;
            for k in 0..4 {
                out[o + k] = (acc[k] / n) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_roundtrip_grey_and_colour() {
        let (w, h) = (64, 32);
        let mut bgra = vec![0u8; w * h * 4];
        for p in 0..w * h {
            let x = p % w;
            let y = p / w;
            bgra[p * 4] = (x * 4 % 256) as u8;
            bgra[p * 4 + 1] = (y * 8 % 256) as u8;
            bgra[p * 4 + 2] = ((x + y) * 2 % 256) as u8;
            bgra[p * 4 + 3] = 255;
        }
        let nv12 = bgra_to_nv12(&bgra, w, h);
        assert_eq!(nv12.len(), w * h * 3 / 2);
        let back = nv12_to_bgra(&nv12, w, h, w, h);
        // BT.601 limited + 4:2:0: допуск ±6 на канал (хроматическая
        // подвыборка даёт большие ошибки на резких градиентах)
        for i in 0..w * h {
            for k in 0..3 {
                let d = (back[i * 4 + k] as i32 - bgra[i * 4 + k] as i32).abs();
                assert!(d <= 6, "канал {k} пикселя {i}: {d}");
            }
        }
    }

    #[test]
    fn downscale_averages() {
        let src = vec![255u8; 4 * 4 * 4];
        let out = downscale_bgra(&src, 4, 4, 2, 2);
        assert_eq!(out, vec![255u8; 2 * 2 * 4]);
    }
}
