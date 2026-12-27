//! Состояние приложения и бэкенд-цикл. Сеть, SQLite и распознавание речи
//! выполняются вне потока интерфейса; UI общается с ядром через короткую
//! блокировку parking_lot и каналы команд.

use crate::recorder::Recorder;
use anyhow::Result;
use audio::{AudioEvent, DeviceInfo, Engine, EngineConfig, LatencyMode, VoiceCodec};
use calls::{CallPhase, CallState};
use common::{limits, ChatId, MessageId, OpId, UserId};
use crypto::Identity;
use messaging::{client_refs, EventTarget, Host, OutEvent};
use network::node::{IncomingRequest, Node};
use parking_lot::Mutex;
use protocol::*;
pub mod virtual_net;
mod voice;
use voice::{decode_key, end_call};
mod history;
use history::{load_history_async, submit_message};
mod events;
use events::{apply_event, dispatch_events, handle_request, on_disconnect, process_request};
mod commands;
use commands::handle_cmd;

#[cfg(feature = "shots")]
pub(crate) async fn pump_cmd(core: &Arc<Mutex<Core>>, cmd: Cmd) {
    commands::handle_cmd(core, cmd).await;
}
pub(crate) mod clipboard;
pub mod desktop;
mod hotkey;
pub mod screen_session;
mod transfers;
use screen_session::{IncomingScreen, PendingScreen, ScreenHost, ScreenView};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use storage::Storage;
use tokio::sync::mpsc;
use transfers::{download_file, upload_file};

pub fn ssrc_of(u: UserId) -> u32 {
    u32::from_le_bytes(u.0[..4].try_into().unwrap())
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TerminalEffects {
    pub enabled: bool,
    pub glow: bool,
    pub glow_strength: u8,
    pub noise: bool,
    pub noise_strength: u8,
    pub scan_strength: u8,
    pub animate: bool,
    pub duration_ms: u16,
}

impl Default for TerminalEffects {
    fn default() -> Self {
        Self {
            enabled: true,
            glow: true,
            glow_strength: 48,
            noise: true,
            noise_strength: 24,
            scan_strength: 34,
            animate: true,
            duration_ms: 360,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub clip_policy: clipboard::Policy,
    pub video: screen_session::Video,
    pub network: Option<virtual_net::Config>,
    pub desktop_passwords: [String; 3],
    pub login: String,
    pub avatar_b64: String,
    pub status: String,
    pub theme: String,
    pub custom_color: [u8; 3],
    pub scanlines: bool,
    pub effects: TerminalEffects,
    pub art_preset: String,
    pub art_custom: String,
    pub font_scale: f32,
    pub compact: bool,
    pub notifications: bool,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub mode: String,
    pub frame_ms: u32,
    pub codec: String,
    pub bitrate: u32,
    pub vad: bool,
    pub vad_sensitivity: f32,
    pub ptt: bool,
    pub ptt_key: String,
    pub mic_muted: bool,
    pub noise_suppress: bool,
    pub noise_strength: f32,
    pub boost_db: f32,
    pub voice_effect: String,
    pub eq_json: String,
    /// Шумовой гейт: ниже порога микрофон молчит (белый шум обрезается).
    pub noise_gate: bool,
    /// 0..1: правее — чувствительнее (порог ниже), левее — порог выше.
    pub gate_sensitivity: f32,
    pub audition_name: String,
    pub previous_noise: Option<(bool, f32)>,
    pub tcp_port: u16,
    pub voice_port: u16,
    pub discovery: bool,
    pub internet: bool,
    pub relay_url: String,
    pub relay_only: bool,
    pub proxy_url: String,
    pub bypass_tor: bool,
    pub two_hop: bool,
    pub hop1_url: String,
    pub direct: bool,
    pub stun_servers: String,
    pub contact_keys: HashMap<String, String>,
    pub contact_relays: HashMap<String, u8>,
    pub file_rate_kbps: u32,
    pub panel_side: String,
    pub panel_width: f32,
    pub people_width: f32,
    pub pinned: Vec<ChatId>,
    pub active_tab: Option<ChatId>,
    pub hide_chats: bool,
    pub hide_people: bool,
    pub open_tabs: Vec<String>,
    pub window_pos: Option<(f32, f32)>,
    pub window_size: Option<(f32, f32)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            clip_policy: Default::default(),
            video: Default::default(),
            network: None,
            desktop_passwords: Default::default(),
            login: String::new(),
            avatar_b64: String::new(),
            status: "Online".into(),
            theme: "amber".into(),
            custom_color: [255, 155, 120],
            scanlines: true,
            effects: TerminalEffects::default(),
            art_preset: "tower".into(),
            art_custom: String::new(),
            font_scale: 1.0,
            compact: false,
            notifications: true,
            input_device: None,
            output_device: None,
            mode: "gaming".into(),
            frame_ms: 10,
            codec: "opus".into(),
            bitrate: 64_000,
            vad: false,
            vad_sensitivity: 0.01,
            ptt: false,
            ptt_key: "F8".into(),
            mic_muted: false,
            noise_suppress: false,
            noise_strength: 0.8,
            boost_db: 0.0,
            voice_effect: "none".into(),
            eq_json: String::new(),
            noise_gate: true,
            gate_sensitivity: 0.5,
            audition_name: String::new(),
            previous_noise: None,
            tcp_port: 47778,
            voice_port: 47779,
            discovery: true,
            internet: true,
            relay_url: String::new(),
            relay_only: false,
            proxy_url: String::new(),
            bypass_tor: false,
            two_hop: false,
            hop1_url: String::new(),
            direct: false,
            stun_servers: String::new(),
            contact_keys: HashMap::new(),
            contact_relays: HashMap::new(),
            file_rate_kbps: 0,
            panel_side: "left".into(),
            panel_width: 230.0,
            people_width: 234.0,
            pinned: vec![],
            active_tab: None,
            hide_chats: false,
            hide_people: false,
            open_tabs: vec![],
            window_pos: None,
            window_size: None,
        }
    }
}

impl Settings {
    pub fn latency_mode(&self) -> LatencyMode {
        match self.mode.as_str() {
            "ull" => LatencyMode::UltraLow,
            "quality" => LatencyMode::Quality,
            _ => LatencyMode::Gaming,
        }
    }
    pub fn voice_codec(&self) -> VoiceCodec {
        if self.codec == "pcm" {
            VoiceCodec::Pcm
        } else {
            VoiceCodec::Opus
        }
    }
    pub fn presence(&self) -> PresenceStatus {
        match self.status.as_str() {
            "DoNotDisturb" => PresenceStatus::DoNotDisturb,
            "Invisible" => PresenceStatus::Invisible,
            _ => PresenceStatus::Online,
        }
    }

    /// Порог гейта в RMS-амплитуде: 0.001 (макс. чувствительность)..0.1.
    pub fn gate_threshold(&self) -> f32 {
        if self.noise_gate {
            0.1 * 0.01f32.powf(self.gate_sensitivity.clamp(0.0, 1.0))
        } else {
            0.0
        }
    }

    pub fn dsp_config(&self) -> audio::dsp::DspConfig {
        let eq = serde_json::from_str::<Vec<(f32, f32, f32)>>(&self.eq_json)
            .unwrap_or_default()
            .into_iter()
            .map(|(freq, gain_db, q)| audio::dsp::EqBand { freq, gain_db, q })
            .collect();
        audio::dsp::DspConfig {
            noise_suppress: self.noise_suppress,
            noise_strength: self.noise_strength,
            boost_db: self.boost_db,
            effect: audio::dsp::VoiceEffect::from_name(&self.voice_effect),
            eq,
            gate: self.gate_threshold(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum MsgStatus {
    Sending,
    Saved,
    Delivered,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct PendingOp {
    pub op_id: OpId,
    pub label: String,
    pub request: Request,
    pub host: UserId,
}

#[derive(Clone, Debug)]
pub struct ChatView {
    pub info: Option<ChatInfo>,
    pub host: UserId,
    pub host_addr: String,
    pub available: bool,
    pub messages: Arc<Vec<Message>>,
    pub deleted: Arc<std::collections::HashSet<MessageId>>,
    pub deletion_cursor: i64,
    pub statuses: Arc<HashMap<MessageId, MsgStatus>>,
    pub has_more: bool,
    pub loading: bool,
    pub draft: String,
    pub preview: bool,
    pub unread: u32,
    pub last_read_seq: i64,
    pub pending: Vec<PendingOp>,
    pub highlight: Option<MessageId>,
    pub saved_draft: String,
    pub reply_to: Option<MessageId>,
    pub editing: Option<MessageId>,
}

impl ChatView {
    pub fn new_ref(host: UserId, addr: String) -> Self {
        ChatView {
            info: None,
            host,
            host_addr: addr,
            available: false,
            messages: Default::default(),
            deleted: Default::default(),
            deletion_cursor: 0,
            statuses: Default::default(),
            has_more: false,
            loading: false,
            draft: String::new(),
            preview: false,
            unread: 0,
            last_read_seq: 0,
            pending: vec![],
            highlight: None,
            saved_draft: String::new(),
            reply_to: None,
            editing: None,
        }
    }
    pub fn name(&self) -> String {
        self.info
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| format!("Чат {}", self.host.short()))
    }
}

#[derive(Clone, Debug)]
pub struct FriendView {
    pub profile: ProfileInfo,
    pub online: bool,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub at: std::time::Instant,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ToastKind {
    Info,
    Error,
    IncomingScreen,
}

#[derive(Clone, Debug)]
pub struct TransferView {
    pub id: String,
    pub name: String,
    pub progress: f32,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub generation: u64,
    pub hits: Vec<SearchHit>,
    pub unavailable: Vec<String>,
    pub searching: bool,
}

pub struct SessionReg {
    pub session_id: String,
    pub voice_key: [u8; 32],
    pub revision: u64,
    pub participants: HashMap<UserId, CallParticipant>,
}

pub enum Cmd {
    Connect(String),
    EnableInternet,
    Adapter(virtual_net::Command),
    Diagnose,
    CreateChat {
        name: String,
        invitees: Vec<UserId>,
    },
    DeclineInvite {
        chat_id: ChatId,
        token: String,
    },
    AcceptInvite {
        chat_id: ChatId,
        token: String,
    },
    Send {
        chat_id: ChatId,
        body: String,
        reply_to: Option<MessageId>,
        attachments: Vec<AttachmentMeta>,
    },
    EditMsg {
        chat_id: ChatId,
        message_id: MessageId,
        body: String,
    },
    DeleteMsg {
        chat_id: ChatId,
        message_id: MessageId,
    },
    LoadHistory {
        chat_id: ChatId,
        before: Option<i64>,
    },
    Search(String),
    TransferOwner {
        chat_id: ChatId,
        new_owner: UserId,
        version: u64,
    },
    Kick {
        chat_id: ChatId,
        user: UserId,
    },
    Leave(ChatId),
    DeleteChat {
        chat_id: ChatId,
        name: String,
    },
    Rename {
        chat_id: ChatId,
        name: String,
    },
    InviteUser {
        chat_id: ChatId,
        user: UserId,
    },
    FriendRequestAddr(String),
    FriendAccept(UserId),
    FriendDecline(UserId),
    FriendRemove(UserId),
    Block(UserId, bool),
    StartCall(ChatId),
    LeaveCall,
    DesktopConnect(UserId, DesktopMode, Option<String>),
    DesktopDecide(String, Option<DesktopMode>),
    DesktopCancel,
    AskControl,
    DesktopPassword(DesktopMode, String),
    StartScreenCall,
    AcceptScreen,
    DeclineScreen,
    StopScreen,
    SetScreenControl(bool),
    InterruptScreenControl,
    HotkeyUnavailable,
    RestartElevated,
    SendScreenInput(Vec<InputEvent>),
    Clipboard {
        session: String,
        copy: bool,
        sequence: u32,
    },
    SwitchCall(ChatId),
    ToggleMic,
    ToggleDeafen,
    PeerVolume {
        ssrc: u32,
        volume: f32,
    },
    PeerMute {
        ssrc: u32,
        muted: bool,
    },
    AttachFile {
        chat_id: ChatId,
        path: PathBuf,
    },
    Preview {
        chat_id: ChatId,
        meta: AttachmentMeta,
        player: crate::media::Player,
    },
    DownloadFile {
        chat_id: ChatId,
        meta: AttachmentMeta,
        dest: PathBuf,
    },
    MarkRead(ChatId, i64),
    SaveSettings,
    RestartAudio,
    ExportProfile {
        passphrase: String,
        path: PathBuf,
    },
    ImportProfile {
        passphrase: String,
        path: PathBuf,
    },
    BackupDb(PathBuf),
    RestoreDb(PathBuf),
    StartRecord(ChatId),
    StopRecord {
        send_to: Option<ChatId>,
    },
    CancelRecord,
    Shutdown,
}

pub struct Core {
    pub adapter: virtual_net::State,
    pub identity: Arc<Identity>,
    pub storage: Storage,
    pub host: Host,
    pub node: Arc<Node>,
    pub data_dir: PathBuf,
    pub vault_key: [u8; 32],
    pub settings: Settings,
    pub chats: HashMap<ChatId, ChatView>,
    pub tabs: Vec<ChatId>,
    pub active: Option<ChatId>,
    pub friends: Vec<FriendView>,
    pub next_presence: std::time::Instant,
    pub next_profile: std::time::Instant,
    pub discovered: HashMap<String, discovery::SeenPeer>,
    pub call: CallState,
    pub engine: Option<Engine>,
    pub sessions: HashMap<ChatId, SessionReg>,
    pub call_rooms: HashMap<ChatId, CallRoster>,
    pub joining_call: Option<ChatId>,
    pub friend_requests: Vec<ProfileInfo>,
    pub processing_invites: std::collections::HashSet<ChatId>,
    pub invites: Vec<(ChatInfo, String)>,
    pub search: SearchState,
    pub toasts: Vec<Toast>,
    pub transfers: Vec<TransferView>,
    pub devices: Vec<DeviceInfo>,
    /// Фактические порты после авто-подбора свободных (могут отличаться от предпочитаемых).
    pub actual_tcp_port: u16,
    pub actual_voice_port: u16,
    pub rtt: HashMap<UserId, f32>,
    pub addr_book: HashMap<UserId, SocketAddr>,
    pub recorder: Option<Recorder>,
    pub record_started: Option<(ChatId, std::time::Instant)>,
    pub desktop: desktop::State,
    pub clipboard: clipboard::State,
    pub screen_host: Option<ScreenHost>,
    pub screen_view: Option<ScreenView>,
    pub incoming_screen: Option<IncomingScreen>,
    pub pending_screen: Option<PendingScreen>,
    /// Windows отклонила удалённый ввод (UIPI): управление не отзываем,
    /// показываем подсказку и кнопку перезапуска от администратора.
    pub screen_input_blocked: bool,
    pub screen_input_warn_at: Option<std::time::Instant>,
    /// Обход через Tor активен (авто‑fallback или тумблер).
    pub tor_active: bool,
    /// Ctrl+Esc на раздающей стороне: живёт только пока управление разрешено.
    pub ctrl_esc: Option<hotkey::Guard>,
    /// Автоперезапуск звука после отказа устройства: не более 3 попыток за минуту.
    pub audio_restarts: u32,
    pub audio_restart_at: std::time::Instant,
    pub show_settings: bool,
    pub settings_tab: usize,
    pub show_members: bool,
    pub show_left: bool,
    pub exit_dialog: bool,
    pub second_call_dialog: Option<ChatId>,
    pub transfer_dialog: Option<(ChatId, UserId, u64)>,
    pub delete_dialog: Option<ChatId>,
    pub profile_dialog: Option<UserId>,
    pub create_dialog: bool,
    pub connect_dialog: bool,
    pub renaming: Option<ChatId>,
    pub mic_test: bool,
    /// RMS обработанного микрофона в тесте (для индикатора порога гейта).
    pub mic_test_rms: Arc<std::sync::atomic::AtomicU32>,
    pub voice_stats: Vec<audio::PeerStats>,
    pub wake: Option<Arc<dyn Fn() + Send + Sync>>,
    pub cmd_tx: crossbeam_channel::Sender<Cmd>,
    audio_ev_rx: crossbeam_channel::Receiver<AudioEvent>,
    audio_ev_tx: crossbeam_channel::Sender<AudioEvent>,
    last_attempt: HashMap<UserId, std::time::Instant>,
    discovery_tx: tokio::sync::watch::Sender<bool>,
    profile_tx: tokio::sync::watch::Sender<(String, String)>,
    timer_guard: Option<screen::timer::TimerGuard>,
}

impl Core {
    pub fn repaint(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    /// Таймер 1 мс живёт только пока идут медиа-сессии (звонок, запись,
    /// передача файлов, демонстрация экрана); в простое ОС не трогаем.
    pub fn sync_timer(&mut self) {
        let need = self.engine.is_some()
            || self.call.active.is_some()
            || !self.transfers.is_empty()
            || self.recorder.is_some()
            || self.screen_host.is_some()
            || self.screen_view.is_some();
        if need && self.timer_guard.is_none() {
            self.timer_guard = screen::timer::TimerGuard::acquire();
        } else if !need {
            self.timer_guard = None;
        }
    }

    pub fn self_profile(&self) -> ProfileInfo {
        ProfileInfo {
            user_id: self.identity.user_id(),
            login: if self.settings.login.is_empty() {
                format!("Пользователь {}", self.identity.user_id().short())
            } else {
                self.settings.login.clone()
            },
            avatar_b64: self.settings.avatar_b64.clone(),
            status: self.settings.presence(),
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        if kind == ToastKind::Info && !self.settings.notifications {
            return;
        }
        self.repaint();
        self.toasts.push(Toast {
            text: text.into(),
            kind,
            at: std::time::Instant::now(),
        });
        if self.toasts.len() > 8 {
            self.toasts.remove(0);
        }
    }

    pub fn destination(&self, id: UserId) -> network::vlan::Destination {
        let hex = id.to_hex();
        let key = self
            .settings
            .contact_keys
            .get(&hex)
            .and_then(|code| network::overlay::parse_contact_code(code))
            .filter(|key| crypto::user_id_from_public_key(key) == id)
            .or_else(|| self.node.route(id).map(|p| p.public_key));
        let lan = self
            .discovered
            .get(&hex)
            .filter(|p| self.settings.discovery && p.last_seen.elapsed().as_secs() < 12)
            .map(|p| SocketAddr::new(p.addr.ip(), p.tcp_port))
            .or_else(|| self.addr_book.get(&id).copied());
        network::vlan::Destination {
            id,
            lan,
            key,
            relay: self.settings.contact_relays.get(&hex).copied(),
            relay_url: None,
            eps: Vec::new(),
        }
    }

    /// Приглашение с собственным ретранслятором (если задан), чтобы оба узла
    /// шли через достижимый узел без зависимости от публичного DNS/relay.
    pub fn invitation(&self) -> String {
        let link = self.node.invitation();
        let relay = self.settings.relay_url.trim();
        if self.settings.internet && !relay.is_empty() {
            network::vlan::with_relay(link, relay)
        } else {
            link
        }
    }

    fn resolve_virtual(&self, addr: &str) -> Result<(UserId, Option<[u8; 32]>)> {
        let known = std::iter::once(self.identity.user_id())
            .chain(self.friends.iter().map(|f| f.profile.user_id))
            .chain(self.chats.values().map(|chat| chat.host))
            .chain(self.node.connected())
            .chain(
                self.settings
                    .contact_keys
                    .keys()
                    .filter_map(|s| UserId::from_hex(s)),
            );
        network::vlan::resolve(addr, known)
    }

    pub fn peer_contact(&self, user: UserId) -> Option<String> {
        let dest = self.destination(user);
        if self.node.route(user).is_some_and(|p| p.media.is_none()) {
            if let Some(addr) = dest.lan {
                return Some(addr.to_string());
            }
        }
        dest.key
            .map(|key| network::overlay::contact_code(&key))
            .or_else(|| dest.lan.map(|addr| addr.to_string()))
    }

    fn remember_relay(&mut self, peer: UserId, relay: Option<u8>) {
        if let Some(tag) = relay.filter(|tag| *tag < 4) {
            if self.settings.contact_relays.insert(peer.to_hex(), tag) != Some(tag) {
                self.save_settings();
            }
        }
    }

    pub fn remember_contact_key(&mut self, user: UserId) {
        let key = self.node.peers.lock().get(&user).map(|p| p.public_key);
        if let Some(key) = key {
            let id = user.to_hex();
            let code = network::overlay::contact_code(&key);
            if self.settings.contact_keys.get(&id) != Some(&code) {
                self.settings.contact_keys.insert(id, code);
                self.save_settings();
            }
        }
    }

    pub fn persist_invites(&self) {
        if let Ok(value) = serde_json::to_string(&self.invites) {
            if let Err(error) = self.storage.set_setting("pending_chat_invites", &value) {
                tracing::warn!(%error,"не удалось сохранить приглашения");
            }
        }
    }

    pub fn save_settings(&self) {
        let result = (|| -> Result<()> {
            let text = toml::to_string_pretty(&self.settings)?;
            if self.vault_key == [0; 32] {
                // Без мастер-ключа (тесты) — обычный файл.
                let temp = self.data_dir.join("config.toml.tmp");
                std::fs::write(&temp, text)?;
                std::fs::rename(temp, self.data_dir.join("config.toml"))?;
            } else {
                crate::datadir::vault::seal_file(
                    &self.vault_key,
                    &self.data_dir.join("config.enc"),
                    text.as_bytes(),
                )?;
                let _ = std::fs::remove_file(self.data_dir.join("config.toml"));
            }
            Ok(())
        })();
        if let Err(e) = result {
            tracing::error!("Не удалось сохранить настройки: {e}");
        }
    }

    pub fn open_tab(&mut self, chat_id: ChatId) {
        if !self.chats.contains_key(&chat_id) {
            return;
        }
        if !self.tabs.contains(&chat_id) {
            self.tabs.push(chat_id);
            self.tabs
                .sort_by_key(|id| !self.settings.pinned.contains(id));
        }
        self.active = Some(chat_id);
        if let Some(v) = self.chats.get_mut(&chat_id) {
            v.unread = 0;
            v.last_read_seq = v
                .messages
                .iter()
                .map(|m| m.seq)
                .max()
                .unwrap_or(v.last_read_seq);
            let _ = self.cmd_tx.send(Cmd::MarkRead(chat_id, v.last_read_seq));
        }
        self.persist_tabs();
    }

    pub fn close_tab(&mut self, chat_id: ChatId) {
        self.tabs.retain(|c| *c != chat_id);
        if self.active == Some(chat_id) {
            self.active = self.tabs.last().copied();
        }
        self.persist_tabs();
    }

    pub fn persist_tabs(&mut self) {
        self.settings.active_tab = self.active;
        self.settings.open_tabs = self.tabs.iter().map(ToString::to_string).collect();
        let _ = self.cmd_tx.send(Cmd::SaveSettings);
    }

    pub fn is_hosting(&self, chat_id: ChatId) -> bool {
        self.chats
            .get(&chat_id)
            .map(|v| v.host == self.identity.user_id())
            .unwrap_or(false)
    }
}

pub struct Backend {
    pub core: Arc<Mutex<Core>>,
    pub cmd_rx: crossbeam_channel::Receiver<Cmd>,
    pub requests_rx: mpsc::Receiver<IncomingRequest>,
    pub events_rx: mpsc::Receiver<(UserId, Event)>,
    pub disconnects_rx: mpsc::Receiver<UserId>,
    pub seen_rx: mpsc::Receiver<discovery::SeenPeer>,
    pub rt: tokio::runtime::Handle,
}

impl Backend {
    pub fn run(self) {
        let Backend {
            core,
            cmd_rx,
            mut requests_rx,
            mut events_rx,
            mut disconnects_rx,
            mut seen_rx,
            rt,
        } = self;
        let (cmd_fwd_tx, mut cmd_fwd_rx) = mpsc::channel::<Cmd>(256);
        {
            let tx = cmd_fwd_tx;
            std::thread::Builder::new()
                .name("zv-cmd-bridge".into())
                .spawn(move || {
                    while let Ok(cmd) = cmd_rx.recv() {
                        if tx.blocking_send(cmd).is_err() {
                            break;
                        }
                    }
                })
                .unwrap();
        }
        let motion_node = core.lock().node.clone();
        let core_task = core.clone();
        rt.spawn(async move {
            let mut feedback=tokio::time::interval(std::time::Duration::from_millis(150));
            feedback.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                tokio::select! {
                    _=motion_node.motion.notified()=>{
                        let mut c=core_task.lock();
                        if let Some(peer)=c.screen_host.as_ref().and_then(|h|h.controller){
                            if let Some((id,event))=motion_node.route(peer).and_then(|p|p.take_motion()){
                                let _=screen_session::input_received(&mut c,peer,&id,&[event]);
                            }
                        }
                    }
                    Some(req) = requests_rx.recv() => handle_request(&core_task, req).await,
                    Some((from, ev)) = events_rx.recv() => {
                        let mut c = core_task.lock();
                        apply_event(&mut c, from, ev);
                        c.sync_timer();
                        c.repaint();
                    }
                    Some(peer) = disconnects_rx.recv() => {
                        let mut c = core_task.lock();
                        on_disconnect(&mut c, peer);
                        c.repaint();
                    }
                    Some(seen) = seen_rx.recv() => {
                        let mut c = core_task.lock();
                        if c.settings.discovery && seen.tcp_port != 0 && UserId::from_hex(&seen.user_id_hex).is_some(){
                            c.discovered.insert(seen.user_id_hex.clone(), seen);
                        }
                        c.repaint();
                    }
                    Some(cmd) = cmd_fwd_rx.recv() => {
                        if matches!(cmd,Cmd::EnableInternet|Cmd::Connect(_)|Cmd::FriendRequestAddr(_)|Cmd::AcceptInvite{..}|Cmd::DeclineInvite{..}|Cmd::RestartAudio|Cmd::AttachFile{..}|Cmd::DownloadFile{..}|Cmd::Preview{..}|Cmd::StopRecord{..}|Cmd::StartCall(_)|Cmd::SwitchCall(_)|Cmd::DesktopPassword(..)|Cmd::DesktopConnect(..)|Cmd::DesktopDecide(..)|Cmd::AskControl|Cmd::StartScreenCall|Cmd::AcceptScreen|Cmd::DeclineScreen|Cmd::StopScreen){
                            let shared=core_task.clone();
                            tokio::spawn(async move{handle_cmd(&shared,cmd).await; shared.lock().sync_timer();});
                        }else{handle_cmd(&core_task,cmd).await; core_task.lock().sync_timer();}
                    },
                    _ = feedback.tick() => {screen_session::feedback(&core_task.lock());}
                    _ = tick.tick() => {
                        periodic(&core_task);
                    }
                }
            }
        });
        // Аудиособытия обрабатываются отдельным мостом.
        let core2 = core.clone();
        let rt_audio = rt.clone();
        let audio_rx = core.lock().audio_ev_rx.clone();
        std::thread::Builder::new()
            .name("zv-audio-bridge".into())
            .spawn(move || {
                while let Ok(ev) = audio_rx.recv() {
                    let mut c = core2.lock();
                    match ev {
                        AudioEvent::DeviceLost { input } => {
                            c.toast(
                                if input {
                                    "Микрофон отключён — пробую устройство по умолчанию"
                                } else {
                                    "Устройство вывода отключено — пробую по умолчанию"
                                },
                                ToastKind::Error,
                            );
                            // Пропавшее устройство заменяем на стандартное,
                            // иначе автоперезапуск снова откроет мёртвое.
                            if input {
                                c.settings.input_device = None;
                            } else {
                                c.settings.output_device = None;
                            }
                            if let Some(e) = c.engine.take() {
                                e.stop();
                            }
                            if let Some(call) = &mut c.call.active {
                                call.phase = CallPhase::Reconnecting;
                            }
                            schedule_audio_restart(&mut c, &core2, &rt_audio);
                        }
                        AudioEvent::CaptureError(e) => {
                            tracing::warn!(error=%e, "ошибка захвата голоса");
                            c.toast(
                                format!("Микрофон: {e} — перезапускаю звук"),
                                ToastKind::Error,
                            );
                            schedule_audio_restart(&mut c, &core2, &rt_audio);
                        }
                        AudioEvent::RenderError(e) => {
                            tracing::warn!(error=%e, "ошибка вывода голоса");
                            c.toast(format!("Звук: {e} — перезапускаю звук"), ToastKind::Error);
                            schedule_audio_restart(&mut c, &core2, &rt_audio);
                        }
                    }
                    c.repaint();
                }
            })
            .unwrap();
    }
}

/// Поток захвата/вывода WASAPI умирает на любой ошибке устройства; без
/// перезапуска собеседник навсегда перестаёт слышать. Перезапускаем движок
/// в том же созвоне, не более 3 попыток за минуту.
fn schedule_audio_restart(c: &mut Core, core: &Arc<Mutex<Core>>, rt: &tokio::runtime::Handle) {
    if c.call.active.is_none() {
        return;
    }
    let now = std::time::Instant::now();
    if now.duration_since(c.audio_restart_at) > std::time::Duration::from_secs(60) {
        c.audio_restarts = 0;
    }
    if c.audio_restarts >= 3 {
        c.toast(
            "Звук не восстанавливается — выберите устройства в настройках",
            ToastKind::Error,
        );
        return;
    }
    c.audio_restarts += 1;
    c.audio_restart_at = now;
    if let Some(call) = &mut c.call.active {
        call.phase = CallPhase::Reconnecting;
    }
    let core = core.clone();
    rt.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        voice::restart_audio(&core).await;
    });
}

/// Рассылает наш статус подключённым друзьям/участникам, чтобы он
/// отображался на других ПК (периодически и при смене статуса).
fn broadcast_presence(c: &mut Core) {
    let me = c.identity.user_id();
    let status = c.settings.presence();
    let peers: Vec<UserId> = c
        .node
        .connected()
        .into_iter()
        .filter(|id| {
            c.friends.iter().any(|f| f.profile.user_id == *id)
                || c.chats.values().any(|v| {
                    v.info
                        .as_ref()
                        .is_some_and(|i| i.members.iter().any(|m| m.user_id == *id))
                })
        })
        .collect();
    for peer in peers {
        c.node.send_event(
            peer,
            &Event::Presence {
                user_id: me,
                online: true,
                status,
            },
        );
    }
}

/// Применяет свежий профиль собеседника: пользователи, друзья, участники
/// чатов и ростеры звонков (логин/аватар/статус).
fn apply_profile(c: &mut Core, p: protocol::ProfileInfo) {
    let _ = c.host.remember_profile(&p);
    if let Some(f) = c
        .friends
        .iter_mut()
        .find(|f| f.profile.user_id == p.user_id)
    {
        f.profile.login = p.login.clone();
        f.profile.avatar_b64 = p.avatar_b64.clone();
        f.profile.status = p.status;
    }
    for v in c.chats.values_mut() {
        if let Some(info) = &mut v.info {
            for m in info.members.iter_mut().filter(|m| m.user_id == p.user_id) {
                m.login = p.login.clone();
            }
        }
    }
    for room in c.sessions.values_mut() {
        if let Some(part) = room.participants.get_mut(&p.user_id) {
            part.profile.login = p.login.clone();
            part.profile.avatar_b64 = p.avatar_b64.clone();
        }
    }
    for roster in c.call_rooms.values_mut() {
        for part in roster
            .participants
            .iter_mut()
            .filter(|x| x.profile.user_id == p.user_id)
        {
            part.profile.login = p.login.clone();
            part.profile.avatar_b64 = p.avatar_b64.clone();
        }
    }
    if let Some(call) = &mut c.call.active {
        for part in call
            .participants
            .iter_mut()
            .filter(|x| x.profile.user_id == p.user_id)
        {
            part.profile.login = p.login.clone();
            part.profile.avatar_b64 = p.avatar_b64.clone();
        }
    }
}

/// Раз в минуту подтягивает логины/аватарки подключённых собеседников.
fn refresh_profiles(c: &Core, core: &Arc<Mutex<Core>>) {
    let peers: Vec<UserId> = c
        .node
        .connected()
        .into_iter()
        .filter(|id| {
            c.friends.iter().any(|f| f.profile.user_id == *id)
                || c.chats.values().any(|v| {
                    v.info
                        .as_ref()
                        .is_some_and(|i| i.members.iter().any(|m| m.user_id == *id))
                })
        })
        .collect();
    for peer in peers {
        let node = c.node.clone();
        let core = core.clone();
        tokio::spawn(async move {
            if let Ok(ResponseBody::Profile { profile }) = node
                .request(peer, Request::GetProfile, std::time::Duration::from_secs(5))
                .await
            {
                if profile.user_id == peer {
                    let mut g = core.lock();
                    apply_profile(&mut g, profile);
                    g.repaint();
                }
            }
        });
    }
}

/// Сверяет чужие чаты с хостом: если хост больше не хранит чат (удалил) или
/// исключил нас — локальная копия и кэш удаляются автоматически.
fn reconcile_chats(c: &Core, core: &Arc<Mutex<Core>>) {
    let me = c.identity.user_id();
    let refs: Vec<_> = c
        .chats
        .iter()
        .filter(|(_, v)| v.host != me && c.node.is_connected(v.host))
        .map(|(id, v)| (*id, v.host, v.deletion_cursor))
        .collect();
    for (cid, host, after_deletion) in refs {
        let node = c.node.clone();
        let core = core.clone();
        tokio::spawn(async move {
            match node
                .request(
                    host,
                    Request::ChatInfo {
                        chat_id: cid,
                        after_deletion,
                    },
                    std::time::Duration::from_secs(5),
                )
                .await
            {
                Ok(ResponseBody::Chat(info)) => {
                    let mut g = core.lock();
                    if info.chat_id == cid {
                        apply_event(&mut g, host, Event::ChatUpdated { chat: info });
                    }
                    g.repaint();
                }
                Ok(_) => {}
                Err(e) => {
                    let m = e.to_string();
                    if m.contains("не найдено") || m.contains("доступ запрещён")
                    {
                        let mut g = core.lock();
                        g.chats.remove(&cid);
                        g.close_tab(cid);
                        let _ = g.storage.cache_clear(&cid.0.to_string());
                        let _ = client_refs::remove_ref(&g.storage, cid);
                        g.toast("Чат удалён владельцем", ToastKind::Info);
                        g.repaint();
                    }
                }
            }
        });
    }
}

fn periodic(core: &Arc<Mutex<Core>>) {
    let mut c = core.lock();
    c.sync_timer();
    let now0 = std::time::Instant::now();
    if now0 >= c.next_presence {
        c.next_presence = now0 + std::time::Duration::from_secs(5);
        broadcast_presence(&mut c);
    }
    if now0 >= c.next_profile {
        c.next_profile = now0 + std::time::Duration::from_secs(60);
        refresh_profiles(&c, core);
        reconcile_chats(&c, core);
    }
    voice::ensure_voice_routes(&mut c);
    desktop::tick(&mut c);
    clipboard::expire(&mut c);
    virtual_net::refresh(&mut c);
    screen_session::periodic(&mut c);
    let before = (c.discovered.len(), c.toasts.len());
    // истечение обнаружения и уведомлений
    c.discovered
        .retain(|_, s| s.last_seen.elapsed() < std::time::Duration::from_secs(12));
    c.toasts.retain(|t| {
        t.at.elapsed() < std::time::Duration::from_secs(12) || t.kind == ToastKind::IncomingScreen
    });
    if before != (c.discovered.len(), c.toasts.len()) {
        c.repaint();
    }
    let contacts: Vec<_> = c
        .node
        .peers
        .lock()
        .iter()
        .filter(|(id, _)| {
            c.friends.iter().any(|f| f.profile.user_id == **id)
                || c.chats.values().any(|v| v.host == **id)
        })
        .map(|(id, p)| (id.to_hex(), network::overlay::contact_code(&p.public_key)))
        .collect();
    let mut changed = false;
    for (id, code) in contacts {
        if c.settings.contact_keys.get(&id) != Some(&code) {
            c.settings.contact_keys.insert(id, code);
            changed = true;
        }
    }
    if changed {
        c.save_settings();
    }
    // переподключение к известным хостам (не чаще раза в 5 с на узел)
    let now = std::time::Instant::now();
    let mut targets: HashMap<UserId, String> = HashMap::new();
    for v in c.chats.values() {
        if v.host != c.identity.user_id() && !v.available && !v.host_addr.is_empty() {
            targets.insert(v.host, v.host_addr.clone());
        }
    }
    // Discovery is an address hint, never a reason to admit a stranger.
    // Wait until media and file transfers finish before upgrading a live path.
    let idle = c.call.active.is_none()
        && c.screen_host.is_none()
        && c.screen_view.is_none()
        && c.pending_screen.is_none()
        && c.incoming_screen.is_none()
        && !c
            .transfers
            .iter()
            .any(|t| t.error.is_none() && t.progress < 1.);
    for uid in c
        .friends
        .iter()
        .map(|f| f.profile.user_id)
        .chain(c.chats.values().map(|v| v.host))
    {
        if uid == c.identity.user_id() {
            continue;
        }
        let active = c.node.route(uid);
        let upgrade = idle
            && !c.settings.relay_only
            && active.as_ref().is_some_and(|p| p.media.is_some())
            && c.discovered.contains_key(&uid.to_hex());
        if active.is_none() || upgrade {
            targets.entry(uid).or_default();
        }
    }
    let self_profile = c.self_profile();
    let storage = c.storage.clone();
    for (uid, addr) in targets {
        if c.host.is_blocked(uid) || c.node.is_dialing(uid) {
            continue;
        }
        if let Some(t) = c.last_attempt.get(&uid) {
            if now.duration_since(*t) < std::time::Duration::from_secs(5) {
                continue;
            }
        }
        c.last_attempt.insert(uid, now);
        let mut dest = c.destination(uid);
        if dest.key.is_none() {
            dest.key = network::overlay::parse_contact_code(&addr)
                .filter(|k| crypto::user_id_from_public_key(k) == uid);
        }
        dest.lan = dest
            .lan
            .or_else(|| addr.parse::<SocketAddr>().ok().filter(|a| a.port() != 0));
        if c.settings.relay_only && dest.key.is_some() && c.node.overlay_enabled()
            || !idle && c.node.is_connected(uid)
        {
            dest.lan = None;
        }
        if dest.lan.is_none() && dest.key.is_none() && !c.node.is_connected(uid) {
            continue;
        }
        let chats_to_refresh: Vec<ChatId> = c
            .chats
            .iter()
            .filter(|(_, v)| v.host == uid)
            .map(|(k, _)| *k)
            .collect();
        let node = c.node.clone();
        let core2 = core.clone();
        let profile = self_profile.clone();
        let storage = storage.clone();
        tokio::spawn(async move {
            if node.connect_virtual(dest.clone()).await.is_err() {
                return;
            }
            let route = node
                .route(uid)
                .map(|p| {
                    dest.lan
                        .filter(|_| p.media.is_none())
                        .map(|lan| lan.to_string())
                        .unwrap_or_else(|| network::overlay::contact_code(&p.public_key))
                })
                .unwrap_or(addr);
            if let Ok(ResponseBody::Hello {
                relay,
                profile: remote,
                ..
            }) = node
                .request(
                    uid,
                    Request::Hello {
                        relay: node.home_tag(),
                        protocol_version: common::PROTOCOL_VERSION,
                        app_version: common::APP_VERSION.into(),
                        profile,
                    },
                    std::time::Duration::from_secs(5),
                )
                .await
            {
                if remote.user_id == uid {
                    core2.lock().remember_relay(uid, relay);
                }
            }
            for cid in chats_to_refresh {
                let after_deletion = core2
                    .lock()
                    .chats
                    .get(&cid)
                    .map_or(0, |v| v.deletion_cursor);
                let _ = client_refs::upsert_ref(&storage, cid, uid, &route);
                if let Ok(ResponseBody::Chat(info)) = node
                    .request(
                        uid,
                        Request::ChatInfo {
                            chat_id: cid,
                            after_deletion,
                        },
                        std::time::Duration::from_secs(5),
                    )
                    .await
                {
                    {
                        let mut c = core2.lock();
                        apply_event(&mut c, uid, Event::ChatUpdated { chat: info });
                        c.repaint();
                    }
                    load_history_async(&core2, cid, None);
                    // Повтор неподтверждённых операций с тем же ID (идемпотентно).
                    let pending: Vec<PendingOp> = core2
                        .lock()
                        .chats
                        .get(&cid)
                        .map(|v| v.pending.clone())
                        .unwrap_or_default();
                    for p in pending {
                        let res = node
                            .request(p.host, p.request.clone(), std::time::Duration::from_secs(8))
                            .await;
                        if res.is_ok() {
                            let mut c = core2.lock();
                            if let Some(v) = c.chats.get_mut(&cid) {
                                v.pending.retain(|x| x.op_id != p.op_id);
                                if let Request::SendMessage { message_id, .. } = &p.request {
                                    Arc::make_mut(&mut v.statuses)
                                        .insert(*message_id, MsgStatus::Saved);
                                }
                            }
                            c.repaint();
                        }
                    }
                }
            }
        });
    }
    // RTT по защищённому каналу (не используется для оценки задержки речи)
    for peer in c.node.connected() {
        let node = c.node.clone();
        let core2 = core.clone();
        tokio::spawn(async move {
            if let Some(report) = node.probe(peer).await {
                let mut c = core2.lock();
                if report.consecutive == 0 {
                    if let Some(ms) = report.rtt {
                        c.rtt.insert(peer, ms);
                    }
                    if let Some(f) = c.friends.iter_mut().find(|f| f.profile.user_id == peer) {
                        f.online = true;
                    }
                } else {
                    c.rtt.remove(&peer);
                }
            }
        });
    }
}

pub fn build_core(
    data_dir: PathBuf,
    identity: Arc<Identity>,
    storage: Storage,
    settings: Settings,
    vault_key: [u8; 32],
    rt: &tokio::runtime::Runtime,
) -> Result<(Arc<Mutex<Core>>, Backend)> {
    let self_id = identity.user_id();
    let host = Host::new(storage.clone(), data_dir.clone(), self_id).with_vault(vault_key);
    let (events_tx, events_rx) = mpsc::channel(1024);
    let (requests_tx, requests_rx) = mpsc::channel(256);
    let (disconnects_tx, disconnects_rx) = mpsc::channel(64);
    let (seen_tx, seen_rx) = mpsc::channel(256);
    let node = Node::new(identity.clone(), events_tx, requests_tx, disconnects_tx);
    let tcp_port = rt.block_on(node.listen(settings.tcp_port))?;
    let settings = Settings {
        tcp_port,
        ..settings
    };
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (audio_ev_tx, audio_ev_rx) = crossbeam_channel::unbounded();

    host.remember_profile(&ProfileInfo {
        user_id: self_id,
        login: settings.login.clone(),
        avatar_b64: settings.avatar_b64.clone(),
        status: settings.presence(),
    })?;
    let mut chats = HashMap::new();
    for info in host.hosted_chats() {
        let mut v = ChatView::new_ref(self_id, String::new());
        v.info = Some(info.clone());
        v.available = true;
        chats.insert(info.chat_id, v);
    }
    for (cid, host_id, addr) in client_refs::refs(&storage) {
        let mut v = ChatView::new_ref(host_id, addr.clone());
        if let Some(existing) = chats.get(&cid) {
            v = existing.clone();
        }
        chats.insert(cid, v);
    }
    let tabs: Vec<ChatId> = settings
        .open_tabs
        .iter()
        .filter_map(|s| uuid::Uuid::parse_str(s).ok())
        .map(ChatId)
        .filter(|c| chats.contains_key(c))
        .collect();
    let friends: Vec<FriendView> = host
        .friends_list()
        .into_iter()
        .map(|profile| FriendView {
            profile,
            online: false,
        })
        .collect();

    let (profile_tx, profile_rx) =
        tokio::sync::watch::channel((settings.login.clone(), settings.status.clone()));
    let (discovery_tx, discovery_rx) = tokio::sync::watch::channel(settings.discovery);
    rt.spawn(discovery::run(
        self_id.to_hex(),
        tcp_port,
        profile_rx,
        seen_tx,
        discovery_rx,
    ));
    let active = settings
        .active_tab
        .filter(|id| tabs.contains(id))
        .or_else(|| tabs.first().copied());
    let show_left = !settings.hide_chats;
    let show_members = !settings.hide_people;
    let preferred_voice = settings.voice_port;
    let friend_requests = host.incoming_friend_requests();
    let invites = storage
        .setting("pending_chat_invites")
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let core = Arc::new(Mutex::new(Core {
        adapter: Default::default(),
        identity: identity.clone(),
        storage,
        host,
        node,
        data_dir,
        vault_key,
        settings,
        chats,
        active,
        tabs,
        friends,
        next_presence: std::time::Instant::now(),
        next_profile: std::time::Instant::now(),
        discovered: HashMap::new(),
        call: CallState::default(),
        timer_guard: None,
        desktop: Default::default(),
        clipboard: Default::default(),
        screen_host: None,
        screen_view: None,
        incoming_screen: None,
        pending_screen: None,
        screen_input_blocked: false,
        screen_input_warn_at: None,
        tor_active: false,
        ctrl_esc: None,
        audio_restarts: 0,
        audio_restart_at: std::time::Instant::now(),
        engine: None,
        sessions: HashMap::new(),
        call_rooms: HashMap::new(),
        joining_call: None,
        friend_requests,
        processing_invites: Default::default(),
        invites,
        search: SearchState::default(),
        toasts: vec![],
        transfers: vec![],
        devices: vec![],
        actual_tcp_port: tcp_port,
        actual_voice_port: preferred_voice,
        rtt: HashMap::new(),
        addr_book: HashMap::new(),
        recorder: None,
        record_started: None,
        show_settings: false,
        settings_tab: 0,
        show_members,
        show_left,
        exit_dialog: false,
        second_call_dialog: None,
        transfer_dialog: None,
        delete_dialog: None,
        profile_dialog: None,
        create_dialog: false,
        connect_dialog: false,
        renaming: None,
        mic_test: false,
        mic_test_rms: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        voice_stats: vec![],
        wake: None,
        cmd_tx,
        audio_ev_rx,
        audio_ev_tx: audio_ev_tx.clone(),
        last_attempt: HashMap::new(),
        profile_tx,
        discovery_tx,
    }));
    {
        let c = core.lock();
        for &cid in &c.tabs {
            let _ = c.cmd_tx.send(Cmd::LoadHistory {
                chat_id: cid,
                before: None,
            });
        }
    }
    let backend = Backend {
        core: core.clone(),
        cmd_rx,
        requests_rx,
        events_rx,
        disconnects_rx,
        seen_rx,
        rt: rt.handle().clone(),
    };
    Ok((core, backend))
}

#[cfg(test)]
pub(crate) mod tests;
