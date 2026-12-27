//! Аудиотракт ZVONOK: микрофон → WASAPI → ресемплинг 48к моно → Opus/PCM →
//! шифрованный UDP → джиттер-буфер → декодирование → микшер → WASAPI.
//!
//! Потоки: захват, отправка, приём, воспроизведение. В аудиопотоках нет
//! обращений к БД, диску и сети с ожиданием; память переиспользуется.

pub mod dsp;
pub mod system;
pub mod wasapi;

use anyhow::{Context, Result};
use crossbeam_channel::Sender;
use crypto::VoiceCipher;
use parking_lot::Mutex;
use protocol::VoiceHeader;
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::HeapRb;
use std::collections::{BTreeMap, HashMap};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use wasapi::{enumerate_devices, DeviceInfo, SAMPLE_RATE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LatencyMode {
    UltraLow,
    Gaming,
    Quality,
}

impl LatencyMode {
    pub fn target_jitter_ms(self) -> u32 {
        match self {
            LatencyMode::UltraLow => 20,
            LatencyMode::Gaming => 40,
            LatencyMode::Quality => 80,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceCodec {
    Opus,
    Pcm,
}

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub input_id: Option<String>,
    pub output_id: Option<String>,
    pub mode: LatencyMode,
    pub frame_ms: u32,
    pub codec: VoiceCodec,
    pub key: [u8; 32],
    pub ssrc: u32,
    pub voice_port: u16,
    pub bitrate: u32,
    pub vad: bool,
    pub vad_threshold: f32,
    pub frame_counter: Arc<AtomicU32>,
    pub initially_muted: bool,
    pub dsp: dsp::DspConfig,
}

#[derive(Clone, Debug)]
pub enum AudioEvent {
    DeviceLost { input: bool },
    CaptureError(String),
    RenderError(String),
}

#[derive(Clone, Debug)]
pub struct PeerStats {
    pub ssrc: u32,
    pub received: u64,
    pub link: VoiceLink,
    pub loss_pct: f32,
    pub lost: u64,
    pub late: u64,
    pub underruns: u64,
    pub buffer_ms: f32,
    pub speaking: bool,
    pub volume: f32,
    pub muted: bool,
}

struct Jitter {
    frames: BTreeMap<u32, Vec<f32>>,
    next_seq: Option<u32>,
    cur: Vec<f32>,
    cur_pos: usize,
    target_samples: usize,
    base_samples: usize,
    queued: usize,
    buffering: bool,
    stable_samples: usize,
    silent_samples: usize,
    max_samples: usize,
    pub lost: u64,
    pub late: u64,
    pub underruns: u64,
}

impl Jitter {
    fn new(target_ms: u32) -> Self {
        let target = (SAMPLE_RATE as usize * target_ms as usize) / 1000;
        Jitter {
            frames: BTreeMap::new(),
            next_seq: None,
            cur: Vec::new(),
            cur_pos: 0,
            target_samples: target,
            base_samples: target,
            queued: 0,
            buffering: true,
            stable_samples: 0,
            silent_samples: 0,
            // нижняя граница 100 мс, иначе режимы с нулевым буфером теряют кадры
            max_samples: (target * 4).max(SAMPLE_RATE as usize / 10),
            lost: 0,
            late: 0,
            underruns: 0,
        }
    }

    fn push(&mut self, ext_seq: u32, pcm: Vec<f32>) {
        if let Some(next) = self.next_seq {
            if ext_seq < next {
                self.late += 1;
                return;
            }
        }
        let frame = pcm.len();
        if self.buffering && self.silent_samples > 0 {
            // Короткое опустошение требует запаса. Длинная пауза типична для PTT/VAD.
            self.target_samples = if self.silent_samples < SAMPLE_RATE as usize / 10 {
                (self.target_samples + frame).min(self.base_samples + SAMPLE_RATE as usize / 25)
            } else {
                self.base_samples
            };
            self.silent_samples = 0;
        }
        self.queued += frame;
        if let Some(old) = self.frames.insert(ext_seq, pcm) {
            self.queued -= old.len();
        }
        if self.queued > self.max_samples {
            while self.queued > self.target_samples.max(frame) {
                let Some((id, dropped)) = self.frames.pop_first() else {
                    break;
                };
                self.queued -= dropped.len();
                self.lost += 1;
                self.next_seq = Some(id.wrapping_add(1));
            }
        }
    }

    fn depth_samples(&self) -> usize {
        self.cur.len().saturating_sub(self.cur_pos) + self.queued
    }

    /// Забирает `out.len()` сэмплов; недостающее заполняет нулями (учёт выпадений).
    fn pull(&mut self, out: &mut [f32]) {
        if self.buffering {
            if self.queued < self.target_samples || self.frames.is_empty() {
                if self.frames.is_empty() {
                    self.silent_samples = self.silent_samples.saturating_add(out.len());
                }
                out.fill(0.0);
                return;
            }
            self.buffering = false;
            self.silent_samples = 0;
        }
        let mut filled = 0;
        while filled < out.len() {
            if self.cur_pos >= self.cur.len() {
                let Some(next) = self
                    .next_seq
                    .or_else(|| self.frames.first_key_value().map(|(&id, _)| id))
                else {
                    break;
                };
                match self.frames.remove(&next) {
                    Some(frame) => {
                        self.queued -= frame.len();
                        self.stable_samples += frame.len();
                        if self.stable_samples >= SAMPLE_RATE as usize * 5
                            && self.target_samples > self.base_samples
                        {
                            self.target_samples = self
                                .target_samples
                                .saturating_sub(frame.len())
                                .max(self.base_samples);
                            self.stable_samples = 0;
                            // Убираем избыточный запас только в паузе речи.
                            if self.queued >= self.target_samples
                                && frame.iter().all(|v| v.abs() < 0.003)
                            {
                                self.next_seq = Some(next.wrapping_add(1));
                                continue;
                            }
                        }
                        self.cur = frame;
                        self.cur_pos = 0;
                        self.next_seq = Some(next.wrapping_add(1));
                    }
                    None => {
                        if self.frames.is_empty() {
                            self.underruns += 1;
                            self.buffering = true;
                            self.stable_samples = 0;
                            self.silent_samples = out.len() - filled;
                            break;
                        }
                        // Кадр потерян: перескакиваем к следующему доступному.
                        let k = *self.frames.keys().next().unwrap();
                        self.lost += k.saturating_sub(next) as u64;
                        self.next_seq = Some(k);
                    }
                }
            }
            let n = (self.cur.len() - self.cur_pos).min(out.len() - filled);
            out[filled..filled + n].copy_from_slice(&self.cur[self.cur_pos..self.cur_pos + n]);
            self.cur_pos += n;
            filled += n;
        }
        for s in &mut out[filled..] {
            *s = 0.0;
        }
    }
}

/// Скользящее окно по номеру отправленного кадра, отдельно для каждого SSRC.
#[derive(Default)]
struct ReceiveWindow {
    highest: u32,
    seen: u64,
}
impl ReceiveWindow {
    fn accept(&mut self, frame: u32) -> bool {
        if frame > self.highest {
            self.seen = self.seen.checked_shl(frame - self.highest).unwrap_or(0);
            self.highest = frame;
        }
        let Some(bit) = 1_u64.checked_shl(self.highest - frame) else {
            return false;
        };
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceLink {
    Waiting,
    Receiving,
    NoPackets,
}

const LINK_TIMEOUT: Duration = Duration::from_secs(4);
const PROBE_MAGIC: &[u8; 3] = b"ZVP";

struct Peer {
    addr: SocketAddr,
    volume: f32,
    muted: bool,
    jitter: Mutex<Jitter>,
    last_voice: Mutex<Option<Instant>>,
    replay: ReceiveWindow,
    received: u64,
    route_since: Instant,
    last_packet: Option<Instant>,
    loss_logged: bool,
}

impl Peer {
    fn link(&self) -> VoiceLink {
        match self.last_packet {
            Some(at) if at.elapsed() < LINK_TIMEOUT => VoiceLink::Receiving,
            None if self.route_since.elapsed() < LINK_TIMEOUT => VoiceLink::Waiting,
            _ => VoiceLink::NoPackets,
        }
    }

    fn note_packet(&mut self, ssrc: u32) {
        if self.link() != VoiceLink::Receiving {
            tracing::info!(
                ssrc,
                udp_port = self.addr.port(),
                "голосовой UDP: подтверждён входящий маршрут"
            );
        }
        self.last_packet = Some(Instant::now());
        self.loss_logged = false;
    }
}

pub struct Shared {
    pub udp: UdpSocket,
    peers: Mutex<HashMap<u32, Peer>>,
    pub mic_muted: AtomicBool,
    pub deafened: AtomicBool,
    pub speaking: AtomicBool,
    mic_level: AtomicU32,
    mic_rms: AtomicU32,
    cipher: VoiceCipher,
    pub cfg: EngineConfig,
    events: Sender<AudioEvent>,
    stop: AtomicBool,
}

impl Shared {
    pub fn add_peer(&self, ssrc: u32, addr: SocketAddr) {
        let mut peers = self.peers.lock();
        let peer = peers.entry(ssrc).or_insert_with(|| Peer {
            addr,
            volume: 1.0,
            muted: false,
            jitter: Mutex::new(Jitter::new(self.cfg.mode.target_jitter_ms())),
            last_voice: Mutex::new(None),
            replay: ReceiveWindow::default(),
            received: 0,
            route_since: Instant::now(),
            last_packet: None,
            loss_logged: false,
        });
        if peer.addr != addr {
            peer.addr = addr;
            peer.route_since = Instant::now();
            peer.last_packet = None;
            peer.loss_logged = false;
        }
    }

    fn send_probe(&self) {
        let mut header = Vec::with_capacity(16);
        VoiceHeader {
            ssrc: self.cfg.ssrc,
            seq: 0,
            timestamp: 0,
            flags: 0,
        }
        .encode(&mut header);
        header[..3].copy_from_slice(PROBE_MAGIC);
        if let Ok(packet) = self.cipher.seal(&header, &[]) {
            let peers: Vec<_> = self
                .peers
                .lock()
                .iter_mut()
                .map(|(&ssrc, peer)| {
                    if !peer.loss_logged && peer.link() == VoiceLink::NoPackets {
                        tracing::warn!(
                            ssrc,
                            remote_udp_port = peer.addr.port(),
                            "голосовой UDP: входящие пакеты не подтверждены"
                        );
                        peer.loss_logged = true;
                    }
                    peer.addr
                })
                .collect();
            for addr in peers {
                let _ = self.udp.send_to(&packet, addr);
            }
        }
    }
    pub fn remove_peer(&self, ssrc: u32) {
        self.peers.lock().remove(&ssrc);
    }
    pub fn set_peer_volume(&self, ssrc: u32, v: f32) {
        if let Some(p) = self.peers.lock().get_mut(&ssrc) {
            p.volume = v.clamp(0.0, 2.0);
        }
    }
    pub fn set_peer_muted(&self, ssrc: u32, m: bool) {
        if let Some(p) = self.peers.lock().get_mut(&ssrc) {
            p.muted = m;
        }
    }
    pub fn mic_level(&self) -> f32 {
        f32::from_bits(self.mic_level.load(Ordering::Relaxed))
    }
    /// RMS обработанного кадра — то, что видит шумовой гейт (для индикатора).
    pub fn mic_rms(&self) -> f32 {
        f32::from_bits(self.mic_rms.load(Ordering::Relaxed))
    }
    pub fn stats(&self) -> Vec<PeerStats> {
        let peers = self.peers.lock();
        peers
            .iter()
            .map(|(&ssrc, p)| {
                let j = p.jitter.lock();
                let speaking = p
                    .last_voice
                    .lock()
                    .map(|t| t.elapsed() < Duration::from_millis(350))
                    .unwrap_or(false);
                let total = p.received + j.lost;
                PeerStats {
                    ssrc,
                    received: p.received,
                    link: p.link(),
                    loss_pct: if total > 0 {
                        j.lost as f32 / total as f32 * 100.0
                    } else {
                        0.0
                    },
                    lost: j.lost,
                    late: j.late,
                    underruns: j.underruns,
                    buffer_ms: j.depth_samples() as f32 / SAMPLE_RATE as f32 * 1000.0,
                    speaking,
                    volume: p.volume,
                    muted: p.muted,
                }
            })
            .collect()
    }
    pub fn peer_count(&self) -> usize {
        self.peers.lock().len()
    }
}

// Единственный ожидающий снимок. Ползунки не создают очередь устаревших
// профилей, и отправитель никогда не ждёт поток интерфейса.
#[derive(Default)]
struct MicUpdates(Mutex<Option<dsp::DspConfig>>);
impl MicUpdates {
    fn apply(&self, processor: &mut dsp::Dsp, frame: &mut [f32]) {
        let config = self.0.try_lock().and_then(|mut slot| slot.take());
        if let Some(config) = config {
            processor.set_config(config);
        }
        processor.process(frame);
    }
}

pub struct Engine {
    mic_updates: Arc<MicUpdates>,
    pub shared: Arc<Shared>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Engine {
    pub fn update_dsp(&self, config: dsp::DspConfig) {
        *self.mic_updates.0.lock() = Some(config);
    }

    pub fn start(cfg: EngineConfig, events: Sender<AudioEvent>) -> Result<Self> {
        let udp = bind_voice_socket(cfg.voice_port)
            .with_context(|| format!("не удалось занять UDP-порт {}", cfg.voice_port))?;
        Self::start_on_socket(cfg, events, udp)
    }

    pub fn start_on_socket(
        cfg: EngineConfig,
        events: Sender<AudioEvent>,
        udp: UdpSocket,
    ) -> Result<Self> {
        let frame_samples = (SAMPLE_RATE as usize * cfg.frame_ms as usize) / 1000;
        anyhow::ensure!(
            cfg.frame_ms == 5 || cfg.frame_ms == 10,
            "поддерживаются кадры 5 и 10 мс"
        );
        udp.set_read_timeout(Some(Duration::from_millis(200)))?;
        let shared = Arc::new(Shared {
            udp,
            peers: Mutex::new(HashMap::new()),
            mic_muted: AtomicBool::new(cfg.initially_muted),
            deafened: AtomicBool::new(false),
            speaking: AtomicBool::new(false),
            mic_level: AtomicU32::new(0),
            mic_rms: AtomicU32::new(0),
            cipher: VoiceCipher::new(&cfg.key),
            cfg: cfg.clone(),
            events,
            stop: AtomicBool::new(false),
        });

        let rb = HeapRb::<f32>::new(SAMPLE_RATE as usize);
        let (mut prod, mut cons) = rb.split();

        let mut threads = vec![];

        // 1. Захват.
        {
            let sh = shared.clone();
            let input_id = cfg.input_id.clone();
            threads.push(std::thread::Builder::new().name("zv-capture".into()).spawn(move || {
                let mut cap = match wasapi::Capture::open_with_latency(input_id.as_deref(), sh.cfg.mode == LatencyMode::UltraLow) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = sh.events.send(AudioEvent::CaptureError(format!("{e:#}")));
                        return;
                    }
                };
                tracing::info!(period_ms = cap.period_ms, format = ?cap.format, "захват запущен");
                let mut buf = Vec::with_capacity(8192);
                while !sh.stop.load(Ordering::Relaxed) {
                    match cap.wait_and_read(&mut buf, 500) {
                        Ok(_) => {
                            let mut level = 0f32;
                            for &s in &buf {
                                level = level.max(s.abs());
                            }
                            sh.mic_level.store(level.to_bits(), Ordering::Relaxed);
                            let _ = prod.push_slice(&buf);
                        }
                        Err(e) => {
                            if wasapi::is_device_lost(&e) {
                                let _ = sh.events.send(AudioEvent::DeviceLost { input: true });
                            } else {
                                let _ = sh.events.send(AudioEvent::CaptureError(format!("{e:#}")));
                            }
                            break;
                        }
                    }
                }
                cap.stop();
            })?);
        }

        // 2. Кодирование и отправка.
        let mic_updates = Arc::new(MicUpdates::default());
        {
            let updates = mic_updates.clone();
            let sh = shared.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("zv-send".into())
                    .spawn(move || {
                        let mut encoder = match opus::Encoder::new(
                            SAMPLE_RATE,
                            opus::Channels::Mono,
                            opus::Application::Audio,
                        ) {
                            Ok(e) => e,
                            Err(e) => {
                                let _ = sh
                                    .events
                                    .send(AudioEvent::CaptureError(format!("opus: {e}")));
                                return;
                            }
                        };
                        let _ = encoder.set_bitrate(opus::Bitrate::Bits(sh.cfg.bitrate as i32));
                        let mut frame = vec![0f32; frame_samples];
                        let mut have = 0usize;
                        let mut destinations = Vec::with_capacity(32);
                        let mut out = vec![0u8; 4096];
                        let mut header_buf = Vec::with_capacity(16);
                        let mut hangover_until = Instant::now();
                        let mut dsp = dsp::Dsp::new(sh.cfg.dsp.clone(), SAMPLE_RATE as f32);
                        while !sh.stop.load(Ordering::Relaxed) {
                            let n = cons.pop_slice(&mut frame[have..]);
                            have += n;
                            if have < frame_samples {
                                std::thread::sleep(Duration::from_millis(1));
                                continue;
                            }
                            have = 0;
                            if sh.mic_muted.load(Ordering::Relaxed) {
                                sh.speaking.store(false, Ordering::Relaxed);
                                sh.mic_rms.store(0, Ordering::Relaxed);
                                continue;
                            }
                            updates.apply(&mut dsp, &mut frame);
                            // Энергия кадра + hangover 400 мс: и для VAD, и для
                            // флага «говорю» в заголовке (кружок у собеседника).
                            let energy: f32 =
                                frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32;
                            sh.mic_rms.store(energy.sqrt().to_bits(), Ordering::Relaxed);
                            let now = Instant::now();
                            if above_voice_threshold(energy, sh.cfg.vad_threshold) {
                                hangover_until = now + Duration::from_millis(400);
                            }
                            let voice_active = now <= hangover_until;
                            sh.speaking.store(voice_active, Ordering::Relaxed);
                            if sh.cfg.vad && !voice_active {
                                continue;
                            }
                            let payload_len = match sh.cfg.codec {
                                VoiceCodec::Opus => match encoder.encode_float(&frame, &mut out) {
                                    Ok(n) => n,
                                    Err(_) => continue,
                                },
                                VoiceCodec::Pcm => {
                                    for (i, &s) in frame.iter().enumerate() {
                                        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                                        out[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
                                    }
                                    frame_samples * 2
                                }
                            };
                            let timestamp = sh.cfg.frame_counter.fetch_add(1, Ordering::Relaxed);
                            let seq = timestamp as u16;
                            let header = VoiceHeader {
                                ssrc: sh.cfg.ssrc,
                                seq,
                                timestamp,
                                flags: sh.cfg.codec as u8
                                    | if voice_active { VOICE_ACTIVE_FLAG } else { 0 },
                            };
                            header.encode(&mut header_buf);
                            let packet = match sh.cipher.seal(&header_buf, &out[..payload_len]) {
                                Ok(p) => p,
                                Err(_) => continue,
                            };
                            destinations.clear();
                            destinations.extend(sh.peers.lock().values().map(|p| p.addr));
                            for addr in &destinations {
                                let _ = sh.udp.send_to(&packet, addr);
                            }
                        }
                    })?,
            );
        }

        // 3. Приём и декодирование.
        {
            let sh = shared.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("zv-recv".into())
                    .spawn(move || {
                        let mut decoders = HashMap::<u32, opus::Decoder>::new();
                        let mut buf = [0u8; 4096];
                        let mut pcm = vec![0f32; 5760];
                        let mut next_probe = Instant::now();
                        while !sh.stop.load(Ordering::Relaxed) {
                            if Instant::now() >= next_probe {
                                sh.send_probe();
                                next_probe = Instant::now() + Duration::from_secs(1);
                            }
                            let (n, from) = match sh.udp.recv_from(&mut buf) {
                                Ok(x) => x,
                                Err(_) => continue,
                            };
                            let (ssrc, _, payload) = match sh.cipher.open(&buf[..n]) {
                                Ok(x) => x,
                                Err(_) => continue,
                            };
                            if buf[..n].starts_with(PROBE_MAGIC) && payload.is_empty() {
                                if let Some(peer) =
                                    sh.peers.lock().get_mut(&ssrc).filter(|p| p.addr == from)
                                {
                                    peer.note_packet(ssrc);
                                }
                                continue;
                            }
                            let header = match VoiceHeader::decode(&buf[..n]) {
                                Some((h, _)) => h,
                                None => continue,
                            };
                            let frame_idx = header.timestamp;
                            {
                                let mut peers = sh.peers.lock();
                                let Some(peer) = peers.get_mut(&ssrc) else {
                                    continue;
                                };
                                if peer.addr != from || !peer.replay.accept(frame_idx) {
                                    continue;
                                }
                                if header.flags & VOICE_ACTIVE_FLAG != 0 {
                                    *peer.last_voice.lock() = Some(Instant::now());
                                }
                            }
                            let samples = match VoiceCodec::from_flag(header.flags) {
                                Some(VoiceCodec::Opus) => {
                                    if let std::collections::hash_map::Entry::Vacant(slot) =
                                        decoders.entry(ssrc)
                                    {
                                        let Ok(d) =
                                            opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono)
                                        else {
                                            continue;
                                        };
                                        slot.insert(d);
                                    }
                                    let decoder = decoders.get_mut(&ssrc).unwrap();
                                    match decoder.decode_float(&payload, &mut pcm, false) {
                                        Ok(n) => n,
                                        Err(_) => continue,
                                    }
                                }
                                Some(VoiceCodec::Pcm) => {
                                    let n = payload.len() / 2;
                                    for i in 0..n {
                                        pcm[i] = i16::from_le_bytes(
                                            payload[i * 2..i * 2 + 2].try_into().unwrap(),
                                        ) as f32
                                            / 32768.0;
                                    }
                                    n
                                }
                                None => continue,
                            };
                            let mut peers = sh.peers.lock();
                            let p = match peers.get_mut(&ssrc) {
                                Some(p) => p,
                                None => continue,
                            };
                            if !matches!(samples, 240 | 480) {
                                continue;
                            }
                            p.note_packet(ssrc);
                            p.received += 1;
                            p.jitter.lock().push(frame_idx, pcm[..samples].to_vec());
                        }
                    })?,
            );
        }

        // 4. Микширование и воспроизведение.
        {
            let sh = shared.clone();
            let output_id = cfg.output_id.clone();
            threads.push(std::thread::Builder::new().name("zv-render".into()).spawn(move || {
                let mut render = match wasapi::Render::open_with_latency(output_id.as_deref(), sh.cfg.mode == LatencyMode::UltraLow) {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = sh.events.send(AudioEvent::RenderError(format!("{e:#}")));
                        return;
                    }
                };
                tracing::info!(period_ms = render.period_ms, format = ?render.format, "воспроизведение запущено");
                let mut tmp = vec![0f32; 16384];
                while !sh.stop.load(Ordering::Relaxed) {
                    let sh2 = sh.clone();
                    let r = render.wait_and_write(&mut |out| {
                        for s in out.iter_mut() {
                            *s = 0.0;
                        }
                        let deafened=sh2.deafened.load(Ordering::Relaxed);
                        let peers = sh2.peers.lock();
                        for p in peers.values() {
                            let n = out.len().min(tmp.len());
                            let mut j = p.jitter.lock();
                            j.pull(&mut tmp[..n]);
                            if deafened || p.muted || p.volume==0.0 {continue;}
                            for i in 0..n {
                                out[i] += tmp[i] * p.volume;
                            }
                        }
                        // Защита от перегрузки: мягкое ограничение.
                        for s in out.iter_mut() {
                            *s = s.clamp(-1.0, 1.0);
                        }
                    });
                    match r {
                        Ok(_) => {}
                        Err(e) => {
                            if wasapi::is_device_lost(&e) {
                                let _ = sh.events.send(AudioEvent::DeviceLost { input: false });
                            } else {
                                let _ = sh.events.send(AudioEvent::RenderError(format!("{e:#}")));
                            }
                            break;
                        }
                    }
                }
                render.stop();
            })?);
        }

        Ok(Engine {
            shared,
            threads,
            mic_updates,
        })
    }

    pub fn stop(self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        for t in self.threads {
            let _ = t.join();
        }
    }
}

impl VoiceCodec {
    pub fn from_flag(f: u8) -> Option<Self> {
        match f & 1 {
            0 => Some(VoiceCodec::Opus),
            1 => Some(VoiceCodec::Pcm),
            _ => None,
        }
    }
}

/// Бит заголовка: отправитель считает кадр речью (энергия + hangover).
/// Получатель рисует кружок говорящего по этому флагу, а не по своему
/// декодированному шуму — иначе на одном ПК кружок горит постоянно.
pub const VOICE_ACTIVE_FLAG: u8 = 0x2;

/// Предпочитаемый UDP-порт; при занятости — следующий свободный, затем порт ОС.
/// Два экземпляра на одном ПК не конфликтуют из-за голоса.
pub fn bind_voice_socket(preferred: u16) -> std::io::Result<UdpSocket> {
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
                // Большие буферы гасят всплески (голос + видео), иначе ОС
                // молча теряет пакеты при заполнении очереди.
                let sr = socket2::SockRef::from(&s);
                let _ = sr.set_send_buffer_size(VOICE_SOCKET_BUFFER);
                let _ = sr.set_recv_buffer_size(VOICE_SOCKET_BUFFER);
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.expect("candidates не пуст"))
}

/// 2 МиБ на приём и отправку: запас на кадровые всплески видео и потери Wi-Fi.
pub const VOICE_SOCKET_BUFFER: usize = 2 * 1024 * 1024;

fn above_voice_threshold(mean_square: f32, amplitude: f32) -> bool {
    mean_square > amplitude.powi(2)
}

#[cfg(test)]
mod tests {
    #[test]
    fn speech_threshold_uses_rms_amplitude() {
        assert!(super::above_voice_threshold(0.02_f32.powi(2), 0.01));
        assert!(!super::above_voice_threshold(0.005_f32.powi(2), 0.01));
    }
    use super::*;

    #[test]
    fn voice_socket_buffers_enlarged() {
        let s = bind_voice_socket(0).unwrap();
        let sr = socket2::SockRef::from(&s);
        assert!(sr.send_buffer_size().unwrap() >= VOICE_SOCKET_BUFFER);
        assert!(sr.recv_buffer_size().unwrap() >= VOICE_SOCKET_BUFFER);
    }

    #[test]
    fn live_noise_update_reaches_opus_receiver() {
        for n in [240, 480] {
            let mut mic = dsp::Dsp::new(Default::default(), SAMPLE_RATE as f32);
            let mut monitor = dsp::Dsp::new(Default::default(), SAMPLE_RATE as f32);
            let updates = MicUpdates::default();
            let mut enc =
                opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Audio)
                    .unwrap();
            enc.set_bitrate(opus::Bitrate::Bits(64000)).unwrap();
            let mut dec = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono).unwrap();
            let mut seed = 41_u32;
            let mut energy = [0f32; 3];
            let mut packet = [0u8; 1024];
            let mut decoded = vec![0.; n];
            let mut frame = vec![0.; n];
            for (phase, total) in energy.iter_mut().enumerate() {
                let config = dsp::DspConfig {
                    noise_suppress: phase == 1,
                    noise_strength: 0.8,
                    ..Default::default()
                };
                monitor.set_config(config.clone());
                *updates.0.lock() = Some(config);
                for k in 0..(48000 / n) {
                    for s in &mut frame {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        *s = seed as i32 as f32 / i32::MAX as f32 * 0.04;
                    }
                    let mut reference = frame.clone();
                    for part in reference.chunks_mut(137) {
                        monitor.process(part);
                    }
                    updates.apply(&mut mic, &mut frame);
                    assert_eq!(frame, reference);
                    let len = enc.encode_float(&frame, &mut packet).unwrap();
                    assert_eq!(
                        dec.decode_float(&packet[..len], &mut decoded, false)
                            .unwrap(),
                        n
                    );
                    if k * n >= 24000 {
                        *total += decoded.iter().map(|s| s * s).sum::<f32>();
                    }
                }
            }
            eprintln!(
                "{n} samples, noise change {:.1} dB",
                10. * (energy[1] / energy[0]).log10()
            );
            assert!(
                energy[0] > 1. && energy[1] < energy[0] * 0.01 && energy[2] > energy[0] * 0.75,
                "{energy:?}"
            );
        }
    }

    #[test]
    fn opus_roundtrip_5_and_10_ms() {
        // Opus вносит алгоритмическую задержку (pre-skip), поэтому энергия
        // сравнивается на установившемся участке после нескольких кадров.
        for frame_ms in [5u32, 10] {
            let n = (SAMPLE_RATE as usize * frame_ms as usize) / 1000;
            let mut enc =
                opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Audio)
                    .unwrap();
            enc.set_bitrate(opus::Bitrate::Bits(64000)).unwrap();
            let mut dec = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono).unwrap();
            let mut e_in = 0f32;
            let mut e_out = 0f32;
            let frames = 24;
            for k in 0..frames {
                let input: Vec<f32> = (0..n)
                    .map(|i| ((k * n + i) as f32 * 0.05).sin() * 0.5)
                    .collect();
                let mut packet = [0u8; 1024];
                let len = enc.encode_float(&input, &mut packet).unwrap();
                assert!(len > 0);
                let mut out = vec![0f32; n];
                let decoded = dec.decode_float(&packet[..len], &mut out, false).unwrap();
                assert_eq!(decoded, n);
                if k >= 8 {
                    e_in += input.iter().map(|s| s * s).sum::<f32>();
                    e_out += out.iter().map(|s| s * s).sum::<f32>();
                }
            }
            assert!(
                e_out > e_in * 0.5,
                "frame {frame_ms} мс: энергия {e_out} vs {e_in}"
            );
        }
    }

    #[test]
    fn udp_opus_reaches_playout_buffer() {
        let source = UdpSocket::bind("127.0.0.1:0").unwrap();
        let key = [4; 32];
        let ssrc = 23;
        let (events, _) = crossbeam_channel::unbounded();
        let engine = Engine::start(
            EngineConfig {
                input_id: Some("test endpoint does not exist".into()),
                output_id: Some("test endpoint does not exist".into()),
                mode: LatencyMode::UltraLow,
                frame_ms: 10,
                codec: VoiceCodec::Opus,
                key,
                ssrc: 42,
                voice_port: 0,
                bitrate: 64_000,
                vad: false,
                vad_threshold: 0.0,
                frame_counter: Default::default(),
                initially_muted: true,
                dsp: dsp::DspConfig::default(),
            },
            events,
        )
        .unwrap();
        let shared = &engine.shared;
        let port = shared.udp.local_addr().unwrap().port();
        shared.add_peer(ssrc, source.local_addr().unwrap());

        let cipher = VoiceCipher::new(&key);
        let mut encoder =
            opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Audio)
                .unwrap();
        let mut encoded = [0; 1024];
        let mut header = Vec::new();
        for index in 0..8 {
            let frame: [f32; 480] =
                std::array::from_fn(|i| ((i as u32 + index * 480) as f32 * 0.06).sin() * 0.5);
            let len = encoder.encode_float(&frame, &mut encoded).unwrap();
            VoiceHeader {
                ssrc,
                seq: index as u16,
                timestamp: index,
                flags: VoiceCodec::Opus as u8,
            }
            .encode(&mut header);
            source
                .send_to(
                    &cipher.seal(&header, &encoded[..len]).unwrap(),
                    ("127.0.0.1", port),
                )
                .unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while shared.stats()[0].received < 8 {
            assert!(Instant::now() < deadline, "UDP-пакеты не дошли до декодера");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut out = [0.0; 480 * 8];
        shared.peers.lock()[&ssrc].jitter.lock().pull(&mut out);
        assert!(out[480..].iter().any(|sample| sample.abs() > 0.3));
        engine.stop();
    }

    #[test]
    fn jitter_reorder_and_loss() {
        let mut j = Jitter::new(20);
        let frame = vec![0.5f32; 480];
        // перестановка: 1, 0, 3 (2 потерян)
        j.push(1, frame.clone());
        j.push(0, frame.clone());
        j.push(3, frame.clone());
        let mut out = vec![0f32; 480 * 4];
        j.pull(&mut out);
        assert!(out[..480].iter().all(|&s| s == 0.5));
        assert_eq!(j.late, 0);
        // поздний пакет отбрасывается
        j.push(0, frame.clone());
        assert_eq!(j.late, 1);
    }

    #[test]
    fn jitter_rebuffers_after_short_gap_and_resets_after_silence() {
        let mut j = Jitter::new(20);
        for id in 0..2 {
            j.push(id, vec![0.4; 480]);
        }
        j.pull(&mut [0.0; 1200]);
        j.push(2, vec![0.5; 480]);
        assert_eq!(j.target_samples, 1440);
        let mut out = [1.0; 480];
        j.pull(&mut out);
        assert!(out.iter().all(|v| *v == 0.0));
        j.push(3, vec![0.5; 480]);
        j.push(4, vec![0.5; 480]);
        j.pull(&mut [0.0; 1920]);
        for _ in 0..20 {
            j.pull(&mut out);
        }
        j.push(5, vec![0.3; 480]);
        assert_eq!(j.target_samples, 960);
        assert_eq!(j.underruns, 2);
    }

    #[test]
    fn jitter_underrun_counted() {
        let mut j = Jitter::new(0);
        j.push(0, vec![0.5f32; 480]);
        let mut out = vec![0f32; 960];
        j.pull(&mut out);
        assert!(out[..480].iter().all(|&s| s == 0.5));
        assert_eq!(j.underruns, 1);
        assert!(out[480..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn voice_port_fallback_when_busy() {
        let a = bind_voice_socket(47900).unwrap();
        let b = bind_voice_socket(47900).unwrap();
        assert_ne!(
            a.local_addr().unwrap().port(),
            b.local_addr().unwrap().port()
        );
    }

    #[test]
    fn voice_packet_header_roundtrip() {
        let h = VoiceHeader {
            ssrc: 7,
            seq: 65535,
            timestamp: 4800,
            flags: 0,
        };
        let mut buf = vec![];
        h.encode(&mut buf);
        buf.extend_from_slice(b"payload");
        let (h2, body) = VoiceHeader::decode(&buf).unwrap();
        assert_eq!(h2.ssrc, 7);
        assert_eq!(h2.seq, 65535);
        assert_eq!(h2.timestamp, 4800);
        assert_eq!(body, b"payload");
    }

    #[test]
    fn voice_active_flag_does_not_break_codec_detection() {
        assert_eq!(VoiceCodec::from_flag(0), Some(VoiceCodec::Opus));
        assert_eq!(
            VoiceCodec::from_flag(VOICE_ACTIVE_FLAG),
            Some(VoiceCodec::Opus)
        );
        assert_eq!(VoiceCodec::from_flag(1), Some(VoiceCodec::Pcm));
        assert_eq!(
            VoiceCodec::from_flag(1 | VOICE_ACTIVE_FLAG),
            Some(VoiceCodec::Pcm)
        );
    }
}

#[test]
fn accepts_reordered_frames_once_across_short_sequence_wrap() {
    let mut w = ReceiveWindow::default();
    for n in [0, 65535, 65537, 65536] {
        assert!(w.accept(n));
    }
    for n in [65536, 65537, 1] {
        assert!(!w.accept(n));
    }
}
