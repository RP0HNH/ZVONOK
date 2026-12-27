//! Декодировщик H.264 (Media Foundation) -> NV12 -> BGRA.
//! Основной путь — программный CLSID_MSH264DecoderMFT (создаётся напрямую,
//! как в проверенных примерах MF); запасной — перебор MFT категории декодеров.
//! Асинхронные MFT обслуживаются событиями, синхронные — ProcessOutput.

use anyhow::{Context, Result};
use crossbeam_channel::{bounded, Receiver, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use windows::core::{implement, Interface};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};

use crate::convert::nv12_to_bgra;

pub struct DecodedFrame {
    pub bgra: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

struct RawFrame {
    nv12: Vec<u8>,
    buf_w: usize,
    buf_h: usize,
    w: usize,
    h: usize,
}

struct DShared {
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    credits: Mutex<usize>,
    wake: Condvar,
    out: Sender<RawFrame>,
    stopping: AtomicBool,
    provides_samples: bool,
    out_size: u32,
    cb: Mutex<Option<IMFAsyncCallback>>,
    events_seen: AtomicBool,
    expected_w: usize,
    expected_h: usize,
}

// MFT свободнопоточен; состояние защищено мьютексами.
unsafe impl Send for DShared {}
unsafe impl Sync for DShared {}

#[implement(IMFAsyncCallback)]
struct DCb(Arc<DShared>);

impl IMFAsyncCallback_Impl for DCb_Impl {
    fn GetParameters(&self, pdwflags: *mut u32, pdwqueue: *mut u32) -> windows::core::Result<()> {
        unsafe {
            *pdwflags = 0;
            *pdwqueue = 0;
        }
        Ok(())
    }
    fn Invoke(&self, result: Option<&IMFAsyncResult>) -> windows::core::Result<()> {
        let st = &self.0;
        if st.stopping.load(Ordering::Relaxed) {
            return Ok(());
        }
        let ev = unsafe { st.events.EndGetEvent(result.expect("AsyncResult"))? };
        let ty = unsafe { ev.GetType()? };
        if ty == METransformNeedInput.0 as u32 {
            st.events_seen.store(true, Ordering::Relaxed);
            *st.credits.lock().unwrap() += 1;
            st.wake.notify_all();
        } else if ty == METransformHaveOutput.0 as u32 {
            st.events_seen.store(true, Ordering::Relaxed);
            ddrain(st);
        }
        let cb = st.cb.lock().unwrap().clone();
        unsafe { st.events.BeginGetEvent(cb.as_ref(), None)? };
        Ok(())
    }
}

fn out_sample(provides: bool, size: u32) -> Option<IMFSample> {
    if provides {
        return None;
    }
    unsafe {
        let buf = MFCreateMemoryBuffer(size.max(1)).ok()?;
        let s = MFCreateSample().ok()?;
        s.AddBuffer(&buf).ok()?;
        Some(s)
    }
}

fn ddrain(st: &DShared) {
    loop {
        let mut out = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(out_sample(st.provides_samples, st.out_size)),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        };
        let mut status = 0u32;
        let result = unsafe {
            st.mft
                .ProcessOutput(0, std::slice::from_mut(&mut out), &mut status)
        };
        let sample = out.pSample.take();
        out.pEvents.take();
        match result {
            Ok(()) => {
                if let Some(sample) = sample {
                    if let Ok(buf) = unsafe { sample.ConvertToContiguousBuffer() } {
                        let mut ptr = std::ptr::null_mut();
                        let mut len = 0u32;
                        if unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }.is_ok() {
                            let nv12 =
                                unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec();
                            let _ = unsafe { buf.Unlock() };
                            let (w, h) = unsafe {
                                st.mft
                                    .GetOutputCurrentType(0)
                                    .ok()
                                    .and_then(|t| t.GetUINT64(&MF_MT_FRAME_SIZE).ok())
                                    .map(|sz| ((sz >> 32) as usize, (sz & 0xFFFF_FFFF) as usize))
                                    .unwrap_or((0, 0))
                            };
                            if w > 0 && h > 0 && nv12.len() >= w * h * 3 / 2 {
                                let _ = st.out.try_send(RawFrame {
                                    nv12,
                                    buf_w: w,
                                    buf_h: h,
                                    w: st.expected_w.min(w),
                                    h: st.expected_h.min(h),
                                });
                            }
                        }
                    }
                }
                break;
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                if let Ok(t) = unsafe { st.mft.GetOutputAvailableType(0, 0) } {
                    let _ = unsafe { st.mft.SetOutputType(0, &t, 0) };
                }
            }
            Err(_) => break,
        }
    }
}

fn contains_idr(data: &[u8]) -> bool {
    data.windows(5)
        .any(|w| w[..4] == [0, 0, 0, 1] && w[4] & 0x1F == 5)
        || data
            .windows(4)
            .any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1F == 5)
}

/// SPS+PPS со стартовыми кодами для MF_MT_MPEG_SEQUENCE_HEADER.
fn extract_seq_header(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut found = false;
    while i + 4 < data.len() {
        if data[i..i + 4] == [0, 0, 0, 1] {
            let nal = data[i + 4] & 0x1F;
            if nal == 7 || nal == 8 {
                let start = i;
                let mut j = i + 4;
                while j + 4 <= data.len() && data[j..j + 4] != [0, 0, 0, 1] {
                    j += 1;
                }
                let end = if j + 4 <= data.len() { j } else { data.len() };
                out.extend_from_slice(&data[start..end]);
                found = true;
                i = end;
                continue;
            }
        }
        i += 1;
    }
    if found {
        Some(out)
    } else {
        None
    }
}

pub struct Decoder {
    mft: IMFTransform,
    width: usize,
    height: usize,
    provides_samples: bool,
    out_size: u32,
    pts: i64,
    header_done: bool,
    hevc: bool,
    in_buf: IMFMediaBuffer,
    pump: Option<Arc<DShared>>,
    rx: Option<Receiver<RawFrame>>,
}

// Используется одним потоком-владельцем.
unsafe impl Send for Decoder {}

fn configure(mft: &IMFTransform, width: u32, height: u32, hevc: bool) -> Result<()> {
    unsafe {
        if let Ok(a) = mft.GetAttributes() {
            let _ = a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            let _ = a.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            let _ = a.SetUINT32(&CODECAPI_AVDecVideoAcceleration_H264, 1);
        }
        let inp = MFCreateMediaType()?;
        inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        inp.SetGUID(
            &MF_MT_SUBTYPE,
            if hevc {
                &MFVideoFormat_HEVC
            } else {
                &MFVideoFormat_H264
            },
        )?;
        inp.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
        inp.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1)?;
        inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        inp.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?;
        mft.SetInputType(0, &inp, 0)?;
        let out = MFCreateMediaType()?;
        inp.CopyAllItems(&out)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        mft.SetOutputType(0, &out, 0)?;
        let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        Ok(())
    }
}

impl Decoder {
    pub fn open(width: u32, height: u32) -> Result<Self> {
        Self::open_codec(width, height, false)
    }
    pub fn open_codec(width: u32, height: u32, hevc: bool) -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, 0)?;
            let mut candidates: Vec<IMFTransform> = Vec::new();
            if let Ok(m) = CoCreateInstance::<_, IMFTransform>(
                &CLSID_MSH264DecoderMFT,
                None,
                CLSCTX_INPROC_SERVER,
            ) {
                if !hevc {
                    candidates.push(m);
                }
            }
            let input = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: if hevc {
                    MFVideoFormat_HEVC
                } else {
                    MFVideoFormat_H264
                },
            };
            let output = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_NV12,
            };
            let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut n = 0u32;
            if MFTEnumEx(
                MFT_CATEGORY_VIDEO_DECODER,
                MFT_ENUM_FLAG_HARDWARE
                    | MFT_ENUM_FLAG_SYNCMFT
                    | MFT_ENUM_FLAG_ASYNCMFT
                    | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                Some(&output),
                &mut ptr,
                &mut n,
            )
            .is_ok()
            {
                let acts: Vec<IMFActivate> = if n == 0 {
                    vec![]
                } else {
                    std::slice::from_raw_parts_mut(ptr, n as usize)
                        .iter_mut()
                        .filter_map(Option::take)
                        .collect()
                };
                CoTaskMemFree(Some(ptr as *const _));
                for act in acts {
                    if let Ok(m) = act.ActivateObject::<IMFTransform>() {
                        candidates.push(m);
                    }
                }
            }
            let mut last_err = anyhow::anyhow!("нет доступных декодировщиков H.264");
            for mft in candidates {
                if let Err(e) = configure(&mft, width, height, hevc) {
                    last_err = e;
                    continue;
                }
                let info = mft.GetOutputStreamInfo(0)?;
                let provides_samples =
                    info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                let out_size = info.cbSize;
                let (pump, rx) = match mft.cast::<IMFMediaEventGenerator>() {
                    Ok(events) => {
                        let (tx, rx) = bounded::<RawFrame>(2);
                        let st = Arc::new(DShared {
                            mft: mft.clone(),
                            events,
                            credits: Mutex::new(0),
                            wake: Condvar::new(),
                            out: tx,
                            stopping: AtomicBool::new(false),
                            provides_samples,
                            out_size,
                            cb: Mutex::new(None),
                            events_seen: AtomicBool::new(false),
                            expected_w: width as usize,
                            expected_h: height as usize,
                        });
                        let cb: IMFAsyncCallback = DCb(st.clone()).into();
                        *st.cb.lock().unwrap() = Some(cb.clone());
                        let _ = st.events.BeginGetEvent(Some(&cb), None);
                        (Some(st), Some(rx))
                    }
                    Err(_) => (None, None),
                };
                return Ok(Self {
                    mft,
                    width: width as usize,
                    height: height as usize,
                    provides_samples,
                    out_size,
                    pts: 0,
                    header_done: hevc,
                    hevc,
                    // Декодер смотрит на выделенный размер входного буфера:
                    // малый буфер приводит к вечному NEED_MORE_INPUT.
                    in_buf: MFCreateMemoryBuffer(4 * 1024 * 1024)?,
                    pump,
                    rx,
                });
            }
            let _ = MFShutdown();
            Err(last_err)
        }
    }

    /// Подаёт Annex B-пакет; None — готового кадра пока нет.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Option<DecodedFrame>> {
        unsafe {
            anyhow::ensure!(
                !packet.is_empty() && packet.len() <= 4 * 1024 * 1024,
                "Размер кадра вне допустимых границ"
            );
            if !self.header_done {
                if let Some(hdr) = extract_seq_header(packet) {
                    if let Ok(mt) = self.mft.GetInputCurrentType(0) {
                        let _ = mt.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &hdr);
                        let _ = self.mft.SetInputType(0, &mt, 0);
                        let _ = self.negotiate_output();
                    }
                    self.header_done = true;
                }
            }
            if self.pump.is_some() {
                self.in_buf = MFCreateMemoryBuffer(packet.len() as u32)?;
            }
            let mut ptr = std::ptr::null_mut();
            self.in_buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(packet.as_ptr(), ptr, packet.len());
            self.in_buf.Unlock()?;
            self.in_buf.SetCurrentLength(packet.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&self.in_buf)?;
            sample.SetSampleTime(self.pts)?;
            sample.SetSampleDuration(333_333)?;
            if !self.hevc && contains_idr(packet) {
                sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            self.pts += 333_333;
            if let Some(pump) = self.pump.clone() {
                if pump.events_seen.load(Ordering::Relaxed) {
                    let mut credits = pump.credits.lock().unwrap();
                    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
                    while *credits == 0 {
                        let (guard, _) = pump
                            .wake
                            .wait_timeout(credits, std::time::Duration::from_millis(10))
                            .unwrap();
                        credits = guard;
                        if *credits == 0 && std::time::Instant::now() >= deadline {
                            return Ok(self.take_raw());
                        }
                    }
                    *credits -= 1;
                    drop(credits);
                }
                pump.mft.ProcessInput(0, &sample, 0)?;
                return Ok(self.take_raw());
            } else {
                self.mft.ProcessInput(0, &sample, 0)?;
            }
            loop {
                let mut out = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(out_sample(
                        self.provides_samples,
                        self.out_size,
                    )),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let result = self
                    .mft
                    .ProcessOutput(0, std::slice::from_mut(&mut out), &mut status);
                let sample = out.pSample.take();
                out.pEvents.take();
                match result {
                    Ok(()) => {
                        let Some(sample) = sample else {
                            continue;
                        };

                        let buf = sample.ConvertToContiguousBuffer()?;
                        let mut ptr = std::ptr::null_mut();
                        let mut len = 0u32;
                        buf.Lock(&mut ptr, None, Some(&mut len))?;
                        let nv12 = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                        buf.Unlock()?;
                        let (buf_w, buf_h) = self
                            .mft
                            .GetOutputCurrentType(0)
                            .ok()
                            .and_then(|t| t.GetUINT64(&MF_MT_FRAME_SIZE).ok())
                            .map(|sz| ((sz >> 32) as usize, (sz & 0xFFFF_FFFF) as usize))
                            .unwrap_or((self.width, self.height));
                        if nv12.len() < buf_w * buf_h * 3 / 2 {
                            continue;
                        }
                        let w = self.width.min(buf_w);
                        let h = self.height.min(buf_h);
                        return Ok(Some(DecodedFrame {
                            bgra: nv12_to_bgra(&nv12, buf_w, buf_h, w, h),
                            width: w,
                            height: h,
                        }));
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e)
                        if e.code() == MF_E_TRANSFORM_STREAM_CHANGE
                            || e.code() == MF_E_TRANSFORM_TYPE_NOT_SET =>
                    {
                        self.negotiate_output()?;
                    }
                    Err(e) => return Err(e).context("ProcessOutput декодера"),
                }
            }
        }
    }

    /// Забирает готовые кадры асинхронного декодера без нового входа.
    pub fn drain(&mut self) -> Option<DecodedFrame> {
        self.take_raw()
    }

    fn negotiate_output(&mut self) -> Result<()> {
        unsafe {
            let mut chosen = None;
            for i in 0..64 {
                match self.mft.GetOutputAvailableType(0, i) {
                    Ok(t) => {
                        if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                            chosen = Some(t);
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let t = chosen.context("декодер не предлагает NV12")?;
            self.mft.SetOutputType(0, &t, 0)?;
            if let Ok(info) = self.mft.GetOutputStreamInfo(0) {
                self.provides_samples =
                    info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                self.out_size = info.cbSize;
            }
            Ok(())
        }
    }

    fn take_raw(&mut self) -> Option<DecodedFrame> {
        let rx = self.rx.as_ref()?;
        let mut last = None;
        while let Ok(f) = rx.try_recv() {
            last = Some(f);
        }
        let f = last?;
        Some(DecodedFrame {
            bgra: nv12_to_bgra(&f.nv12, f.buf_w, f.buf_h, f.w, f.h),
            width: f.w,
            height: f.h,
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            if let Some(p) = &self.pump {
                p.stopping.store(true, Ordering::Relaxed);
                p.cb.lock().unwrap().take();
            }
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(sh) = self.mft.cast::<IMFShutdown>() {
                let _ = sh.Shutdown();
            }
            let _ = MFShutdown();
        }
    }
}
