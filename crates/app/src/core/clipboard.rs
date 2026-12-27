//! A transfer starts on a viewer shortcut. Never poll or publish the idle clipboard.
use super::*;
use anyhow::{anyhow, bail, ensure};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use clipboard_win::{formats, raw, Clipboard};
use std::{
    collections::VecDeque,
    fs::File,
    io::{Read, Write},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

const CHUNK: usize = 256 * 1024;
const MAX_BITMAP: u64 = 40 * 1024 * 1024;

// Rebuild a canonical BITMAPINFOHEADER. No palettes, offsets, executable
// metadata, arbitrary compression or uninitialised row padding cross the wire.
fn bitmap(dib: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        (40..=MAX_BITMAP as usize).contains(&dib.len()),
        "Размер изображения"
    );
    let field = |i: usize| i32::from_le_bytes(dib[i..i + 4].try_into().unwrap());
    let (width, height) = (field(4), field(8));
    let bits = u16::from_le_bytes([dib[14], dib[15]]);
    ensure!(
        field(0) == 40
            && (1..=8192).contains(&width)
            && (1..=8192).contains(&height.unsigned_abs())
            && dib[12..14] == [1, 0]
            && matches!(bits, 24 | 32)
            && field(16) == 0
            && field(32) == 0,
        "Требуется несжатое изображение RGB 24/32"
    );
    let row = width as usize * (bits as usize / 8);
    let stride = row.next_multiple_of(4);
    let size = stride * height.unsigned_abs() as usize;
    ensure!(40 + size <= dib.len(), "Неполное изображение");
    let mut out = vec![0; 40 + size];
    out[..16].copy_from_slice(&dib[..16]);
    out[20..24].copy_from_slice(&(size as u32).to_le_bytes());
    for (to, from) in out[40..]
        .chunks_exact_mut(stride)
        .zip(dib[40..].chunks_exact(stride))
    {
        to[..row].copy_from_slice(&from[..row]);
    }
    Ok(out)
}

const MAX_TEXT: u64 = 4 * 1024 * 1024;
type Shared = Arc<Mutex<Core>>;
pub(crate) type HostSlot = Arc<Mutex<Option<Transfer>>>;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Policy {
    pub enabled: bool,
    pub text: bool,
    pub images: bool,
    pub files: bool,
    pub send: bool,
    pub receive: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            text: true,
            images: true,
            files: true,
            send: true,
            receive: true,
        }
    }
}
impl Policy {
    fn check(self, sending: bool, meta: Option<&ClipMeta>) -> Result<()> {
        let direction = if sending { self.send } else { self.receive };
        let format = match meta {
            Some(ClipMeta::Text(_)) => self.text,
            Some(ClipMeta::Bitmap(_)) => self.images,
            Some(ClipMeta::Files(_)) => self.files,
            None => self.text || self.images || self.files,
        };
        ensure!(
            self.enabled && direction && format,
            "Передача запрещена настройками буфера"
        );
        Ok(())
    }
}

#[derive(Default)]
pub struct State {
    pub cancelled: bool,
    pub progress: Option<u8>,
    // Explorer reads the files after Ctrl+V. Keep them alive across session end.
    files: Option<(u32, TempDir)>,
    retired: Vec<(Instant, TempDir)>,
}

pub(crate) struct Transfer {
    id: String,
    last: Instant,
    focus: isize,
    stream: Stream,
}
enum Stream {
    Sending(Source),
    Receiving(Sink),
}
fn total(meta: &ClipMeta) -> Result<u64> {
    match meta {
        ClipMeta::Bitmap(n) => {
            ensure!((40..=MAX_BITMAP).contains(n), "Изображение до 40 МБ");
            Ok(*n)
        }
        ClipMeta::Text(n) => {
            ensure!((1..=MAX_TEXT).contains(n), "Текст до 4 МБ");
            Ok(*n)
        }
        ClipMeta::Files(files) => {
            ensure!(
                (1..=128).contains(&files.len()),
                "Выберите от 1 до 128 файлов"
            );
            let mut size = 0;
            for (name, len) in files {
                let base = name
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .trim_end()
                    .to_ascii_uppercase();
                let reserved = matches!(
                    base.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                ) || (base.starts_with("COM") || base.starts_with("LPT"))
                    && base.chars().count() == 4
                    && base.ends_with(char::is_numeric);
                ensure!(
                    !reserved
                        && !name.is_empty()
                        && !name.ends_with(['.', ' '])
                        && name.encode_utf16().count() <= 255
                        && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
                        && !name.contains(char::is_control),
                    "Недопустимое имя файла"
                );
                ensure!(
                    *len <= limits::MAX_ATTACHMENT_BYTES - size,
                    "Общий размер файлов до 512 МБ"
                );
                size += len;
            }
            Ok(size)
        }
    }
}

struct Source {
    meta: ClipMeta,
    reader: Box<dyn Read + Send>,
    len: u64,
    offset: u64,
}
impl Source {
    fn new(meta: ClipMeta, reader: Box<dyn Read + Send>) -> Result<Self> {
        let len = total(&meta)?;
        Ok(Self {
            meta,
            reader,
            len,
            offset: 0,
        })
    }
    fn files(paths: Vec<PathBuf>) -> Result<Self> {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            (1..=128).contains(&paths.len()),
            "Выберите от 1 до 128 файлов"
        );
        let mut reader: Box<dyn Read + Send> = Box::new(std::io::empty());
        let mut files = Vec::new();
        for path in paths {
            ensure!(
                path.is_absolute()
                    && matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_))),
                "Выберите локальные файлы"
            );
            let attrs = path.symlink_metadata()?;
            ensure!(
                attrs.is_file() && attrs.file_attributes() & 0x400 == 0,
                "Папки и ссылки не поддерживаются"
            );
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("Имя файла"))?
                .to_owned();
            let file = File::open(&path)?;
            let len = file.metadata()?.len();
            files.push((name, len));
            reader = Box::new(reader.chain(file.take(len)));
        }
        Self::new(ClipMeta::Files(files), reader)
    }
    fn read(&mut self, offset: u64) -> Result<String> {
        ensure!(self.offset == offset && offset < self.len, "Порядок блоков");
        let mut data = vec![0; CHUNK.min((self.len - offset) as usize)];
        self.reader.read_exact(&mut data)?;
        self.offset += data.len() as u64;
        Ok(B64.encode(data))
    }
}
struct Sink {
    image: bool,
    seq: u32,
    text: Vec<u8>,
    writers: VecDeque<(File, u64)>,
    paths: Vec<String>,
    dir: Option<TempDir>,
    len: u64,
    offset: u64,
}
impl Sink {
    fn new(meta: ClipMeta, seq: u32, cache: PathBuf) -> Result<Self> {
        let len = total(&meta)?;
        let mut sink = Self {
            image: matches!(meta, ClipMeta::Bitmap(_)),
            seq,
            text: vec![],
            writers: VecDeque::new(),
            paths: vec![],
            dir: None,
            len,
            offset: 0,
        };
        if let ClipMeta::Files(files) = meta {
            std::fs::create_dir_all(&cache)?;
            let dir = tempfile::Builder::new().prefix("clip-").tempdir_in(cache)?;
            for (i, (name, n)) in files.into_iter().enumerate() {
                let folder = dir.path().join(i.to_string());
                std::fs::create_dir(&folder)?;
                let path = folder.join(name);
                let file = File::create_new(&path)?;
                if n > 0 {
                    sink.writers.push_back((file, n));
                }
                sink.paths
                    .push(path.to_str().ok_or_else(|| anyhow!("Путь к файлу"))?.into());
            }
            sink.dir = Some(dir);
        }
        Ok(sink)
    }
    fn write(&mut self, offset: u64, bytes: String) -> Result<()> {
        ensure!(offset == self.offset, "Порядок блоков");
        let data = B64.decode(bytes)?;
        ensure!(
            !data.is_empty() && data.len() <= CHUNK && offset + data.len() as u64 <= self.len,
            "Размер блока"
        );
        if self.dir.is_none() {
            self.text.extend_from_slice(&data);
        } else {
            let mut rest = data.as_slice();
            while !rest.is_empty() {
                let (file, left) = self
                    .writers
                    .front_mut()
                    .ok_or_else(|| anyhow!("Лишние данные"))?;
                let n = rest.len().min(*left as usize);
                file.write_all(&rest[..n])?;
                rest = &rest[n..];
                *left -= n as u64;
                if *left == 0 {
                    self.writers.pop_front();
                }
            }
        }
        self.offset += data.len() as u64;
        Ok(())
    }
    fn publish(self, c: &mut Core) -> Result<()> {
        ensure!(
            self.offset == self.len && self.writers.is_empty(),
            "Передача не закончена"
        );
        let _guard = open()?;
        ensure!(sequence() == self.seq, "Буфер обмена уже изменился");
        if let Some(dir) = self.dir {
            raw::set_file_list(&self.paths)
                .map_err(|_| anyhow!("Не удалось записать список файлов"))?;
            if let Some((_, old)) = c.clipboard.files.replace((sequence(), dir)) {
                c.clipboard.retired.push((Instant::now(), old));
            }
        } else if self.image {
            raw::set(formats::CF_DIB, &bitmap(&self.text)?)
                .map_err(|_| anyhow!("Ошибка записи изображения"))?;
        } else {
            let text = String::from_utf8(self.text)?;
            ensure!(!text.contains('\0'), "Ошибка текста");
            raw::set_string(&text).map_err(|_| anyhow!("Не удалось записать текст"))?;
        }
        Ok(())
    }
}
fn open() -> Result<Clipboard> {
    Clipboard::new_attempts(10).map_err(|_| anyhow!("Буфер обмена занят"))
}
fn sequence() -> u32 {
    clipboard_win::seq_num().map_or(0, |s| s.get())
}
fn focus() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}
fn source(seq: u32) -> Result<Source> {
    let guard = open()?;
    ensure!(sequence() == seq, "Буфер обмена изменился");
    if raw::is_format_avail(formats::CF_HDROP) {
        let mut paths = Vec::new();
        raw::get_file_list(&mut paths)
            .map_err(|_| anyhow!("Не удалось прочитать список файлов"))?;
        drop(guard);
        return Source::files(paths.into_iter().map(PathBuf::from).collect());
    }
    if raw::is_format_avail(formats::CF_DIB) && !raw::is_format_avail(formats::CF_UNICODETEXT) {
        ensure!(
            raw::size(formats::CF_DIB).is_some_and(|s| s.get() <= MAX_BITMAP as usize),
            "Изображение до 40 МБ"
        );
        let mut bytes = Vec::new();
        raw::get_vec(formats::CF_DIB, &mut bytes)
            .map_err(|_| anyhow!("Ошибка чтения изображения"))?;
        drop(guard);
        let data = bitmap(&bytes)?;
        return Source::new(
            ClipMeta::Bitmap(data.len() as u64),
            Box::new(std::io::Cursor::new(data)),
        );
    }
    ensure!(
        raw::size(formats::CF_UNICODETEXT).is_some_and(|s| s.get() <= 2 * MAX_TEXT as usize + 2),
        "Выберите текст, изображение или файлы"
    );
    let mut bytes = Vec::new();
    raw::get_string(&mut bytes).map_err(|_| anyhow!("Не удалось прочитать текст"))?;
    Source::new(
        ClipMeta::Text(bytes.len() as u64),
        Box::new(std::io::Cursor::new(bytes)),
    )
}

fn shortcut(h: &screen_session::ScreenHost, vk: u16) {
    h.handle.input(&[
        InputEvent::Key { vk: 17, down: true },
        InputEvent::Key { vk, down: true },
        InputEvent::Key { vk, down: false },
        InputEvent::Key {
            vk: 17,
            down: false,
        },
    ]);
}

fn host<'a>(c: &'a Core, peer: UserId, session: &str) -> Option<&'a screen_session::ScreenHost> {
    c.screen_host.as_ref().filter(|h| {
        h.controller == Some(peer)
            && h.session_id == session
            && h.mode == DesktopMode::Full
            && h.handle.control()
    })
}
fn serve(
    shared: &Shared,
    peer: UserId,
    session: &str,
    id: String,
    op: ClipOp,
) -> Result<ResponseBody> {
    let (slot, dir, policy) = {
        let c = shared.lock();
        let h = host(&c, peer, session).ok_or_else(|| anyhow!("Нет доступа"))?;
        (
            h.clipboard.clone(),
            c.data_dir.join("cache"),
            c.settings.clip_policy,
        )
    };
    let mut slot_guard = slot.try_lock().ok_or_else(|| anyhow!("Буфер занят"))?;
    let slot_guard = &mut *slot_guard;
    let active = || {
        let c = shared.lock();
        ensure!(
            host(&c, peer, session).is_some_and(|h| Arc::ptr_eq(&h.clipboard, &slot)),
            "Доступ отозван"
        );
        Ok::<_, anyhow::Error>(c)
    };
    ensure!(uuid::Uuid::parse_str(&id).is_ok(), "Номер передачи");
    match op {
        ClipOp::Copy => {
            policy.check(true, None)?;
            let window = focus();
            ensure!(window != 0, "Нет активного окна");
            let seq = sequence();
            {
                let c = active()?;
                shortcut(c.screen_host.as_ref().unwrap(), 0x43);
            }
            for _ in 0..80 {
                std::thread::sleep(Duration::from_millis(12));
                if sequence() != seq {
                    break;
                }
            }
            let changed = sequence();
            ensure!(
                window != 0 && focus() == window && changed != seq,
                "Не удалось скопировать выделение"
            );
            drop(active()?);
            let src = source(changed)?;
            let meta = src.meta.clone();
            active()?.settings.clip_policy.check(true, Some(&meta))?;
            *slot_guard = Some(Transfer {
                id,
                last: Instant::now(),
                focus: window,
                stream: Stream::Sending(src),
            });
            return Ok(ResponseBody::Clipboard(meta));
        }
        ClipOp::Begin(meta) => {
            policy.check(false, Some(&meta))?;
            let window = focus();
            let sink = Sink::new(meta, sequence(), dir)?;
            *slot_guard = Some(Transfer {
                id,
                last: Instant::now(),
                focus: window,
                stream: Stream::Receiving(sink),
            });
        }
        other => {
            let mut t = slot_guard
                .take()
                .filter(|t| t.id == id && t.last.elapsed().as_secs() < 45)
                .ok_or_else(|| anyhow!("Передача истекла"))?;
            t.last = Instant::now();
            let mut response = ResponseBody::Accepted;
            match (other, &mut t.stream) {
                (ClipOp::Read(offset), Stream::Sending(s)) => {
                    response = ResponseBody::ClipboardData(s.read(offset)?);
                }
                (ClipOp::Write { offset, bytes }, Stream::Receiving(s)) => {
                    s.write(offset, bytes)?
                }
                (ClipOp::Finish, _) => {
                    if let Stream::Receiving(sink) = t.stream {
                        let mut c = active()?;
                        ensure!(focus() == t.focus && t.focus != 0, "Окно изменилось");
                        sink.publish(&mut c)?;
                        if focus() == t.focus {
                            shortcut(c.screen_host.as_ref().unwrap(), 0x56);
                        }
                    }
                    return Ok(ResponseBody::Accepted);
                }
                (ClipOp::Cancel, _) => return Ok(ResponseBody::Accepted),
                _ => bail!("Направление передачи"),
            }
            drop(active()?);
            *slot_guard = Some(t);
            return Ok(response);
        }
    }
    Ok(ResponseBody::Accepted)
}

pub(super) fn incoming(
    core: &Shared,
    peer: UserId,
    session: String,
    id: String,
    op: ClipOp,
    reply: tokio::sync::oneshot::Sender<Result<ResponseBody, ProtoError>>,
) {
    if host(&core.lock(), peer, &session).is_none() {
        let _ = reply.send(Err(messaging::err_response(common::Error::Forbidden)));
        return;
    }
    let shared = core.clone();
    tokio::task::spawn_blocking(move || {
        let result = serve(&shared, peer, &session, id, op);
        let _ = reply.send(result.map_err(|_| {
            messaging::err_response(common::Error::Invalid(
                "Буфер обмена недоступен или окно изменилось".into(),
            ))
        }));
    });
}

fn viewer(c: &Core, session: &str) -> Option<UserId> {
    c.screen_view
        .as_ref()
        .filter(|v| {
            v.session_id == session && v.capture_input && v.control_allowed && !v.mouse_only
        })
        .map(|v| v.peer)
}
pub(super) fn start(core: &Shared, session: String, copy: bool, sequence: u32) {
    let shared = core.clone();
    let (node, peer, cache, policy) = {
        let mut c = shared.lock();
        let Some(peer) = viewer(&c, &session) else {
            return;
        };
        if c.clipboard.progress.is_some() {
            c.toast("Дождитесь передачи буфера", ToastKind::Info);
            return;
        }
        c.clipboard.cancelled = false;
        c.clipboard.progress = Some(0);
        (
            c.node.clone(),
            peer,
            c.data_dir.join("cache"),
            c.settings.clip_policy,
        )
    };
    let rt = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let transfer = uuid::Uuid::new_v4().to_string();
        let request = |op| {
            rt.block_on(node.request(
                peer,
                Request::ScreenClipboard {
                    session_id: session.clone(),
                    transfer: transfer.clone(),
                    op,
                },
                Duration::from_secs(15),
            ))
        };
        let progress = |offset: u64, len: u64| -> Result<()> {
            let mut c = shared.lock();
            ensure!(
                !c.clipboard.cancelled && policy == c.settings.clip_policy,
                "Передача отменена"
            );
            ensure!(viewer(&c, &session) == Some(peer), "Управление завершено");
            c.clipboard.progress = Some((offset * 100 / len.max(1)) as u8);
            Ok(())
        };
        let run = || -> Result<()> {
            policy.check(!copy, None)?;
            progress(0, 1)?;
            if copy {
                let ResponseBody::Clipboard(meta) = request(ClipOp::Copy)? else {
                    bail!("Нет данных")
                };
                policy.check(false, Some(&meta))?;
                let mut sink = Sink::new(meta, sequence, cache)?;
                while sink.offset < sink.len {
                    progress(sink.offset, sink.len)?;
                    let ResponseBody::ClipboardData(bytes) = request(ClipOp::Read(sink.offset))?
                    else {
                        bail!("Ошибка чтения")
                    };
                    sink.write(sink.offset, bytes)?;
                }
                request(ClipOp::Finish)?;
                let mut c = shared.lock();
                ensure!(
                    !c.clipboard.cancelled && policy == c.settings.clip_policy,
                    "Передача отменена"
                );
                ensure!(viewer(&c, &session) == Some(peer), "Сеанс завершён");
                sink.publish(&mut c)?;
            } else {
                let mut src = source(sequence)?;
                policy.check(true, Some(&src.meta))?;
                progress(0, 1)?;
                request(ClipOp::Begin(src.meta.clone()))?;
                while src.offset < src.len {
                    progress(src.offset, src.len)?;
                    let offset = src.offset;
                    let bytes = src.read(offset)?;
                    request(ClipOp::Write { offset, bytes })?;
                }
                progress(src.len, src.len)?;
                request(ClipOp::Finish)?;
            }
            Ok(())
        };
        let result = run();
        let mut c = shared.lock();
        c.clipboard.progress = None;
        if let Err(e) = result {
            c.toast(format!("Буфер обмена: {e}"), ToastKind::Error);
            drop(c);
            let _ = request(ClipOp::Cancel);
        } else {
            c.toast(
                if copy {
                    "Скопировано на этот ПК"
                } else {
                    "Передано на удалённый ПК"
                },
                ToastKind::Info,
            );
        }
    });
}
pub(super) fn expire(c: &mut Core) {
    if c.clipboard
        .files
        .as_ref()
        .is_some_and(|(seq, _)| *seq != sequence())
    {
        if let Some((_, dir)) = c.clipboard.files.take() {
            c.clipboard.retired.push((Instant::now(), dir));
        }
    }
    if let Some(h) = &c.screen_host {
        if let Some(mut slot) = h.clipboard.try_lock() {
            if slot
                .as_ref()
                .is_some_and(|t| t.last.elapsed().as_secs() >= 45)
            {
                slot.take();
            }
        }
    }
    c.clipboard
        .retired
        .retain(|(at, _)| at.elapsed().as_secs() < 300);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipboard_stream_handles_unicode_empty_files_and_chunk_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["данные.bin", "пустой", "ещё.txt"].map(|name| dir.path().join(name));
        std::fs::write(&paths[0], vec![8; CHUNK + 7]).unwrap();
        std::fs::write(&paths[1], []).unwrap();
        std::fs::write(&paths[2], "проверка").unwrap();
        let mut src = Source::files(paths.to_vec()).unwrap();
        let mut sink = Sink::new(src.meta.clone(), 0, dir.path().into()).unwrap();
        while src.offset < src.len {
            let off = src.offset;
            sink.write(off, src.read(off).unwrap()).unwrap();
        }
        assert_eq!(sink.offset, sink.len);
        for (src, dst) in paths.iter().zip(sink.paths.iter()) {
            assert_eq!(std::fs::read(src).unwrap(), std::fs::read(dst).unwrap());
        }
    }
    #[test]
    fn clipboard_rejects_bad_names_lengths_and_offsets() {
        for name in [
            "..",
            "..\\x",
            "C:evil",
            "file:stream",
            "CON.txt",
            "nul",
            "a.",
            "x/y",
        ] {
            assert!(total(&ClipMeta::Files(vec![(name.into(), 1)])).is_err());
        }
        assert!(total(&ClipMeta::Files(vec![("big".into(), u64::MAX)])).is_err());
        let data = "Привет 🐈\r\n".as_bytes();
        let mut sink = Sink::new(ClipMeta::Text(data.len() as u64), 0, PathBuf::new()).unwrap();
        assert!(sink.write(1, B64.encode(data)).is_err());
        sink.write(0, B64.encode(data)).unwrap();
        assert_eq!(sink.text, data);
        assert!(sink.write(0, B64.encode(data)).is_err());
    }
}

#[test]
fn validate_clipboard_bitmap() {
    let mut data = [0u8; 44];
    data[0] = 40;
    data[4] = 1;
    data[8] = 1;
    data[12] = 1;
    data[14] = 24;
    data[40..].copy_from_slice(&[1, 2, 3, 255]);
    assert_eq!(&bitmap(&data).unwrap()[40..], &[1, 2, 3, 0]);
    assert!(bitmap(&data[..43]).is_err());
    data[16] = 1;
    assert!(bitmap(&data).is_err());
}

#[test]
fn format_and_direction_are_independent() {
    let mut p = Policy {
        send: false,
        files: false,
        ..Default::default()
    };
    assert!(p.check(true, None).is_err());
    assert!(p.check(false, Some(&ClipMeta::Text(1))).is_ok());
    assert!(p.check(false, Some(&ClipMeta::Files(vec![]))).is_err());
    p.enabled = false;
    assert!(p.check(false, Some(&ClipMeta::Bitmap(128))).is_err());
}
