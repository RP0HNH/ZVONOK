//! Принимающая сторона: UDP -> сборка фрагментов -> декодер H.264 -> BGRA.
//! Последний кадр хранится в ячейке «последний кадр», UI забирает его при
//! отрисовке; устаревшие кадры не накапливаются.

use crate::{decode, transport};
use anyhow::Result;
use crypto::VoiceCipher;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Default, Debug)]
pub struct ViewerStats {
    pub fps: f32,
    pub kbps: f32,
    pub lost_frames: u64,
    pub error: Option<String>,
    pub recv_packets: u64,
    pub first_frame_ms: Option<u64>,
    pub stalled: bool,
}

pub struct ViewerHandle {
    pub volume: Arc<std::sync::atomic::AtomicU8>,
    pub hevc: bool,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
    pub latest: Arc<Mutex<Option<decode::DecodedFrame>>>,
    pub cursor: Arc<Mutex<Option<(i32, i32)>>>,
    pub stats: Arc<Mutex<ViewerStats>>,
    pub want_keyframe: Arc<AtomicBool>,
    pub udp_port: u16,
}

pub fn start(
    bind_port: u16,
    key: [u8; 32],
    width: u32,
    height: u32,
    _host_addr: SocketAddr,
) -> Result<ViewerHandle> {
    start_codec(bind_port, key, width, height, false)
}
pub fn start_codec(
    bind_port: u16,
    key: [u8; 32],
    width: u32,
    height: u32,
    allow_hevc: bool,
) -> Result<ViewerHandle> {
    let socket = transport::bind_udp(bind_port)?;
    let udp_port = socket.local_addr()?.port();
    socket.set_read_timeout(Some(Duration::from_millis(50)))?;
    let cipher = VoiceCipher::new(&key);
    let candidate = allow_hevc
        .then(|| decode::Decoder::open_codec(width, height, true).ok())
        .flatten();
    let hevc = candidate.is_some();
    let mut decoder = match candidate {
        Some(d) => d,
        None => decode::Decoder::open(width, height)?,
    };
    let mut current_hevc = hevc;
    let stop = Arc::new(AtomicBool::new(false));
    let latest = Arc::new(Mutex::new(None));
    let cursor = Arc::new(Mutex::new(None));
    let stats = Arc::new(Mutex::new(ViewerStats::default()));
    let want_keyframe = Arc::new(AtomicBool::new(false));
    let volume = Arc::new(std::sync::atomic::AtomicU8::new(80));
    let thread = {
        let volume = volume.clone();
        let stop = stop.clone();
        let latest = latest.clone();
        let cursor = cursor.clone();
        let stats = stats.clone();
        let want_keyframe = want_keyframe.clone();
        std::thread::Builder::new()
            .name("zv-screen-recv".into())
            .spawn(move || {
                let mut sound = None;
                let mut retry_sound = Instant::now();
                let mut reasm = transport::Reassembly::default();
                let mut buf = vec![0u8; 65536];
                let mut decoded = 0u32;
                let mut bytes = 0u64;
                let mut since = Instant::now();
                let started = Instant::now();
                let mut last_frame = started;
                let mut last_request = started;
                while !stop.load(Ordering::Relaxed) {
                    let stalled = last_frame.elapsed() >= Duration::from_millis(550);
                    if (stalled || reasm.needs_keyframe())
                        && last_request.elapsed() >= Duration::from_millis(300)
                    {
                        last_request = Instant::now();
                        want_keyframe.store(true, Ordering::Relaxed);
                        stats.lock().unwrap().stalled = stalled;
                    }
                    let mut publish = |frame| {
                        *latest.lock().unwrap() = Some(frame);
                        decoded += 1;
                        last_frame = Instant::now();
                        let mut s = stats.lock().unwrap();
                        s.stalled = false;
                        s.error = None;
                        s.first_frame_ms
                            .get_or_insert(started.elapsed().as_millis() as u64);
                    };
                    let n = match socket.recv_from(&mut buf) {
                        Ok((n, _)) => {
                            stats.lock().unwrap().recv_packets += 1;
                            n
                        }
                        Err(_) => {
                            if let Some(frame) = decoder.drain() {
                                publish(frame);
                            }
                            continue;
                        }
                    };
                    bytes += n as u64;
                    let Some(f) = transport::unpack(&cipher, &buf[..n]) else {
                        continue;
                    };
                    if buf[3] & 4 != 0 {
                        if sound.is_none() && Instant::now() >= retry_sound {
                            sound = audio::system::playback(volume.clone()).ok();
                            retry_sound = Instant::now() + Duration::from_secs(1);
                        }
                        if let Some(tx) = &sound {
                            if tx.try_send(f.data).is_err_and(|e| e.is_disconnected()) {
                                sound = None;
                            }
                        }
                        continue;
                    }
                    if f.data.len() == 8 && f.frag_count == 1 {
                        let x = i32::from_le_bytes(f.data[..4].try_into().unwrap());
                        let y = i32::from_le_bytes(f.data[4..].try_into().unwrap());
                        *cursor.lock().unwrap() = Some((x, y));
                        continue;
                    }
                    if current_hevc && buf[3] & 2 == 0 {
                        let Ok(h264) = decode::Decoder::open(width, height) else {
                            continue;
                        };
                        decoder = h264;
                        current_hevc = false;
                    }
                    if let Some((_idx, _key, data)) = reasm.push(f) {
                        stats.lock().unwrap().lost_frames = reasm.lost();
                        match decoder.decode(&data) {
                            Ok(Some(frame)) => publish(frame),
                            Ok(None) => {}
                            Err(e) => {
                                stats.lock().unwrap().error = Some(format!("{e:#}"));
                                want_keyframe.store(true, Ordering::Relaxed);
                                if let Ok(new) =
                                    decode::Decoder::open_codec(width, height, current_hevc)
                                {
                                    decoder = new;
                                }
                            }
                        }
                    }
                    if since.elapsed() >= Duration::from_secs(1) {
                        let mut s = stats.lock().unwrap();
                        s.fps = decoded as f32 / since.elapsed().as_secs_f32();
                        s.kbps = bytes as f32 * 8.0 / 1000.0 / since.elapsed().as_secs_f32();
                        decoded = 0;
                        bytes = 0;
                        since = Instant::now();
                    }
                }
            })?
    };
    Ok(ViewerHandle {
        volume,
        hevc,
        stop,
        thread: Mutex::new(Some(thread)),
        latest,
        cursor,
        stats,
        want_keyframe,
        udp_port,
    })
}

impl ViewerHandle {
    pub fn take_keyframe_request(&self) -> bool {
        self.want_keyframe.swap(false, Ordering::Relaxed)
    }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for ViewerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
