//! Шифрованный UDP-транспорт видео: фрагментация, сборка, pacer.
//! Заголовок 16 байт совместим с crypto::VoiceCipher (AAD): магия ZV3,
//! ключевой кадр, ssrc, номер фрагмента, номер кадра, число фрагментов.
//! Потери на LAN не переспрашиваются поштучно: недостающий кадр заменяется
//! запросом ключевого (техника PLI/FIR из TailRTC).

use anyhow::Result;
use crypto::VoiceCipher;
use std::collections::HashMap;
use std::net::UdpSocket;
use std::time::{Duration, Instant};

pub const MAX_FRAGMENT: usize = 1000;
pub const VIDEO_MAGIC: [u8; 3] = *b"ZV3";

pub struct Frag {
    pub frame_idx: u32,
    pub frag_idx: u16,
    pub frag_count: u16,
    pub key: bool,
    pub data: Vec<u8>,
}

pub fn pack(
    cipher: &VoiceCipher,
    ssrc: u32,
    frame_idx: u32,
    frag_idx: u16,
    frag_count: u16,
    key: bool,
    payload: &[u8],
) -> Result<Vec<u8>> {
    let mut header = [0u8; 16];
    header[..3].copy_from_slice(&VIDEO_MAGIC);
    header[3] = key as u8;
    header[4..8].copy_from_slice(&ssrc.to_le_bytes());
    header[8..10].copy_from_slice(&frag_idx.to_le_bytes());
    header[10..14].copy_from_slice(&frame_idx.to_le_bytes());
    header[14..16].copy_from_slice(&frag_count.to_le_bytes());
    cipher.seal(&header, payload)
}

pub fn unpack(cipher: &VoiceCipher, packet: &[u8]) -> Option<Frag> {
    if packet.len() < 56 || packet[..3] != VIDEO_MAGIC {
        return None;
    }
    let key = packet[3] & 1 == 1;
    let frame_idx = u32::from_le_bytes(packet[10..14].try_into().ok()?);
    let frag_count = u16::from_le_bytes(packet[14..16].try_into().ok()?);
    let (_ssrc, frag_idx, data) = cipher.open(packet).ok()?;
    if frag_count == 0 || frag_idx >= frag_count {
        return None;
    }
    Some(Frag {
        frame_idx,
        frag_idx,
        frag_count,
        key,
        data,
    })
}

struct Partial {
    count: u16,
    key: bool,
    parts: Vec<Option<Vec<u8>>>,
    got: u16,
    first: Instant,
}

#[derive(Default)]
pub struct Reassembly {
    frames: HashMap<u32, Partial>,
}

impl Reassembly {
    /// Возвращает собранный кадр; просроченные сборки отбрасываются.
    pub fn push(&mut self, f: Frag) -> Option<(u32, bool, Vec<u8>)> {
        self.frames
            .retain(|_, p| p.first.elapsed() < Duration::from_millis(250));
        let entry = self.frames.entry(f.frame_idx).or_insert_with(|| Partial {
            count: f.frag_count,
            key: f.key,
            parts: vec![None; f.frag_count as usize],
            got: 0,
            first: Instant::now(),
        });
        if entry.count != f.frag_count {
            return None;
        }
        if entry.parts[f.frag_idx as usize].is_none() {
            entry.parts[f.frag_idx as usize] = Some(f.data);
            entry.got += 1;
        }
        if entry.got == entry.count {
            let p = self.frames.remove(&f.frame_idx).unwrap();
            let mut data = Vec::new();
            for part in p.parts.into_iter().flatten() {
                data.extend_from_slice(&part);
            }
            Some((f.frame_idx, p.key, data))
        } else {
            None
        }
    }

    /// Есть кадр, который ждёт недостающие фрагменты дольше 80 мс.
    pub fn needs_keyframe(&self) -> bool {
        self.frames
            .values()
            .any(|p| p.got < p.count && p.first.elapsed() > Duration::from_millis(80))
    }
}

/// Token-bucket pacer (TailRTC): ровная отправка без всплесков, иначе
/// переполняются очереди UDP и растут задержки.
pub struct Pacer {
    tokens: f64,
    rate: f64,
    burst: f64,
    last: Instant,
}

impl Pacer {
    pub fn new(bitrate_bps: u32) -> Self {
        let rate = bitrate_bps as f64 / 8.0;
        Self {
            tokens: rate * 0.02,
            rate,
            burst: rate * 0.05,
            last: Instant::now(),
        }
    }
    pub fn wait(&mut self, len: usize) {
        loop {
            let now = Instant::now();
            self.tokens = (self.tokens + self.rate * now.duration_since(self.last).as_secs_f64())
                .min(self.burst);
            self.last = now;
            if self.tokens >= len as f64 {
                self.tokens -= len as f64;
                return;
            }
            let need = (len as f64 - self.tokens) / self.rate;
            std::thread::sleep(Duration::from_secs_f64(need.min(0.005)));
        }
    }
}

/// UDP-сокет видео с запасными портами и большими буферами.
pub fn bind_udp(preferred: u16) -> std::io::Result<UdpSocket> {
    let mut candidates = vec![preferred];
    if preferred != 0 {
        for d in 1..=10u16 {
            candidates.push(preferred.saturating_add(d));
        }
        candidates.push(0);
    }
    let mut last = None;
    for p in candidates {
        match UdpSocket::bind(("0.0.0.0", p)) {
            Ok(s) => {
                let sr = socket2::SockRef::from(&s);
                let _ = sr.set_send_buffer_size(4 * 1024 * 1024);
                let _ = sr.set_recv_buffer_size(4 * 1024 * 1024);
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.expect("candidates не пуст"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_unpack_roundtrip() {
        let key = VoiceCipher::random_key();
        let c = VoiceCipher::new(&key);
        let payload = vec![7u8; 900];
        let pkt = pack(&c, 42, 100, 3, 5, true, &payload).unwrap();
        let f = unpack(&c, &pkt).unwrap();
        assert_eq!(f.frame_idx, 100);
        assert_eq!(f.frag_idx, 3);
        assert_eq!(f.frag_count, 5);
        assert!(f.key);
        assert_eq!(f.data, payload);
        // чужой ключ не проходит проверку
        let other = VoiceCipher::new(&VoiceCipher::random_key());
        assert!(unpack(&other, &pkt).is_none());
    }

    #[test]
    fn reassembly_out_of_order_and_loss() {
        let mut r = Reassembly::default();
        let mk = |i: u16| Frag {
            frame_idx: 1,
            frag_idx: i,
            frag_count: 3,
            key: true,
            data: vec![i as u8; 10],
        };
        assert!(r.push(mk(2)).is_none());
        assert!(r.push(mk(0)).is_none());
        let (idx, key, data) = r.push(mk(1)).unwrap();
        assert_eq!(idx, 1);
        assert!(key);
        assert_eq!(data.len(), 30);
        // потерянный фрагмент: кадр не собирается, нужен ключевой
        let mut r2 = Reassembly::default();
        r2.push(Frag {
            frame_idx: 2,
            frag_idx: 0,
            frag_count: 2,
            key: false,
            data: vec![0; 10],
        });
        std::thread::sleep(Duration::from_millis(90));
        assert!(r2.needs_keyframe());
    }

    #[test]
    fn pacer_smooths_burst() {
        let mut p = Pacer::new(8_000_000);
        let start = Instant::now();
        for _ in 0..40 {
            p.wait(1200);
        }
        // 48 КБ при 1 МБ/с не могут уйти мгновенно
        assert!(start.elapsed() >= Duration::from_millis(20));
    }
}
