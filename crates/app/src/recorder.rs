//! Запись голосового сообщения: WASAPI-захват → WAV 48 кГц моно 16 бит.
//! Отправка только по явному действию пользователя; отмена удаляет файл.

use anyhow::Result;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct Recorder {
    stop: Arc<AtomicBool>,
    updates: crossbeam_channel::Sender<audio::dsp::DspConfig>,
    path: PathBuf,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Recorder {
    pub fn start(
        path: PathBuf,
        input_id: Option<String>,
        config: audio::dsp::DspConfig,
        vault_key: [u8; 32],
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let (updates, receiver) = crossbeam_channel::unbounded();
        let path2 = path.clone();
        let thread = std::thread::Builder::new()
            .name("zv-record".into())
            .spawn(move || {
                let mut cap = match audio::wasapi::Capture::open(input_id.as_deref()) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!("запись: микрофон недоступен: {e:#}");
                        return;
                    }
                };
                let mut dsp = audio::dsp::Dsp::new(config, audio::SAMPLE_RATE as f32);
                let mut skip = dsp.latency_samples();
                let mut samples: Vec<i16> = Vec::new();
                let mut buf = Vec::with_capacity(8192);
                while !stop2.load(Ordering::Relaxed) {
                    match cap.wait_and_read(&mut buf, 300) {
                        Ok(true) => {
                            if let Some(config) = receiver.try_iter().last() {
                                let old = dsp.latency_samples();
                                dsp.set_config(config);
                                if old != dsp.latency_samples() {
                                    skip = dsp.latency_samples();
                                }
                            }
                            dsp.process(&mut buf);
                            let discard = skip.min(buf.len());
                            skip -= discard;
                            for &s in &buf[discard..] {
                                samples.push((s.clamp(-1.0, 1.0) * 32767.0) as i16);
                            }
                        }
                        Ok(false) => continue,
                        Err(_) => break,
                    }
                }
                cap.stop();
                let mut tail = vec![0.; dsp.latency_samples()];
                dsp.process(&mut tail);
                samples.extend(
                    tail.into_iter()
                        .skip(skip)
                        .map(|s| (s.clamp(-1., 1.) * 32767.) as i16),
                );
                let _ = write_wav(&path2, &samples, vault_key);
            })?;
        Ok(Recorder {
            stop,
            updates,
            path,
            thread: Some(thread),
        })
    }

    pub fn update_dsp(&self, config: audio::dsp::DspConfig) {
        let _ = self.updates.send(config);
    }

    /// Останавливает запись и возвращает путь к готовому WAV (если данные есть).
    pub fn stop(mut self) -> Option<PathBuf> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if std::fs::metadata(&self.path)
            .map(|m| m.len() > 44)
            .unwrap_or(false)
        {
            Some(self.path)
        } else {
            let _ = std::fs::remove_file(&self.path);
            None
        }
    }
}

fn write_wav(path: &PathBuf, samples: &[i16], key: [u8; 32]) -> Result<()> {
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + samples.len() * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&(48_000 * 2u32).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    // Голосовое на диске — шифротекст (если задан мастер-ключ).
    if key != [0; 32] {
        std::fs::write(path, crypto::cache_seal(&key, &wav)?)?;
    } else {
        std::fs::write(path, wav)?;
    }
    Ok(())
}
