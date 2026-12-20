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
}

pub struct ViewerHandle {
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
    let socket = transport::bind_udp(bind_port)?;
    let udp_port = socket.local_addr()?.port();
    socket.set_read_timeout(Some(Duration::from_millis(50)))?;
    let cipher = VoiceCipher::new(&key);
    let mut decoder = decode::Decoder::open(width, height)?;
    let stop = Arc::new(AtomicBool::new(false));
    let latest = Arc::new(Mutex::new(None));
    let cursor = Arc::new(Mutex::new(None));
    let stats = Arc::new(Mutex::new(ViewerStats::default()));
    let want_keyframe = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = stop.clone();
        let latest = latest.clone();
        let cursor = cursor.clone();
        let stats = stats.clone();
        let want_keyframe = want_keyframe.clone();
        std::thread::Builder::new()
            .name("zv-screen-recv".into())
            .spawn(move || {
                let mut reasm = transport::Reassembly::default();
                let mut buf = vec![0u8; 65536];
                let mut decoded = 0u32;
                let mut bytes = 0u64;
                let mut since = Instant::now();
                let mut last_frame = 0u32;
                let mut have_last = false;
                while !stop.load(Ordering::Relaxed) {
                    let n = match socket.recv_from(&mut buf) {
                        Ok((n, _)) => {
                            stats.lock().unwrap().recv_packets += 1;
                            n
                        }
                        Err(_) => {
                            if reasm.needs_keyframe() {
                                want_keyframe.store(true, Ordering::Relaxed);
                            }
                            continue;
                        }
                    };
                    bytes += n as u64;
                    let Some(f) = transport::unpack(&cipher, &buf[..n]) else {
                        continue;
                    };
                    if f.data.len() == 8 && f.frag_count == 1 {
                        let x = i32::from_le_bytes(f.data[..4].try_into().unwrap());
                        let y = i32::from_le_bytes(f.data[4..].try_into().unwrap());
                        *cursor.lock().unwrap() = Some((x, y));
                        continue;
                    }
                    if have_last && f.frame_idx.wrapping_sub(last_frame) > 1 {
                        stats.lock().unwrap().lost_frames +=
                            (f.frame_idx.wrapping_sub(last_frame) - 1) as u64;
                    }
                    last_frame = f.frame_idx;
                    have_last = true;
                    if let Some((_idx, _key, data)) = reasm.push(f) {
                        match decoder.decode(&data) {
                            Ok(Some(frame)) => {
                                *latest.lock().unwrap() = Some(frame);
                                decoded += 1;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                stats.lock().unwrap().error = Some(format!("{e:#}"));
                                break;
                            }
                        }
                    }
                    if reasm.needs_keyframe() {
                        want_keyframe.store(true, Ordering::Relaxed);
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
