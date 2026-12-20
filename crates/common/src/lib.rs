use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROTOCOL_VERSION: u32 = 4;
pub const APP_NAME: &str = "ZVONOK";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Стабильный идентификатор пользователя: отпечаток публичного ключа ed25519.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UserId(pub [u8; 32]);

impl UserId {
    pub fn to_hex(self) -> String {
        let mut s = String::with_capacity(64);
        for b in self.0 {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }
    pub fn from_hex(s: &str) -> Option<Self> {
        if !s.is_ascii() || s.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(UserId(out))
    }
    pub fn short(self) -> String {
        self.to_hex()[..8].to_string()
    }
}

impl std::fmt::Debug for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "User({})", self.short())
    }
}
impl std::fmt::Display for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct ChatId(pub Uuid);

impl ChatId {
    pub fn new() -> Self {
        ChatId(Uuid::new_v4())
    }
}
impl Default for ChatId {
    fn default() -> Self {
        Self::new()
    }
}
impl std::fmt::Display for ChatId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct MessageId(pub Uuid);

impl MessageId {
    pub fn new() -> Self {
        MessageId(Uuid::new_v4())
    }
}
impl Default for MessageId {
    fn default() -> Self {
        Self::new()
    }
}

/// Идемпотентный идентификатор операции (повтор с тем же ID не создаёт дубликат).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct OpId(pub Uuid);

impl OpId {
    pub fn new() -> Self {
        OpId(Uuid::new_v4())
    }
}
impl Default for OpId {
    fn default() -> Self {
        Self::new()
    }
}

pub fn now_utc_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("доступ запрещён")]
    Forbidden,
    #[error("не найдено")]
    NotFound,
    #[error("конфликт версий")]
    VersionConflict,
    #[error("недопустимые данные: {0}")]
    Invalid(String),
    #[error("хост недоступен")]
    HostUnavailable,
    #[error("внутренняя ошибка: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Лимиты протокола (проверяются на хосте).
pub mod limits {
    pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
    pub const MAX_CHAT_NAME_CHARS: usize = 80;
    pub const MAX_LOGIN_CHARS: usize = 40;
    pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
    pub const HISTORY_PAGE: usize = 50;
    pub const MAX_ATTACHMENT_BYTES: u64 = 512 * 1024 * 1024;
    pub const FILE_CHUNK_BYTES: usize = 64 * 1024;
    pub const MAX_MEMBERS: usize = 32;
}
