//! Цифровая обработка микрофона: буст, шумоподавление (RNNoise/nnnoiseless,
//! как у RTX Voice по принципу ML-денойза), параметрический EQ и эффекты голоса.
//! Применяется к кадрам захвата до кодирования Opus.

use nnnoiseless::{DenoiseState, FRAME_SIZE};

#[derive(Clone, Debug, PartialEq)]
pub enum VoiceEffect {
    None,
    Robot,
    Vampire,
    Drunk,
    Alien,
    Chipmunk,
    Demon,
    Telephone,
    Echo,
}

impl VoiceEffect {
    pub fn from_name(s: &str) -> Self {
        match s {
            "robot" => Self::Robot,
            "vampire" => Self::Vampire,
            "drunk" => Self::Drunk,
            "alien" => Self::Alien,
            "chipmunk" => Self::Chipmunk,
            "demon" => Self::Demon,
            "telephone" => Self::Telephone,
            "echo" => Self::Echo,
            _ => Self::None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Robot => "robot",
            Self::Vampire => "vampire",
            Self::Drunk => "drunk",
            Self::Alien => "alien",
            Self::Chipmunk => "chipmunk",
            Self::Demon => "demon",
            Self::Telephone => "telephone",
            Self::Echo => "echo",
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::None => "Без эффекта",
            Self::Robot => "Робот",
            Self::Vampire => "Вампир",
            Self::Drunk => "Пьяный",
            Self::Alien => "Пришелец",
            Self::Chipmunk => "Бурундук",
            Self::Demon => "Демон",
            Self::Telephone => "Телефон",
            Self::Echo => "Эхо",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EqBand {
    pub freq: f32,
    pub gain_db: f32,
    pub q: f32,
}

#[derive(Clone, Debug)]
pub struct DspConfig {
    pub noise_suppress: bool,
    pub noise_strength: f32, // 0..1 wet/dry
    pub boost_db: f32,       // 0..24
    pub effect: VoiceEffect,
    pub eq: Vec<EqBand>,
    /// Порог шумового гейта (RMS амплитуда): ниже — тишина, 0 — выключен.
    pub gate: f32,
}

impl Default for DspConfig {
    fn default() -> Self {
        Self {
            noise_suppress: false,
            noise_strength: 0.8,
            boost_db: 0.0,
            effect: VoiceEffect::None,
            eq: vec![],
            gate: 0.0,
        }
    }
}

pub(crate) struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    fn peaking(fs: f32, f: f32, q: f32, gain_db: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * f / fs;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q.max(0.1));
        let a = 10f32.powf(gain_db / 40.0);
        let (b0, b1, b2) = (1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a);
        let (a0, a1, a2) = (1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a);
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }
    fn highpass(fs: f32, f: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * f / fs;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * 0.707);
        let (b0, b1, b2) = ((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0);
        let (a0, a1, a2) = (1.0 + alpha, -2.0 * c, 1.0 - alpha);
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }
    pub(crate) fn lowpass(fs: f32, f: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * f / fs;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * 0.707);
        let (b0, b1, b2) = ((1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0);
        let (a0, a1, a2) = (1.0 + alpha, -2.0 * c, 1.0 - alpha);
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }
    pub(crate) fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

// RNNoise иногда уверенно распознаёт широкополосное шипение как речь.
// Проверяем стационарность и корреляцию с двумя соседними отсчётами
// на уже накопленном кадре. Голос и скачок уровня сразу открывают фильтр.
#[derive(Default)]
struct WhiteNoise {
    power: f32,
    frames: u8,
}

impl WhiteNoise {
    fn sustained(&mut self, frame: &[f32]) -> bool {
        let (mut power, mut lag1, mut lag2) = (0., 0., 0.);
        for w in frame.windows(3) {
            power += w[2] * w[2];
            lag1 += w[2] * w[1];
            lag2 += w[2] * w[0];
        }
        let steady = power > 1. && power > self.power * 0.65 && power < self.power * 1.55;
        self.power = power;
        self.frames = if steady && lag1.abs().max(lag2.abs()) < power * 0.18 {
            self.frames.saturating_add(1)
        } else {
            0
        };
        self.frames >= 10
    }
}

pub struct Dsp {
    hiss: WhiteNoise,
    cfg: DspConfig,
    fs: f32,
    denoise: Box<DenoiseState<'static>>,
    rn_in: Vec<f32>,
    rn_out: Vec<f32>,
    rn_pos: usize,
    rn_dry: Vec<f32>,
    rn_gain: f32,
    eq: Vec<Biquad>,
    hp: Biquad,
    lp: Biquad,
    phase: f32,
    hist: Vec<f32>,
    write_pos: usize,
    shift_phase: f32,
    delay: Vec<f32>,
    delay_pos: usize,
    gate_gain: f32,
    gate_hold: usize,
    gate_env: f32,
}

impl Dsp {
    pub fn new(cfg: DspConfig, fs: f32) -> Self {
        let eq = cfg
            .eq
            .iter()
            .map(|b| Biquad::peaking(fs, b.freq.clamp(20.0, fs / 2.0 - 100.0), b.q, b.gain_db))
            .collect();
        Self {
            cfg,
            fs,
            hiss: WhiteNoise::default(),
            denoise: DenoiseState::new(),
            rn_in: vec![0.0; FRAME_SIZE],
            rn_out: vec![0.0; FRAME_SIZE],
            rn_pos: 0,
            rn_dry: vec![0.0; FRAME_SIZE],
            rn_gain: 1.0,
            eq,
            hp: Biquad::highpass(fs, 300.0),
            lp: Biquad::lowpass(fs, 3400.0),
            phase: 0.0,
            hist: vec![0.0; (fs * 0.032) as usize + 3],
            write_pos: 0,
            shift_phase: 0.0,
            delay: vec![0.0; (fs * 0.25) as usize],
            delay_pos: 0,
            gate_gain: 1.0,
            gate_hold: 0,
            gate_env: 0.0,
        }
    }

    pub fn set_config(&mut self, cfg: DspConfig) {
        if cfg.eq != self.cfg.eq {
            self.eq = cfg
                .eq
                .iter()
                .map(|b| {
                    Biquad::peaking(
                        self.fs,
                        b.freq.clamp(20.0, self.fs / 2.0 - 100.0),
                        b.q,
                        b.gain_db,
                    )
                })
                .collect();
        }
        if self.cfg.effect != cfg.effect {
            self.hist.fill(0.0);
            self.delay.fill(0.0);
            self.shift_phase = 0.0;
            self.phase = 0.0;
        }
        if self.latency_samples() > 0 && (!cfg.noise_suppress || cfg.noise_strength <= 0.0) {
            self.hiss = WhiteNoise::default();
            self.denoise = DenoiseState::new();
            self.rn_dry.fill(0.0);
            self.rn_out.fill(0.0);
            self.rn_pos = 0;
            self.rn_gain = 1.0;
        }
        self.cfg = cfg;
    }

    pub fn latency_samples(&self) -> usize {
        if self.cfg.noise_suppress && self.cfg.noise_strength > 0.0 {
            2 * FRAME_SIZE
        } else {
            0
        }
    }

    pub fn process(&mut self, x: &mut [f32]) {
        let gain = 10f32.powf(self.cfg.boost_db / 20.0);
        if self.latency_samples() != 0 {
            let strength = self.cfg.noise_strength.clamp(0.0, 1.0);
            for s in x.iter_mut() {
                let i = self.rn_pos;
                self.rn_in[i] = *s * 32768.0;
                *s = self.rn_out[i];
                self.rn_pos += 1;
                if self.rn_pos == FRAME_SIZE {
                    // Analysis/synthesis delays the wet signal by one frame.
                    // Mix with the previous input, then emit during the next frame.
                    let speech = self.denoise.process_frame(&mut self.rn_out, &self.rn_in);
                    let target = if self.hiss.sustained(&self.rn_dry) {
                        0.008
                    } else {
                        0.032 + 0.968 * (speech / 0.35).clamp(0.0, 1.0)
                    };
                    let speed = if target > self.rn_gain { 0.005 } else { 0.0002 };
                    // При сильном подавлении сухая дорожка возвращала шипение
                    // в паузах. Плавно приглушаем её только при низкой вероятности речи.
                    let gate = (2.0 * strength - 1.0).max(0.0);
                    for (wet, dry) in self.rn_out.iter_mut().zip(&self.rn_dry) {
                        self.rn_gain += (target - self.rn_gain) * speed;
                        let dry_gain = (1.0 - strength) * (1.0 - gate * (1.0 - self.rn_gain));
                        *wet = (*wet * self.rn_gain * strength + dry * dry_gain) / 32768.0;
                    }
                    std::mem::swap(&mut self.rn_in, &mut self.rn_dry);
                    self.rn_pos = 0;
                }
            }
        }
        for s in x.iter_mut() {
            *s *= gain;
            for b in self.eq.iter_mut() {
                *s = b.process(*s);
            }
        }
        self.apply_effect(x);
        for s in x.iter_mut() {
            if s.abs() > 0.9 {
                *s = s.signum() * (0.9 + 0.1 * ((s.abs() - 0.9) * 10.0).tanh());
            }
        }
        self.apply_gate(x);
    }

    /// Шумовой гейт: ниже порога микрофон молчит (белый шум обрезается).
    /// Порог сравнивается с огибающей уровня (~10 мс), а не с RMS всего
    /// кадра — решение не зависит от длины кадра. Плавные атака/спад без
    /// щелчков и hangover ~350 мс, чтобы не резать слоги и короткие паузы.
    fn apply_gate(&mut self, x: &mut [f32]) {
        let threshold = self.cfg.gate;
        if threshold <= 0.0 || x.is_empty() {
            self.gate_gain = 1.0;
            self.gate_hold = 0;
            self.gate_env = 0.0;
            return;
        }
        let env_k = 1.0 / (self.fs * 0.010).max(1.0);
        let attack = 1.0 / (self.fs * 0.002).max(1.0);
        let release = 1.0 / (self.fs * 0.030).max(1.0);
        for s in x.iter_mut() {
            self.gate_env += (s.abs() - self.gate_env) * env_k;
            if self.gate_env > threshold {
                self.gate_hold = (self.fs * 0.35) as usize;
            }
            let target = if self.gate_hold > 0 { 1.0 } else { 0.0 };
            let k = if target > self.gate_gain {
                attack
            } else {
                release
            };
            self.gate_gain += (target - self.gate_gain) * k;
            self.gate_hold = self.gate_hold.saturating_sub(1);
            *s *= self.gate_gain;
        }
    }

    fn apply_effect(&mut self, x: &mut [f32]) {
        let eff = self.cfg.effect.clone();
        if eff == VoiceEffect::None {
            return;
        }

        let dt = 1.0 / self.fs;
        for s in x.iter_mut() {
            self.phase = (self.phase + dt) % 5.0;
            let input = *s;
            let mut y;
            match eff {
                VoiceEffect::Robot => {
                    let ring = (2.0 * std::f32::consts::PI * 50.0 * self.phase).sin();
                    y = input * if ring >= 0.0 { 1.0 } else { -1.0 };
                }
                VoiceEffect::Telephone => {
                    y = self.lp.process(self.hp.process(input));
                }
                VoiceEffect::Echo => {
                    let d = self.delay[self.delay_pos];
                    self.delay[self.delay_pos] = input + d * 0.4;
                    self.delay_pos = (self.delay_pos + 1) % self.delay.len();
                    y = input + d * 0.5;
                }
                VoiceEffect::Vampire
                | VoiceEffect::Drunk
                | VoiceEffect::Alien
                | VoiceEffect::Chipmunk
                | VoiceEffect::Demon => {
                    let rate = match eff {
                        VoiceEffect::Vampire => 0.75,
                        VoiceEffect::Drunk => {
                            1.0 + 0.12 * (2.0 * std::f32::consts::PI * 0.4 * self.phase).sin()
                        }
                        VoiceEffect::Alien => 1.4,
                        VoiceEffect::Chipmunk => 1.8,
                        VoiceEffect::Demon => 0.5,
                        _ => 1.0,
                    };
                    // Two fractional delay taps fade across each wrap. The read
                    // distance stays within 32 ms regardless of stream duration.
                    let len = self.hist.len();
                    let span = (len - 3) as f32;
                    self.hist[self.write_pos] = input;
                    let tap = |phase: f32| {
                        let delay = phase * span;
                        let a = (self.write_pos + len - delay as usize) % len;
                        let b = (a + len - 1) % len;
                        self.hist[a] + (self.hist[b] - self.hist[a]) * delay.fract()
                    };
                    let phase = self.shift_phase;
                    let weight = (phase * 2.0 - 1.0).abs();
                    y = tap(phase) * (1.0 - weight) + tap((phase + 0.5).fract()) * weight;
                    self.shift_phase = (phase + (1.0 - rate) / span).rem_euclid(1.0);
                    self.write_pos = (self.write_pos + 1) % len;
                    if eff == VoiceEffect::Alien {
                        y *= 0.8 + 0.2 * (2.0 * std::f32::consts::PI * 30.0 * self.phase).sin();
                    }
                }
                VoiceEffect::None => unreachable!(),
            }
            *s = y;
        }
    }
}

/// Разбор конфига Adobe Audition (.sesx): параметрический EQ и шумоподавление.
/// Нормализованные частоты Audition (0..1) -> Гц (умножаем на Nyquist 24000).
pub fn parse_sesx(xml: &str) -> DspConfig {
    let mut cfg = DspConfig::default();
    // Adaptive Noise Reduction: "Reduce Noise By" (0..1).
    if let Some(pos) = xml.find("Adaptive Noise Reduction") {
        let seg = &xml[pos..];
        if let Some(v) = extract_param(seg, "Reduce Noise By") {
            cfg.noise_suppress = true;
            cfg.noise_strength = v.clamp(0.0, 1.0);
        }
    }
    // Parametric Equalizer: полосы 1..5 (Center Frequency / Q / Gain / Enable).
    if let Some(pos) = xml.find("Parametric Equalizer") {
        let seg = &xml[pos..];
        let end = seg.find("</component>").unwrap_or(seg.len());
        let seg = &seg[..end];
        for band in 1..=5 {
            let en = extract_param(seg, &format!("EQ Band {band} Enable")).unwrap_or(0.0);
            if en < 0.5 {
                continue;
            }
            let f = extract_param(seg, &format!("EQ Band {band} Center Frequency")).unwrap_or(0.0);
            let g = extract_param(seg, &format!("EQ Band {band} Gain")).unwrap_or(0.5);
            let q = extract_param(seg, &format!("EQ Band {band} Q")).unwrap_or(0.0002);
            let freq = f * 24000.0;
            let gain_db = (g - 0.5) * 30.0;
            let qv = 0.5 + q * 2000.0;
            if freq > 20.0 && freq < 20000.0 {
                cfg.eq.push(EqBand {
                    freq,
                    gain_db,
                    q: qv.clamp(0.3, 8.0),
                });
            }
        }
    }
    cfg
}

fn extract_param(seg: &str, name: &str) -> Option<f32> {
    let key = format!("name=\"{name}\"");
    let pos = seg.find(&key)?;
    let after = &seg[pos..];
    let vp = after.find("parameterValue=\"")?;
    let start = vp + "parameterValue=\"".len();
    let end = after[start..].find('"')? + start;
    after[start..end].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitch_shift_does_not_accumulate_old_speech() {
        for effect in [
            VoiceEffect::Demon,
            VoiceEffect::Vampire,
            VoiceEffect::Chipmunk,
            VoiceEffect::Drunk,
            VoiceEffect::Alien,
        ] {
            let mut dsp = Dsp::new(
                DspConfig {
                    effect,
                    ..Default::default()
                },
                48000.0,
            );
            for _ in 0..200 {
                dsp.process(&mut [0.4; 480]);
            }
            let mut silence = [0.0; 2400];
            dsp.process(&mut silence);
            assert!(silence[1600..].iter().all(|s| *s == 0.0));
        }
    }

    #[test]
    fn noise_mix_is_aligned_across_uneven_packets() {
        let run = |strength, chunk| {
            let mut dsp = Dsp::new(
                DspConfig {
                    noise_suppress: true,
                    noise_strength: strength,
                    ..Default::default()
                },
                48000.,
            );
            let mut data = vec![0.; FRAME_SIZE * 6];
            data[20] = 0.5;
            for x in data.chunks_mut(chunk) {
                dsp.process(x);
            }
            data
        };
        let wet = run(1.0, 480);
        let half = run(0.5, 137);
        for (i, (a, b)) in half.iter().zip(wet).enumerate() {
            let dry = if i == 2 * FRAME_SIZE + 20 { 0.5 } else { 0. };
            assert!((a - 0.5 * (dry + b)).abs() < 1e-6);
        }
        assert_eq!(run(0., 100)[20], 0.5);
    }

    #[test]
    fn hiss_filter_releases_on_voice_and_ignores_short_bursts() {
        let mut detector = WhiteNoise::default();
        let mut seed = 41_u32;
        for i in 0..15 {
            let frame = [(); FRAME_SIZE].map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                seed as i32 as f32 / i32::MAX as f32
            });
            assert_eq!(detector.sustained(&frame), i >= 10);
        }
        let tone: Vec<_> = (0..FRAME_SIZE)
            .map(|i| (i as f32 * 0.035).sin() * 0.8)
            .collect();
        assert!(!detector.sustained(&tone));
        for _ in 0..30 {
            assert!(!detector.sustained(&tone));
        }
    }

    #[test]
    fn suppresses_stationary_white_noise() {
        let mut dsp = Dsp::new(
            DspConfig {
                noise_suppress: true,
                noise_strength: 1.,
                ..Default::default()
            },
            48000.,
        );
        let mut seed = 41_u32;
        let mut data: Vec<_> = (0..48000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as i32 as f32 / i32::MAX as f32) * 0.04
            })
            .collect();
        let power = |data: &[f32]| data[24000..].iter().map(|x| x * x).sum::<f32>();
        let before = power(&data);
        dsp.process(&mut data);
        assert!(power(&data) < before * 0.1);
    }

    #[test]
    fn gate_cuts_noise_below_threshold_and_passes_voice() {
        let mut dsp = Dsp::new(
            DspConfig {
                gate: 0.05,
                ..Default::default()
            },
            48000.0,
        );
        // Белый шум RMS ~0.023 ниже порога 0.05 — после спада тишина.
        let mut seed = 7u32;
        let mut noise = vec![0f32; 48000];
        for s in noise.iter_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *s = (seed as i32 as f32 / i32::MAX as f32) * 0.04;
        }
        dsp.process(&mut noise);
        assert!(noise[24000..].iter().all(|s| s.abs() < 1e-4));
        // Голос выше порога проходит.
        let mut voice: Vec<f32> = (0..48000).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        dsp.process(&mut voice);
        assert!(voice[24000..].iter().any(|s| s.abs() > 0.2));
        // Короткая пауза (200 мс) внутри речи держится hangover'ом,
        // длинная тишина — обрезается.
        let mut speech = vec![0f32; 48000];
        for (i, s) in speech.iter_mut().enumerate() {
            let t = i as f32 / 48000.0;
            let voice = (i as f32 * 0.05).sin() * 0.3;
            // тихий шум в паузе 0.2..0.9
            *s = if t < 0.2 || t > 0.9 {
                voice
            } else {
                voice * 0.05
            };
        }
        dsp.process(&mut speech);
        assert!(speech[(0.3 * 48000.0) as usize].abs() > 0.001);
        assert!(speech[(0.8 * 48000.0) as usize].abs() < 1e-4);
    }

    #[test]
    fn boost_applies_gain() {
        let mut dsp = Dsp::new(
            DspConfig {
                boost_db: 6.0,
                ..Default::default()
            },
            48000.0,
        );
        let mut x = vec![0.1f32; 480];
        dsp.process(&mut x);
        let expect = 0.1 * 10f32.powf(6.0 / 20.0);
        assert!((x[479] - expect).abs() < 1e-4);
    }

    #[test]
    fn sesx_parse_eq_and_noise() {
        let xml = concat!(
            "<component name=\"Adaptive Noise Reduction\"><parameter index=\"0\" name=\"Reduce Noise By\" parameterValue=\"0.5\"/></component>",
            "<component name=\"Parametric Equalizer\">",
            "<parameter name=\"EQ Band 3 Enable\" parameterValue=\"1\"/>",
            "<parameter name=\"EQ Band 3 Center Frequency\" parameterValue=\"0.0113\"/>",
            "<parameter name=\"EQ Band 3 Gain\" parameterValue=\"0.4684\"/>",
            "<parameter name=\"EQ Band 3 Q\" parameterValue=\"0.00015\"/>",
            "</component>",
        );
        let cfg = parse_sesx(xml);
        assert!(cfg.noise_suppress);
        assert!((cfg.noise_strength - 0.5).abs() < 1e-6);
        assert_eq!(cfg.eq.len(), 1);
        assert!((cfg.eq[0].freq - 271.2).abs() < 1.0);
    }
}
