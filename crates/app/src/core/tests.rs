use super::*;
use iroh_relay::tls::CaTlsConfig;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("zvonok-app-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn peer(&self, rt: &Runtime, name: &str) -> (Arc<Mutex<Core>>, Backend) {
        let path = self.0.join(name);
        let id = Arc::new(Identity::load_or_create(&path.join("profiles")).unwrap());
        let settings = Settings {
            login: name.into(),
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        };
        build_core(
            path,
            id,
            Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            rt,
        )
        .unwrap()
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
// Тесты делят один физический захват экрана и программный кодер — по одному.
pub(crate) static DESKTOP: Mutex<()> = Mutex::new(());

/// Захват экрана недоступен в момент UAC/secure desktop или переключения
/// сессии — экранные тесты в такие моменты пропускаются, а не падают.
pub(crate) fn wait_capture() -> bool {
    for _ in 0..10 {
        if screen::capture::Capture::primary().is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    false
}

#[track_caller]
fn wait_for(check: impl Fn() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "состояние не обновилось"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

// The local relay certificate is trusted only by the two test endpoints.
fn test_transport(rt: &Runtime, nodes: &[&Arc<Mutex<Core>>], relayed: bool) -> impl Send {
    use iroh::{endpoint::presets, Endpoint, RelayMode};
    let nodes = nodes
        .iter()
        .map(|core| core.lock().node.clone())
        .collect::<Vec<_>>();
    rt.block_on(async move {
        let (map, _, server) = iroh::test_utils::run_relay_server().await.unwrap();
        let lookup = iroh::test_utils::DnsPkarrServer::run().await.unwrap();
        for node in &nodes {
            let builder = Endpoint::builder(presets::Minimal)
                .preset(lookup.preset())
                .relay_mode(RelayMode::Custom(map.clone()))
                .ca_tls_config(CaTlsConfig::insecure_skip_verify());
            let builder = if relayed {
                builder.clear_ip_transports()
            } else {
                builder
            };
            node.start_overlay_with(builder).await.unwrap();
            tokio::time::timeout(Duration::from_secs(8), node.overlay_online())
                .await
                .unwrap();
            lookup
                .on_endpoint(&node.overlay_address().unwrap().id, Duration::from_secs(5))
                .await
                .unwrap();
        }
        (server, lookup)
    })
}

#[test]
fn two_backends_friend_invite_message_file_and_call_signalling() {
    chat_and_file(None);
}

#[test]
fn message_file_and_call_signalling_over_relay() {
    chat_and_file(Some(true));
}

#[test]
fn virtual_chat_and_file_over_direct_quic() {
    chat_and_file(Some(false));
}

#[test]
fn two_hop_friend_invite_via_connect_proxy() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, ba) = dir.peer(&rt, "Origin");
    let (b, bb) = dir.peer(&rt, "Recipient");
    let aid = a.lock().identity.user_id();
    ba.run();
    bb.run();
    // Первый хоп (CONNECT-прокси) + relay; весь трафик узлов идёт через прокси.
    // DNS не нужен: relay второго хопа передаётся прямо в приглашении.
    let _server = rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hop_addr = listener.local_addr().unwrap();
        tokio::spawn(crate::hop::serve(listener));
        let (map, _, server) = iroh::test_utils::run_relay_server().await.unwrap();
        for core in [&a, &b] {
            let node = core.lock().node.clone();
            let builder = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
                .relay_mode(iroh::RelayMode::Custom(map.clone()))
                .ca_tls_config(CaTlsConfig::insecure_skip_verify())
                .clear_ip_transports()
                .proxy_url(format!("http://{hop_addr}").parse().unwrap());
            node.start_overlay_with(builder).await.unwrap();
            tokio::time::timeout(Duration::from_secs(20), node.overlay_online())
                .await
                .unwrap();
        }
        server
    });
    let b_relay = b
        .lock()
        .node
        .overlay_address()
        .unwrap()
        .relay_urls()
        .next()
        .unwrap()
        .to_string();
    let invitation = network::vlan::with_relay(
        network::vlan::invitation(&b.lock().identity.public_key().to_bytes()),
        &b_relay,
    );
    a.lock()
        .cmd_tx
        .send(Cmd::FriendRequestAddr(invitation))
        .unwrap();
    wait_for(|| b.lock().friend_requests.iter().any(|r| r.user_id == aid));
}

#[test]
fn virtual_screen_over_direct_quic() {
    screen_over_transport(Some(false));
}

#[test]
fn direct_p2p_mesh_no_relay_no_dns() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, ba) = dir.peer(&rt, "A");
    let (b, bb) = dir.peer(&rt, "B");
    let (c, cc) = dir.peer(&rt, "C");
    ba.run();
    bb.run();
    cc.run();
    // Прямой транспорт: Minimal + RelayMode::Disabled, без DNS/pkarr и relay.
    rt.block_on(async {
        for core in [&a, &b, &c] {
            let node = core.lock().node.clone();
            node.start_overlay_with(network::overlay::internet_builder(None, true))
                .await
                .unwrap();
        }
    });
    let cores = [&a, &b, &c];
    // Все пары одновременно (mesh), dial по прямым endpoint'ам из «приглашения».
    for i in 0..3 {
        for j in 0..3 {
            if i == j {
                continue;
            }
            let (x, y) = (cores[i], cores[j]);
            let y_id = y.lock().identity.user_id();
            let y_key = y.lock().identity.public_key().to_bytes();
            let eps: Vec<std::net::SocketAddr> = y
                .lock()
                .node
                .overlay_address()
                .unwrap()
                .ip_addrs()
                .copied()
                .collect();
            assert!(!eps.is_empty(), "у узла должны быть прямые адреса");
            let x_node = x.lock().node.clone();
            let dest = network::vlan::Destination {
                relay: None,
                relay_url: None,
                eps,
                id: y_id,
                lan: None,
                key: Some(y_key),
            };
            rt.block_on(x_node.connect_virtual(dest)).unwrap();
            assert!(x_node.is_connected(y_id));
            assert_eq!(x_node.route(y_id).unwrap().route_name(), "Прямое соединение");
        }
    }
}

#[test]
fn virtual_invitation_prefers_lan_and_remembers_short_address() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, backend_a) = dir.peer(&rt, "Origin");
    let (b, backend_b) = dir.peer(&rt, "Recipient");
    let aid = a.lock().identity.user_id();
    let bid = b.lock().identity.user_id();
    let port = b.lock().actual_tcp_port;
    let invitation = network::vlan::invitation(&b.lock().identity.public_key().to_bytes());
    let short = network::vlan::Address::from(bid).to_string();
    assert!(a.lock().resolve_virtual(&short).is_err());
    backend_a.run();
    backend_b.run();
    let _relay = test_transport(&rt, &[&a, &b], true);
    a.lock()
        .addr_book
        .insert(bid, ([127, 0, 0, 1], port).into());
    a.lock()
        .cmd_tx
        .send(Cmd::FriendRequestAddr(invitation))
        .unwrap();
    wait_for(|| b.lock().friend_requests.iter().any(|r| r.user_id == aid));
    b.lock().cmd_tx.send(Cmd::FriendAccept(aid)).unwrap();
    wait_for(|| a.lock().friends.iter().any(|f| f.profile.user_id == bid));
    assert_eq!(a.lock().node.route(bid).unwrap().route_name(), "LAN");
    assert_eq!(a.lock().resolve_virtual(&short).unwrap().0, bid);
    assert!(a.lock().destination(bid).key.is_some());
}

#[test]
fn virtual_stale_lan_falls_back_to_relay_then_upgrades_to_lan() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, backend_a) = dir.peer(&rt, "Origin");
    let (b, backend_b) = dir.peer(&rt, "Recipient");
    let (other, backend_other) = dir.peer(&rt, "Unrelated");
    let node = a.lock().node.clone();
    let bid = b.lock().identity.user_id();
    let port = b.lock().actual_tcp_port;
    let mut dest = network::vlan::Destination {
        relay: None,
        relay_url: None,
        eps: Vec::new(),
        id: bid,
        key: Some(b.lock().identity.public_key().to_bytes()),
        lan: Some(([127, 0, 0, 1], other.lock().actual_tcp_port).into()),
    };
    backend_a.run();
    backend_b.run();
    backend_other.run();
    let _relay = test_transport(&rt, &[&a, &b], true);
    assert_eq!(rt.block_on(node.connect_virtual(dest.clone())).unwrap(), bid);
    assert!(!node.is_connected(other.lock().identity.user_id()));
    assert_eq!(node.route(bid).unwrap().route_name(), "Ретранслятор");
    dest.lan = Some(([127, 0, 0, 1], port).into());
    assert_eq!(rt.block_on(node.connect_virtual(dest)).unwrap(), bid);
    wait_for(|| {
        b.lock()
            .node
            .route(node.self_id)
            .is_some_and(|p| p.media.is_none())
    });
    assert_eq!(node.route(bid).unwrap().route_name(), "LAN");
    assert!(matches!(
        rt.block_on(node.request(bid, Request::Ping, Duration::from_secs(3)))
            .unwrap(),
        ResponseBody::Pong { .. }
    ));
}

fn chat_and_file(overlay: Option<bool>) {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, backend_a) = dir.peer(&rt, "Аня");
    let (b, backend_b) = dir.peer(&rt, "Олег");
    let aid = a.lock().identity.user_id();
    let bid = b.lock().identity.user_id();
    let port = b.lock().settings.tcp_port;
    backend_a.run();
    backend_b.run();
    let send = |core: &Arc<Mutex<Core>>, cmd| core.lock().cmd_tx.send(cmd).unwrap();
    let _relay = overlay.map(|relay| test_transport(&rt, &[&a, &b], relay));
    let address = if overlay.is_some() {
        network::vlan::invitation(&b.lock().identity.public_key().to_bytes())
    } else {
        format!("127.0.0.1:{port}")
    };
    send(&a, Cmd::FriendRequestAddr(address.clone()));
    wait_for(|| b.lock().friend_requests.iter().any(|p| p.user_id == aid));
    send(&b, Cmd::FriendAccept(aid));
    wait_for(|| a.lock().friends.iter().any(|f| f.profile.user_id == bid));
    if overlay == Some(false) {
        wait_for(|| {
            a.lock()
                .node
                .route(bid)
                .is_some_and(|p| p.route_name() == "Прямое соединение")
        });
    }
    if overlay == Some(true) {
        let c = a.lock();
        assert_eq!(
            c.node.peers.lock()[&bid]
                .media
                .as_ref()
                .unwrap()
                .route_name(),
            "Ретранслятор"
        );
        assert!(address.ends_with(&c.settings.contact_keys[&bid.to_hex()]));
    }
    send(
        &a,
        Cmd::CreateChat {
            name: "Общий".into(),
            invitees: vec![bid],
        },
    );
    wait_for(|| !b.lock().invites.is_empty());
    let (chat, token) = b.lock().invites[0].clone();
    let cid = chat.chat_id;
    send(
        &b,
        Cmd::AcceptInvite {
            chat_id: cid,
            token,
        },
    );
    wait_for(|| b.lock().active == Some(cid));
    send(
        &b,
        Cmd::Send {
            chat_id: cid,
            body: "Проверка".into(),
            reply_to: None,
            attachments: vec![],
        },
    );
    wait_for(|| {
        a.lock().chats[&cid].messages.len() == 1 && b.lock().chats[&cid].pending.is_empty()
    });
    let mid = a.lock().chats[&cid].messages[0].message_id;
    send(
        &b,
        Cmd::EditMsg {
            chat_id: cid,
            message_id: mid,
            body: "Исправлено".into(),
        },
    );
    wait_for(|| b.lock().chats[&cid].messages[0].body_md == "Исправлено");
    let bytes = vec![42u8; 2 * limits::FILE_CHUNK_BYTES + 71];
    let path = dir.0.join("проверка.bin");
    std::fs::write(&path, &bytes).unwrap();
    send(&b, Cmd::AttachFile { chat_id: cid, path });
    wait_for(|| b.lock().chats[&cid].messages.len() == 2);
    let meta = b.lock().chats[&cid].messages[1].attachments[0].clone();
    let dest = dir.0.join("получено.bin");
    send(
        &b,
        Cmd::DownloadFile {
            chat_id: cid,
            meta: meta.clone(),
            dest: dest.clone(),
        },
    );
    wait_for(|| dest.exists());
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    let mut invalid = meta;
    invalid.sha256_hex = "00".repeat(32);
    std::fs::write(&dest, b"original").unwrap();
    send(
        &b,
        Cmd::DownloadFile {
            chat_id: cid,
            meta: invalid,
            dest: dest.clone(),
        },
    );
    wait_for(|| b.lock().transfers.iter().any(|t| t.error.is_some()));
    assert_eq!(std::fs::read(&dest).unwrap(), b"original");
    let file_id = a.lock().chats[&cid].messages[1].message_id;
    send(
        &a,
        Cmd::DeleteMsg {
            chat_id: cid,
            message_id: file_id,
        },
    );
    wait_for(|| {
        a.lock().chats[&cid].messages.len() == 1 && b.lock().chats[&cid].messages.len() == 1
    });
    assert!(!history::cache_load(&b.lock(), cid)
        .iter()
        .any(|m| m.message_id == file_id));
    assert_eq!(std::fs::read(&dest).unwrap(), b"original");
    send(&b, Cmd::StartCall(cid));
    wait_for(|| a.lock().call_rooms.contains_key(&cid) && b.lock().engine.is_some());
    assert!(a.lock().call.active.is_none());
    send(&b, Cmd::LeaveCall);
    wait_for(|| !a.lock().call_rooms.contains_key(&cid));
    send(
        &a,
        Cmd::Send {
            chat_id: cid,
            body: "Получено".into(),
            reply_to: None,
            attachments: vec![],
        },
    );
    wait_for(|| {
        a.lock().chats[&cid]
            .statuses
            .values()
            .any(|s| matches!(s, MsgStatus::Delivered))
    });
    let version = a.lock().chats[&cid].info.as_ref().unwrap().version;
    send(
        &a,
        Cmd::TransferOwner {
            chat_id: cid,
            new_owner: bid,
            version,
        },
    );
    wait_for(|| b.lock().chats[&cid].info.as_ref().unwrap().owner_id == bid);
    send(
        &b,
        Cmd::Rename {
            chat_id: cid,
            name: "Новый чат".into(),
        },
    );
    wait_for(|| a.lock().chats[&cid].name() == "Новый чат");
    send(
        &b,
        Cmd::DeleteChat {
            chat_id: cid,
            name: "Новый чат".into(),
        },
    );
    wait_for(|| a.lock().chats.is_empty() && b.lock().chats.is_empty());
}

#[test]
fn two_backends_voice_route_survives_muted_mics_and_detects_missing_udp() {
    voice_over_transport(None);
}

#[test]
fn two_backends_voice_over_relay() {
    voice_over_transport(Some(true));
}

#[test]
fn two_backends_voice_over_direct_quic() {
    voice_over_transport(Some(false));
}

fn voice_over_transport(overlay: Option<bool>) {
    voice_scenario(overlay, false)
}

#[test]
#[ignore = "Requires an interactive Windows desktop for local DXGI and loopback relay"]
fn simultaneous_voice_screen_and_file() {
    let _desktop = DESKTOP.lock();
    assert!(wait_capture());
    voice_scenario(Some(true), true);
}

fn voice_scenario(overlay: Option<bool>, mixed: bool) {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, backend_a) = dir.peer(&rt, "Аня");
    let (b, backend_b) = dir.peer(&rt, "Олег");
    for core in [&a, &b] {
        let mut c = core.lock();
        c.settings.voice_port = 0;
        c.settings.ptt = true;
        c.settings.mode = "ull".into();
    }
    let bid = b.lock().identity.user_id();
    let port = b.lock().settings.tcp_port;
    backend_a.run();
    backend_b.run();
    let send = |core: &Arc<Mutex<Core>>, cmd| core.lock().cmd_tx.send(cmd).unwrap();
    let _relay = overlay.map(|relay| test_transport(&rt, &[&a, &b], relay));
    let address = if overlay.is_some() {
        network::vlan::invitation(&b.lock().identity.public_key().to_bytes())
    } else {
        format!("127.0.0.1:{port}")
    };
    send(&a, Cmd::FriendRequestAddr(address.clone()));
    let aid = a.lock().identity.user_id();
    wait_for(|| b.lock().friend_requests.iter().any(|p| p.user_id == aid));
    send(&b, Cmd::FriendAccept(aid));
    wait_for(|| a.lock().friends.iter().any(|f| f.profile.user_id == bid));
    if overlay == Some(false) {
        wait_for(|| {
            a.lock()
                .node
                .route(bid)
                .is_some_and(|p| p.route_name() == "Прямое соединение")
        });
    }
    if overlay == Some(true) {
        let c = a.lock();
        assert_eq!(
            c.node.peers.lock()[&bid]
                .media
                .as_ref()
                .unwrap()
                .route_name(),
            "Ретранслятор"
        );
        assert!(address.ends_with(&c.settings.contact_keys[&bid.to_hex()]));
    }
    send(
        &a,
        Cmd::CreateChat {
            name: "Проверка голоса".into(),
            invitees: vec![bid],
        },
    );
    wait_for(|| !b.lock().invites.is_empty());
    let (chat, token) = b.lock().invites[0].clone();
    send(
        &b,
        Cmd::AcceptInvite {
            chat_id: chat.chat_id,
            token,
        },
    );
    wait_for(|| b.lock().active == Some(chat.chat_id));

    if overlay == Some(false) {
        wait_for(|| {
            a.lock().node.peers.lock()[&bid]
                .media
                .as_ref()
                .unwrap()
                .route_name()
                == "Прямое соединение"
        });
    }
    send(&a, Cmd::StartCall(chat.chat_id));
    wait_for(|| {
        b.lock()
            .call_rooms
            .get(&chat.chat_id)
            .is_some_and(|r| r.participants.len() == 1)
    });
    assert!(b.lock().call.active.is_none());
    let initial_session = b.lock().call_rooms[&chat.chat_id].session_id.clone();
    send(&b, Cmd::StartCall(chat.chat_id));
    let voice_link = |core: &Arc<Mutex<Core>>| {
        core.lock()
            .engine
            .as_ref()
            .and_then(|e| e.shared.stats().first().cloned())
    };
    for core in [&a, &b] {
        wait_for(|| voice_link(core).is_some_and(|s| s.link == audio::VoiceLink::Receiving));
        assert_eq!(
            voice_link(core).unwrap().received,
            0,
            "PTT выключает микрофон, UDP остаётся доступен"
        );
    }

    assert_eq!(
        b.lock().call.active.as_ref().unwrap().session_id,
        initial_session
    );
    if mixed {
        send(&a, Cmd::StartScreenCall);
        wait_for(|| b.lock().incoming_screen.is_some());
        send(&b, Cmd::AcceptScreen);
        let packets = || {
            b.lock()
                .screen_view
                .as_ref()
                .map_or(0, |v| v.handle.stats.lock().unwrap().recv_packets)
        };
        wait_for(|| {
            b.lock()
                .screen_view
                .as_ref()
                .is_some_and(|v| v.handle.latest.lock().unwrap().is_some())
        });
        let path = dir.0.join("load.bin");
        let bytes = vec![47; 16 * 1024 * 1024];
        std::fs::write(&path, &bytes).unwrap();
        let start = Instant::now();
        let before = packets();
        let attachment = || {
            a.lock().chats[&chat.chat_id]
                .messages
                .iter()
                .flat_map(|m| m.attachments.iter())
                .next()
                .cloned()
        };
        send(
            &b,
            Cmd::AttachFile {
                chat_id: chat.chat_id,
                path,
            },
        );
        let mut sent = 0;
        while attachment().is_none() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "file upload stalled"
            );
            assert_pcm_delivered(&rt, &b, &a);
            sent += 8;
            std::thread::sleep(Duration::from_millis(70));
        }
        let count = packets() - before;
        eprintln!(
            "16 MiB upload + {sent} encrypted voice packets + {count} screen packets in {:?}",
            start.elapsed()
        );
        assert!(sent >= 8 && count > 0);
        let dest = dir.0.join("copy.bin");
        send(
            &b,
            Cmd::DownloadFile {
                chat_id: chat.chat_id,
                meta: attachment().unwrap(),
                dest: dest.clone(),
            },
        );
        let start = Instant::now();
        while !dest.exists() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "file download stalled"
            );
            assert_pcm_delivered(&rt, &a, &b);
            std::thread::sleep(Duration::from_millis(70));
        }
        assert_eq!(std::fs::read(dest).unwrap(), bytes);
        send(&a, Cmd::StopScreen);
        wait_for(|| b.lock().screen_view.is_none());
    }
    assert_pcm_delivered(&rt, &a, &b);
    assert_pcm_delivered(&rt, &b, &a);
    if overlay.is_none() {
        // TCP остаётся подключён, но заведомо неверный UDP-порт исключает голосовой обмен.
        let sink = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let b_port = b.lock().actual_voice_port;
        let a_engine = a.lock().engine.as_ref().unwrap().shared.clone();
        let set_port = |port| {
            let mut c = a.lock();
            let remote = c
                .call
                .active
                .as_mut()
                .unwrap()
                .participants
                .iter_mut()
                .find(|p| p.profile.user_id == bid)
                .unwrap();
            remote.udp_port = port;
        };
        set_port(sink.local_addr().unwrap().port());
        a_engine.add_peer(ssrc_of(bid), sink.local_addr().unwrap());
        wait_for(|| voice_link(&a).is_some_and(|s| s.link == audio::VoiceLink::NoPackets));
        assert!(a.lock().node.is_connected(bid));
        set_port(b_port);
        a_engine.add_peer(ssrc_of(bid), SocketAddr::from(([127, 0, 0, 1], b_port)));
        wait_for(|| voice_link(&a).is_some_and(|s| s.link == audio::VoiceLink::Receiving));
    }
    send(&a, Cmd::LeaveCall);
    wait_for(|| {
        a.lock().engine.is_none()
            && b.lock()
                .call
                .active
                .as_ref()
                .is_some_and(|r| r.participants.len() == 1)
    });
    assert_eq!(
        b.lock().call.active.as_ref().unwrap().session_id,
        initial_session
    );
    send(&a, Cmd::StartCall(chat.chat_id));
    for core in [&a, &b] {
        wait_for(|| voice_link(core).is_some_and(|s| s.link == audio::VoiceLink::Receiving));
    }
    assert_eq!(
        a.lock().call.active.as_ref().unwrap().session_id,
        initial_session
    );
    assert_pcm_delivered(&rt, &a, &b);
    assert_pcm_delivered(&rt, &b, &a);
    send(&a, Cmd::LeaveCall);
    send(&b, Cmd::LeaveCall);
    wait_for(|| a.lock().engine.is_none() && b.lock().engine.is_none());
    wait_for(|| {
        !a.lock().call_rooms.contains_key(&chat.chat_id)
            && !b.lock().call_rooms.contains_key(&chat.chat_id)
    });
}

fn assert_pcm_delivered(rt: &Runtime, source: &Arc<Mutex<Core>>, target: &Arc<Mutex<Core>>) {
    let (target_id, port) = {
        let c = target.lock();
        (c.identity.user_id(), c.actual_voice_port)
    };
    let (engine, peer) = {
        let c = source.lock();
        let peer = c.node.peers.lock()[&target_id].clone();
        (c.engine.as_ref().unwrap().shared.clone(), peer)
    };
    let addr = if let Some(bridge) = peer.media {
        rt.block_on(async {
            bridge
                .media_addr(
                    network::overlay::MediaLane::Voice,
                    engine.udp.local_addr().unwrap().port(),
                )
                .unwrap()
        })
    } else {
        SocketAddr::new(peer.addr.ip(), port)
    };
    let cipher = crypto::VoiceCipher::new(&engine.cfg.key);
    let sample = std::iter::repeat_n(0i16, 480);
    let payload: Vec<_> = sample.flat_map(i16::to_le_bytes).collect();
    let mut header = Vec::new();
    let received = || {
        target
            .lock()
            .engine
            .as_ref()
            .unwrap()
            .shared
            .stats()
            .into_iter()
            .find(|stats| stats.ssrc == engine.cfg.ssrc)
            .map_or(0, |stats| stats.received)
    };
    let prior = received();
    for _ in 0..8 {
        let frame = engine
            .cfg
            .frame_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        VoiceHeader {
            ssrc: engine.cfg.ssrc,
            seq: frame as u16,
            timestamp: frame,
            flags: audio::VoiceCodec::Pcm as u8,
        }
        .encode(&mut header);
        engine
            .udp
            .send_to(&cipher.seal(&header, &payload).unwrap(), addr)
            .unwrap();
    }
    wait_for(|| received() >= prior + 8);
}

#[test]
fn three_group_members_join_one_room_without_the_chat_host_in_the_call() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, a_backend) = dir.peer(&rt, "Хост");
    let (b, b_backend) = dir.peer(&rt, "Борис");
    let (c, c_backend) = dir.peer(&rt, "Вика");
    let aid = a.lock().identity.user_id();
    let bid = b.lock().identity.user_id();
    let cid = c.lock().identity.user_id();
    let port = a.lock().actual_tcp_port;
    for core in [&a, &b, &c] {
        let mut state = core.lock();
        state.settings.voice_port = 0;
        state.settings.ptt = true;
    }
    a_backend.run();
    b_backend.run();
    c_backend.run();
    let send = |state: &Arc<Mutex<Core>>, cmd| state.lock().cmd_tx.send(cmd).unwrap();
    for (peer, id) in [(&b, bid), (&c, cid)] {
        send(peer, Cmd::FriendRequestAddr(format!("127.0.0.1:{port}")));
        wait_for(|| a.lock().friend_requests.iter().any(|r| r.user_id == id));
        send(&a, Cmd::FriendAccept(id));
        wait_for(|| peer.lock().friends.iter().any(|f| f.profile.user_id == aid));
    }
    send(
        &a,
        Cmd::CreateChat {
            name: "Группа".into(),
            invitees: vec![bid, cid],
        },
    );
    for peer in [&b, &c] {
        wait_for(|| !peer.lock().invites.is_empty());
        let (chat, token) = peer.lock().invites[0].clone();
        send(
            peer,
            Cmd::AcceptInvite {
                chat_id: chat.chat_id,
                token,
            },
        );
        wait_for(|| peer.lock().active == Some(chat.chat_id));
    }
    let chat = a.lock().active.unwrap();
    assert!(!b.lock().node.is_connected(cid));
    send(&b, Cmd::StartCall(chat));
    send(&c, Cmd::StartCall(chat));
    for peer in [&b, &c] {
        wait_for(|| {
            peer.lock()
                .call
                .active
                .as_ref()
                .is_some_and(|call| call.participants.len() == 2)
        });
    }
    assert!(a.lock().call.active.is_none());
    let sid = a.lock().call_rooms[&chat].session_id.clone();
    for peer in [&b, &c] {
        assert_eq!(peer.lock().call.active.as_ref().unwrap().session_id, sid);
    }
    for (from, to) in [(&b, &c), (&c, &b)] {
        wait_for(|| {
            from.lock().engine.as_ref().is_some_and(|e| {
                e.shared
                    .stats()
                    .iter()
                    .any(|s| s.link == audio::VoiceLink::Receiving)
            })
        });
        assert_pcm_delivered(&rt, from, to);
    }
    send(&a, Cmd::StartCall(chat));
    for state in [&a, &b, &c] {
        wait_for(|| {
            state
                .lock()
                .call
                .active
                .as_ref()
                .is_some_and(|call| call.participants.len() == 3 && call.session_id == sid)
        });
    }
    for state in [&a, &b, &c] {
        send(state, Cmd::LeaveCall);
    }
    for state in [&a, &b, &c] {
        wait_for(|| !state.lock().call_rooms.contains_key(&chat));
    }
}

#[test]
fn declined_chat_invite_is_removed_after_host_confirms() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, a_backend) = dir.peer(&rt, "Хост");
    let (b, b_backend) = dir.peer(&rt, "Гость");
    let bid = b.lock().identity.user_id();
    let port = b.lock().actual_tcp_port;
    a_backend.run();
    b_backend.run();
    let send = |state: &Arc<Mutex<Core>>, cmd| state.lock().cmd_tx.send(cmd).unwrap();
    send(&a, Cmd::Connect(format!("127.0.0.1:{port}")));
    wait_for(|| a.lock().node.is_connected(bid));
    send(
        &a,
        Cmd::CreateChat {
            name: "Приглашение".into(),
            invitees: vec![bid],
        },
    );
    wait_for(|| !b.lock().invites.is_empty());
    let (chat, token) = b.lock().invites[0].clone();
    assert!(b
        .lock()
        .storage
        .setting("pending_chat_invites")
        .is_some_and(|saved| saved.contains(&chat.chat_id.to_string())));
    send(
        &b,
        Cmd::DeclineInvite {
            chat_id: chat.chat_id,
            token,
        },
    );
    wait_for(|| b.lock().invites.is_empty());
    assert!(a.lock().host.pending_invites_for(bid).is_empty());
    assert_eq!(
        b.lock().storage.setting("pending_chat_invites").as_deref(),
        Some("[]")
    );
}

#[test]
fn two_backends_screen_share_control_and_stop() {
    screen_over_transport(None);
}

#[test]
fn two_backends_screen_share_control_and_stop_over_relay() {
    screen_over_transport(Some(true));
}

fn screen_over_transport(overlay: Option<bool>) {
    let _desktop = DESKTOP.lock();
    if !wait_capture() {
        eprintln!("пропущено: захват экрана недоступен (UAC/secure desktop)");
        return;
    }
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, backend_a) = dir.peer(&rt, "Аня");
    let (b, backend_b) = dir.peer(&rt, "Олег");
    let aid = a.lock().identity.user_id();
    let bid = b.lock().identity.user_id();
    let port = b.lock().settings.tcp_port;
    backend_a.run();
    backend_b.run();
    let send = |core: &Arc<Mutex<Core>>, cmd| core.lock().cmd_tx.send(cmd).unwrap();
    let _relay = overlay.map(|relay| test_transport(&rt, &[&a, &b], relay));
    let address = if overlay.is_some() {
        network::vlan::invitation(&b.lock().identity.public_key().to_bytes())
    } else {
        format!("127.0.0.1:{port}")
    };
    send(&a, Cmd::FriendRequestAddr(address.clone()));
    wait_for(|| b.lock().friend_requests.iter().any(|p| p.user_id == aid));
    send(&b, Cmd::FriendAccept(aid));
    wait_for(|| a.lock().friends.iter().any(|f| f.profile.user_id == bid));
    if overlay == Some(false) {
        wait_for(|| {
            a.lock()
                .node
                .route(bid)
                .is_some_and(|p| p.route_name() == "Прямое соединение")
        });
    }
    if overlay == Some(true) {
        let c = a.lock();
        assert_eq!(
            c.node.peers.lock()[&bid]
                .media
                .as_ref()
                .unwrap()
                .route_name(),
            "Ретранслятор"
        );
        assert!(address.ends_with(&c.settings.contact_keys[&bid.to_hex()]));
    }

    rt.block_on(screen_session::offer(&a, bid));
    wait_for(|| b.lock().incoming_screen.is_some());
    send(&b, Cmd::AcceptScreen);
    wait_for(|| a.lock().screen_host.is_some() && b.lock().screen_view.is_some());
    // кадры доходят до зрителя по UDP (программный кодер стартует медленнее
    // под нагрузкой всего набора тестов — даём запас)
    let start = Instant::now();
    while !b
        .lock()
        .screen_view
        .as_ref()
        .is_some_and(|v| v.handle.latest.lock().unwrap().is_some())
    {
        assert!(start.elapsed() < Duration::from_secs(15), "кадры не дошли");
        std::thread::sleep(Duration::from_millis(20));
    }
    {
        let c = a.lock();
        let stats = c.screen_host.as_ref().unwrap().handle.stats.lock().unwrap();
        let other = b.lock();
        let s = other
            .screen_view
            .as_ref()
            .unwrap()
            .handle
            .stats
            .lock()
            .unwrap();
        eprintln!(
            "screen test transport={overlay:?} encoder={} gpu={} first decoded={:?}ms",
            stats.encoder, stats.gpu_conversion, s.first_frame_ms
        );
    }
    send(&b, Cmd::AskControl);
    wait_for(|| a.lock().desktop.prompt.is_some());
    let ask = a.lock().desktop.prompt.clone().unwrap();
    assert!(ask.control);
    assert!(!a.lock().screen_host.as_ref().unwrap().handle.control());
    send(&a, Cmd::DesktopDecide(ask.id, Some(DesktopMode::Full)));
    wait_for(|| {
        b.lock()
            .screen_view
            .as_ref()
            .is_some_and(|v| v.control_allowed)
    });
    b.lock().screen_view.as_mut().unwrap().capture_input = true;
    // Test the authenticated clipboard wire path without changing the OS clipboard.
    let session_id = b.lock().screen_view.as_ref().unwrap().session_id.clone();
    let transfer = uuid::Uuid::new_v4().to_string();
    let node = b.lock().node.clone();
    let clip = |op| {
        rt.block_on(node.request(
            aid,
            Request::ScreenClipboard {
                session_id: session_id.clone(),
                transfer: transfer.clone(),
                op,
            },
            Duration::from_secs(5),
        ))
    };
    let data = vec![43u8; 256 * 1024];
    use base64::Engine as _;
    clip(ClipOp::Begin(ClipMeta::Files(vec![(
        "пример.bin".into(),
        data.len() as u64,
    )])))
    .unwrap();
    clip(ClipOp::Write {
        offset: 0,
        bytes: base64::engine::general_purpose::STANDARD.encode(&data),
    })
    .unwrap();
    clip(ClipOp::Cancel).unwrap();

    std::thread::sleep(Duration::from_millis(300));
    send(&a, Cmd::SetScreenControl(false));
    wait_for(|| {
        b.lock()
            .screen_view
            .as_ref()
            .is_some_and(|v| !v.control_allowed && !v.capture_input)
    });
    assert!(clip(ClipOp::Begin(ClipMeta::Text(3))).is_err());
    send(&a, Cmd::StopScreen);
    wait_for(|| a.lock().screen_host.is_none() && b.lock().screen_view.is_none());
    send(&b, Cmd::DesktopConnect(aid, DesktopMode::Full, None));
    wait_for(|| a.lock().desktop.prompt.is_some());
    let id = a.lock().desktop.prompt.as_ref().unwrap().id.clone();
    send(&a, Cmd::DesktopDecide(id, Some(DesktopMode::View)));
    wait_for(|| a.lock().screen_host.is_some() && b.lock().screen_view.is_some());
    assert!(!a.lock().screen_host.as_ref().unwrap().handle.control());
    assert!(a.lock().call.active.is_none());
    send(&b, Cmd::StopScreen);
    wait_for(|| a.lock().screen_host.is_none() && b.lock().screen_view.is_none());
    if overlay.is_none() {
        let password = uuid::Uuid::new_v4().to_string();
        rt.block_on(desktop::set_password(
            &a,
            DesktopMode::Mouse,
            password.clone(),
        ));
        let hash = a.lock().settings.desktop_passwords[1].clone();
        assert!(hash.starts_with("$argon2id$") && !hash.contains(&password));
        for (mode, secret) in [
            (DesktopMode::Full, password.clone()),
            (DesktopMode::Mouse, "wrong".into()),
        ] {
            rt.block_on(desktop::connect(&b, aid, mode, Some(secret)));
            assert!(a.lock().desktop.prompt.is_none());
            assert!(b.lock().desktop.outgoing.is_none());
        }
        rt.block_on(desktop::connect(
            &b,
            aid,
            DesktopMode::Mouse,
            Some(password),
        ));
        {
            let mut c = a.lock();
            let p = c.desktop.prompt.as_mut().unwrap();
            assert!(p.automatic);
            assert!(p.until > Instant::now());
            p.until = Instant::now();
        }
        wait_for(|| {
            b.lock()
                .screen_view
                .as_ref()
                .is_some_and(|v| v.control_allowed)
        });
        assert_eq!(
            a.lock().screen_host.as_ref().unwrap().mode,
            DesktopMode::Mouse
        );
        assert!(b.lock().screen_view.as_ref().unwrap().mouse_only);
        send(&a, Cmd::StopScreen);
        wait_for(|| a.lock().screen_host.is_none() && b.lock().screen_view.is_none());
    }
}

#[test]
fn restored_history_and_tab_state() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (shared, _) = dir.peer(&rt, "Анна");
    for name in ["Первый", "Второй"] {
        rt.block_on(handle_cmd(
            &shared,
            Cmd::CreateChat {
                name: name.into(),
                invitees: vec![],
            },
        ));
    }
    let mut c = shared.lock();
    let id = c.active.unwrap();
    c.open_tab(id);
    assert_eq!(c.tabs.len(), 2);
    c.settings.pinned.push(id);
    c.save_settings();
    let mut cfg: Settings =
        toml::from_str(&std::fs::read_to_string(c.data_dir.join("config.toml")).unwrap()).unwrap();
    cfg.tcp_port = 0;
    let storage = c.storage.clone();
    let data_dir = c.data_dir.clone();
    let identity = c.identity.clone();
    drop(c);
    rt.block_on(handle_cmd(
        &shared,
        Cmd::Send {
            chat_id: id,
            body: "История".into(),
            reply_to: None,
            attachments: vec![],
        },
    ));
    let (restored, backend) = build_core(data_dir, identity, storage, cfg, [0; 32], &rt).unwrap();
    for cmd in backend.cmd_rx.try_iter() {
        rt.block_on(handle_cmd(&restored, cmd));
    }
    let mut c = restored.lock();
    assert_eq!(c.active, Some(id));
    assert_eq!(c.chats[&id].messages[0].body_md, "История");
    assert_eq!(c.settings.pinned, vec![id]);
    let other = UserId([7; 32]);
    apply_event(&mut c, other, Event::ChatDeleted { chat_id: id });
    assert!(c.chats.contains_key(&id));
    assert!(process_request(
        &mut c,
        other,
        Request::CallJoin {
            chat_id: id,
            expected_session: None,
            udp_port: 10000,
            tcp_port: 10001
        }
    )
    .is_err());
    c.close_tab(id);
    assert!(c.chats.contains_key(&id));
}

#[test]
fn old_settings_keep_user_preferences() {
    let s: Settings = toml::from_str("login = 'Лена'\ntheme = 'light'").unwrap();
    assert_eq!(s.login, "Лена");
    assert_eq!(s.theme, "light");
    assert!(s.pinned.is_empty());
}

#[test]
fn tcp_port_fallback_when_busy() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let make = |name: &str| {
        let path = dir.0.join(name);
        let id = Arc::new(Identity::load_or_create(&path.join("profiles")).unwrap());
        let settings = Settings {
            login: name.into(),
            tcp_port: 47850,
            discovery: false,
            ..Default::default()
        };
        build_core(
            path,
            id,
            Storage::open_memory().unwrap(),
            settings,
            [0; 32],
            &rt,
        )
        .unwrap()
    };
    let (a, _ba) = make("a");
    let (b, _bb) = make("b");
    let pa = a.lock().actual_tcp_port;
    let pb = b.lock().actual_tcp_port;
    assert_eq!(pa, 47850, "первый экземпляр занимает предпочитаемый порт");
    assert_ne!(pa, pb, "второй экземпляр берёт свободный порт, а не падает");
    assert_eq!(b.lock().settings.tcp_port, pb);
}

#[test]
fn client_cache_is_encrypted_and_readable_offline() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, _ba) = dir.peer(&rt, "Аня");
    let cid = ChatId::new();
    let msg = Message {
        message_id: MessageId::new(),
        chat_id: cid,
        seq: 1,
        author_id: a.lock().identity.user_id(),
        author_login: "Аня".into(),
        body_md: "секретная переписка".into(),
        reply_to: None,
        created_utc_ms: 1,
        edited_utc_ms: None,
        attachments: vec![],
    };
    {
        let c = a.lock();
        super::history::cache_store(&c, cid, std::slice::from_ref(&msg));
        // в БД лежит шифротекст, а не открытый текст
        let raw = c.storage.cache_load(&cid.0.to_string());
        assert_eq!(raw.len(), 1);
        assert!(!raw[0].2.windows(6).any(|w| w == "секрет".as_bytes()));
        let back = super::history::cache_load(&c, cid);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].body_md, msg.body_md);
        // другой профиль не расшифровывает
        let other = Identity::load_or_create(&dir.0.join("other")).unwrap();
        assert!(crypto::cache_open(&other.cache_key(), &raw[0].2).is_err());
        c.storage.cache_clear(&cid.0.to_string()).unwrap();
        assert!(super::history::cache_load(&c, cid).is_empty());
    }
}

#[test]
fn profile_login_avatar_sync_on_refresh() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, ba) = dir.peer(&rt, "Аня");
    let (b, bb) = dir.peer(&rt, "Олег");
    let aid = a.lock().identity.user_id();
    let bid = b.lock().identity.user_id();
    let port = b.lock().settings.tcp_port;
    ba.run();
    bb.run();
    let send = |core: &Arc<Mutex<Core>>, cmd| core.lock().cmd_tx.send(cmd).unwrap();
    send(&a, Cmd::FriendRequestAddr(format!("127.0.0.1:{port}")));
    wait_for(|| b.lock().friend_requests.iter().any(|p| p.user_id == aid));
    send(&b, Cmd::FriendAccept(aid));
    wait_for(|| a.lock().friends.iter().any(|f| f.profile.user_id == bid));
    // Аня меняет логин и аватар; Олег подтягивает их при обновлении профилей.
    a.lock().settings.login = "АннаНовая".into();
    a.lock().settings.avatar_b64 = "YWJj".into();
    rt.block_on(async {
        super::refresh_profiles(&b.lock(), &b);
    });
    wait_for(|| {
        b.lock().friends.iter().any(|f| {
            f.profile.user_id == aid
                && f.profile.login == "АннаНовая"
                && f.profile.avatar_b64 == "YWJj"
        })
    });
}

#[test]
fn mic_toggle_persists_pre_call_state() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, _ba) = dir.peer(&rt, "Аня");
    assert!(!a.lock().settings.mic_muted);
    rt.block_on(super::commands::handle_cmd(&a, Cmd::ToggleMic));
    assert!(
        a.lock().settings.mic_muted,
        "мут до звонка сохраняется в настройках"
    );
    rt.block_on(super::commands::handle_cmd(&a, Cmd::ToggleMic));
    assert!(!a.lock().settings.mic_muted);
}

#[test]
fn audio_restart_limited_per_minute_and_resets() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, _ba) = dir.peer(&rt, "Аня");
    let chat = ChatId(uuid::Uuid::new_v4());
    {
        let mut c = a.lock();
        let profile = c.self_profile();
        c.call
            .begin("s".into(), chat, "чат".into(), [1; 32], 0, profile)
            .unwrap();
        // spawned перезапуск упирается в joining_call и ничего не делает.
        c.joining_call = Some(chat);
    }
    let handle = rt.handle().clone();
    for _ in 0..3 {
        let mut c = a.lock();
        super::schedule_audio_restart(&mut c, &a, &handle);
        assert_eq!(
            c.call.active.as_ref().unwrap().phase,
            CallPhase::Reconnecting
        );
    }
    assert_eq!(a.lock().audio_restarts, 3);
    let toasts = a.lock().toasts.len();
    {
        let mut c = a.lock();
        super::schedule_audio_restart(&mut c, &a, &handle);
        assert_eq!(c.audio_restarts, 3, "четвёртая попытка за минуту запрещена");
        assert!(c.toasts.len() > toasts);
    }
    {
        let mut c = a.lock();
        c.audio_restart_at = Instant::now() - Duration::from_secs(61);
        super::schedule_audio_restart(&mut c, &a, &handle);
        assert_eq!(c.audio_restarts, 1, "после минуты счётчик сбрасывается");
    }
}

#[test]
#[ignore = "Requires an isolated interactive Windows desktop for live clicks"]
fn screen_click_injection_not_blocked_locally() {
    let _desktop = DESKTOP.lock();
    if !wait_capture() {
        eprintln!("пропущено: захват экрана недоступен (UAC/secure desktop)");
        return;
    }
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, ba) = dir.peer(&rt, "Аня");
    let (b, bb) = dir.peer(&rt, "Олег");
    let aid = a.lock().identity.user_id();
    let bid = b.lock().identity.user_id();
    let port = b.lock().settings.tcp_port;
    ba.run();
    bb.run();
    let send = |core: &Arc<Mutex<Core>>, cmd| core.lock().cmd_tx.send(cmd).unwrap();
    send(&a, Cmd::FriendRequestAddr(format!("127.0.0.1:{port}")));
    wait_for(|| b.lock().friend_requests.iter().any(|p| p.user_id == aid));
    send(&b, Cmd::FriendAccept(aid));
    wait_for(|| a.lock().friends.iter().any(|f| f.profile.user_id == bid));
    rt.block_on(screen_session::offer(&a, bid));
    wait_for(|| b.lock().incoming_screen.is_some());
    send(&b, Cmd::AcceptScreen);
    wait_for(|| a.lock().screen_host.is_some() && b.lock().screen_view.is_some());
    send(&b, Cmd::AskControl);
    wait_for(|| a.lock().desktop.prompt.is_some());
    let ask = a.lock().desktop.prompt.clone().unwrap();
    send(&a, Cmd::DesktopDecide(ask.id, Some(DesktopMode::Full)));
    wait_for(|| {
        b.lock()
            .screen_view
            .as_ref()
            .is_some_and(|v| v.control_allowed)
    });
    b.lock().screen_view.as_mut().unwrap().capture_input = true;
    send(
        &b,
        Cmd::SendScreenInput(vec![
            InputEvent::MouseMove { x: 0.5, y: 0.5 },
            InputEvent::MouseButton {
                button: 0,
                down: true,
            },
            InputEvent::MouseButton {
                button: 0,
                down: false,
            },
        ]),
    );
    std::thread::sleep(Duration::from_millis(700));
    let c = a.lock();
    let toasts: Vec<String> = c.toasts.iter().map(|t| t.text.clone()).collect();
    if c.screen_input_blocked {
        // UIPI при активном elevated-окне — корректное поведение, не регрессия.
        if toasts.iter().any(|t| t.contains("правами администратора")) {
            eprintln!("пропущено: активно окно с правами администратора (UIPI)");
            return;
        }
        panic!("клик заблокирован: {toasts:?}");
    }
}

#[test]
fn group_screen_one_controller_others_watch() {
    let _desktop = DESKTOP.lock();
    if !wait_capture() {
        eprintln!("пропущено: захват экрана недоступен (UAC/secure desktop)");
        return;
    }
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, ab) = dir.peer(&rt, "Хост");
    let (b, bb) = dir.peer(&rt, "Борис");
    let (c, cb) = dir.peer(&rt, "Вика");
    let (d, db) = dir.peer(&rt, "Глеб");
    let aid = a.lock().identity.user_id();
    let bid = b.lock().identity.user_id();
    let cid = c.lock().identity.user_id();
    let did = d.lock().identity.user_id();
    let port = a.lock().actual_tcp_port;
    for core in [&a, &b, &c, &d] {
        let mut s = core.lock();
        s.settings.voice_port = 0;
        s.settings.ptt = true;
    }
    ab.run();
    bb.run();
    cb.run();
    db.run();
    let send = |core: &Arc<Mutex<Core>>, cmd| core.lock().cmd_tx.send(cmd).unwrap();
    for (peer, id) in [(&b, bid), (&c, cid), (&d, did)] {
        send(peer, Cmd::FriendRequestAddr(format!("127.0.0.1:{port}")));
        wait_for(|| a.lock().friend_requests.iter().any(|r| r.user_id == id));
        send(&a, Cmd::FriendAccept(id));
        wait_for(|| peer.lock().friends.iter().any(|f| f.profile.user_id == aid));
    }
    send(
        &a,
        Cmd::CreateChat {
            name: "Группа".into(),
            invitees: vec![bid, cid, did],
        },
    );
    for peer in [&b, &c, &d] {
        wait_for(|| !peer.lock().invites.is_empty());
        let (chat, token) = peer.lock().invites[0].clone();
        send(
            peer,
            Cmd::AcceptInvite {
                chat_id: chat.chat_id,
                token,
            },
        );
        wait_for(|| peer.lock().active == Some(chat.chat_id));
    }
    let chat = a.lock().active.unwrap();
    for peer in [&a, &b, &c, &d] {
        send(peer, Cmd::StartCall(chat));
    }
    for peer in [&a, &b, &c, &d] {
        wait_for(|| {
            peer.lock()
                .call
                .active
                .as_ref()
                .is_some_and(|call| call.participants.len() == 4)
        });
    }
    // Групповой показ: видео получают все трое собеседников.
    send(&a, Cmd::StartScreenCall);
    for peer in [&b, &c, &d] {
        wait_for(|| peer.lock().incoming_screen.is_some());
        send(peer, Cmd::AcceptScreen);
    }
    wait_for(|| {
        a.lock()
            .screen_host
            .as_ref()
            .is_some_and(|h| h.viewers.len() == 3)
    });
    for peer in [&b, &c, &d] {
        wait_for(|| peer.lock().screen_view.is_some());
    }
    // Управление берёт Борис; Вика и Глеб наблюдают.
    send(&b, Cmd::AskControl);
    wait_for(|| a.lock().desktop.prompt.is_some());
    let id = a.lock().desktop.prompt.as_ref().unwrap().id.clone();
    send(&a, Cmd::DesktopDecide(id, Some(DesktopMode::Full)));
    wait_for(|| {
        b.lock()
            .screen_view
            .as_ref()
            .is_some_and(|v| v.control_allowed)
    });
    assert!(!c.lock().screen_view.as_ref().unwrap().control_allowed);
    assert!(!d.lock().screen_view.as_ref().unwrap().control_allowed);
    assert_eq!(a.lock().screen_host.as_ref().unwrap().controller, Some(bid));
    // Действия управляющего видны всем зрителям (кадры идут каждому).
    b.lock().screen_view.as_mut().unwrap().capture_input = true;

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let ok = [&c, &d].iter().all(|p| {
            p.lock().screen_view.as_ref().is_some_and(|v| {
                v.handle.stats.lock().unwrap().recv_packets > 0
                    && v.handle.latest.lock().unwrap().is_some()
            })
        });
        if ok {
            break;
        }
        if Instant::now() > deadline {
            let host = a.lock().screen_host.as_ref().map(|h| {
                let s = h.handle.stats.lock().unwrap();
                format!(
                    "err={:?} submitted={} packets={} fps={}",
                    s.error, s.submitted, s.packets, s.fps
                )
            });
            let cs = c
                .lock()
                .screen_view
                .as_ref()
                .map(|v| v.handle.stats.lock().unwrap().recv_packets);
            let ds = d
                .lock()
                .screen_view
                .as_ref()
                .map(|v| v.handle.stats.lock().unwrap().recv_packets);
            panic!("кадры не дошли: host={host:?} c={cs:?} d={ds:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Передача управления другому зрителю: предыдущий теряет ввод.
    send(&c, Cmd::AskControl);
    wait_for(|| a.lock().desktop.prompt.is_some());
    let id = a.lock().desktop.prompt.as_ref().unwrap().id.clone();
    send(&a, Cmd::DesktopDecide(id, Some(DesktopMode::Full)));
    wait_for(|| {
        c.lock()
            .screen_view
            .as_ref()
            .is_some_and(|v| v.control_allowed)
    });
    wait_for(|| {
        b.lock()
            .screen_view
            .as_ref()
            .is_some_and(|v| !v.control_allowed)
    });
    assert_eq!(a.lock().screen_host.as_ref().unwrap().controller, Some(cid));
    // Зритель (он же управляющий) вышел — показ продолжается для остальных.
    send(&c, Cmd::StopScreen);
    wait_for(|| {
        a.lock()
            .screen_host
            .as_ref()
            .is_some_and(|h| h.viewers.len() == 2 && h.controller.is_none())
    });
    assert!(c.lock().screen_view.is_none());
    assert!(b.lock().screen_view.is_some());
    assert!(d.lock().screen_view.is_some());
    // Хост завершил показ — у всех зрителей просмотр закрыт.
    send(&a, Cmd::StopScreen);
    for peer in [&b, &d] {
        wait_for(|| peer.lock().screen_view.is_none());
    }
    wait_for(|| a.lock().screen_host.is_none());
}

#[test]
fn ctrl_esc_guard_lives_only_while_control_allowed() {
    let _desktop = DESKTOP.lock();
    if !wait_capture() {
        eprintln!("пропущено: захват экрана недоступен (UAC/secure desktop)");
        return;
    }
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let _enter = rt.enter();
    let (a, _ba) = dir.peer(&rt, "Хост");
    let handle = screen::host::start(screen::host::HostConfig {
        dest: "127.0.0.1:9".parse().unwrap(),
        key: [3; 32],
        fps: 10,
        bitrate: 1_000_000,
        max_width: 640,
        max_height: 360,
    })
    .unwrap();
    let peer = UserId::from_hex(&"ab".repeat(32)).unwrap();
    {
        let mut c = a.lock();
        c.screen_host = Some(ScreenHost {
            clipboard: Default::default(),
            mode: DesktopMode::Full,
            session_id: "s".into(),
            viewers: vec![screen_session::ViewerLink {
                peer,
                dest: std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
            }],
            controller: None,
            handle,
            started: Instant::now(),
        });
        screen_session::set_control(&mut c, true);
        assert!(
            c.ctrl_esc.is_some(),
            "Ctrl+Esc зарегистрирован при разрешении"
        );
        assert!(c.screen_host.as_ref().unwrap().handle.control());
    }
    // Send only to this test's hotkey thread, never the active desktop.
    wait_for(|| {
        a.lock()
            .ctrl_esc
            .as_ref()
            .is_some_and(|g| g.registered() || g.failed())
    });
    a.lock().ctrl_esc.as_ref().unwrap().post_hotkey();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut interrupted = false;
    while Instant::now() < deadline && !interrupted {
        interrupted = _ba
            .cmd_rx
            .try_iter()
            .any(|cmd| matches!(cmd, Cmd::InterruptScreenControl));
        if !interrupted {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(
        interrupted,
        "Ctrl+Esc на раздающей стороне должен прерывать управление"
    );
    rt.block_on(super::commands::handle_cmd(&a, Cmd::InterruptScreenControl));
    {
        let c = a.lock();
        assert!(c.ctrl_esc.is_none(), "после прерывания клавиша снята");
        assert!(!c.screen_host.as_ref().unwrap().handle.control());
        assert!(c.toasts.iter().any(|t| t.text.contains("Ctrl+Esc")));
    }
    {
        let mut c = a.lock();
        screen_session::set_control(&mut c, true);
        assert!(c.ctrl_esc.is_some());
        screen_session::stop_all(&mut c);
        assert!(c.ctrl_esc.is_none(), "при завершении показа клавиша снята");
        assert!(c.screen_host.is_none());
    }
}

#[test]
#[ignore = "Uses a public iroh relay with disposable identities"]
fn public_relay_friend_request_without_ip_or_lookup() {
    // Distinct relays, no direct IP and no DNS address publication.
    use iroh::RelayMode;
    let _ = tracing_subscriber::fmt()
        .with_env_filter("warn,network=info,iroh::socket::transports::relay=info")
        .try_init();
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, backend_a) = dir.peer(&rt, "Origin");
    let (b, backend_b) = dir.peer(&rt, "Recipient");
    let first = a.lock().node.clone();
    let second = b.lock().node.clone();
    let aid = first.self_id;
    let bid = second.self_id;
    backend_a.run();
    backend_b.run();
    rt.block_on(async {
        for (node, relay) in [
            (&first, iroh::defaults::prod::default_na_east_relay()),
            (&second, iroh::defaults::prod::default_eu_relay()),
        ] {
            let builder = network::overlay::internet_builder(None, false)
                .clear_ip_transports()
                .clear_address_lookup()
                .relay_mode(RelayMode::Custom(relay.into()));
            node.start_overlay_with(builder).await.unwrap();
            tokio::time::timeout(Duration::from_secs(20), node.overlay_online())
                .await
                .unwrap();
            assert!(node.relay_connected());
        }
    });
    let address = second.invitation();
    assert!(address.ends_with("?r=0"));
    let address = if std::env::var_os("ZVONOK_TEST_STALE_RELAY").is_some() {
        address.replace("?r=0", "?r=3")
    } else {
        address
    };
    let started = Instant::now();
    a.lock()
        .cmd_tx
        .send(Cmd::FriendRequestAddr(address))
        .unwrap();
    while !b.lock().friend_requests.iter().any(|r| r.user_id == aid) {
        assert!(
            started.elapsed() < Duration::from_secs(58),
            "Нет приглашения: {:?}",
            a.lock()
                .toasts
                .iter()
                .map(|t| t.text.clone())
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        first.peers.lock()[&bid]
            .media
            .as_ref()
            .unwrap()
            .route_name(),
        "Ретранслятор"
    );
    b.lock().cmd_tx.send(Cmd::FriendAccept(aid)).unwrap();
    wait_for(|| a.lock().friends.iter().any(|f| f.profile.user_id == bid));
    assert!(b.lock().friend_requests.is_empty());
    assert_eq!(a.lock().destination(bid).relay, Some(0));
    assert_eq!(b.lock().destination(aid).relay, Some(1));
    println!(
        "Friend request delivered and accepted over public relay in {:?}",
        started.elapsed()
    );
}

#[test]
#[ignore = "30-minute loopback relay load test, temporary profiles"]
fn relay_soak() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, ba) = dir.peer(&rt, "Origin");
    let (b, bb) = dir.peer(&rt, "Recipient");
    let first = a.lock().node.clone();
    let second = b.lock().node.clone();
    ba.run();
    bb.run();
    let _relay = test_transport(&rt, &[&a, &b], true);
    a.lock()
        .cmd_tx
        .send(Cmd::FriendRequestAddr(second.invitation()))
        .unwrap();
    wait_for(|| !b.lock().friend_requests.is_empty());
    b.lock()
        .cmd_tx
        .send(Cmd::FriendAccept(first.self_id))
        .unwrap();
    wait_for(|| !a.lock().friends.is_empty());
    let start = Instant::now();
    let mut samples = Vec::new();
    let mut peak = 0;
    println!("pid={}", std::process::id());
    rt.block_on(async {
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while start.elapsed() < Duration::from_secs(1800) {
            tick.tick().await;
            let at = Instant::now();
            let response = first
                .request(second.self_id, Request::Ping, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(matches!(response, ResponseBody::Pong { .. }));
            samples.push(at.elapsed().as_micros());
            let route = first.route(second.self_id).unwrap();
            peak = peak.max(route.backlog());
            if samples.len() % 600 == 0 {
                println!(
                    "elapsed={:?} n={} backlog={} route={}",
                    start.elapsed(),
                    samples.len(),
                    peak,
                    route.route_name()
                );
            }
        }
    });
    samples.sort_unstable();
    println!(
        "n={} p50={} p95={} max={} us",
        samples.len(),
        samples[samples.len() / 2],
        samples[samples.len() * 95 / 100],
        samples.last().unwrap()
    );
    first.route(second.self_id).unwrap().retire();
    wait_for(|| !first.is_connected(second.self_id));
}

#[test]
fn adapter_packet_over_relay_uses_authenticated_source_and_membership() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, ba) = dir.peer(&rt, "Alice");
    let (b, bb) = dir.peer(&rt, "Bob");
    let first = a.lock().node.clone();
    let second = b.lock().node.clone();
    let _backends = (ba, bb); // observe the application inbox without a competing consumer
    let _relay = test_transport(&rt, &[&a, &b], true);
    let mut rx = second.attach_adapter();
    let mut net = virtual_net::Config {
        id: [7; 16],
        name: "Test".into(),
        ip: [10, 77, 2, 1],
        members: vec![(first.self_id, 2)],
    };
    let mut packet = [0u8; 28];
    packet[0] = 0x45;
    packet[3] = 28;
    packet[8] = 64;
    packet[9] = 1;
    packet[20] = 8;
    packet[12..16].copy_from_slice(&[10, 77, 2, 2]);
    packet[16..20].copy_from_slice(&net.ip);
    let key = b.lock().identity.public_key().to_bytes();
    rt.block_on(async {
        first
            .connect_virtual(network::vlan::Destination {
                id: second.self_id,
                key: Some(key),
                relay: None,
                relay_url: None,
                eps: Vec::new(),
                lan: None,
            })
            .await
            .unwrap();
        let sid=uuid::Uuid::new_v4().to_string();
        first.route(second.self_id).unwrap().enable_motion(true);
        assert!(first.queue_input(second.self_id,sid.clone(),vec![InputEvent::MouseMove{x:0.25,y:0.75}]));
        tokio::time::timeout(Duration::from_secs(2),second.motion.notified()).await.unwrap();
        let (got,event)=second.route(first.self_id).unwrap().take_motion().unwrap();
        assert_eq!(got,sid);
        assert!(matches!(event,InputEvent::MouseMove{x,y} if (x-0.25).abs()<0.0001&&(y-0.75).abs()<0.0001));
        assert!(first.send_ip(second.self_id, net.id, &packet));
        let (source, mut msg) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(source, first.self_id);
        assert!(net.accepts(source, &msg));
        assert!(!net.accepts(second.self_id, &msg));
        msg[35] = 3;
        assert!(!net.accepts(source, &msg));
        msg[35] = 2;
        msg[4] ^= 1;
        assert!(!net.accepts(source, &msg));
        msg[4] ^= 1;
        net.members.clear();
        assert!(!net.accepts(source, &msg));
    });
}
#[test]
fn channel_without_application_answers_is_retired() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, _ba) = dir.peer(&rt, "Alice");
    let (b, _bb) = dir.peer(&rt, "Bob");
    let first = a.lock().node.clone();
    let port = b.lock().actual_tcp_port;
    rt.block_on(async {
        let peer = first.connect(([127, 0, 0, 1], port).into()).await.unwrap();
        for n in 1..=3 {
            assert_eq!(first.probe(peer).await.unwrap().consecutive, n);
        }
        wait_for(|| !first.is_connected(peer));
    });
}

#[test]
fn network_settings_roundtrip_preserves_identity_and_policy() {
    let mut settings = Settings::default();
    settings.clip_policy.send = false;
    settings.network = Some(virtual_net::Config {
        id: [5; 16],
        name: "Сеть".into(),
        ip: [10, 97, 5, 1],
        members: vec![(UserId([13; 32]), 2)],
    });
    let encoded = toml::to_string(&settings).unwrap();
    let loaded: Settings = toml::from_str(&encoded).unwrap();
    assert_eq!(loaded.network, settings.network);
    assert_eq!(loaded.clip_policy, settings.clip_policy);
    let old: Settings = toml::from_str("login = 'Test'").unwrap();
    assert!(old.network.is_none());
    assert_eq!(old.clip_policy, clipboard::Policy::default());
}

#[test]
fn reconnect_accepted_friends_after_relay_channel_closes() {
    let dir = Sandbox::new();
    let rt = Runtime::new().unwrap();
    let (a, ba) = dir.peer(&rt, "Origin");
    let (b, bb) = dir.peer(&rt, "Recipient");
    let first = a.lock().node.clone();
    let second = b.lock().node.clone();
    ba.run();
    bb.run();
    let _relay = test_transport(&rt, &[&a, &b], true);
    a.lock()
        .cmd_tx
        .send(Cmd::FriendRequestAddr(second.invitation()))
        .unwrap();
    wait_for(|| {
        b.lock()
            .friend_requests
            .iter()
            .any(|r| r.user_id == first.self_id)
    });
    b.lock()
        .cmd_tx
        .send(Cmd::FriendAccept(first.self_id))
        .unwrap();
    wait_for(|| {
        a.lock()
            .friends
            .iter()
            .any(|f| f.profile.user_id == second.self_id)
    });
    wait_for(|| {
        a.lock().destination(second.self_id).key.is_some()
            && b.lock().destination(first.self_id).key.is_some()
    });
    let old = first.route(second.self_id).unwrap();
    old.retire();
    wait_for(|| {
        first
            .route(second.self_id)
            .is_some_and(|p| !old.tx.same_channel(&p.tx) && p.route_name() == "Ретранслятор")
    });
    // Фоновый probe может быть в полёте (5 с для relay) — повторяем, пока не получим ответ.
    let mut health = None;
    for _ in 0..30 {
        if let Some(h) = rt.block_on(first.probe(second.self_id)) {
            health = Some(h);
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let health = health.unwrap();
    assert_eq!(health.consecutive, 0);
    assert!(health.rtt.is_some());
}
