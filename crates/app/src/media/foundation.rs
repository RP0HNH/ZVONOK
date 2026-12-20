//! Synchronous Media Foundation readers live on worker threads, never on the UI.
use super::*;
use windows::{
    core::HSTRING,
    Win32::{Media::MediaFoundation::*, System::Com::*},
};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

struct Runtime;
impl Runtime {
    fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(e.into());
            }
        }
        Ok(Self)
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

fn reader(path: &Path, stream: u32) -> Result<IMFSourceReader> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.unwrap();
        if stream == VIDEO {
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        }
        // Source Reader accepts ordinary absolute Windows paths, not verbatim paths.
        let absolute = std::path::absolute(path)?;
        let name = absolute.to_string_lossy();
        let name = name.strip_prefix(r"\\?\").unwrap_or(&name);
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(name), &attributes)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(stream, true)?;
        let format = MFCreateMediaType()?;
        if stream == VIDEO {
            format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            format.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        } else {
            format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            format.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            format.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        }
        reader.SetCurrentMediaType(stream, None, &format)?;
        Ok(reader)
    }
}

fn samples(
    player: &Player,
    reader: &IMFSourceReader,
    stream: u32,
    mut consume: impl FnMut(Duration, &[u8]) -> Result<()>,
) -> Result<()> {
    loop {
        {
            let state = player.state.lock();
            if state.stopped || state.seek.is_some() {
                break;
            }
        }
        let mut flags = 0;
        let mut timestamp = 0;
        let mut sample = None;
        unsafe {
            reader.ReadSample(
                stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )?;
            ensure!(
                flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0,
                "Ошибка декодирования"
            );
            if let Some(sample) = sample {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut bytes = std::ptr::null_mut();
                let mut len = 0;
                buffer.Lock(&mut bytes, None, Some(&mut len))?;
                // MF owns this slice until Unlock, and consume never retains it.
                let result = if len > 0 && !bytes.is_null() {
                    consume(
                        Duration::from_micros(timestamp.max(0) as u64 / 10),
                        std::slice::from_raw_parts(bytes, len as usize),
                    )
                } else {
                    Ok(())
                };
                buffer.Unlock()?;
                result?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
    }
    Ok(())
}

fn video(player: &Player, source: &IMFSourceReader) -> Result<()> {
    let (width, height, stride) = unsafe {
        let format = source.GetCurrentMediaType(VIDEO)?;
        let size = format.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let width = (size >> 32) as usize;
        let height = size as u32 as usize;
        ensure!(
            (1..=8192).contains(&width) && (1..=4320).contains(&height),
            "Неподдерживаемый размер видео"
        );
        let stride = format
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map_or(-(width as i32) * 4, |v| v as i32);
        (width, height, stride)
    };
    let pitch = stride.unsigned_abs() as usize;
    let mut first = true;
    samples(player, source, VIDEO, |timestamp, bytes| {
        ensure!(
            pitch >= width * 4 && bytes.len() >= height * pitch,
            "Неполный кадр"
        );
        if !first && !player.wait(timestamp) {
            return Ok(());
        }
        if !first
            && player.state.lock().time() > timestamp + Duration::from_millis(150)
            && timestamp != Duration::ZERO
        {
            return Ok(());
        }
        first = false;
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            let start = if stride < 0 { height - 1 - y } else { y } * pitch;
            pixels.extend(
                bytes[start..start + width * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| egui::Color32::from_rgb(p[2], p[1], p[0])),
            );
        }
        player.frame(ColorImage {
            size: [width, height],
            pixels,
        });
        Ok(())
    })
}

fn audio_track(player: &Player, path: &Path, output: Option<&str>, optional: bool) -> Result<()> {
    let _runtime = Runtime::new()?;
    let source = match reader(path, AUDIO) {
        Ok(source) => source,
        Err(_) if optional => return Ok(()),
        Err(e) => return Err(e),
    };
    let (channels, rate) = unsafe {
        let format = source.GetCurrentMediaType(AUDIO)?;
        ensure!(
            format.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)? == 16,
            "Ожидался PCM16"
        );
        (
            format.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize,
            format.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)? as usize,
        )
    };
    ensure!(
        (1..=32).contains(&channels) && (8000..=384000).contains(&rate),
        "Неверный формат звука"
    );
    if !optional {
        let duration = unsafe {
            source.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        }?;
        let mut state = player.state.lock();
        state.duration = Duration::from_micros(u64::try_from(&duration)? / 10);
        if let Some(position) = state.seek.take() {
            let ticks = windows::core::PROPVARIANT::from((position.as_micros() * 10) as i64);
            unsafe {
                source.SetCurrentPosition(&windows::core::GUID::zeroed(), &ticks)?;
            }
            state.elapsed = position;
            state.started = None;
        }
    }
    if !player.wait(Duration::ZERO) {
        return Ok(());
    }
    let mut render = audio::wasapi::Render::open(output)?;
    let mut queue = std::collections::VecDeque::new();
    let mut phase = 0;
    let buffer_time =
        Duration::from_secs_f64(render.buffer_frames as f64 / render.format.rate as f64);
    let reserve = (buffer_time.as_secs_f64() * 48000.).ceil() as usize + 2;
    let mut first = true;
    let mut drain = |queue: &mut std::collections::VecDeque<f32>, limit: usize| -> Result<()> {
        while queue.len() > limit && player.wait(Duration::ZERO) {
            if first && !optional {
                let mut state = player.state.lock();
                if !state.paused && state.seek.is_none() {
                    state.buffering = false;
                    state.started = Some(Instant::now());
                    player.ctx.request_repaint();
                    first = false;
                }
            }
            let volume = player.state.lock().volume;
            render.wait_and_write(&mut |out| {
                for value in out {
                    *value = queue.pop_front().unwrap_or_default() * volume;
                }
            })?;
        }
        Ok(())
    };
    samples(player, &source, AUDIO, |_, bytes| {
        for frame in bytes.chunks_exact(2 * channels) {
            let mono = frame
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32)
                .sum::<f32>()
                / (32768.0 * channels as f32);
            phase += 48000;
            while phase >= rate {
                queue.push_back(mono);
                phase -= rate;
            }
        }
        drain(&mut queue, reserve)
    })?;
    drain(&mut queue, 0)?;
    if !player.stopped() && player.state.lock().seek.is_none() {
        thread::sleep(buffer_time);
    }
    render.stop();
    Ok(())
}

pub(super) fn play(player: &Player, path: &Path, output: Option<&str>) -> Result<()> {
    let _runtime = Runtime::new()?;
    if player.kind == Kind::Audio {
        player.start();
        return audio_track(player, path, output, false);
    }
    let source = reader(path, VIDEO)?;
    player.start();
    thread::scope(|scope| {
        let audio = scope.spawn(|| audio_track(player, path, output, true));
        let result = video(player, &source);
        if result.is_err() {
            player.state.lock().stopped = true;
        }
        let audio_result = audio
            .join()
            .map_err(|_| anyhow::anyhow!("Ошибка потока аудио"))?;
        result.and(audio_result)
    })
}
