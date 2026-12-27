//! Кодировщик H.264 через Media Foundation:
//! аппаратный MFT с CODECAPI_AVLowLatencyMode, B-кадрами 0 и буфером bitrate/2;
//! асинхронный MFT обслуживается событиями (кредиты входа, дренаж выхода),
//! программный синхронный MFT — запасной путь.

use anyhow::Result;
use crossbeam_channel::Sender;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use windows::core::{implement, Interface, GUID, VARIANT};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub key: bool,
}

#[derive(Clone, Copy)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

struct Shared {
    mft: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    credits: Mutex<usize>,
    wake: Condvar,
    out: Sender<EncodedPacket>,
    stopping: AtomicBool,
    dropped: AtomicBool,
    pts: AtomicI64,
    cb: Mutex<Option<IMFAsyncCallback>>,
    async_mode: bool,
    provides_samples: bool,
    out_size: u32,
    pub error: Mutex<Option<String>>,
}

/// Выходной образец для MFT, которые не выделяют его сами.
fn make_out_sample(size: u32) -> Result<IMFSample> {
    unsafe {
        let buf = MFCreateMemoryBuffer(size.max(1))?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buf)?;
        Ok(sample)
    }
}

fn output_info(mft: &IMFTransform) -> Result<(bool, u32)> {
    unsafe {
        let info = mft.GetOutputStreamInfo(0)?;
        Ok((
            info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0,
            info.cbSize,
        ))
    }
}

#[implement(IMFAsyncCallback)]
struct Cb(Arc<Shared>);

// MF MFT свободнопоточны; объекты живут в одном потоке-владельце плюс
// callback-поток MF, доступ к состоянию защищён мьютексами Shared.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl IMFAsyncCallback_Impl for Cb_Impl {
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
        let events = st.events.as_ref().expect("async MFT");
        let ev = unsafe { events.EndGetEvent(result.expect("AsyncResult"))? };
        let ty = unsafe { ev.GetType()? };
        if ty == METransformNeedInput.0 as u32 {
            *st.credits.lock().unwrap() += 1;
            st.wake.notify_all();
        } else if ty == METransformHaveOutput.0 as u32 {
            drain(st);
        } else if ty == MEError.0 as u32 {
            let hr = unsafe { ev.GetStatus() };
            *st.error.lock().unwrap() = Some(format!("ошибка MF: {hr:?}"));
        }
        let cb = st.cb.lock().unwrap().clone();
        unsafe { events.BeginGetEvent(cb.as_ref(), None)? };
        Ok(())
    }
}

fn drain(st: &Shared) {
    loop {
        let provided = if st.provides_samples {
            None
        } else {
            make_out_sample(st.out_size).ok()
        };
        let mut out = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(provided),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        };
        let mut status = 0u32;
        let hr = unsafe {
            st.mft
                .ProcessOutput(0, std::slice::from_mut(&mut out), &mut status)
        };
        let sample = out.pSample.take();
        out.pEvents.take();
        match hr {
            Ok(()) => {
                if let Some(sample) = sample {
                    if let Ok(buf) = unsafe { sample.ConvertToContiguousBuffer() } {
                        let mut ptr = std::ptr::null_mut();
                        let mut len = 0u32;
                        if unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }.is_ok() {
                            let data =
                                unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec();
                            let _ = unsafe { buf.Unlock() };
                            let key = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }
                                .unwrap_or(0)
                                == 1;
                            if st.out.try_send(EncodedPacket { data, key }).is_err() {
                                st.dropped.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                }
                // Async MFT permits one ProcessOutput per METransformHaveOutput.
                if st.async_mode {
                    break;
                }
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                if let Ok(t) = unsafe { st.mft.GetOutputAvailableType(0, 0) } {
                    let _ = unsafe { st.mft.SetOutputType(0, &t, 0) };
                }
            }
            Err(e) => {
                *st.error.lock().unwrap() = Some(format!("ProcessOutput: {e}"));
                break;
            }
        }
    }
}

fn set_codec(codec: &Option<ICodecAPI>, guid: &GUID, v: u32, bool_val: bool) {
    if let Some(c) = codec {
        let val = if bool_val {
            VARIANT::from(v != 0)
        } else {
            VARIANT::from(v)
        };
        let _ = unsafe { c.SetValue(guid, &val) };
    }
}

fn video_type(subtype: &windows::core::GUID, cfg: &EncoderConfig) -> Result<IMFMediaType> {
    unsafe {
        let mt = MFCreateMediaType()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        mt.SetUINT64(
            &MF_MT_FRAME_SIZE,
            ((cfg.width as u64) << 32) | cfg.height as u64,
        )?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, ((cfg.fps as u64) << 32) | 1)?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?;
        Ok(mt)
    }
}

fn configure(
    mft: &IMFTransform,
    cfg: &EncoderConfig,
    hevc: bool,
) -> Result<(Option<ICodecAPI>, bool)> {
    unsafe {
        if let Ok(a) = mft.GetAttributes() {
            let _ = a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
        }
        let out = video_type(
            if hevc {
                &MFVideoFormat_HEVC
            } else {
                &MFVideoFormat_H264
            },
            cfg,
        )?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate)?;
        // Baseline: без B-кадров, максимальная совместимость декодеров.
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, if hevc { 1 } else { 66 })?;
        mft.SetOutputType(0, &out, 0)?;
        let inp = video_type(&MFVideoFormat_NV12, cfg)?;
        mft.SetInputType(0, &inp, 0)?;
        let codec = mft.cast::<ICodecAPI>().ok();
        set_codec(&codec, &CODECAPI_AVLowLatencyMode, 1, true);
        set_codec(&codec, &CODECAPI_AVEncCommonRateControlMode, 0, false);
        set_codec(&codec, &CODECAPI_AVEncCommonMeanBitRate, cfg.bitrate, false);
        set_codec(
            &codec,
            &CODECAPI_AVEncCommonBufferSize,
            (cfg.bitrate / 2).max(1),
            false,
        );
        set_codec(&codec, &CODECAPI_AVEncMPVDefaultBPictureCount, 0, false);
        set_codec(&codec, &CODECAPI_AVEncMPVGOPSize, cfg.fps * 2, false);
        let attrs = mft.GetAttributes()?;
        let async_mode = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1;
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        Ok((codec, async_mode))
    }
}

fn enumerate(
    category: windows::core::GUID,
    flags: MFT_ENUM_FLAG,
    input: &MFT_REGISTER_TYPE_INFO,
    output: &MFT_REGISTER_TYPE_INFO,
) -> Result<Vec<IMFActivate>> {
    unsafe {
        let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        MFTEnumEx(category, flags, Some(input), Some(output), &mut ptr, &mut n)?;
        if n == 0 {
            return Ok(vec![]);
        }
        let acts: Vec<IMFActivate> = std::slice::from_raw_parts_mut(ptr, n as usize)
            .iter_mut()
            .filter_map(Option::take)
            .collect();
        CoTaskMemFree(Some(ptr as *const _));
        Ok(acts)
    }
}

pub struct Encoder {
    pub hevc: bool,
    st: Arc<Shared>,
    cfg: EncoderConfig,
}

impl Encoder {
    pub fn open(cfg: EncoderConfig, out: Sender<EncodedPacket>) -> Result<Self> {
        Self::open_codec(cfg, out, false)
    }
    pub fn open_codec(cfg: EncoderConfig, out: Sender<EncodedPacket>, hevc: bool) -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, 0)?;
        }
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: if hevc {
                MFVideoFormat_HEVC
            } else {
                MFVideoFormat_H264
            },
        };
        let mut attempts = enumerate(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            &input,
            &output,
        )
        .unwrap_or_default();
        if !hevc {
            attempts.extend(
                enumerate(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    &input,
                    &output,
                )
                .unwrap_or_default(),
            );
        }
        let mut last_err = anyhow::anyhow!("нет доступных кодировщиков H.264");
        for act in attempts {
            let mft = match unsafe { act.ActivateObject::<IMFTransform>() } {
                Ok(m) => m,
                Err(e) => {
                    last_err = e.into();
                    continue;
                }
            };
            match configure(&mft, &cfg, hevc) {
                Ok((codec, async_mode)) => {
                    let events = if async_mode {
                        mft.cast::<IMFMediaEventGenerator>().ok()
                    } else {
                        None
                    };
                    let (provides_samples, out_size) = output_info(&mft)?;
                    let st = Arc::new(Shared {
                        mft,
                        events,
                        codec,
                        credits: Mutex::new(0),
                        wake: Condvar::new(),
                        out,
                        stopping: AtomicBool::new(false),
                        dropped: AtomicBool::new(false),
                        pts: AtomicI64::new(0),
                        cb: Mutex::new(None),
                        async_mode,
                        provides_samples,
                        out_size,
                        error: Mutex::new(None),
                    });
                    if async_mode {
                        let cb: IMFAsyncCallback = Cb(st.clone()).into();
                        *st.cb.lock().unwrap() = Some(cb.clone());
                        unsafe {
                            st.events
                                .as_ref()
                                .expect("events")
                                .BeginGetEvent(Some(&cb), None)?;
                        }
                    }
                    return Ok(Self { st, cfg, hevc });
                }
                Err(e) => {
                    last_err = e;
                    let _ = unsafe { act.ShutdownObject() };
                }
            }
        }
        unsafe {
            let _ = MFShutdown();
        }
        Err(last_err)
    }

    pub fn set_bitrate(&self, rate: u32) -> bool {
        self.st.codec.as_ref().is_some_and(|codec| unsafe {
            codec
                .SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(rate))
                .is_ok()
        })
    }
    pub fn last_error(&self) -> Option<String> {
        self.st.error.lock().unwrap().clone()
    }

    pub fn name(&self) -> &'static str {
        if self.hevc {
            "аппаратный HEVC"
        } else if self.st.async_mode {
            "аппаратный H.264 (async MFT)"
        } else {
            "программный H.264 (sync MFT)"
        }
    }

    /// Подаёт NV12-кадр; false — кадр пропущен (кодер занят), это нормально
    /// для живой демонстрации.
    pub fn submit(&self, nv12: &[u8], force_key: bool) -> Result<bool> {
        let st = &self.st;
        if let Some(e) = st.error.lock().unwrap().take() {
            anyhow::bail!(e);
        }
        if st.async_mode {
            let mut credits = st.credits.lock().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
            while *credits == 0 {
                let (guard, timeout) = st
                    .wake
                    .wait_timeout(credits, std::time::Duration::from_millis(20))
                    .unwrap();
                credits = guard;
                if *credits == 0 && std::time::Instant::now() >= deadline {
                    return Ok(false);
                }
                let _ = timeout;
            }
            *credits -= 1;
        }
        unsafe {
            if force_key || st.dropped.swap(false, Ordering::Relaxed) {
                set_codec(&st.codec, &CODECAPI_AVEncVideoForceKeyFrame, 1, false);
            }
            let buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
            buf.Unlock()?;
            buf.SetCurrentLength(nv12.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            let pts = st
                .pts
                .fetch_add(10_000_000 / self.cfg.fps as i64, Ordering::Relaxed);
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(10_000_000 / self.cfg.fps as i64)?;
            st.mft.ProcessInput(0, &sample, 0)?;
        }
        if !st.async_mode {
            drain(st);
        }
        Ok(true)
    }

    pub fn stop(&self) {
        if self.st.stopping.swap(true, Ordering::Relaxed) {
            return;
        }
        self.st.cb.lock().unwrap().take();
        unsafe {
            let _ = self
                .st
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(sh) = self.st.mft.cast::<IMFShutdown>() {
                let _ = sh.Shutdown();
            }
            let _ = MFShutdown();
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.stop();
    }
}
