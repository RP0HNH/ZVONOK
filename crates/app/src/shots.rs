//! Демо-скриншоты актуального UI (cargo feature `shots`, не входит в обычную
//! сборку): `zvonok.exe --scene <имя> --out <png>`. Сидирует нейтральные
//! демо-данные во временном каталоге, рендерит окно и сохраняет PNG кадра.
//! Личных данных и рабочего стола пользователя в кадре нет.

use crate::core::*;
use crate::ui::ZvonokApp;
use common::{ChatId, MessageId, UserId};
use protocol::{
    AttachmentMeta, CallParticipant, CallRoster, ChatInfo, MemberInfo, Message, ProfileInfo, Role,
};
use sha2::Digest;
use std::path::PathBuf;
use std::sync::Arc;

fn peer_profile() -> ProfileInfo {
    ProfileInfo {
        user_id: UserId([2; 32]),
        login: "Марина".into(),
        avatar_b64: String::new(),
        status: protocol::PresenceStatus::Online,
    }
}

fn seed(c: &mut Core, scene: &str, dir: &std::path::Path) {
    let me = c.identity.user_id();
    let peer = UserId([2; 32]);
    let chat = ChatId::new();
    {
        let conn = c.storage.lock();
        let _ = conn.execute_batch(&format!(
            "INSERT OR IGNORE INTO users(user_id,login,avatar_b64,status,first_seen_ms,last_seen_ms)
             VALUES('{}','Марина','','Online',0,0);
             INSERT OR IGNORE INTO friends(user_id,added_ms) VALUES('{}',0);",
            peer.to_hex(),
            peer.to_hex()
        ));
    }
    let with_chat = matches!(scene, "chat" | "desktop" | "call" | "screen" | "hostbar");
    if with_chat {
        let info = ChatInfo {
            chat_id: chat,
            creator_id: me,
            owner_id: me,
            name: "Демо".into(),
            avatar_b64: String::new(),
            version: 1,
            members: vec![
                MemberInfo {
                    user_id: me,
                    login: c.settings.login.clone(),
                    role: Role::Owner,
                },
                MemberInfo {
                    user_id: peer,
                    login: "Марина".into(),
                    role: Role::Member,
                },
            ],
            host_user_id: me,
            deletions: vec![],
        };
        let pic = std::fs::read(
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .join("demo-picture.png"),
        )
        .unwrap_or_default();
        let pic_path = dir.join("attachments").join("demo.png");
        let _ = std::fs::create_dir_all(pic_path.parent().unwrap());
        let _ = std::fs::write(&pic_path, &pic);
        let pic_hash = hex::encode(sha2::Sha256::digest(&pic));
        {
            let conn = c.storage.lock();
            let _ = conn.execute_batch(&format!(
            "INSERT OR IGNORE INTO chats(chat_id,creator_id,owner_id,name,created_ms)
             VALUES('{}','{}','{}','Демо',0);
             INSERT OR IGNORE INTO chat_members(chat_id,user_id,joined_ms) VALUES('{}','{}',0);
             INSERT OR IGNORE INTO chat_members(chat_id,user_id,joined_ms) VALUES('{}','{}',0);
             INSERT OR IGNORE INTO attachments(attachment_id,chat_id,message_id,name,size,sha256_hex,rel_path,published,uploader)
             VALUES('demo-pic','{}','m3','demo.png',{},'{}','attachments/demo.png',1,'{}');",
            chat.0, me.to_hex(), me.to_hex(), chat.0, me.to_hex(), chat.0, peer.to_hex(), chat.0, pic.len(), pic_hash, me.to_hex()
        ));
        }
        let m =
            |seq: i64, author: UserId, login: &str, body: &str, att: Vec<AttachmentMeta>| Message {
                message_id: MessageId::new(),
                chat_id: chat,
                seq,
                author_id: author,
                author_login: login.into(),
                body_md: body.into(),
                reply_to: None,
                created_utc_ms: common::now_utc_ms() - (4 - seq) * 60_000,
                edited_utc_ms: None,
                attachments: att,
            };
        let messages = vec![
            m(
                1,
                peer,
                "Марина",
                "Привет! Проверим **Markdown**, `код` и медиа.",
                vec![],
            ),
            m(
                2,
                me,
                &c.settings.login,
                "Готово. Список:\n- голос\n- файлы\n\n```rust\nfn main() {}\n```",
                vec![],
            ),
            m(
                3,
                peer,
                "Марина",
                "Картинка:",
                vec![AttachmentMeta {
                    attachment_id: "demo-pic".into(),
                    name: "demo.png".into(),
                    size: pic.len() as u64,
                    sha256_hex: pic_hash.clone(),
                }],
            ),
        ];
        let mut view = ChatView::new_ref(me, String::new());
        view.info = Some(info.clone());
        view.available = true;
        view.messages = Arc::new(messages);
        c.chats.insert(chat, view);
        c.active = Some(chat);
        c.tabs.push(chat);

        let in_call = matches!(scene, "call" | "screen" | "hostbar");
        if in_call {
            let roster = CallRoster {
                session_id: "demo-session".into(),
                revision: 1,
                participants: vec![
                    CallParticipant {
                        profile: c.self_profile(),
                        network_key: None,
                        address: None,
                        udp_port: 47900,
                        mic_muted: false,
                        speaking: false,
                    },
                    CallParticipant {
                        profile: peer_profile(),
                        network_key: None,
                        address: None,
                        udp_port: 47901,
                        mic_muted: false,
                        speaking: true,
                    },
                ],
            };
            c.call_rooms.insert(chat, roster.clone());
            let _ = c.call.begin(
                "demo-session".into(),
                chat,
                "Демо".into(),
                [7; 32],
                47900,
                c.self_profile(),
            );
            if let Some(call) = &mut c.call.active {
                call.participants = roster.participants;
                call.phase = calls::CallPhase::Active;
            }
        }
    }
    if scene == "screen" {
        let handle = ::screen::viewer::start(
            0,
            [7; 32],
            640,
            360,
            std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
        )
        .unwrap();
        let mut bgra = vec![0u8; 640 * 360 * 4];
        for y in 0..360 {
            for x in 0..640 {
                let i = (y * 640 + x) * 4;
                bgra[i] = 24 + (x / 8) as u8;
                bgra[i + 1] = 28 + (y / 8) as u8;
                bgra[i + 2] = 40;
                bgra[i + 3] = 255;
            }
        }
        for y in 330..360 {
            for x in 0..640 {
                let i = (y * 640 + x) * 4;
                bgra[i] = 16;
                bgra[i + 1] = 20;
                bgra[i + 2] = 28;
            }
        }
        *handle.latest.lock().unwrap() = Some(::screen::decode::DecodedFrame {
            bgra,
            width: 640,
            height: 360,
        });
        *handle.cursor.lock().unwrap() = Some((320, 180));
        c.screen_view = Some(screen_session::ScreenView {
            session_id: "demo-session".into(),
            peer,
            handle,
            control_allowed: true,
            mouse_only: false,
            capture_input: true,
            started: std::time::Instant::now(),
        });
    }
    if scene == "hostbar" {
        let handle = ::screen::host::start(::screen::host::HostConfig {
            dest: std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
            key: [7; 32],
            fps: 10,
            bitrate: 1_000_000,
            max_width: 640,
            max_height: 360,
        })
        .unwrap();
        c.screen_host = Some(screen_session::ScreenHost {
            clipboard: Default::default(),
            mode: protocol::DesktopMode::Full,
            session_id: "demo-session".into(),
            viewers: vec![
                screen_session::ViewerLink {
                    peer,
                    dest: std::net::SocketAddr::from(([127, 0, 0, 1], 47901)),
                },
                screen_session::ViewerLink {
                    peer: UserId([3; 32]),
                    dest: std::net::SocketAddr::from(([127, 0, 0, 1], 47902)),
                },
            ],
            controller: Some(peer),
            handle,
            started: std::time::Instant::now(),
        });
    }
    if scene == "gate" {
        c.show_settings = true;
        c.settings_tab = 2;
        c.settings.noise_gate = true;
        c.mic_test_rms
            .store(0.03f32.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(preset) = scene.strip_prefix("art-") {
        c.settings.art_preset = preset.into();
    }
}

struct ShotApp {
    inner: ZvonokApp,
    passes: u32,
    out: PathBuf,
}

impl eframe::App for ShotApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.inner.update(ctx, frame);
        self.passes += 1;
        if self.passes == 60 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
        }
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            if let egui::Event::Screenshot { image, .. } = ev {
                let w = image.width() as u32;
                let h = image.height() as u32;
                let bytes: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                let _ = image::save_buffer(&self.out, &bytes, w, h, image::ColorType::Rgba8);
                std::process::exit(0);
            }
        }
        ctx.request_repaint();
    }
}

pub fn run(scene: &str, out: PathBuf) -> anyhow::Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    let dir = std::env::temp_dir().join(format!("zvonok-shots-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let identity = Arc::new(crypto::Identity::load_or_create(&dir)?);
    let settings = Settings {
        login: "Алексей".into(),
        discovery: false,
        tcp_port: 0,
        voice_port: 0,
        ..Default::default()
    };
    let storage = storage::Storage::open_memory()?;
    let (core, backend) = build_core(dir.clone(), identity, storage, settings, [0; 32], &rt)?;
    {
        let mut c = core.lock();
        seed(&mut c, scene, &dir);
    }
    let pump_core = core.clone();
    let rx = backend.cmd_rx.clone();
    rt.spawn(async move {
        while let Ok(cmd) = rx.recv() {
            pump_cmd(&pump_core, cmd).await;
        }
    });
    let size = match scene {
        "narrow" | "art-narrow" => [430.0, 800.0],
        "desktop" => [1600.0, 900.0],
        _ => [1280.0, 800.0],
    };
    let app_core = core.clone();
    let tx = core.lock().cmd_tx.clone();
    let out2 = out.clone();
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(size)
            .with_title("ZVONOK"),
        ..Default::default()
    };
    eframe::run_native(
        "ZVONOK",
        native,
        Box::new(move |cc| {
            Ok(Box::new(ShotApp {
                inner: ZvonokApp::new(app_core.clone(), tx.clone(), &cc.egui_ctx),
                passes: 0,
                out: out2.clone(),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}
