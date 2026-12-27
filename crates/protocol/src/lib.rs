//! Протокол ZVONOK v4.
//!
//! Надёжный канал команд: TCP + Noise_XX (snow), поверх — кадры JSON с префиксом
//! длины (u32 LE, максимум `limits::MAX_FRAME_BYTES`). Каждый запрос несёт
//! `req_id`; ответ повторяет его. Повтор запроса с тем же `op_id` идемпотентен.
//! Идентификатор отправителя определяется аутентифицированной сессией (статический
//! ключ Noise), а не полями сообщения.
//!
//! Голос: UDP, кадр `VoicePacket` (бинарный), шифрование XChaCha20Poly1305
//! ключом сессии звонка, распространяемым хостом по защищённому каналу.

use common::{ChatId, MessageId, OpId, UserId};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub user_id: UserId,
    pub login: String,
    /// PNG-аватар, base64; пусто — нет аватара.
    pub avatar_b64: String,
    pub status: PresenceStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PresenceStatus {
    Online,
    DoNotDisturb,
    Invisible,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatInfo {
    pub chat_id: ChatId,
    pub creator_id: UserId,
    pub owner_id: UserId,
    pub name: String,
    pub avatar_b64: String,
    pub version: u64,
    pub members: Vec<MemberInfo>,
    /// Адрес хоста этого чата (для клиента).
    pub host_user_id: UserId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deletions: Vec<(i64, MessageId)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemberInfo {
    pub user_id: UserId,
    pub login: String,
    pub role: Role,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Owner,
    Member,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub message_id: MessageId,
    pub chat_id: ChatId,
    pub seq: i64,
    pub author_id: UserId,
    pub author_login: String,
    pub body_md: String,
    pub reply_to: Option<MessageId>,
    pub created_utc_ms: i64,
    pub edited_utc_ms: Option<i64>,
    pub attachments: Vec<AttachmentMeta>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub attachment_id: String,
    pub name: String,
    pub size: u64,
    pub sha256_hex: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchHit {
    pub chat_id: ChatId,
    pub chat_name: String,
    pub message_id: MessageId,
    pub seq: i64,
    pub author_login: String,
    pub snippet: String,
    pub kind: HitKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HitKind {
    Message,
    FileName,
    Chat,
    User,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum DesktopMode {
    View,
    Mouse,
    Full,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DesktopSecret(pub String);
impl std::fmt::Debug for DesktopSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Only the owner of the source resolves paths. Peers see basenames and sizes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ClipMeta {
    Bitmap(u64),
    Text(u64),
    Files(Vec<(String, u64)>),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ClipOp {
    Copy,
    Read(u64),
    Begin(ClipMeta),
    Write { offset: u64, bytes: String },
    Finish,
    Cancel,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum NetworkAction {
    Invite { name: String, ip: [u8; 4] },
    Ready { host: u8 },
    Leave,
}

/// Запрос клиента к хосту (или к равному узлу для друзей/звонков).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Request {
    VirtualNetwork {
        id: [u8; 16],
        action: NetworkAction,
    },
    Hello {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<u8>,
        protocol_version: u32,
        app_version: String,
        profile: ProfileInfo,
    },
    CreateChat {
        op_id: OpId,
        chat_id: ChatId,
        name: String,
        invitees: Vec<UserId>,
    },
    AcceptInvite {
        chat_id: ChatId,
        token: String,
    },
    DeclineInvite {
        chat_id: ChatId,
        token: String,
    },
    SendMessage {
        op_id: OpId,
        chat_id: ChatId,
        message_id: MessageId,
        body_md: String,
        reply_to: Option<MessageId>,
        attachments: Vec<AttachmentMeta>,
    },
    EditMessage {
        op_id: OpId,
        chat_id: ChatId,
        message_id: MessageId,
        body_md: String,
    },
    DeleteMessage {
        op_id: OpId,
        chat_id: ChatId,
        message_id: MessageId,
    },
    History {
        chat_id: ChatId,
        before_seq: Option<i64>,
        limit: usize,
    },
    ChatInfo {
        chat_id: ChatId,
        #[serde(default)]
        after_deletion: i64,
    },
    Search {
        query: String,
        chat_id: Option<ChatId>,
    },
    TransferOwner {
        op_id: OpId,
        chat_id: ChatId,
        new_owner: UserId,
        expected_version: u64,
    },
    Kick {
        op_id: OpId,
        chat_id: ChatId,
        user_id: UserId,
    },
    LeaveChat {
        chat_id: ChatId,
    },
    DeleteChat {
        op_id: OpId,
        chat_id: ChatId,
        confirm_name: String,
    },
    RenameChat {
        op_id: OpId,
        chat_id: ChatId,
        name: String,
    },
    InviteToChat {
        chat_id: ChatId,
        user_id: UserId,
    },
    FriendRequest {
        profile: ProfileInfo,
    },
    FriendResponse {
        accept: bool,
    },
    FriendRemove,
    Block {
        blocked: bool,
    },
    /// Начало загрузки вложения на хост.
    FileBegin {
        chat_id: ChatId,
        attachment_id: String,
        name: String,
        size: u64,
        sha256_hex: String,
    },
    FileChunk {
        attachment_id: String,
        offset: u64,
        data_b64: String,
    },
    FileEnd {
        attachment_id: String,
    },
    FileGet {
        chat_id: ChatId,
        attachment_id: String,
        offset: u64,
    },
    /// The chat host starts or joins the single live room for this chat.
    CallJoin {
        chat_id: ChatId,
        expected_session: Option<String>,
        udp_port: u16,
        tcp_port: u16,
    },
    CallLeave {
        chat_id: ChatId,
        session_id: String,
    },
    /// Демонстрация экрана: предложение посмотреть рабочий стол.
    DesktopRequest {
        id: String,
        mode: DesktopMode,
        password: Option<DesktopSecret>,
    },
    DesktopCancel {
        id: String,
    },
    AskControl {
        session_id: String,
    },
    ScreenOffer {
        #[serde(default)]
        hevc: bool,
        session_id: String,
        udp_port: u16,
        width: u32,
        height: u32,
        fps: u32,
        key_b64: String,
    },
    ScreenAnswer {
        #[serde(default)]
        sound: bool,
        #[serde(default)]
        hevc: bool,
        session_id: String,
        accept: bool,
        udp_port: u16,
    },
    ScreenStop {
        session_id: String,
    },
    ScreenKeyframe {
        session_id: String,
    },
    /// Разрешение зрителю управлять мышью и клавиатурой (решает хозяин).
    ScreenControl {
        #[serde(default)]
        motion: bool,
        session_id: String,
        allow: bool,
        #[serde(default)]
        mouse_only: bool,
    },
    ScreenClipboard {
        session_id: String,
        transfer: String,
        op: ClipOp,
    },
    ScreenInput {
        session_id: String,
        events: Vec<InputEvent>,
    },
    /// Лёгкий запрос текущего профиля (логин/аватар/статус) без побочных эффектов.
    GetProfile,
    Ping,
}

/// События удалённого ввода; координаты мыши нормализованы в 0..1 по кадру.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum InputEvent {
    MouseMove { x: f32, y: f32 },
    MouseButton { button: u8, down: bool },
    Wheel { dx: i32, dy: i32 },
    Key { vk: u16, down: bool },
    Unicode { unit: u16 },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub req_id: u64,
    pub request: Request,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub req_id: u64,
    pub result: Result<ResponseBody, ProtoError>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProtoError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    Forbidden,
    NotFound,
    VersionConflict,
    Invalid,
    IncompatibleVersion,
    RateLimited,
    Internal,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ResponseBody {
    Clipboard(ClipMeta),
    ClipboardData(String),
    Hello {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<u8>,
        protocol_version: u32,
        profile: ProfileInfo,
    },
    Chat(ChatInfo),
    CallJoined {
        voice_key: [u8; 32],
        roster: CallRoster,
    },
    Accepted,
    MessageSaved {
        message: Message,
    },
    History {
        messages: Vec<Message>,
        has_more: bool,
    },
    Search {
        hits: Vec<SearchHit>,
    },
    FileBegin {
        accepted: bool,
    },
    FileChunkAck {
        next_offset: u64,
    },
    FilePublished {
        meta: AttachmentMeta,
    },
    FileData {
        data_b64: String,
        total_size: u64,
        done: bool,
    },
    Pong {
        host_time_utc_ms: i64,
    },
    Profile {
        profile: ProfileInfo,
    },
}

/// События хоста/узла, рассылаемые подключённым клиентам без запроса.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    NewMessage {
        message: Message,
    },
    MessageEdited {
        chat_id: ChatId,
        message_id: MessageId,
        body_md: String,
        edited_utc_ms: i64,
    },
    MessageDeleted {
        chat_id: ChatId,
        message_id: MessageId,
    },
    ChatUpdated {
        chat: ChatInfo,
    },
    ChatDeleted {
        chat_id: ChatId,
    },
    Kicked {
        chat_id: ChatId,
    },
    ChatInvite {
        chat: ChatInfo,
        token: String,
    },
    FriendRequest {
        profile: ProfileInfo,
    },
    FriendAccepted {
        profile: ProfileInfo,
    },
    Presence {
        user_id: UserId,
        online: bool,
        status: PresenceStatus,
    },
    CallParticipants {
        chat_id: ChatId,
        roster: CallRoster,
    },
    CallEnded {
        chat_id: ChatId,
        session_id: String,
    },
    DeliveryReceipt {
        chat_id: ChatId,
        message_id: MessageId,
        delivered_to: Vec<UserId>,
    },
    ScreenStopped {
        session_id: String,
    },
    HostShuttingDown {
        chat_ids: Vec<ChatId>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallParticipant {
    pub profile: ProfileInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_key: Option<[u8; 32]>,
    pub address: Option<std::net::SocketAddr>,
    pub udp_port: u16,
    pub mic_muted: bool,
    pub speaking: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallRoster {
    pub session_id: String,
    pub revision: u64,
    pub participants: Vec<CallParticipant>,
}

/// ZV2: 16 байт AAD, 24 байта XNonce и шифротекст с тегом.
/// timestamp — номер отправленного кадра с начала сессии, seq — младшие 16 бит.
pub const VOICE_MAGIC: [u8; 3] = *b"ZV2";

#[derive(Clone, Copy, Debug)]
pub struct VoiceHeader {
    pub ssrc: u32,
    pub seq: u16,
    pub timestamp: u32,
    pub flags: u8,
}

impl VoiceHeader {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(&VOICE_MAGIC);
        out.push(self.flags);
        out.extend_from_slice(&self.ssrc.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.timestamp.to_le_bytes());
        out.extend_from_slice(&[0u8; 2]);
    }
    pub fn decode(buf: &[u8]) -> Option<(VoiceHeader, &[u8])> {
        if buf.len() < 16 || buf[..3] != VOICE_MAGIC {
            return None;
        }
        Some((
            VoiceHeader {
                flags: buf[3],
                ssrc: u32::from_le_bytes(buf[4..8].try_into().ok()?),
                seq: u16::from_le_bytes(buf[8..10].try_into().ok()?),
                timestamp: u32::from_le_bytes(buf[10..14].try_into().ok()?),
            },
            &buf[16..],
        ))
    }
}

pub fn encode_frame(value: &impl Serialize) -> serde_json::Result<Vec<u8>> {
    let body = serde_json::to_vec(value)?;
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}
