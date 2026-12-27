//! Обход ограничений (РФ) «из коробки»: портативный Tor загружается с GitHub
//! (Chara-Freedom/Tor-Portable) при включении обхода, обновляется повторной
//! загрузкой и поднимает HTTP‑туннель (HTTPTunnelPort 9080). Relay‑трафик ZVONOK
//! идёт через него поверх TLS, обходя поведенческую заморозку ТСПУ.
//!
//! Для «белых списков» (IP/AS‑фильтрация) additionally нужен транзит через
//! разрешённый CDN — см. docs; Tor с мостами meek/obfs4 закрывает DPI.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const TOR_HTTP_PROXY: &str = "http://127.0.0.1:9080";
const TOR_REPO_ZIP: &str =
    "https://codeload.github.com/Chara-Freedom/Tor-Portable/zip/refs/heads/main";
// Запасной источник того же репозитория (codeload может быть недоступен в РФ).
const TOR_REPO_ZIP_ALT: &str =
    "https://github.com/Chara-Freedom/Tor-Portable/archive/refs/heads/main.zip";

fn base_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

fn tor_dir() -> Option<PathBuf> {
    let dir = base_dir()?.join("tor");
    find_tor_exe(&dir).map(|exe| exe.parent().unwrap().to_path_buf())
}

fn find_tor_exe(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    let mut depth = 0;
    while let Some(dir) = stack.pop() {
        if depth > 6 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("tor.exe")) {
                return Some(p);
            }
            if p.is_dir() {
                stack.push(p);
            }
        }
        depth += 1;
    }
    None
}

fn run(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Загружает и распаковывает Tor‑Portable, если его нет или он устарел
/// (авто‑обновление из репозитория раз в неделю). Возвращает каталог.
pub fn ensure_tor_with_proxy(proxy: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = tor_dir() {
        let stamp = dir.join(".updated");
        let fresh = std::fs::metadata(&stamp)
            .and_then(|m| m.modified())
            .map(|t| t.elapsed().map(|e| e < Duration::from_secs(7 * 24 * 3600)).unwrap_or(false))
            .unwrap_or(false);
        if fresh {
            return Some(dir);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    let base = base_dir()?;
    let zip = base.join("tor-download.zip");
    let tmp = base.join("tor-extract");
    let mut args: Vec<String> = vec![
        "-L".into(), "--fail".into(), "--silent".into(), "--show-error".into(),
        "--connect-timeout".into(), "15".into(), "-o".into(), zip.to_str()?.to_owned(),
    ];
    if let Some(p) = proxy.filter(|p| !p.is_empty()) {
        args.push("--proxy".into());
        args.push(p.to_owned());
    }
    let mut ok = false;
    for url in [TOR_REPO_ZIP, TOR_REPO_ZIP_ALT] {
        let mut a: Vec<&str> = args.iter().map(String::as_str).collect();
        a.push(url);
        if run("curl", &a) {
            ok = true;
            break;
        }
    }
    if !ok {
        tracing::warn!("не удалось скачать Tor-Portable ни с одного источника");
        return None;
    }
    let _ = std::fs::create_dir_all(&tmp);
    if !run("tar", &["-xf", zip.to_str()?, "-C", tmp.to_str()?]) {
        tracing::warn!("не удалось распаковать Tor-Portable");
        return None;
    }
    let exe = find_tor_exe(&tmp)?;
    let src = exe.parent()?.to_path_buf();
    let dst = base.join("tor");
    let _ = std::fs::remove_dir_all(&dst);
    std::fs::rename(&src, &dst).ok()?;
    let _ = std::fs::remove_file(&zip);
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::write(dst.join(".updated"), b"");
    tor_dir()
}

/// Запускает Tor (если ещё не запущен) и ждёт HTTP‑туннель. Возвращает URL прокси.
pub fn start_tor_with_proxy(proxy: Option<&str>) -> Option<String> {
    let dir = ensure_tor_with_proxy(proxy)?;
    let tor_exe = find_tor_exe(&dir)?;
    let torrc = find_torrc(&dir).unwrap_or_else(|| {
        let p = dir.join("torrc");
        write_default_torrc(&p);
        p
    });
    if port_open(9080) {
        return Some(TOR_HTTP_PROXY.to_owned());
    }
    // Две попытки: мосты могут подняться не с первого раза.
    for attempt in 0..2 {
        let mut cmd = std::process::Command::new(&tor_exe);
        cmd.arg("-f").arg(&torrc).current_dir(&dir);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if cmd.spawn().is_err() {
            tracing::warn!("не удалось запустить Tor");
            return None;
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(25) {
            if port_open(9080) {
                return Some(TOR_HTTP_PROXY.to_owned());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        tracing::warn!(attempt, "Tor не поднял HTTP-туннель за 25 с");
    }
    None
}

/// Ищем родной torrc Tor‑Portable (в нём рабочие мосты для РФ).
fn find_torrc(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file()
                && p.file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("torrc"))
            {
                return Some(p);
            }
            if p.is_dir() {
                stack.push(p);
            }
        }
    }
    None
}

/// Минимальный torrc с HTTP‑туннелем. Мосты добавляются родным torrc
/// Tor‑Portable; без них Tor работает там, где не заблокирован.
fn write_default_torrc(path: &Path) {
    let _ = std::fs::write(
        path,
        "SocksPort 127.0.0.1:9050\nHTTPTunnelPort 127.0.0.1:9080\n",
    );
}

fn port_open(port: u16) -> bool {
    TcpStream::connect(("127.0.0.1", port))
        .map(|_| true)
        .unwrap_or(false)
}

/// Не блокирует runtime: загрузка/запуск Tor в blocking‑пуле.
pub async fn tor_proxy() -> Option<String> {
    tor_proxy_with_proxy(None).await
}

pub async fn tor_proxy_with_proxy(proxy: Option<String>) -> Option<String> {
    tokio::task::spawn_blocking(move || start_tor_with_proxy(proxy.as_deref()))
        .await
        .ok()
        .flatten()
}

/// «Открыл и работает»: ждём штатный relay; если он недоступен (блокировки РФ),
/// автоматически скачиваем/запускаем Tor и перезапускаем транспорт через него.
/// Никаких настроек от пользователя не требуется.
pub async fn auto_fallback(core: std::sync::Arc<parking_lot::Mutex<crate::core::Core>>) {
    let node = core.lock().node.clone();
    for _ in 0..12 {
        if node.relay_connected() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if node.relay_connected() {
        return;
    }
    let (relay, cfg_proxy) = {
        let c = core.lock();
        (
            c.settings.relay_url.trim().to_owned(),
            c.settings.proxy_url.trim().to_owned(),
        )
    };
    let Some(proxy) =
        tor_proxy_with_proxy((!cfg_proxy.is_empty()).then_some(cfg_proxy)).await
    else {
        return;
    };
    if node
        .restart_overlay(
            (!relay.is_empty()).then_some(relay.as_str()),
            true,
            Some(&proxy),
            false,
        )
        .await
        .is_ok()
    {
        let mut c = core.lock();
        c.tor_active = true;
        c.toast(
            "Публичный узел недоступен — включён обход через Tor",
            crate::core::ToastKind::Info,
        );
    }
}
