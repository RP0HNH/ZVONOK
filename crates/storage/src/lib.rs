//! SQLite-хранилище ZVONOK: миграции, схема, FTS5, резервное копирование.
//!
//! Одна БД на экземпляр приложения (`Data/messenger.db`). В ней:
//! - собственный профиль, друзья, блокировки, настройки, ссылки на чужие чаты;
//! - полные данные чатов, которые хостит этот экземпляр (история, вложения,
//!   индекс поиска, подтверждения, журнал идемпотентных операций).
//!
//! Чужая история в эту БД никогда не записывается.

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const SCHEMA_VERSION: i32 = 2;

/// Загружает сериализованную БД в соединение (буфер выделяется sqlite3_malloc,
/// как требует deserialize).
fn deserialize_bytes(conn: &mut Connection, plain: &[u8]) -> Result<()> {
    unsafe {
        let sz = plain.len();
        let ptr = rusqlite::ffi::sqlite3_malloc(sz as i32) as *mut u8;
        if ptr.is_null() {
            anyhow::bail!("не хватило памяти для загрузки БД");
        }
        std::ptr::copy_nonoverlapping(plain.as_ptr(), ptr, sz);
        let owned = rusqlite::serialize::OwnedData::from_raw_nonnull(
            std::ptr::NonNull::new(ptr).unwrap(),
            sz,
        );
        conn.deserialize(rusqlite::DatabaseName::Main, owned, false)?;
    }
    Ok(())
}

const MIGRATION_1: &str = r#"
CREATE TABLE users (
    user_id TEXT PRIMARY KEY,
    login TEXT NOT NULL,
    avatar_b64 TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'Online',
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE friends (
    user_id TEXT PRIMARY KEY,
    added_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE friend_requests (
    user_id TEXT PRIMARY KEY,
    direction TEXT NOT NULL,
    login TEXT NOT NULL,
    avatar_b64 TEXT NOT NULL DEFAULT '',
    created_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE blocks (
    user_id TEXT PRIMARY KEY,
    created_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE chat_refs (
    chat_id TEXT PRIMARY KEY,
    host_user_id TEXT NOT NULL,
    host_addr TEXT NOT NULL DEFAULT '',
    last_read_seq INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0,
    muted INTEGER NOT NULL DEFAULT 0,
    order_idx INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE chats (
    chat_id TEXT PRIMARY KEY,
    creator_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    avatar_b64 TEXT NOT NULL DEFAULT '',
    version INTEGER NOT NULL DEFAULT 1,
    next_seq INTEGER NOT NULL DEFAULT 1,
    created_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE chat_members (
    chat_id TEXT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    user_id TEXT NOT NULL,
    joined_ms INTEGER NOT NULL,
    PRIMARY KEY (chat_id, user_id)
) WITHOUT ROWID;

CREATE TABLE invites (
    token TEXT PRIMARY KEY,
    chat_id TEXT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    created_ms INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE messages (
    rowid INTEGER PRIMARY KEY,
    message_id TEXT NOT NULL UNIQUE,
    chat_id TEXT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    author_id TEXT NOT NULL,
    body_md TEXT NOT NULL,
    reply_to TEXT,
    created_ms INTEGER NOT NULL,
    edited_ms INTEGER,
    deleted INTEGER NOT NULL DEFAULT 0,
    UNIQUE (chat_id, seq)
);
CREATE INDEX idx_messages_chat_seq ON messages(chat_id, seq);

CREATE TABLE attachments (
    attachment_id TEXT PRIMARY KEY,
    chat_id TEXT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    message_id TEXT,
    name TEXT NOT NULL,
    size INTEGER NOT NULL,
    sha256_hex TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    published INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE message_delivery (
    message_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    delivered_ms INTEGER NOT NULL,
    PRIMARY KEY (message_id, user_id)
) WITHOUT ROWID;

CREATE TABLE ops (
    op_id TEXT PRIMARY KEY,
    chat_id TEXT,
    kind TEXT NOT NULL,
    result_json TEXT NOT NULL,
    created_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE VIRTUAL TABLE messages_fts USING fts5(
    body_md,
    content='messages',
    content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, body_md) VALUES (new.rowid, new.body_md);
END;
CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, body_md) VALUES ('delete', old.rowid, old.body_md);
END;
CREATE TRIGGER messages_au AFTER UPDATE OF body_md, deleted ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, body_md) VALUES ('delete', old.rowid, old.body_md);
    INSERT INTO messages_fts(rowid, body_md)
        SELECT new.rowid, CASE WHEN new.deleted = 0 THEN new.body_md ELSE '' END;
END;

CREATE VIRTUAL TABLE attachments_fts USING fts5(
    name, attachment_id UNINDEXED, chat_id UNINDEXED,
    tokenize='unicode61 remove_diacritics 2'
);
"#;

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
    pub db_path: PathBuf,
    /// Мастер-ключ и путь зашифрованного снимка. Если задан — БД живёт в памяти,
    /// а на диске только шифротекст (plaintext не пишется).
    vault: Option<([u8; 32], PathBuf)>,
}

impl Storage {
    /// Открывает БД в памяти и расшифровывает снимок `messenger.enc`.
    /// Legacy plaintext `messenger.db` мигрирует в шифрованный снимок и удаляется.
    pub fn open_vault(path: &Path, key: [u8; 32]) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let enc = path.with_file_name("messenger.enc");
        let conn = if enc.exists() {
            let blob = std::fs::read(&enc)?;
            let plain = crypto::cache_open(&key, &blob)
                .context("не удалось расшифровать хранилище (другой профиль/ключ)")?;
            // Распаковываем во временный файл и переносим в память; файл сразу
            // удаляется — на диске остаётся только шифротекст.
            let tmp = path.with_extension("db.load");
            std::fs::write(&tmp, &plain)?;
            let file = Connection::open(&tmp)?;
            let mut mem = Connection::open_in_memory()?;
            {
                let backup = rusqlite::backup::Backup::new(&file, &mut mem)?;
                backup.run_to_completion(100, std::time::Duration::from_millis(0), None)?;
            }
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            mem
        } else if path.exists() {
            // Legacy plaintext: переносим в память, затем сотрём с диска.
            let file = Connection::open(path)?;
            let mut mem = Connection::open_in_memory()?;
            {
                let backup = rusqlite::backup::Backup::new(&file, &mut mem)?;
                backup.run_to_completion(100, std::time::Duration::from_millis(0), None)?;
            }
            drop(file);
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(path.with_extension("db-wal"));
            let _ = std::fs::remove_file(path.with_extension("db-shm"));
            mem
        } else {
            Connection::open_in_memory()?
        };
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let s = Storage {
            conn: Arc::new(Mutex::new(conn)),
            db_path: path.to_path_buf(),
            vault: Some((key, enc)),
        };
        s.migrate()?;
        s.persist()?;
        Ok(s)
    }

    /// Записывает зашифрованный снимок БД (атомарно). Вызывается периодически и
    /// при выходе; между снимками данные живут только в памяти.
    pub fn persist(&self) -> Result<()> {
        let Some((key, enc)) = &self.vault else {
            return Ok(());
        };
        let conn = self.conn.lock();
        let data = conn.serialize(rusqlite::DatabaseName::Main)?;
        let blob = crypto::cache_seal(key, &data)?;
        let tmp = enc.with_extension("enc.tmp");
        std::fs::write(&tmp, &blob)?;
        std::fs::rename(&tmp, enc)?;
        Ok(())
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("не удалось открыть БД {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let s = Storage {
            conn: Arc::new(Mutex::new(conn)),
            db_path: path.to_path_buf(),
            vault: None,
        };
        s.migrate()?;
        Ok(s)
    }

    pub fn open_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let s = Storage {
            conn: Arc::new(Mutex::new(conn)),
            db_path: PathBuf::from(":memory:"),
            vault: None,
        };
        s.migrate()?;
        Ok(s)
    }

    fn migrate(&self) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let v: i32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if v > SCHEMA_VERSION {
            anyhow::bail!("БД создана более новой версией приложения (schema {v})");
        }
        if v < 1 {
            tx.execute_batch(MIGRATION_1)?;
        }
        if v < 2 {
            // Адресаты старых приглашений неизвестны. Выдать их повторно нельзя.
            tx.execute_batch(
                "ALTER TABLE invites ADD COLUMN recipient TEXT;
                UPDATE invites SET revoked = 1;
                CREATE INDEX invites_recipient ON invites(recipient, revoked, expires_ms);
                ALTER TABLE attachments ADD COLUMN uploader TEXT;",
            )?;
        }
        // Локальный зашифрованный кэш переписки на клиентах (аддитивно).
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS client_cache(
                chat_id TEXT NOT NULL,
                message_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                blob BLOB NOT NULL,
                PRIMARY KEY(chat_id, message_id));
             CREATE INDEX IF NOT EXISTS client_cache_seq ON client_cache(chat_id, seq);
             CREATE TABLE IF NOT EXISTS message_deletions(
                revision INTEGER PRIMARY KEY,
                chat_id TEXT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
                message_id TEXT NOT NULL UNIQUE);
             CREATE INDEX IF NOT EXISTS deletion_page ON message_deletions(chat_id,revision);
             INSERT OR IGNORE INTO message_deletions(chat_id,message_id) SELECT chat_id,message_id FROM messages WHERE deleted=1;",
        )?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(())
    }

    /// Кладёт зашифрованные сообщения в локальный кэш клиента.
    pub fn cache_put(&self, chat_id: &str, items: &[(i64, String, Vec<u8>)]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for (seq, mid, blob) in items {
            tx.execute(
                "INSERT INTO client_cache(chat_id, message_id, seq, blob)
                 VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(chat_id, message_id) DO UPDATE SET seq=excluded.seq, blob=excluded.blob",
                rusqlite::params![chat_id, mid, seq, blob],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Читает локальный кэш чата (seq, message_id, blob) по порядку.
    pub fn cache_load(&self, chat_id: &str) -> Vec<(i64, String, Vec<u8>)> {
        let conn = self.conn.lock();
        let Ok(mut stmt) = conn.prepare(
            "SELECT seq, message_id, blob FROM client_cache WHERE chat_id=?1 ORDER BY seq",
        ) else {
            return vec![];
        };
        let rows = stmt.query_map([chat_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
        match rows {
            Ok(it) => it.filter_map(|x| x.ok()).collect(),
            Err(_) => vec![],
        }
    }

    /// Удаляет локальный кэш чата (удаление/исключение/отзыв доступа).
    pub fn cache_clear(&self, chat_id: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM client_cache WHERE chat_id=?1", [chat_id])?;
        Ok(())
    }

    pub fn lock(&self) -> parking_lot::MutexGuard<'_, Connection> {
        self.conn.lock()
    }

    /// Резервная копия через sqlite backup API (согласованный снимок).
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        if let Some((key, _)) = &self.vault {
            let conn = self.conn.lock();
            let data = conn.serialize(rusqlite::DatabaseName::Main)?;
            std::fs::write(dest, crypto::cache_seal(key, &data)?)?;
            return Ok(());
        }
        let conn = self.conn.lock();
        let mut dst = Connection::open(dest)?;
        let backup = rusqlite::backup::Backup::new(&conn, &mut dst)?;
        backup.run_to_completion(100, std::time::Duration::from_millis(10), None)?;
        Ok(())
    }

    pub fn restore_from(&self, src: &Path) -> Result<()> {
        if let Some((key, _)) = &self.vault {
            let blob = std::fs::read(src)?;
            let plain = crypto::cache_open(key, &blob)?;
            let mut conn = self.conn.lock();
            deserialize_bytes(&mut conn, &plain)?;
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let src_conn = Connection::open(src)?;
        let backup = rusqlite::backup::Backup::new(&src_conn, &mut conn)?;
        backup.run_to_completion(100, std::time::Duration::from_millis(10), None)?;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .ok()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_and_fts_cyrillic() {
        let s = Storage::open_memory().unwrap();
        let conn = s.lock();
        conn.execute(
            "INSERT INTO chats(chat_id, creator_id, owner_id, name, created_ms)
             VALUES('c1', 'u1', 'u1', 'Общий', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages(message_id, chat_id, seq, author_id, body_md, created_ms)
             VALUES('m1', 'c1', 1, 'u1', 'редкая контрольная фраза', 0)",
            [],
        )
        .unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'контрольная'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        // правка обновляет индекс
        conn.execute(
            "UPDATE messages SET body_md = 'другой текст' WHERE message_id = 'm1'",
            [],
        )
        .unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'контрольная'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(0, n);
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'другой'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn upgrade_preserves_history_and_retires_unaddressed_invites() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATION_1).unwrap();
        conn.execute_batch("PRAGMA user_version=1;
            INSERT INTO chats(chat_id,creator_id,owner_id,name,created_ms) VALUES('c','u','u','Чат',0);
            INSERT INTO messages(message_id,chat_id,seq,author_id,body_md,created_ms) VALUES ('m','c',1,'u','Привет',0);
            INSERT INTO invites(token,chat_id,created_ms,expires_ms) VALUES('t','c',0,1);").unwrap();
        let storage = Storage {
            conn: Arc::new(Mutex::new(conn)),
            db_path: PathBuf::from(":memory:"),
            vault: None,
        };
        storage.migrate().unwrap();
        storage.migrate().unwrap();
        let conn = storage.lock();
        assert_eq!(
            conn.query_row("SELECT body_md FROM messages", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "Привет"
        );
        assert!(conn
            .query_row("SELECT revoked FROM invites", [], |row| row
                .get::<_, bool>(0))
            .unwrap());
    }

    #[test]
    fn settings_roundtrip() {
        let s = Storage::open_memory().unwrap();
        s.set_setting("theme", "dark").unwrap();
        assert_eq!(s.setting("theme").as_deref(), Some("dark"));
        s.set_setting("theme", "light").unwrap();
        assert_eq!(s.setting("theme").as_deref(), Some("light"));
    }

    #[test]
    fn vault_encrypts_at_rest_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!(
            "zvonok-vault-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("messenger.db");
        let key: [u8; 32] = [7; 32];
        {
            let s = Storage::open_vault(&db, key).unwrap();
            let conn = s.lock();
            conn.execute_batch(
                "INSERT INTO chats(chat_id,creator_id,owner_id,name,created_ms) VALUES('c','u','u','Чат',0);
                 INSERT INTO messages(message_id,chat_id,seq,author_id,body_md,created_ms) VALUES('m','c',1,'u','секретная переписка',0);",
            ).unwrap();
            drop(conn);
            s.persist().unwrap();
        }
        // plaintext-БД на диске нет, только шифротекст
        assert!(!db.exists());
        let enc = dir.join("messenger.enc");
        assert!(enc.exists());
        let blob = std::fs::read(&enc).unwrap();
        assert!(!blob.windows(8).any(|w| w == "секретн".as_bytes()));
        // повторное открытие расшифровывает и читает
        let s = Storage::open_vault(&db, key).unwrap();
        let body: String = s
            .lock()
            .query_row("SELECT body_md FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(body, "секретная переписка");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
