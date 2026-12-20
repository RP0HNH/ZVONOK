//! Идентичность и защищённые каналы ZVONOK.
//!
//! - Личность: ed25519 (ключ подписи). `UserId` = SHA-256 публичного ключа.
//! - Надёжный канал: Noise_XX_25519_ChaChaPoly_SHA256 через библиотеку `snow`
//!   (готовый протокол, собственная криптография не разрабатывается).
//!   После рукопожатия стороны подписывают хеш рукопожатия ключом ed25519,
//!   связывая личность с каналом; смена ключа трактуется как новая личность.
//! - Голос UDP: XChaCha20Poly1305, ключ сессии звонка (32 случайных байта),
//!   распространяется только по защищённому каналу.
//! - Экспорт профиля: Argon2id(passphrase) -> ключ ChaCha20Poly1305.

use anyhow::{anyhow, bail, Context, Result};
use chacha20poly1305::{
    aead::{Aead, AeadCore, KeyInit, Payload},
    ChaCha20Poly1305, Key, Nonce, XChaCha20Poly1305, XNonce,
};
use common::UserId;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use std::path::Path;

pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_SHA256";

/// Локальный ключ кэша переписки: детерминирован от ключа подписи, поэтому
/// расшифровать кэш может только этот ПК/профиль.
pub fn cache_key(signing: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"zvonok-client-cache-v1");
    h.update(signing);
    h.finalize().into()
}

/// Шифрует blob для локального кэша (nonceprepend).
pub fn cache_seal(key: &[u8; 32], plain: &[u8]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ct = cipher
        .encrypt(&nonce, plain)
        .map_err(|_| anyhow!("ошибка шифрования кэша"))?;
    let mut out = Vec::with_capacity(24 + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Расшифровывает blob локального кэша.
pub fn cache_open(key: &[u8; 32], blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() < 24 + 16 {
        bail!("повреждённый кэш");
    }
    let (nonce, ct) = blob.split_at(24);
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    cipher
        .decrypt(XNonce::from_slice(nonce), ct)
        .map_err(|_| anyhow!("кэш не расшифровывается"))
}

#[derive(Clone)]
pub struct Identity {
    signing: SigningKey,
    pub noise_static: [u8; 32],
}

#[derive(serde::Serialize, serde::Deserialize)]
struct IdentityFile {
    signing_key_hex: String,
    noise_static_hex: String,
}

impl Identity {
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("identity.toml");
        if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            let f: IdentityFile = toml::from_str(&text)?;
            let sk_bytes = hex::decode(f.signing_key_hex)?;
            let sk: [u8; 32] = sk_bytes
                .try_into()
                .map_err(|_| anyhow!("повреждённый ключ подписи"))?;
            let ns_bytes = hex::decode(f.noise_static_hex)?;
            let ns: [u8; 32] = ns_bytes
                .try_into()
                .map_err(|_| anyhow!("повреждённый статический ключ Noise"))?;
            Ok(Identity {
                signing: SigningKey::from_bytes(&sk),
                noise_static: ns,
            })
        } else {
            let signing = SigningKey::generate(&mut OsRng);
            let mut ns = [0u8; 32];
            use rand::RngCore;
            OsRng.fill_bytes(&mut ns);
            let id = Identity {
                signing,
                noise_static: ns,
            };
            let f = IdentityFile {
                signing_key_hex: hex::encode(id.signing.to_bytes()),
                noise_static_hex: hex::encode(id.noise_static),
            };
            std::fs::write(&path, toml::to_string_pretty(&f)?)?;
            Ok(id)
        }
    }

    pub fn public_key(&self) -> VerifyingKey {
        self.signing.verifying_key()
    }

    /// Сохраняет ключи в каталог профиля (используется при импорте).
    pub fn save_to(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let f = IdentityFile {
            signing_key_hex: hex::encode(self.signing.to_bytes()),
            noise_static_hex: hex::encode(self.noise_static),
        };
        std::fs::write(dir.join("identity.toml"), toml::to_string_pretty(&f)?)?;
        Ok(())
    }

    fn to_text(&self) -> Result<String> {
        let f = IdentityFile {
            signing_key_hex: hex::encode(self.signing.to_bytes()),
            noise_static_hex: hex::encode(self.noise_static),
        };
        Ok(toml::to_string_pretty(&f)?)
    }

    fn from_text(text: &str) -> Result<Self> {
        let f: IdentityFile = toml::from_str(text)?;
        let sk: [u8; 32] = hex::decode(f.signing_key_hex)?
            .try_into()
            .map_err(|_| anyhow!("повреждённый ключ подписи"))?;
        let ns: [u8; 32] = hex::decode(f.noise_static_hex)?
            .try_into()
            .map_err(|_| anyhow!("повреждённый статический ключ Noise"))?;
        Ok(Identity {
            signing: SigningKey::from_bytes(&sk),
            noise_static: ns,
        })
    }

    /// Ключи профиля в зашифрованном файле `identity.enc` (ключ мастер-ключа).
    /// Legacy `identity.toml` мигрирует и удаляется.
    pub fn load_or_create_sealed(dir: &Path, key: &[u8; 32]) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let enc = dir.join("identity.enc");
        let legacy = dir.join("identity.toml");
        if enc.exists() {
            let plain = cache_open(key, &std::fs::read(&enc)?)?;
            return Self::from_text(&String::from_utf8(plain)?);
        }
        let id = if legacy.exists() {
            Self::from_text(&std::fs::read_to_string(&legacy)?)?
        } else {
            let signing = SigningKey::generate(&mut OsRng);
            let mut ns = [0u8; 32];
            use rand::RngCore;
            OsRng.fill_bytes(&mut ns);
            Identity {
                signing,
                noise_static: ns,
            }
        };
        id.save_sealed(dir, key)?;
        let _ = std::fs::remove_file(&legacy);
        Ok(id)
    }

    pub fn save_sealed(&self, dir: &Path, key: &[u8; 32]) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let blob = cache_seal(key, self.to_text()?.as_bytes())?;
        let tmp = dir.join("identity.enc.tmp");
        std::fs::write(&tmp, blob)?;
        std::fs::rename(&tmp, dir.join("identity.enc"))?;
        Ok(())
    }

    /// Seed of the same Ed25519 identity used by the QUIC transport.
    /// Keep it in memory and never include it in a contact code.
    pub fn network_signing_seed(&self) -> [u8; 32] {
        self.signing.to_bytes()
    }

    pub fn user_id(&self) -> UserId {
        user_id_from_public_key(&self.public_key().to_bytes())
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        self.signing.sign(msg).to_bytes()
    }

    /// Ключ локального зашифрованного кэша переписки.
    pub fn cache_key(&self) -> [u8; 32] {
        cache_key(&self.signing.to_bytes())
    }

    /// Защищённый экспорт профиля (Argon2id + ChaCha20Poly1305).
    pub fn export_encrypted(&self, passphrase: &str) -> Result<Vec<u8>> {
        let mut salt = [0u8; 16];
        let mut nonce = [0u8; 12];
        use rand::RngCore;
        OsRng.fill_bytes(&mut salt);
        OsRng.fill_bytes(&mut nonce);
        let key = derive_key(passphrase, &salt)?;
        let plain = [self.signing.to_bytes().to_vec(), self.noise_static.to_vec()].concat();
        let ct = ChaCha20Poly1305::new(&key)
            .encrypt(Nonce::from_slice(&nonce), plain.as_slice())
            .map_err(|_| anyhow!("ошибка шифрования экспорта"))?;
        let mut out = b"ZVX1".to_vec();
        out.extend_from_slice(&salt);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn import_encrypted(data: &[u8], passphrase: &str) -> Result<Self> {
        if data.len() < 32 || &data[..4] != b"ZVX1" {
            bail!("неверный формат экспорта");
        }
        let salt: [u8; 16] = data[4..20].try_into()?;
        let nonce: [u8; 12] = data[20..32].try_into()?;
        let key = derive_key(passphrase, &salt)?;
        let plain = ChaCha20Poly1305::new(&key)
            .decrypt(Nonce::from_slice(&nonce), &data[32..])
            .map_err(|_| anyhow!("неверная парольная фраза или повреждённый файл"))?;
        if plain.len() != 64 {
            bail!("повреждённый экспорт");
        }
        let sk: [u8; 32] = plain[..32].try_into()?;
        let ns: [u8; 32] = plain[32..].try_into()?;
        Ok(Identity {
            signing: SigningKey::from_bytes(&sk),
            noise_static: ns,
        })
    }
}

fn derive_key(passphrase: &str, salt: &[u8]) -> Result<Key> {
    let mut out = [0u8; 32];
    argon2::Argon2::default()
        .hash_password_into(passphrase.as_bytes(), salt, &mut out)
        .map_err(|e| anyhow!("argon2: {e}"))?;
    Ok(*Key::from_slice(&out))
}

/// Привязка личности к каналу Noise: подпись хеша рукопожатия.
pub fn binding_payload(id: &Identity, handshake_hash: &[u8]) -> Vec<u8> {
    let mut msg = b"ZVONOK-bind-v1".to_vec();
    msg.extend_from_slice(handshake_hash);
    let sig = id.sign(&msg);
    let mut out = id.public_key().to_bytes().to_vec();
    out.extend_from_slice(&sig);
    out
}

pub fn user_id_from_public_key(key: &[u8; 32]) -> UserId {
    UserId(Sha256::digest(key).into())
}

pub fn verify_binding(payload: &[u8], handshake_hash: &[u8]) -> Result<UserId> {
    if payload.len() != 96 {
        bail!("неверная привязка личности");
    }
    let pk: [u8; 32] = payload[..32].try_into()?;
    let vk = VerifyingKey::from_bytes(&pk).context("неверный публичный ключ")?;
    let sig = Signature::from_bytes(payload[32..96].try_into()?);
    let mut msg = b"ZVONOK-bind-v1".to_vec();
    msg.extend_from_slice(handshake_hash);
    vk.verify(&msg, &sig)
        .context("подпись привязки не прошла")?;
    Ok(user_id_from_public_key(&pk))
}

/// Шифрование голосовых пакетов UDP.
#[derive(Clone)]
pub struct VoiceCipher {
    cipher: XChaCha20Poly1305,
}

impl VoiceCipher {
    pub fn new(key: &[u8; 32]) -> Self {
        VoiceCipher {
            cipher: XChaCha20Poly1305::new(Key::from_slice(key)),
        }
    }
    pub fn random_key() -> [u8; 32] {
        let mut k = [0u8; 32];
        use rand::RngCore;
        OsRng.fill_bytes(&mut k);
        k
    }
    /// Случайный XNonce не зависит от короткого номера кадра и смены устройства.
    pub fn seal(&self, header: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        anyhow::ensure!(header.len() == 16, "длина заголовка");
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ct = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: header,
                },
            )
            .map_err(|_| anyhow!("ошибка шифрования голоса"))?;
        let mut out = Vec::with_capacity(40 + ct.len());
        out.extend_from_slice(header);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }
    pub fn open(&self, packet: &[u8]) -> Result<(u32, u16, Vec<u8>)> {
        if packet.len() < 40 + 16 {
            bail!("короткий голосовой пакет");
        }
        let (header, body) = packet.split_at(16);
        let ssrc = u32::from_le_bytes(header[4..8].try_into()?);
        let seq = u16::from_le_bytes(header[8..10].try_into()?);
        let (nonce, body) = body.split_at(24);
        let pt = self
            .cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: body,
                    aad: header,
                },
            )
            .map_err(|_| anyhow!("голосовой пакет не прошёл проверку"))?;
        Ok((ssrc, seq, pt))
    }
}

pub fn random_token() -> String {
    let mut b = [0u8; 24];
    use rand::RngCore;
    OsRng.fill_bytes(&mut b);
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_roundtrip_and_binding() {
        let dir = std::env::temp_dir().join(format!("zvonok-test-{}", uuid_like()));
        let id = Identity::load_or_create(&dir).unwrap();
        let id2 = Identity::load_or_create(&dir).unwrap();
        assert_eq!(id.user_id(), id2.user_id());
        let hh = [7u8; 32];
        let payload = binding_payload(&id, &hh);
        assert_eq!(verify_binding(&payload, &hh).unwrap(), id.user_id());
        assert!(verify_binding(&payload, &[8u8; 32]).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn voice_cipher_roundtrip() {
        let key = VoiceCipher::random_key();
        let c = VoiceCipher::new(&key);
        // заголовок как в protocol::VoiceHeader: magic, flags, ssrc, seq, ts
        let mut header = vec![b'Z', b'V', b'1', 0];
        header.extend_from_slice(&42u32.to_le_bytes());
        header.extend_from_slice(&7u16.to_le_bytes());
        header.extend_from_slice(&480u32.to_le_bytes());
        header.extend_from_slice(&[0, 0]);
        let sealed = c.seal(&header, b"opus-data").unwrap();
        assert_ne!(sealed, c.seal(&header, b"opus-data").unwrap());
        let (ssrc, seq, pt) = c.open(&sealed).unwrap();
        assert_eq!((ssrc, seq), (42, 7));
        assert_eq!(pt, b"opus-data");
        let wrong = VoiceCipher::new(&VoiceCipher::random_key());
        assert!(wrong.open(&sealed).is_err());
        // подмена заголовка ломает проверку (AAD)
        let mut tampered = sealed.clone();
        tampered[10] ^= 1;
        assert!(c.open(&tampered).is_err());
    }

    #[test]
    fn export_import() {
        let dir = std::env::temp_dir().join(format!("zvonok-test-{}", uuid_like()));
        let id = Identity::load_or_create(&dir).unwrap();
        let blob = id.export_encrypted("пароль").unwrap();
        let back = Identity::import_encrypted(&blob, "пароль").unwrap();
        assert_eq!(id.user_id(), back.user_id());
        assert!(Identity::import_encrypted(&blob, "неверно").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn uuid_like() -> u128 {
        use rand::RngCore;
        let mut b = [0u8; 16];
        OsRng.fill_bytes(&mut b);
        u128::from_le_bytes(b)
    }
}
