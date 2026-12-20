//! Декодирование через IMFSourceReader поверх собственного IMFByteStream.
//! Source Reader сам согласует форматы с декодировщиком и разбирает Annex B —
//! прямой насос MFT оказался капризен на части сборок Windows.

use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use windows::core::implement;
use windows::Win32::Foundation::BOOL;
use windows::Win32::Media::MediaFoundation::*;

use crate::convert::nv12_to_bgra;
use crate::decode::DecodedFrame;

/// «Растущий файл» байтов Annex B: производитель дописывает собранные кадры,
/// читатель тянет последовательно. Потреблённый префикс отбрасывается, чтобы
/// память не росла бесконечно; смещения учитывают базу.
pub struct Queue {
    inner: Mutex<Buf>,
    wake: Condvar,
    closed: AtomicBool,
}

struct Buf {
    base: u64,
    data: Vec<u8>,
    pos: usize,
}

impl Queue {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Buf {
                base: 0,
                data: Vec::new(),
                pos: 0,
            }),
            wake: Condvar::new(),
            closed: AtomicBool::new(false),
        })
    }
    pub fn push(&self, data: &[u8]) {
        self.inner.lock().unwrap().data.extend(data);
        self.wake.notify_all();
    }
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }
    fn read(&self, out: &mut [u8]) -> usize {
        let mut b = self.inner.lock().unwrap();
        loop {
            if b.pos < b.data.len() {
                let n = out.len().min(b.data.len() - b.pos);
                out[..n].copy_from_slice(&b.data[b.pos..b.pos + n]);
                b.pos += n;
                if b.pos > 4 * 1024 * 1024 {
                    let consumed = b.pos;
                    b.data.drain(..consumed);
                    b.base += consumed as u64;
                    b.pos = 0;
                }
                return n;
            }
            if self.closed.load(Ordering::Relaxed) {
                return 0;
            }
            let (guard, _) = self
                .wake
                .wait_timeout(b, std::time::Duration::from_millis(50))
                .unwrap();
            b = guard;
        }
    }
    fn seek_to(&self, abs: u64) -> windows::core::Result<()> {
        let mut b = self.inner.lock().unwrap();
        if abs >= b.base && abs - b.base <= b.data.len() as u64 {
            b.pos = (abs - b.base) as usize;
            Ok(())
        } else {
            Err(windows::core::Error::new(
                windows::core::HRESULT(0x80070057u32 as i32),
                "смещение вне доступного окна",
            ))
        }
    }
}

#[implement(IMFByteStream)]
struct QueueStream(Arc<Queue>);

impl IMFByteStream_Impl for QueueStream_Impl {
    fn GetCapabilities(&self) -> windows::core::Result<u32> {
        Ok(MFBYTESTREAM_IS_READABLE)
    }
    fn GetLength(&self) -> windows::core::Result<u64> {
        let b = self.0.inner.lock().unwrap();
        Ok(b.base + b.data.len() as u64)
    }
    fn SetLength(&self, _qwlength: u64) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004001u32 as i32),
            "только чтение",
        ))
    }
    fn GetCurrentPosition(&self) -> windows::core::Result<u64> {
        let b = self.0.inner.lock().unwrap();
        Ok(b.base + b.pos as u64)
    }
    fn SetCurrentPosition(&self, qwposition: u64) -> windows::core::Result<()> {
        self.0.seek_to(qwposition)
    }
    fn IsEndOfStream(&self) -> windows::core::Result<BOOL> {
        let b = self.0.inner.lock().unwrap();
        Ok(BOOL(
            (b.pos == b.data.len() && self.0.closed.load(Ordering::Relaxed)) as i32,
        ))
    }
    fn Read(&self, pb: *mut u8, cb: u32, pcbread: *mut u32) -> windows::core::Result<()> {
        let buf = unsafe { std::slice::from_raw_parts_mut(pb, cb as usize) };
        let n = self.0.read(buf);
        unsafe { *pcbread = n as u32 };
        Ok(())
    }
    fn BeginRead(
        &self,
        _pb: *mut u8,
        _cb: u32,
        _pcallback: Option<&IMFAsyncCallback>,
        _punkstate: Option<&windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004001u32 as i32),
            "синхронное чтение",
        ))
    }
    fn EndRead(&self, _presult: Option<&IMFAsyncResult>) -> windows::core::Result<u32> {
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004001u32 as i32),
            "синхронное чтение",
        ))
    }
    fn Write(&self, _pb: *const u8, _cb: u32) -> windows::core::Result<u32> {
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004001u32 as i32),
            "только чтение",
        ))
    }
    fn BeginWrite(
        &self,
        _pb: *const u8,
        _cb: u32,
        _pcallback: Option<&IMFAsyncCallback>,
        _punkstate: Option<&windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004001u32 as i32),
            "только чтение",
        ))
    }
    fn EndWrite(&self, _presult: Option<&IMFAsyncResult>) -> windows::core::Result<u32> {
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004001u32 as i32),
            "только чтение",
        ))
    }
    fn Seek(
        &self,
        seekorigin: MFBYTESTREAM_SEEK_ORIGIN,
        llseekoffset: i64,
        _dwseekflags: u32,
    ) -> windows::core::Result<u64> {
        let b = self.0.inner.lock().unwrap();
        let cur = b.base + b.pos as u64;
        let end = b.base + b.data.len() as u64;
        // MFBYTESTREAM_SEEK_ORIGIN: Begin=0, Current=1, End=2.
        let origin = seekorigin.0;
        let target = if origin == 0 {
            llseekoffset as u64
        } else if origin == 1 {
            (cur as i64 + llseekoffset) as u64
        } else if origin == 2 {
            (end as i64 + llseekoffset) as u64
        } else {
            return Err(windows::core::Error::new(
                windows::core::HRESULT(0x80070057u32 as i32),
                "неизвестная точка отсчёта",
            ));
        };
        drop(b);
        self.0.seek_to(target)?;
        Ok(target)
    }
    fn Flush(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn Close(&self) -> windows::core::Result<()> {
        self.0.close();
        Ok(())
    }
}

pub struct ReaderDecoder {
    reader: IMFSourceReader,
}

impl ReaderDecoder {
    pub fn open(queue: Arc<Queue>) -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, 0)?;
            let stream: IMFByteStream = QueueStream(queue).into();
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.context("атрибуты Source Reader")?;
            attrs.SetString(
                &MF_BYTESTREAM_CONTENT_TYPE,
                &windows::core::HSTRING::from("video/h264"),
            )?;
            attrs.SetString(
                &MF_BYTESTREAM_ORIGIN_NAME,
                &windows::core::HSTRING::from("zvonok-screen.h264"),
            )?;
            let reader =
                MFCreateSourceReaderFromByteStream(&stream, &attrs).context("Source Reader")?;
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true);
            let hint = MFCreateMediaType()?;
            hint.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            hint.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            reader
                .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &hint)
                .context("тип входа H264")?;
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader
                .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out)
                .context("тип выхода NV12")?;
            Ok(Self { reader })
        }
    }

    /// Блокируется до кадра или конца очереди; None — поток закрыт.
    pub fn read_frame(&self) -> Result<Option<DecodedFrame>> {
        unsafe {
            loop {
                let mut stream = 0u32;
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample = None;
                self.reader
                    .ReadSample(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        0,
                        Some(&mut stream),
                        Some(&mut flags),
                        Some(&mut ts),
                        Some(&mut sample),
                    )
                    .context("ReadSample")?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                let Some(sample) = sample else {
                    continue;
                };
                let buf = sample.ConvertToContiguousBuffer()?;
                let mut ptr = std::ptr::null_mut();
                let mut len = 0u32;
                buf.Lock(&mut ptr, None, Some(&mut len))?;
                let nv12 = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                buf.Unlock()?;
                let (w, h) = sample
                    .GetUINT64(&MF_MT_FRAME_SIZE)
                    .map(|sz| ((sz >> 32) as usize, (sz & 0xFFFF_FFFF) as usize))
                    .unwrap_or((0, 0));
                if w == 0 || h == 0 || nv12.len() < w * h * 3 / 2 {
                    continue;
                }
                return Ok(Some(DecodedFrame {
                    bgra: nv12_to_bgra(&nv12, w, h, w, h),
                    width: w,
                    height: h,
                }));
            }
        }
    }
}

impl Drop for ReaderDecoder {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}
