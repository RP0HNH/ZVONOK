//! WASAPI: перечисление устройств, событийный захват и воспроизведение
//! в общем режиме (shared), чтобы одновременно слышать игру и собеседников.
//!
//! Требования unsafe: COM инициализируется в каждом потоке, использующем
//! интерфейсы; указатели буферов действительны только между
//! GetBuffer/ReleaseBuffer; WAVEFORMATEX из GetMixFormat освобождается
//! CoTaskMemFree после копирования параметров.

use anyhow::{bail, Context, Result};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

pub const SAMPLE_RATE: u32 = 48_000;

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub is_input: bool,
    pub is_default: bool,
}

struct ComInit;
impl ComInit {
    fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .context("CoInitializeEx")?;
        }
        Ok(ComInit)
    }
}
impl Drop for ComInit {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.context("MMDeviceEnumerator")
}

fn device_id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let ptr = device.GetId()?;
        let value = ptr.to_string();
        CoTaskMemFree(Some(ptr.0.cast()));
        Ok(value?)
    }
}

pub fn enumerate_devices() -> Result<Vec<DeviceInfo>> {
    let _com = ComInit::new()?;
    let en = enumerator()?;
    let mut out = vec![];
    for (flow, is_input) in [(eCapture, true), (eRender, false)] {
        let default_id = unsafe { en.GetDefaultAudioEndpoint(flow, eConsole) }
            .ok()
            .and_then(|d| device_id(&d).ok());
        let col = unsafe { en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }?;
        let count = unsafe { col.GetCount() }?;
        for i in 0..count {
            let dev = unsafe { col.Item(i) }?;
            let id_str = device_id(&dev)?;
            let name = unsafe {
                let store: IPropertyStore = dev.OpenPropertyStore(STGM_READ)?;
                let pv = store.GetValue(&PKEY_Device_FriendlyName)?;
                let raw = pv.as_raw();
                if raw.Anonymous.Anonymous.vt == VT_LPWSTR.0 {
                    PWSTR(raw.Anonymous.Anonymous.Anonymous.pwszVal)
                        .to_string()
                        .unwrap_or_default()
                } else {
                    String::new()
                }
                // pv освобождается автоматически (PropVariantClear в Drop)
            };
            out.push(DeviceInfo {
                is_default: default_id.as_deref() == Some(id_str.as_str()),
                id: id_str,
                name: if name.is_empty() {
                    format!("Устройство {i}")
                } else {
                    name
                },
                is_input,
            });
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug)]
pub struct MixFormat {
    pub channels: usize,
    pub rate: u32,
    pub float: bool,
    pub bits: u16,
}

unsafe fn read_mix_format(fmt: *const WAVEFORMATEX) -> MixFormat {
    let f = &*fmt;
    let mut float = f.wBitsPerSample == 32 && f.wFormatTag == WAVE_FORMAT_IEEE_FLOAT as u16;
    if f.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 && f.cbSize >= 22 {
        let ext = &*(fmt as *const WAVEFORMATEXTENSIBLE);
        // WAVEFORMATEXTENSIBLE упакован (1 байт); читаем поле без выравнивания.
        let sub = std::ptr::read_unaligned(std::ptr::addr_of!(ext.SubFormat));
        float = sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    }
    MixFormat {
        channels: (f.nChannels as usize).max(1),
        rate: f.nSamplesPerSec.max(8000),
        float,
        bits: f.wBitsPerSample,
    }
}

fn device_by_id(flow: EDataFlow, id: Option<&str>) -> Result<IMMDevice> {
    let en = enumerator()?;
    match id {
        Some(id) if !id.is_empty() => {
            let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe { en.GetDevice(PCWSTR(wide.as_ptr())) }.context("устройство не найдено")
        }
        _ => unsafe { en.GetDefaultAudioEndpoint(flow, eConsole) }
            .context("устройство по умолчанию недоступно"),
    }
}

fn open_shared_client(
    device: &IMMDevice,
    low_latency: bool,
) -> Result<(IAudioClient, MixFormat, f64)> {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let fmt = client.GetMixFormat()?;
        let format = read_mix_format(fmt);
        let result = if low_latency {
            low_latency_client(&client, fmt, format.rate)
        } else {
            None
        };
        let result = match result {
            Some(period_ms) => Ok((client, format, period_ms)),
            None => {
                // Use a fresh client after an IAudioClient3 initialization attempt.
                let client = if low_latency {
                    device.Activate(CLSCTX_ALL, None)
                } else {
                    Ok(client)
                };
                client.and_then(|client: IAudioClient| {
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        0,
                        0,
                        fmt,
                        None,
                    )?;
                    let mut period = 0;
                    client.GetDevicePeriod(Some(&mut period), None)?;
                    Ok((client, format, period as f64 / 10_000.0))
                })
            }
        };
        CoTaskMemFree(Some(fmt as *const _));
        result.context("инициализация аудиоустройства WASAPI")
    }
}

unsafe fn low_latency_client(
    client: &IAudioClient,
    fmt: *const WAVEFORMATEX,
    rate: u32,
) -> Option<f64> {
    let client = client.cast::<IAudioClient3>().ok()?;
    let (mut default, mut step, mut min, mut max) = (0, 0, 0, 0);
    client
        .GetSharedModeEnginePeriod(fmt, &mut default, &mut step, &mut min, &mut max)
        .ok()?;
    if min == 0 {
        return None;
    }
    client
        .InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, min, fmt, None)
        .ok()?;
    Some(min as f64 * 1000.0 / rate as f64)
}

pub struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    pub format: MixFormat,
    pub period_ms: f64,
    anti_alias: Option<[crate::dsp::Biquad; 2]>,
    in_count: u64,
    next_out: f64,
    prev: f32,
    // COM must outlive the client and its services (Rust drops fields in order).
    _com: ComInit,
}

impl Capture {
    pub fn open(device_id: Option<&str>) -> Result<Self> {
        Self::open_with_latency(device_id, false)
    }

    pub(crate) fn open_with_latency(device_id: Option<&str>, low_latency: bool) -> Result<Self> {
        Self::open_capture(device_id, low_latency, false)
    }
    pub fn loopback() -> Result<Self> {
        Self::open_capture(None, false, true)
    }
    fn open_capture(device_id: Option<&str>, low_latency: bool, loopback: bool) -> Result<Self> {
        let com = ComInit::new()?;
        let (client, format, period_ms) = if loopback {
            unsafe extern "C" {
                fn zv_loopback(client: *mut *mut std::ffi::c_void) -> windows::core::HRESULT;
            }
            // The helper returns one owned, initialized IAudioClient on success.
            let mut raw = std::ptr::null_mut();
            unsafe { zv_loopback(&mut raw) }
                .ok()
                .context("Windows не смогла исключить звук ZVONOK. Трансляция звука отключена.")?;
            (
                unsafe { IAudioClient::from_raw(raw) },
                MixFormat {
                    channels: 2,
                    rate: 48000,
                    float: false,
                    bits: 16,
                },
                10.,
            )
        } else {
            let dev = device_by_id(eCapture, device_id)?;
            open_shared_client(&dev, low_latency)?
        };
        unsafe {
            let event = CreateEventW(None, false, false, None)?;
            let capture: IAudioCaptureClient = match client
                .SetEventHandle(event)
                .and_then(|_| client.GetService())
                .and_then(|service| client.Start().map(|_| service))
            {
                Ok(capture) => capture,
                Err(err) => {
                    let _ = CloseHandle(event);
                    return Err(err.into());
                }
            };
            Ok(Capture {
                _com: com,
                client,
                capture,
                event,
                format,
                period_ms,
                anti_alias: (format.rate > SAMPLE_RATE).then(|| {
                    std::array::from_fn(|_| {
                        crate::dsp::Biquad::lowpass(format.rate as f32, 18000.0)
                    })
                }),
                in_count: 0,
                next_out: 1.0,
                prev: 0.0,
            })
        }
    }

    /// Ждёт события устройства и забирает пакеты. Возвращает моно-48к f32.
    pub fn wait_and_read(&mut self, out: &mut Vec<f32>, timeout_ms: u32) -> Result<bool> {
        out.clear();
        let r = unsafe { WaitForSingleObject(self.event, timeout_ms) };
        if r != WAIT_OBJECT_0 {
            return Ok(false);
        }
        let step = self.format.rate as f64 / SAMPLE_RATE as f64;
        let byte_stride = self.format.channels * (self.format.bits as usize / 8);
        unsafe {
            loop {
                let packet = self.capture.GetNextPacketSize()?;
                if packet == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                if !silent {
                    let slice = std::slice::from_raw_parts(data, frames as usize * byte_stride);
                    for frame in slice.chunks_exact(byte_stride) {
                        let mut acc = 0f32;
                        for ch in 0..self.format.channels {
                            acc += read_sample(frame, ch, self.format);
                        }
                        self.push_mono_sample(acc / self.format.channels as f32, step, out);
                    }
                } else {
                    for _ in 0..frames {
                        self.push_mono_sample(0.0, step, out);
                    }
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(true)
    }

    /// Линейный ресемплинг к 48 кГц с сохранением дробной позиции между
    /// вызовами (без дрейфа на длинных сеансах).
    fn push_mono_sample(&mut self, s: f32, step: f64, out: &mut Vec<f32>) {
        let s = match &mut self.anti_alias {
            Some([first, second]) => second.process(first.process(s)),
            None => s,
        };
        self.in_count += 1;
        let n = self.in_count as f64;
        while self.next_out <= n {
            let frac = (self.next_out - (n - 1.0)).clamp(0.0, 1.0) as f32;
            out.push(self.prev + (s - self.prev) * frac);
            self.next_out += step;
        }
        self.prev = s;
    }

    pub fn stop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            CloseHandle(self.event).ok();
        }
    }
}

unsafe fn read_sample(frame: &[u8], ch: usize, fmt: MixFormat) -> f32 {
    let bytes = fmt.bits as usize / 8;
    let off = ch * bytes;
    if off + bytes > frame.len() {
        return 0.0;
    }
    if fmt.float && fmt.bits == 32 {
        f32::from_le_bytes(frame[off..off + 4].try_into().unwrap())
    } else if fmt.bits == 16 {
        i16::from_le_bytes(frame[off..off + 2].try_into().unwrap()) as f32 / 32768.0
    } else if fmt.bits == 24 {
        let b = &frame[off..off + 3];
        let v = (b[0] as i32) | ((b[1] as i32) << 8) | ((b[2] as i8 as i32) << 16);
        v as f32 / 8_388_608.0
    } else if fmt.bits == 32 {
        i32::from_le_bytes(frame[off..off + 4].try_into().unwrap()) as f32 / 2_147_483_648.0
    } else {
        0.0
    }
}

pub struct Render {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    pub format: MixFormat,
    pub buffer_frames: u32,
    pub period_ms: f64,
    out_count: u64,
    mono: Vec<f32>,
    // COM must outlive the client and its services (Rust drops fields in order).
    _com: ComInit,
}

impl Render {
    pub fn open(device_id: Option<&str>) -> Result<Self> {
        Self::open_with_latency(device_id, false)
    }

    pub(crate) fn open_with_latency(device_id: Option<&str>, low_latency: bool) -> Result<Self> {
        let com = ComInit::new()?;
        let dev = device_by_id(eRender, device_id)?;
        let (client, format, period_ms) = open_shared_client(&dev, low_latency)?;
        unsafe {
            let buffer_frames = client.GetBufferSize()?;
            let event = CreateEventW(None, false, false, None)?;
            client.SetEventHandle(event)?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            Ok(Render {
                _com: com,
                client,
                render,
                event,
                format,
                buffer_frames,
                period_ms,
                out_count: 0,
                mono: Vec::with_capacity(buffer_frames as usize * 2 + 2),
            })
        }
    }

    /// Ждёт события и заполняет доступные кадры, вызывая `fill` для моно-48к.
    pub fn wait_and_write(&mut self, fill: &mut dyn FnMut(&mut [f32])) -> Result<bool> {
        let r = unsafe { WaitForSingleObject(self.event, 2000) };
        if r != WAIT_OBJECT_0 {
            return Ok(false);
        }
        unsafe {
            let padding = self.client.GetCurrentPadding()?;
            let avail = self.buffer_frames.saturating_sub(padding);
            if avail == 0 {
                return Ok(true);
            }
            let data = self.render.GetBuffer(avail)?;
            let stride = self.format.channels * (self.format.bits as usize / 8);
            let slice = std::slice::from_raw_parts_mut(data, avail as usize * stride);
            if self.format.rate == SAMPLE_RATE {
                debug_assert!(self.mono.is_empty());
                self.mono.resize(avail as usize, 0.0);
                fill(&mut self.mono);
                for (i, &sample) in self.mono.iter().enumerate() {
                    for channel in 0..self.format.channels {
                        write_sample(
                            slice,
                            i * self.format.channels + channel,
                            sample,
                            self.format,
                        );
                    }
                }
                self.mono.clear();
            } else {
                let ratio = SAMPLE_RATE as f64 / self.format.rate as f64;
                let start = (self.out_count as f64 * ratio).floor();
                let end = ((self.out_count + avail as u64) as f64 * ratio).floor();
                let pos0 = self.out_count as f64 * ratio - start;
                let need = (end - start) as usize + 2;
                let cached = self.mono.len();
                self.mono.resize(need, 0.0);
                fill(&mut self.mono[cached..]);
                for i in 0..avail as usize {
                    let pos = pos0 + i as f64 * ratio;
                    let i0 = pos.floor() as usize;
                    let frac = (pos - i0 as f64) as f32;
                    let s0 = self.mono[i0];
                    let sample = s0 + (self.mono[i0 + 1] - s0) * frac;
                    for channel in 0..self.format.channels {
                        write_sample(
                            slice,
                            i * self.format.channels + channel,
                            sample,
                            self.format,
                        );
                    }
                }
                self.mono.copy_within(need - 2.., 0);
                self.mono.truncate(2);
            }
            self.out_count += avail as u64;
            self.render.ReleaseBuffer(avail, 0)?;
        }
        Ok(true)
    }

    pub fn stop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            CloseHandle(self.event).ok();
        }
    }
}

unsafe fn write_sample(frame: &mut [u8], idx: usize, s: f32, fmt: MixFormat) {
    let bytes = fmt.bits as usize / 8;
    let off = idx * bytes;
    if off + bytes > frame.len() {
        return;
    }
    let s = s.clamp(-1.0, 1.0);
    if fmt.float && fmt.bits == 32 {
        frame[off..off + 4].copy_from_slice(&s.to_le_bytes());
    } else if fmt.bits == 16 {
        let v = (s * 32767.0) as i16;
        frame[off..off + 2].copy_from_slice(&v.to_le_bytes());
    } else if fmt.bits == 24 {
        let bytes = ((s * 8_388_607.0) as i32).to_le_bytes();
        frame[off..off + 3].copy_from_slice(&bytes[..3]);
    } else if fmt.bits == 32 {
        let v = (s * 2_147_483_647.0) as i32;
        frame[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
}

pub fn is_device_lost(e: &anyhow::Error) -> bool {
    let msg = format!("{e:#}");
    msg.contains("0x88890004") || msg.contains("DEVICE_INVALIDATED")
}

pub fn check_available() -> Result<()> {
    let devs = enumerate_devices()?;
    if devs.is_empty() {
        bail!("аудиоустройства не обнаружены");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_24_bit_output_contains_audio() {
        let format = MixFormat {
            channels: 1,
            rate: 48_000,
            float: false,
            bits: 24,
        };
        let mut bytes = [0; 6];
        unsafe {
            write_sample(&mut bytes, 0, 0.5, format);
            write_sample(&mut bytes, 1, -0.5, format);
            assert!((read_sample(&bytes[..3], 0, format) - 0.5).abs() < 0.00001);
            assert!((read_sample(&bytes[3..], 0, format) + 0.5).abs() < 0.00001);
        }
    }
}
