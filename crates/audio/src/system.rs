//! Explicit screen audio. No microphone, recording or persistent enablement.
use crate::wasapi::{Capture, Render};
use anyhow::Result;
use crossbeam_channel::{bounded, Sender, TryRecvError};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering},
};

pub fn capture(enabled: &AtomicBool, mut send: impl FnMut(&[u8])) -> Result<()> {
    let mut enc = opus::Encoder::new(48000, opus::Channels::Mono, opus::Application::Audio)?;
    enc.set_bitrate(opus::Bitrate::Bits(64000))?;
    let mut capture = Capture::loopback()?;
    let mut buffer = Vec::new();
    let mut samples = Vec::with_capacity(1920);
    let mut packet = [0u8; 960];
    let result = (|| -> Result<()> {
        while enabled.load(Ordering::Acquire) {
            if capture.wait_and_read(&mut buffer, 50)? {
                samples.extend_from_slice(&buffer);
                let (blocks, tail) = samples.as_chunks::<960>();
                for frame in blocks {
                    let n = enc.encode_float(frame, &mut packet)?;
                    if enabled.load(Ordering::Acquire) {
                        send(&packet[..n]);
                    }
                }
                let consumed = samples.len() - tail.len();
                samples.drain(..consumed);
            }
        }
        Ok(())
    })();
    capture.stop();
    result
}

pub fn playback(volume: std::sync::Arc<std::sync::atomic::AtomicU8>) -> Result<Sender<Vec<u8>>> {
    let (tx, rx) = bounded::<Vec<u8>>(5);
    std::thread::Builder::new()
        .name("zv-system-output".into())
        .spawn(move || {
            let Ok(mut dec) = opus::Decoder::new(48000, opus::Channels::Mono) else {
                return;
            };
            let Ok(mut device) = Render::open(None) else {
                return;
            };
            let mut fifo = VecDeque::<f32>::with_capacity(1920);
            let mut samples = [0f32; 960];
            let mut alive = true;
            let mut buffering = true;
            let mut target = 2;
            let mut idle = std::time::Instant::now();
            let mut stable = idle;
            while alive && idle.elapsed().as_secs() < 2 {
                let result = device.wait_and_write(&mut |out| {
                    out.fill(0.);
                    if buffering && rx.len() < target && idle.elapsed().as_millis() < 80 {
                        return;
                    }
                    buffering = false;
                    let level = volume.load(Ordering::Relaxed) as f32 * 0.01;
                    for sample in out {
                        while fifo.is_empty() {
                            match rx.try_recv() {
                                Ok(data) => {
                                    idle = std::time::Instant::now();
                                    if stable.elapsed().as_secs() >= 5 {
                                        target = target.saturating_sub(1).max(1);
                                        stable = idle;
                                    }
                                    if let Ok(n) = dec.decode_float(&data, &mut samples, false) {
                                        fifo.extend(&samples[..n])
                                    }
                                }
                                Err(TryRecvError::Disconnected) => {
                                    alive = false;
                                    return;
                                }
                                Err(TryRecvError::Empty) => {
                                    if idle.elapsed().as_millis() < 80 {
                                        target = (target + 1).min(4);
                                    }
                                    buffering = true;
                                    stable = std::time::Instant::now();
                                    return;
                                }
                            }
                        }
                        *sample = fifo.pop_front().unwrap_or_default() * level;
                    }
                });
                if result.is_err() {
                    break;
                }
            }
            device.stop();
        })?;
    Ok(tx)
}

#[test]
#[ignore = "Requires Windows process loopback. Opens and immediately closes without reading samples."]
fn loopback_open_close() {
    let mut device = Capture::loopback().unwrap();
    device.stop();
}
