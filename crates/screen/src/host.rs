//! Демонстрирующая сторона: захват -> NV12 -> H.264 -> pacer -> UDP.
//! Управление чужим вводом разрешается только явным флагом control.

use crate::{capture, convert, encode, input, transport};
use anyhow::{Context, Result};
use crossbeam_channel::bounded;
use crypto::VoiceCipher;
use protocol::InputEvent;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::atomic::{AtomicU32, AtomicU64};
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
    pub recovering: bool,
    pub gpu_conversion: bool,
    pub audio_error: Option<String>,
    pub target_bps: u32,
    pub skipped: u64,
    pub packets: u64,
}

pub struct HostHandle {
    audio: Mutex<Option<Arc<AtomicBool>>>,
    cipher: Arc<VoiceCipher>,
    ssrc: u32,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    pub stats: Arc<Mutex<HostStats>>,
    control: Arc<AtomicBool>,
    injector: Arc<Mutex<input::Injector>>,
    keyframe: Arc<AtomicBool>,
    dests: Arc<Mutex<Vec<Destination>>>,
    socket: Arc<std::net::UdpSocket>,
    bitrate: u32,
    paused: Arc<AtomicBool>,
    target: Arc<AtomicU32>,
    bytes: Arc<AtomicU64>,
    pub width: u32,
    pub height: u32,
    pub udp_port: u16,
}

type Batch = Arc<Vec<Vec<u8>>>;
struct Destination {
    sound: bool,
    addr: SocketAddr,
    queue: crossbeam_channel::Sender<Batch>,
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Destination {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn submit_frame(request: &AtomicBool, submit: impl FnOnce(bool) -> Result<bool>) -> Result<bool> {
    let force = request.swap(false, Ordering::AcqRel);
    let result = submit(force);
    if force && !matches!(result, Ok(true)) {
        request.store(true, Ordering::Release)
    }
    result
}

pub fn start(cfg: HostConfig) -> Result<HostHandle> {
    start_on(cfg, String::new(), false)
}
pub fn start_on(cfg: HostConfig, monitor: String, prefer_hevc: bool) -> Result<HostHandle> {
    let mut cap = capture::Capture::open(&monitor).context("захват экрана")?;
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
    let (enc_tx, mut enc_rx) = bounded::<encode::EncodedPacket>(4);
    let spec = encode::EncoderConfig {
        width: dw,
        height: dh,
        fps: cfg.fps,
        bitrate: cfg.bitrate,
    };
    let mut encoder = if prefer_hevc {
        encode::Encoder::open_codec(spec, enc_tx.clone(), true)
            .or_else(|_| encode::Encoder::open(spec, enc_tx))?
    } else {
        encode::Encoder::open(spec, enc_tx)?
    };
    // Программный кодировщик не тянет 1080p в реальном времени — снижаем
    // разрешение до 540p, аппаратный оставляет исходное.
    if encoder.name().starts_with("программный") && (dw > 960 || dh > 540) {
        let scale2 = (960f64 / sw as f64).min(540f64 / sh as f64).min(1.0);
        dw = ((sw as f64 * scale2) as u32 & !1).max(2);
        dh = ((sh as f64 * scale2) as u32 & !1).max(2);
        let (tx2, rx2) = bounded::<encode::EncodedPacket>(4);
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
    cap.accelerate(dw, dh);
    let hevc = encoder.hevc;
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
    let injector = Arc::new(Mutex::new(input::Injector::desktop(cap.bounds)));
    // Несколько зрителей группы: один и тот же поток уходит каждому.
    let dests = Arc::new(Mutex::new(Vec::<Destination>::new()));
    let paused = Arc::new(AtomicBool::new(false));
    let bytes = Arc::new(AtomicU64::new(0));
    let target = Arc::new(AtomicU32::new(cfg.bitrate));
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
        let injector = injector.clone();
        let paused = paused.clone();
        let target = target.clone();
        threads.push(
            std::thread::Builder::new()
                .name("zv-screen-cap".into())
                .spawn(move || {
                    let mut frames = 0u32;
                    let mut since = Instant::now();
                    let mut frame_idx = 0u32;
                    let mut last: Option<Vec<u8>> = None;
                    let mut last_send = Instant::now();
                    let mut rate = cfg.bitrate;
                    let period = Duration::from_secs_f64(1. / fps.max(1) as f64);
                    let mut next = Instant::now();
                    let mut cap = Some(cap);
                    while !stop.load(Ordering::Relaxed) {
                        if cap.is_none() {
                            std::thread::sleep(Duration::from_millis(200));
                            let Ok(mut fresh) = capture::Capture::open(&monitor) else {
                                continue;
                            };
                            *injector.lock().unwrap() = input::Injector::desktop(fresh.bounds);
                            fresh.accelerate(dw, dh);
                            cap = Some(fresh);
                            keyframe.store(true, Ordering::Release);
                        }
                        let active = cap.as_mut().unwrap();
                        let cursor = match active.frame(1000 / fps.max(1)) {
                            Ok(Some(f)) => {
                                let (sw, sh) = (f.width, f.height);
                                let point = f.cursor.map(|(x, y)| {
                                    (
                                        (x as f64 * dw as f64 / sw as f64).round() as i32,
                                        (y as f64 * dh as f64 / sh as f64).round() as i32,
                                    )
                                });
                                let (w, h) = (dw as usize, dh as usize);
                                stats.lock().unwrap().gpu_conversion = f.nv12.is_some();
                                last = Some(f.nv12.unwrap_or_else(|| {
                                    let bgra = if (sw, sh) == (w, h) {
                                        f.bgra
                                    } else {
                                        convert::downscale_bgra(&f.bgra, sw, sh, w, h)
                                    };
                                    convert::bgra_to_nv12(&bgra, w, h)
                                }));
                                point
                            }
                            Ok(None) => {
                                if !keyframe.load(Ordering::Acquire)
                                    && last_send.elapsed() < Duration::from_millis(250)
                                {
                                    continue;
                                }
                                None
                            }
                            Err(_) => {
                                paused.store(true, Ordering::Release);
                                injector.lock().unwrap().release();
                                stats.lock().unwrap().recovering = true;
                                cap = None;
                                last = None;
                                continue;
                            }
                        };
                        let Some(nv12) = &last else { continue };
                        let requested = target.load(Ordering::Relaxed);
                        if rate != requested && encoder.set_bitrate(requested) {
                            rate = requested;
                        }
                        match submit_frame(&keyframe, |force| encoder.submit(nv12, force)) {
                            Ok(true) => {
                                paused.store(false, Ordering::Release);
                                last_send = Instant::now();
                                frame_idx = frame_idx.wrapping_add(1);
                                frames += 1;
                                {
                                    let mut st = stats.lock().unwrap();
                                    st.submitted += 1;
                                    st.recovering = false;
                                    st.target_bps = rate;
                                }
                                if frame_idx == 1 {
                                    for _ in 0..2 {
                                        let _ = encoder.submit(nv12, false);
                                    }
                                }
                                if let Some((x, y)) = cursor {
                                    let mut payload = [0; 8];
                                    payload[..4].copy_from_slice(&x.to_le_bytes());
                                    payload[4..].copy_from_slice(&y.to_le_bytes());
                                    if let Ok(pkt) = transport::pack(
                                        &cipher, ssrc, frame_idx, 0, 1, false, &payload,
                                    ) {
                                        for d in dests.lock().unwrap().iter() {
                                            let _ = socket.send_to(&pkt, d.addr);
                                        }
                                    }
                                }
                            }
                            Ok(false) => stats.lock().unwrap().skipped += 1,
                            Err(e) => {
                                stats.lock().unwrap().error = Some(format!("{e:#}"));
                                break;
                            }
                        }
                        next = (next + period).max(Instant::now());
                        std::thread::sleep(next.saturating_duration_since(Instant::now()));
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
        let keyframe = keyframe.clone();
        let bytes = bytes.clone();
        let cipher = cipher.clone();
        let dests = dests.clone();
        threads.push(
            std::thread::Builder::new()
                .name("zv-screen-send".into())
                .spawn(move || {
                    let mut since = Instant::now();
                    let mut frame_idx = 0u32;
                    while !stop.load(Ordering::Relaxed) {
                        let pkt = match enc_rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(p) => p,
                            Err(_) => continue,
                        };
                        frame_idx = frame_idx.wrapping_add(1);
                        let count = pkt.data.len().div_ceil(transport::MAX_FRAGMENT);
                        if count == 0 || count > 4096 {
                            keyframe.store(true, Ordering::Release);
                            continue;
                        }
                        let mut batch = Vec::with_capacity(count);
                        for i in 0..count {
                            let part = &pkt.data[i * transport::MAX_FRAGMENT
                                ..((i + 1) * transport::MAX_FRAGMENT).min(pkt.data.len())];
                            let Ok(wire) = transport::pack_flags(
                                &cipher,
                                ssrc,
                                frame_idx,
                                i as u16,
                                count as u16,
                                (pkt.key && i == 0) as u8 | ((hevc as u8) << 1),
                                part,
                            ) else {
                                continue;
                            };
                            batch.push(wire);
                        }
                        let batch = Arc::new(batch);
                        for dest in dests.lock().unwrap().iter() {
                            if dest.queue.try_send(batch.clone()).is_err() {
                                stats.lock().unwrap().skipped += 1;
                                if !pkt.key {
                                    keyframe.store(true, Ordering::Release);
                                }
                            }
                        }
                        if since.elapsed() >= Duration::from_secs(1) {
                            stats.lock().unwrap().kbps = bytes.swap(0, Ordering::Relaxed) as f32
                                * 8.
                                / 1000.
                                / since.elapsed().as_secs_f32();
                            since = Instant::now();
                        }
                    }
                })?,
        );
    }

    let handle = HostHandle {
        audio: Mutex::new(None),
        cipher,
        ssrc,
        paused,
        target,
        socket,
        bitrate: cfg.bitrate,
        bytes,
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
    };
    handle.add_dest(cfg.dest)?;
    Ok(handle)
}

impl HostHandle {
    pub fn system_audio(&self) -> bool {
        self.audio
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|v| v.load(Ordering::Acquire))
    }
    pub fn set_system_audio(&self, on: bool) {
        let mut slot = self.audio.lock().unwrap();
        if let Some(flag) = slot.take() {
            flag.store(false, Ordering::Release);
        }
        if !on || self.stop.load(Ordering::Acquire) {
            return;
        }
        let flag = Arc::new(AtomicBool::new(true));
        *slot = Some(flag.clone());
        let stats = self.stats.clone();
        stats.lock().unwrap().audio_error = None;
        let (cipher, ssrc, dests, socket) = (
            self.cipher.clone(),
            self.ssrc,
            self.dests.clone(),
            self.socket.clone(),
        );
        let mut seq = 0u32;
        let thread = std::thread::Builder::new()
            .name("zv-system-capture".into())
            .spawn(move || {
                let result = audio::system::capture(&flag, |data| {
                    seq = seq.wrapping_add(1);
                    if let Ok(wire) = transport::pack_flags(&cipher, ssrc, seq, 0, 1, 4, data) {
                        for dest in dests.lock().unwrap().iter().filter(|d| d.sound) {
                            let _ = socket.send_to(&wire, dest.addr);
                        }
                    }
                });
                flag.store(false, Ordering::Release);
                if let Err(e) = result {
                    stats.lock().unwrap().audio_error = Some(e.to_string());
                }
            });
        if let Ok(thread) = thread {
            let mut list = self.threads.lock().unwrap();
            list.retain(|t| !t.is_finished());
            list.push(thread);
        } else {
            slot.take();
            self.stats.lock().unwrap().audio_error = Some("Не удалось запустить звук".into());
        }
    }
    pub fn sound_capable(&self) -> bool {
        self.dests.lock().unwrap().iter().any(|d| d.sound)
    }
    pub fn allow_sound(&self, addr: SocketAddr) {
        if let Some(d) = self
            .dests
            .lock()
            .unwrap()
            .iter_mut()
            .find(|d| d.addr == addr)
        {
            d.sound = true;
        }
    }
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
        if self.stop.load(Ordering::Relaxed)
            || self.paused.load(Ordering::Acquire)
            || !self.control.load(Ordering::Relaxed)
        {
            return false;
        }
        inj.apply_batch(events)
    }
    pub fn request_keyframe(&self) {
        self.keyframe.store(true, Ordering::Relaxed);
    }
    pub fn add_dest(&self, addr: SocketAddr) -> Result<()> {
        let mut destinations = self.dests.lock().unwrap();
        if destinations.iter().any(|d| d.addr == addr) {
            return Ok(());
        }
        anyhow::ensure!(destinations.len() < 32, "Лимит зрителей");
        let (queue, rx) = bounded::<Batch>(3);
        let cancelled = Arc::new(AtomicBool::new(false));
        let done = cancelled.clone();
        let socket = self.socket.clone();
        let bytes = self.bytes.clone();
        let stats = self.stats.clone();
        let stop = self.stop.clone();
        let mut pacer = transport::Pacer::new(self.bitrate);
        let thread = std::thread::Builder::new()
            .name("zv-viewer-send".into())
            .spawn(move || {
                while !done.load(Ordering::Acquire) && !stop.load(Ordering::Relaxed) {
                    let Ok(batch) = rx.recv_timeout(Duration::from_millis(20)) else {
                        continue;
                    };
                    let mut sent = 0;
                    for wire in batch.iter() {
                        pacer.wait(wire.len());
                        if done.load(Ordering::Acquire) || stop.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Ok(n) = socket.send_to(wire, addr) {
                            bytes.fetch_add(n as u64, Ordering::Relaxed);
                            sent += 1;
                        }
                    }
                    stats.lock().unwrap().packets += sent;
                }
            })?;
        destinations.push(Destination {
            sound: false,
            addr,
            queue,
            cancelled,
            thread: Some(thread),
        });
        self.request_keyframe();
        Ok(())
    }
    pub fn remove_dest(&self, addr: SocketAddr) {
        self.dests.lock().unwrap().retain(|d| d.addr != addr);
    }
    pub fn adapt(&self, congested: bool) {
        let now = self.target.load(Ordering::Relaxed);
        self.target
            .store(adapt_rate(now, self.bitrate, congested), Ordering::Relaxed);
    }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.set_system_audio(false);
        self.dests.lock().unwrap().clear();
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

fn adapt_rate(now: u32, limit: u32, congested: bool) -> u32 {
    if congested {
        (now * 3 / 4).max(600_000)
    } else {
        now + limit / 40
    }
    .min(limit)
}
#[test]
fn static_keyframe_survives_backpressure_and_concurrent_request() {
    let request = AtomicBool::new(true);
    for accepted in [false, true] {
        assert_eq!(
            submit_frame(&request, |force| {
                assert!(force);
                Ok(accepted)
            })
            .unwrap(),
            accepted
        );
    }
    assert!(!request.load(Ordering::Acquire));
    submit_frame(&request, |_| {
        request.store(true, Ordering::Release);
        Ok(true)
    })
    .unwrap();
    assert!(request.load(Ordering::Acquire));
}
#[test]
fn simulated_congestion_matrix() {
    for rtt in [20, 50, 80, 150, 250] {
        for loss in [0, 1, 3, 5] {
            for capacity in [1, 2, 5, 10, 20, 50, 100] {
                let limit = 20_000_000;
                let mut rate = limit;
                for i in 0..60 {
                    rate = adapt_rate(
                        rate,
                        limit,
                        rtt >= 150 || i * loss % 100 < loss || rate > capacity * 1_000_000,
                    );
                    assert!((600_000..=limit).contains(&rate));
                }
                if rtt >= 150 || capacity < 20 {
                    assert!(rate < limit);
                }
                for _ in 0..50 {
                    rate = adapt_rate(rate, limit, false);
                }
                assert_eq!(rate, limit);
            }
        }
    }
}
