//! Потоковые вложения. Только проверенный файл попадает в выбранный путь.
//! Передача идёт окном блоков (messaging::stream), а не «блок → ждём ACK».
use super::*;
use anyhow::Result;

struct Transfer {
    core: Arc<Mutex<Core>>,
    id: String,
    chat: ChatId,
    dest: UserId,
    local: Host,
    node: Arc<Node>,
    rate: u32,
}

impl Transfer {
    fn new(core: &Arc<Mutex<Core>>, chat: ChatId, name: Option<String>) -> Option<Self> {
        let mut c = core.lock();
        let dest = c.chats.get(&chat)?.host;
        let id = uuid::Uuid::new_v4().to_string();
        if let Some(name) = name {
            c.transfers.push(TransferView {
                id: id.clone(),
                name,
                progress: 0.0,
                error: None,
            });
            c.sync_timer();
            c.repaint();
        }
        Some(Self {
            core: core.clone(),
            chat,
            dest,
            id,
            local: c.host.clone(),
            node: c.node.clone(),
            rate: c.settings.file_rate_kbps,
        })
    }
    fn finish(&self, result: Result<()>) {
        let mut c = self.core.lock();
        if let Err(e) = result {
            if let Some(t) = c.transfers.iter_mut().find(|t| t.id == self.id) {
                t.error = Some(format!("{e:#}"));
            }
        } else {
            c.transfers.retain(|t| t.id != self.id);
        }
        c.sync_timer();
        c.repaint();
    }
    fn progress(&self) -> impl FnMut(u64, u64) {
        let core = self.core.clone();
        let id = self.id.clone();
        move |done, total| {
            if let Some(t) = core.lock().transfers.iter_mut().find(|t| t.id == id) {
                t.progress = done as f32 / total as f32;
            }
        }
    }
    async fn upload(&self, path: PathBuf, name: String) -> Result<AttachmentMeta> {
        messaging::stream::upload(
            messaging::stream::Ctx {
                node: &self.node,
                local: &self.local,
                dest: self.dest,
            },
            self.chat,
            &self.id,
            &name,
            &path,
            self.rate,
            self.progress(),
        )
        .await
    }
    async fn download(
        &self,
        meta: &AttachmentMeta,
        dest: &std::path::Path,
        progress: impl FnMut(u64, u64),
    ) -> Result<()> {
        messaging::stream::download(
            messaging::stream::Ctx {
                node: &self.node,
                local: &self.local,
                dest: self.dest,
            },
            self.chat,
            meta,
            dest,
            self.rate,
            progress,
        )
        .await
    }
}

pub(super) async fn upload_file(core: Arc<Mutex<Core>>, chat: ChatId, path: PathBuf) {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let Some(t) = Transfer::new(&core, chat, Some(name.clone())) else {
        return;
    };
    let result = t
        .upload(path, name)
        .await
        .map(|meta| submit_message(&core, chat, String::new(), None, vec![meta]));
    t.finish(result);
}

pub(super) async fn download_file(
    core: Arc<Mutex<Core>>,
    chat: ChatId,
    meta: AttachmentMeta,
    dest: PathBuf,
) {
    let Some(t) = Transfer::new(&core, chat, Some(meta.name.clone())) else {
        return;
    };
    let result = t.download(&meta, &dest, t.progress()).await;
    if result.is_ok() {
        core.lock()
            .toast(format!("Сохранено: {}", dest.display()), ToastKind::Info);
    }
    t.finish(result);
}

pub(super) async fn preview(
    core: Arc<Mutex<Core>>,
    chat: ChatId,
    meta: AttachmentMeta,
    player: crate::media::Player,
) {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);
    let Ok(_slot) = SLOTS.acquire().await else {
        return;
    };
    if player.stopped() {
        return;
    }
    let Some(t) = Transfer::new(&core, chat, None) else {
        player.error("Чат закрыт");
        return;
    };
    let (cache, output) = {
        let c = core.lock();
        (c.data_dir.join("cache"), c.settings.output_device.clone())
    };
    let path = cache.join(format!("{}.{}", t.id, player.extension));
    let result = async {
        tokio::fs::create_dir_all(cache).await?;
        t.download(&meta, &path, |done, total| player.progress(done, total))
            .await
    }
    .await;
    match result {
        Err(err) => player.error(&format!("Не удалось получить файл: {err}")),
        Ok(()) => {
            tokio::task::spawn_blocking(move || {
                player.play(&path, output.as_deref());
                let _ = std::fs::remove_file(path);
            });
        }
    }
}
