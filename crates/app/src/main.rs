//! ZVONOK — голосовой LAN-мессенджер. Точка входа.
//!
//! Данные по умолчанию в `%APPDATA%\ZVONOK` (как у Discord): замена EXE при
//! обновлениях не затрагивает профиль, историю и настройки. `--portable` —
//! Data рядом с EXE, `--data-dir` — явный каталог. Legacy Data рядом с EXE
//! переносится в новый каталог без удаления.
//! Одна активная копия на каталог данных: эксклюзивная блокировка файла .lock
//! (разделяемый доступ запрещён; ОС освобождает её при завершении процесса).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adapter;
mod bypass;
mod core;
mod hop;
mod datadir;
mod md;
mod media;
mod recorder;
#[cfg(feature = "shots")]
mod shots;
mod strings;
mod tray;
mod ui;

use anyhow::{bail, Context, Result};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Arc;

fn parse_args() -> (Option<PathBuf>, Option<u16>, Option<u16>, bool, bool) {
    let mut data_dir = None;
    let mut port = None;
    let mut voice_port = None;
    let mut no_discovery = false;
    let mut portable = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data-dir" => data_dir = args.next().map(PathBuf::from),
            "--port" => port = args.next().and_then(|s| s.parse().ok()),
            "--voice-port" => voice_port = args.next().and_then(|s| s.parse().ok()),
            "--no-discovery" => no_discovery = true,
            "--tray" => {}
            "--portable" => portable = true,
            "--help" | "-h" => {
                println!("ZVONOK — голосовой LAN-мессенджер");
                println!("  --data-dir <путь>   каталог данных (по умолчанию %APPDATA%\\ZVONOK)");
                println!("  --portable          хранить Data рядом с EXE (переносимый режим)");
                println!("  --port <порт>       TCP-порт команд (по умолчанию 47778)");
                println!("  --voice-port <порт> UDP-порт голоса (по умолчанию 47779)");
                println!("  --no-discovery      отключить автообнаружение");
                std::process::exit(0);
            }
            other => {
                eprintln!("Неизвестный аргумент: {other}");
                std::process::exit(2);
            }
        }
    }
    (data_dir, port, voice_port, no_discovery, portable)
}

fn main() {
    if let Err(e) = run() {
        let message = format!("{e:#}");
        eprintln!("{message}");
        if std::env::args_os().len() == 1 {
            rfd::MessageDialog::new()
                .set_title("ZVONOK")
                .set_level(rfd::MessageLevel::Error)
                .set_description(&message)
                .show();
        }
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--adapter") => return adapter::worker(false),
        Some("--test-adapter") => return adapter::worker(true),
        Some("--hop1") => {
            let listen = std::env::args().nth(2).unwrap_or_else(|| "0.0.0.0:443".into());
            let rt = tokio::runtime::Runtime::new()?;
            return rt.block_on(hop::run_hop1(&listen));
        }
        _ => {}
    }
    #[cfg(feature = "shots")]
    {
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--scene") {
            let scene = args.get(i + 1).cloned().unwrap_or_else(|| "welcome".into());
            let out = args
                .iter()
                .position(|a| a == "--out")
                .and_then(|j| args.get(j + 1))
                .cloned()
                .unwrap_or_else(|| "shot.png".into());
            shots::run(&scene, PathBuf::from(out))?;
            return Ok(());
        }
    }
    let (data_dir_arg, port, voice_port, no_discovery, portable) = parse_args();
    let exe_dir = std::env::current_exe()
        .context("не удалось определить путь EXE")?
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let data_dir = datadir::resolve(data_dir_arg.clone(), portable, &exe_dir, appdata);
    // Бережный перенос legacy Data рядом с EXE: ничего не удаляется.
    // Если legacy-каталог держит запущенный старый экземпляр, перенос откладывается
    // (нельзя копировать живую БД).
    let mut migrated = false;
    let mut legacy_busy = false;
    if data_dir_arg.is_none() && !portable {
        let legacy = exe_dir.join("Data");
        legacy_busy = match std::fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(legacy.join(".lock"))
        {
            Ok(f) => {
                drop(f);
                false
            }
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        };
        if !legacy_busy {
            migrated = datadir::migrate_legacy(&legacy, &data_dir)
                .with_context(|| format!("перенос legacy Data в {}", data_dir.display()))?;
        }
    }
    std::fs::create_dir_all(&data_dir).with_context(|| {
        format!(
            "каталог данных недоступен для записи: {}",
            data_dir.display()
        )
    })?;
    for sub in ["profiles", "avatars", "attachments", "cache", "logs"] {
        std::fs::create_dir_all(data_dir.join(sub))?;
    }
    // проверка записи (переносимость: путь с пробелами и кириллицей)
    let probe = data_dir.join(".write-probe");
    std::fs::write(&probe, b"ok").context("нет прав записи в каталог данных")?;
    let _ = std::fs::remove_file(&probe);

    // эксклюзивная блокировка каталога данных
    let lock_path = data_dir.join(".lock");
    let _lock_file = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(&lock_path)
            .inspect_err(|e| {
                if e.raw_os_error() == Some(32) {
                    tray::activate(&data_dir);
                    std::process::exit(0);
                }
            })?
    };

    // диагностика (без содержимого переписки и секретов)
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir.join("logs").join("zvonok.log"))?;
    tracing_subscriber::fmt()
        .with_writer(std::sync::Mutex::new(log_file))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("ZVONOK_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_ansi(false)
        .init();
    tracing::info!(data_dir = %data_dir.display(), version = common::APP_VERSION, "запуск ZVONOK");
    if migrated {
        tracing::info!("legacy Data рядом с EXE перенесён в каталог данных без удаления");
    }
    if legacy_busy {
        tracing::warn!(
            "legacy Data рядом с EXE занят другим экземпляром — перенос отложен до его закрытия"
        );
    }

    // Мастер-ключ (DPAPI) и шифрованное хранилище: plaintext на диске нет.
    let vault_key = datadir::vault::master_key(&data_dir)
        .context("не удалось получить мастер-ключ хранилища")?;
    let identity = Arc::new(
        crypto::Identity::load_or_create_sealed(&data_dir.join("profiles"), &vault_key)
            .context("не удалось загрузить/создать профиль")?,
    );
    let storage = storage::Storage::open_vault(&data_dir.join("messenger.db"), vault_key)
        .context("не удалось открыть базу данных")?;

    let mut settings: core::Settings =
        datadir::vault::open_file(&vault_key, &data_dir.join("config.enc"))
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .or_else(|| {
                std::fs::read_to_string(data_dir.join("config.toml"))
                    .ok()
                    .and_then(|s| toml::from_str(&s).ok())
            })
            .unwrap_or_default();
    if let Some(p) = port {
        settings.tcp_port = p;
    }
    if let Some(p) = voice_port {
        settings.voice_port = p;
    }
    if no_discovery {
        settings.discovery = false;
    }
    if settings.login.is_empty() {
        settings.login = format!("Пользователь {}", identity.user_id().short());
    }
    // Классические темы удалены: старые значения мигрируем в янтарную палитру,
    // остальные настройки пользователя не трогаем.
    if matches!(settings.theme.as_str(), "classic" | "light" | "dark") {
        settings.theme = "amber".into();
    }

    // Периодический снимок шифрованной БД (между снимками данные только в памяти).
    let storage_p = storage.clone();
    let stop_p = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop_p.clone();
    std::thread::Builder::new()
        .name("zv-vault".into())
        .spawn(move || {
            while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_secs(3));
                let _ = storage_p.persist();
            }
        })?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (core, backend) = core::build_core(
        data_dir.clone(),
        identity,
        storage,
        settings,
        vault_key,
        &rt,
    )?;
    // Сразу прячем legacy config.toml в шифрованный config.enc.
    if vault_key != [0; 32] {
        core.lock().save_settings();
    }
    let cmd_tx = core.lock().cmd_tx.clone();
    backend.run();
    let (node, internet, relay, mut relay_only, mut proxy, bypass_tor, two_hop, hop1, direct, stun) = {
        let c = core.lock();
        (
            c.node.clone(),
            c.settings.internet,
            c.settings.relay_url.trim().to_owned(),
            c.settings.relay_only,
            c.settings.proxy_url.trim().to_owned(),
            c.settings.bypass_tor,
            c.settings.two_hop,
            c.settings.hop1_url.trim().to_owned(),
            c.settings.direct,
            c.settings.stun_servers.clone(),
        )
    };
    if !stun.trim().is_empty() {
        *node.stun_servers.lock() = stun
            .split(['\n', ';', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if internet {
        let fallback = core.clone();
        let core = core.clone();
        rt.spawn(async move {
            if bypass_tor {
                if let Some(p) = bypass::tor_proxy().await {
                    proxy = p;
                    relay_only = true;
                    core.lock().tor_active = true;
                }
            }
            // Two-hop: первый хоп — «белый» CONNECT-прокси, второй — relay.
            if two_hop && !hop1.is_empty() {
                proxy = hop1;
                relay_only = true;
            }
            if let Err(e) = node
                .start_overlay(
                    (!relay.is_empty()).then_some(relay.as_str()),
                    relay_only,
                    (!proxy.is_empty()).then_some(proxy.as_str()),
                    direct,
                )
                .await
            {
                tracing::warn!(error=%e,"межсетевой транспорт не запустился");
                core.lock().toast(
                    "Не запустилось подключение между сетями. LAN доступна.",
                    core::ToastKind::Error,
                );
            } else {
                core.lock().repaint();
            }
        });
        // Авто‑обход без настроек: если штатный relay недоступен — Tor.
        rt.spawn(bypass::auto_fallback(fallback));
    }

    let (win_pos, win_size) = {
        let c = core.lock();
        (c.settings.window_pos, c.settings.window_size)
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("ZVONOK")
        .with_icon(
            eframe::icon_data::from_png_bytes(include_bytes!("../assets/zvonok.png"))
                .expect("ZVONOK icon"),
        )
        .with_decorations(true)
        .with_inner_size(win_size.unwrap_or((1200.0, 760.0)))
        .with_min_inner_size([740.0, 540.0]);
    if let Some((x, y)) = win_pos {
        viewport = viewport.with_position([x, y]);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let core_ui = core.clone();
    let result = eframe::run_native(
        "ZVONOK",
        options,
        Box::new(move |cc| Ok(Box::new(ui::ZvonokApp::new(core_ui, cmd_tx, &cc.egui_ctx)))),
    );
    stop_p.store(true, std::sync::atomic::Ordering::Relaxed);
    {
        let c = core.lock();
        let _ = c.storage.persist();
    }
    if let Err(e) = result {
        bail!("ошибка интерфейса: {e}");
    }
    let _ = std::io::stdout().flush();
    Ok(())
}
