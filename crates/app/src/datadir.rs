//! Выбор каталога данных и бережный перенос legacy-раскладки.
//!
//! По умолчанию данные живут в `%APPDATA%\ZVONOK` (как у Discord и подобных
//! программ): обновление или замена EXE не затрагивает профиль, историю и настройки.
//! `--portable` возвращает прежнее поведение (Data рядом с EXE),
//! `--data-dir` задаёт каталог явно (приоритетнее всего).
//!
//! Перенос никогда не удаляет данные: если новый каталог уже существует,
//! оба остаются нетронутыми; если rename невозможен (разные диски),
//! выполняется копирование, исходный каталог сохраняется.

use std::path::{Path, PathBuf};

pub fn resolve(
    cli: Option<PathBuf>,
    portable: bool,
    exe_dir: &Path,
    appdata: Option<PathBuf>,
) -> PathBuf {
    if let Some(p) = cli {
        return p;
    }
    if portable {
        return exe_dir.join("Data");
    }
    match appdata {
        Some(base) => base.join("ZVONOK"),
        None => exe_dir.join("Data"),
    }
}

/// Переносит legacy `Data` рядом с EXE в новый каталог. Возвращает true,
/// если перенос выполнен. Ничего не удаляет.
pub fn migrate_legacy(old: &Path, new: &Path) -> std::io::Result<bool> {
    if !old.exists() || new.exists() {
        return Ok(false);
    }
    if let Some(parent) = new.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::rename(old, new) {
        Ok(()) => Ok(true),
        Err(_) => {
            copy_dir_all(old, new)?;
            Ok(true)
        }
    }
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// Локальное шифрование всех данных «от обычного пользователя»: мастер-ключ
/// защищён DPAPI (привязан к учётной записи Windows), остальные файлы —
/// XChaCha20Poly1305 этим ключом. Без приложения/учётки данные нечитаемы.
pub mod vault {
    use anyhow::{Context, Result};
    use std::path::Path;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB,
    };

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    fn protect(data: &[u8]) -> Result<Vec<u8>> {
        unsafe {
            let input = blob(data);
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptProtectData(&input, None, None, None, None, 0, &mut out)
                .ok()
                .context("DPAPI protect")?;
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(HLOCAL(out.pbData as *mut _));
            Ok(v)
        }
    }

    fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
        unsafe {
            let input = blob(data);
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptUnprotectData(&input, None, None, None, None, 0, &mut out)
                .ok()
                .context("DPAPI unprotect (другой пользователь Windows?)")?;
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(HLOCAL(out.pbData as *mut _));
            Ok(v)
        }
    }

    /// Мастер-ключ хранилища: создаётся один раз и хранится защищённым DPAPI.
    pub fn master_key(dir: &Path) -> Result<[u8; 32]> {
        let p = dir.join("key.bin");
        if p.exists() {
            let prot = std::fs::read(&p)?;
            let raw = unprotect(&prot)?;
            let key: [u8; 32] = raw
                .try_into()
                .map_err(|_| anyhow::anyhow!("повреждён key.bin"))?;
            return Ok(key);
        }
        let key: [u8; 32] = rand::random();
        std::fs::create_dir_all(dir)?;
        std::fs::write(&p, protect(&key)?)?;
        Ok(key)
    }

    pub fn seal_file(key: &[u8; 32], path: &Path, plain: &[u8]) -> Result<()> {
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, crypto::cache_seal(key, plain)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn open_file(key: &[u8; 32], path: &Path) -> Result<Vec<u8>> {
        let blob = std::fs::read(path)?;
        crypto::cache_open(key, &blob)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("zvonok-datadir-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn resolve_priority() {
        let exe = Path::new(r"C:\app");
        let appdata = Some(PathBuf::from(r"C:\Users\u\AppData\Roaming"));
        assert_eq!(
            resolve(
                Some(PathBuf::from(r"D:\custom")),
                false,
                exe,
                appdata.clone()
            ),
            PathBuf::from(r"D:\custom")
        );
        assert_eq!(resolve(None, true, exe, appdata.clone()), exe.join("Data"));
        assert_eq!(
            resolve(None, false, exe, appdata.clone()),
            PathBuf::from(r"C:\Users\u\AppData\Roaming\ZVONOK")
        );
        assert_eq!(resolve(None, false, exe, None), exe.join("Data"));
    }

    #[test]
    fn migrate_moves_and_keeps_data() {
        let base = tmp("move");
        let old = base.join("Data");
        std::fs::create_dir_all(old.join("profiles")).unwrap();
        std::fs::write(old.join("messenger.db"), b"db").unwrap();
        std::fs::write(old.join("profiles").join("identity.toml"), b"key").unwrap();
        let new = base.join("Roaming").join("ZVONOK");
        assert!(migrate_legacy(&old, &new).unwrap());
        assert!(!old.exists());
        assert_eq!(std::fs::read(new.join("messenger.db")).unwrap(), b"db");
        assert_eq!(
            std::fs::read(new.join("profiles").join("identity.toml")).unwrap(),
            b"key"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn migrate_never_overwrites_existing() {
        let base = tmp("both");
        let old = base.join("Data");
        let new = base.join("ZVONOK");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("a"), b"old").unwrap();
        std::fs::write(new.join("a"), b"new").unwrap();
        assert!(!migrate_legacy(&old, &new).unwrap());
        assert_eq!(std::fs::read(old.join("a")).unwrap(), b"old");
        assert_eq!(std::fs::read(new.join("a")).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn migrate_absent_legacy_is_noop() {
        let base = tmp("absent");
        let new = base.join("ZVONOK");
        assert!(!migrate_legacy(&base.join("Data"), &new).unwrap());
        assert!(!new.exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
