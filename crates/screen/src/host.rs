//! Демонстрирующая сторона: захват -> NV12 -> H.264 -> pacer -> UDP.
//! Управление чужим вводом разрешается только явным флагом control.

use crate::{capture, convert, encode, input, transport};
use anyhow::{Context, Result};
use crossbeam_channel::bounded;
use crypto::VoiceCipher;
use protocol::InputEvent;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct HostConfig {
    pub dest: SocketAddr,
    pub key: [u8; 32],
    pub fps: u32,
    pub bitrate: u32,
    pub max_width: u32,
    pub max_height: u32,
}

#[derive(Clone, Default, Debug)]
pub struct HostStats {
    pub fps: f32,
    pub kbps: f32,
    pub encoder: String,
    pub width: u32,
    pub height: u32,
    pub error: Option<String>,
    pub submitted: u64,
    pub packets: u64,
}

pub struct HostHandle {
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    pub stats: Arc<Mutex<HostStats>>,
    control: Arc<AtomicBool>,
    injector: Arc<Mutex<input::Injector>>,
    keyframe: Arc<AtomicBool>,
    dests: Arc<Mutex<Vec<SocketAddr>>>,
    pub width: u32,
    pub height: u32,
    pub udp_port: u16,
}

pub fn start(cfg: HostConfig) -> Result<HostHandle> {
    let mut cap = capture::Capture::primary().context("захват экрана")?;
    let (sw, sh) = (cap.width, cap.height);
    let scale = (cfg.max_width as f64 / sw as f64)
        .min(cfg.max_height as f64 / sh as f64)
        .min(1.0);
    let mut dw = ((sw as f64 * scale) as u32 & !1).max(2);
    let mut dh = ((sh as f64 * scale) as u32 & !1).max(2);
    let socket = Arc::new(transport::bind_udp(0)?);
    let udp_port = socket.local_addr()?.port();
    let cipher = Arc::new(VoiceCipher::new(&cfg.key));
    let ssrc: u32 = rand::random();
    let (enc_tx, mut enc_rx) = bounded::<encode::EncodedPacket>(64);
    let mut encoder = encode::Encoder::open(
        encode::EncoderConfig {
            width: dw,
            height: dh,
            fps: cfg.fps,
            bitrate: cfg.bitrate,
        },
        enc_tx,
    )?;
    // Программный кодировщик не тянет 1080p в реальном времени — снижаем
    // разрешение до 540p, аппаратный оставляет исходное.
    if encoder.name().starts_with("программный") && (dw > 960 || dh > 540) {
        let scale2 = (960f64 / sw as f64).min(540f64 / sh as f64).min(1.0);
        dw = ((sw as f64 * scale2) as u32 & !1).max(2);
        dh = ((sh as f64 * scale2) as u32 & !1).max(2);
        let (tx2, rx2) = bounded::<encode::EncodedPacket>(64);
        encoder = encode::Encoder::open(
            encode::EncoderConfig {
                width: dw,
                height: dh,
                fps: cfg.fps,
                bitrate: cfg.bitrate,
            },
            tx2,
        )?;
        enc_rx = rx2;
    }
    let encoder = Arc::new(encoder);
    let stats = Arc::new(Mutex::new(HostStats {
        encoder: encoder.name().into(),
        width: dw,
        height: dh,
        ..Default::default()
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let keyframe = Arc::new(AtomicBool::new(true));
    let control = Arc::new(AtomicBool::new(false));
    let injector = Arc::new(Mutex::new(input::Injector::new(cap.bounds)));
    // Несколько зрителей группы: один и тот же поток уходит каждому.
    let dests = Arc::new(Mutex::new(vec![cfg.dest]));
    let mut threads = Vec::new();

    {
        let stop = stop.clone();
        let stats = stats.clone();
        let keyframe = keyframe.clone();
        let encoder = encoder.clone();
        let socket = socket.clone();
        let cipher = cipher.clone();
        let dests = dests.clone();
        let fps = cfg.fps;
        threads.push(
            std::thread::Builder::new()
                .name("zv-screen-cap".into())
                .spawn(move || {
                    let mut frames = 0u32;
                    let mut since = Instant::now();
                    let mut frame_idx = 0u32;
                    let mut last: Option<Vec<u8>> = None;
                    let mut last_send = Instant::now();
                    while !stop.load(Ordering::Relaxed) {
                        match cap.frame(1000 / fps.max(1)) {
                            Ok(Some(f)) => {
                                let (bgra, w, h) =
                                    if (f.width, f.height) != (dw as usize, dh as usize) {
                                        (
                                            convert::downscale_bgra(
                                                &f.bgra,
                                                f.width,
                                                f.height,
                                                dw as usize,
                                                dh as usize,
                                            ),
                                            dw as usize,
                                            dh as usize,
                                        )
                                    } else {
                                        (f.bgra, f.width, f.height)
                                    };
                                let nv12 = convert::bgra_to_nv12(&bgra, w, h);
                                last = Some(nv12.clone());
                                last_send = Instant::now();
                                let force = keyframe.swap(false, Ordering::Relaxed);
                                match encoder.submit(&nv12, force) {
                                    Ok(true) => {
                                        frame_idx = frame_idx.wrapping_add(1);
                                        frames += 1;
                                        stats.lock().unwrap().submitted += 1;
                                        // Прайминг: несколько быстрых подач первого
                                        // кадра, чтобы кодер сразу выдал поток.
                                        if frame_idx == 1 {
                                            for _ in 0..2 {
                                                let _ = encoder.submit(&nv12, false);
                                            }
                                        }
                                        // курсор отдельным пакетом (8 байт)
                                        if let Some((x, y)) = f.cursor {
                                            let x =
                                                (x as f64 * dw as f64 / sw as f64).round() as i32;
                                            let y =
                                                (y as f64 * dh as f64 / sh as f64).round() as i32;
                                            let mut payload = Vec::with_capacity(8);
                                            payload.extend_from_slice(&x.to_le_bytes());
                                            payload.extend_from_slice(&y.to_le_bytes());
                                            if let Ok(pkt) = transport::pack(
                                                &cipher, ssrc, frame_idx, 0, 1, false, &payload,
                                            ) {
                                                for d in dests.lock().unwrap().iter() {
                                                    let _ = socket.send_to(&pkt, d);
                                                }
                                            }
                                        }
                                    }
                                    Ok(false) => {}
                                    Err(e) => {
                                        stats.lock().unwrap().error = Some(format!("{e:#}"));
                                        break;
                                    }
                                }
                            }
                            Ok(None) => {
                                // Статичный стол: периодически кормим кодировщик
                                // последним кадром, чтобы поток не замирал.
                                if let Some(nv12) = &last {
                                    if last_send.elapsed() >= Duration::from_millis(250) {
                                        last_send = Instant::now();
                                        if encoder.submit(nv12, false).is_ok() {
                                            frame_idx = frame_idx.wrapping_add(1);
                                            frames += 1;
                                            stats.lock().unwrap().submitted += 1;
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                stats.lock().unwrap().error = Some(format!("{e:#}"));
                                break;
                            }
                        }
                        if since.elapsed() >= Duration::from_secs(1) {
                            stats.lock().unwrap().fps =
                                frames as f32 / since.elapsed().as_secs_f32();
                            frames = 0;
                            since = Instant::now();
                        }
                    }
                })?,
        );
    }
    {
        let stop = stop.clone();
        let stats = stats.clone();
        let socket = socket.clone();
        let cipher = cipher.clone();
        let dests = dests.clone();
        let mut pacer = transport::Pacer::new(cfg.bitrate);
        threads.push(
            std::thread::Builder::new()
                .name("zv-screen-send".into())
                .spawn(move || {
                    let mut bytes = 0u64;
                    let mut since = Instant::now();
                    let mut frame_idx = 0u32;
                    while !stop.load(Ordering::Relaxed) {
                        let pkt = match enc_rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(p) => p,
                            Err(_) => continue,
                        };
                        frame_idx = frame_idx.wrapping_add(1);
                        let count = pkt.data.len().div_ceil(transport::MAX_FRAGMENT);
                        for i in 0..count {
                            let part = &pkt.data[i * transport::MAX_FRAGMENT
                                ..((i + 1) * transport::MAX_FRAGMENT).min(pkt.data.len())];
                            let Ok(wire) = transport::pack(
                                &cipher,
                                ssrc,
                                frame_idx,
                                i as u16,
                                count as u16,
                                pkt.key && i == 0,
                                part,
                            ) else {
                                continue;
                            };
                            // Ошибка одного зрителя не должна гасить показ
                            // для остальных.
                            for d in dests.lock().unwrap().clone() {
                                pacer.wait(wire.len());
                                let _ = socket.send_to(&wire, d);
                                bytes += wire.len() as u64;
                                stats.lock().unwrap().packets += 1;
                            }
                        }
                        if since.elapsed() >= Duration::from_secs(1) {
                            stats.lock().unwrap().kbps =
                                bytes as f32 * 8.0 / 1000.0 / since.elapsed().as_secs_f32();
                            bytes = 0;
                            since = Instant::now();
                        }
                    }
                })?,
        );
    }

    Ok(HostHandle {
        udp_port,
        stop,
        threads: Mutex::new(threads),
        stats,
        control,
        injector,
        keyframe,
        dests,
        width: dw,
        height: dh,
    })
}

impl HostHandle {
    pub fn set_control(&self, allow: bool) {
        self.control.store(allow, Ordering::Relaxed);
        if !allow {
            self.injector.lock().unwrap().release();
        }
    }
    pub fn control(&self) -> bool {
        self.control.load(Ordering::Relaxed)
    }
    pub fn last_error(&self) -> u32 {
        self.injector.lock().unwrap().last_error()
    }
    pub fn input(&self, events: &[InputEvent]) -> bool {
        let mut inj = self.injector.lock().unwrap();
        if self.stop.load(Ordering::Relaxed) || !self.control.load(Ordering::Relaxed) {
            return false;
        }
        inj.apply_batch(events)
    }
    pub fn request_keyframe(&self) {
        self.keyframe.store(true, Ordering::Relaxed);
    }
    pub fn add_dest(&self, addr: SocketAddr) {
        let mut d = self.dests.lock().unwrap();
        if !d.contains(&addr) {
            d.push(addr);
        }
    }
    pub fn remove_dest(&self, addr: SocketAddr) {
        self.dests.lock().unwrap().retain(|d| *d != addr);
    }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.injector.lock().unwrap().release();
        for t in self.threads.lock().unwrap().drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
