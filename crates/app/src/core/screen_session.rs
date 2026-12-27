//! Сессии демонстрации экрана: сигналинг по защищённому TCP, видео по
//! шифрованному UDP, управление вводом только с разрешения хозяина.

use super::*;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use network::overlay::{MediaBridge, MediaLane};

/// Зритель группового показа: один управляет, остальные наблюдают.
pub struct ViewerLink {
    pub peer: UserId,
    pub dest: SocketAddr,
}

pub struct ScreenHost {
    pub(crate) clipboard: clipboard::HostSlot,
    pub mode: DesktopMode,
    pub session_id: String,
    pub viewers: Vec<ViewerLink>,
    pub controller: Option<UserId>,
    pub handle: ::screen::host::HostHandle,
    pub started: std::time::Instant,
}

pub struct ScreenView {
    pub session_id: String,
    pub peer: UserId,
    pub handle: ::screen::viewer::ViewerHandle,
    pub control_allowed: bool,
    pub mouse_only: bool,
    pub capture_input: bool,
    pub started: std::time::Instant,
}

pub struct IncomingScreen {
    pub hevc: bool,
    pub session_id: String,
    pub from: ProfileInfo,
    pub width: u32,
    pub height: u32,
    pub key: [u8; 32],
    pub received: std::time::Instant,
}

pub struct PendingScreen {
    pub video: Video,
    pub hevc: bool,
    pub mode: Option<DesktopMode>,
    pub started: std::time::Instant,
    pub session_id: String,
    pub peers: Vec<UserId>,
    pub key: [u8; 32],
    pub fps: u32,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Video {
    pub monitor: String,
    pub preset: usize,
    pub height: u32,
    pub fps: u32,
    pub mbps: u32,
    pub adaptive: bool,
    pub hevc: bool,
}
impl Default for Video {
    fn default() -> Self {
        Self {
            monitor: String::new(),
            preset: 0,
            height: 1080,
            fps: 60,
            mbps: 8,
            adaptive: true,
            hevc: true,
        }
    }
}
impl Video {
    pub fn limits(&self) -> (u32, u32, u32, u32) {
        let (height, fps, mbps) = match self.preset {
            1 => (720, 30, 2),
            2 => (1080, 60, 8),
            3 => (1080, 120, 20),
            4 => (1440, 60, 24),
            5 => (2160, 60, 48),
            6 => (
                self.height.clamp(360, 2160),
                self.fps.clamp(15, 120),
                self.mbps.clamp(1, 80),
            ),
            _ => (1080, 60, 10),
        };
        (height * 16 / 9, height, fps, mbps * 1_000_000)
    }
}

fn overlay(node: &Node, peer: UserId) -> Option<Arc<MediaBridge>> {
    node.peers.lock().get(&peer).and_then(|p| p.media.clone())
}

fn detach(node: &Node, peer: UserId) {
    if let Some(bridge) = overlay(node, peer) {
        bridge.detach(MediaLane::Screen);
    }
}

fn capped_dims(w: u32, h: u32, video: &Video) -> (u32, u32) {
    let (mw, mh, _, _) = video.limits();
    let scale = (mw as f64 / w as f64).min(mh as f64 / h as f64).min(1.0);
    (
        ((w as f64 * scale) as u32 & !1).max(2),
        ((h as f64 * scale) as u32 & !1).max(2),
    )
}

/// Адресный показ одному собеседнику (групповой — offer_call).
#[allow(dead_code)]
pub async fn offer(c: &Arc<Mutex<Core>>, peer: UserId) {
    offer_with(c, peer, None).await
}
pub async fn offer_with(c: &Arc<Mutex<Core>>, peer: UserId, grant: Option<(String, DesktopMode)>) {
    {
        let mut core = c.lock();
        if !core.node.is_connected(peer) {
            core.toast("Собеседник не подключён", ToastKind::Error);
            return;
        }
        if grant.is_none() && desktop::busy(&core) {
            core.toast("Демонстрация уже идёт", ToastKind::Error);
            return;
        }
    }
    start_offer(c, vec![peer], grant).await
}

/// Групповой показ: предложение всем подключённым участникам звонка.
/// Один зритель может взять управление, остальные наблюдают за его действиями.
pub async fn offer_call(c: &Arc<Mutex<Core>>) {
    let peers = {
        let mut core = c.lock();
        if desktop::busy(&core) {
            core.toast("Демонстрация уже идёт", ToastKind::Error);
            return;
        }
        core.call
            .active
            .iter()
            .flat_map(|call| call.participants.iter())
            .map(|p| p.profile.user_id)
            .filter(|id| *id != core.identity.user_id() && core.node.is_connected(*id))
            .collect::<Vec<_>>()
    };
    if peers.is_empty() {
        c.lock()
            .toast("В звонке нет подключённых собеседников", ToastKind::Error);
        return;
    }
    start_offer(c, peers, None).await
}

async fn start_offer(
    c: &Arc<Mutex<Core>>,
    peers: Vec<UserId>,
    grant: Option<(String, DesktopMode)>,
) {
    let video = c.lock().settings.video.clone();
    let hevc = video.hevc && peers.len() == 1;
    let (_, _, fps, _) = video.limits();
    let cap = match ::screen::capture::Capture::open(&video.monitor) {
        Ok(cap) => cap,
        Err(e) => {
            let mut core = c.lock();
            if grant.is_some() {
                core.desktop.prompt = None;
            }
            core.toast(format!("Захват экрана: {e:#}"), ToastKind::Error);
            return;
        }
    };
    let (width, height) = capped_dims(cap.width as u32, cap.height as u32, &video);
    drop(cap);
    let key = crypto::VoiceCipher::random_key();
    let session_id = grant
        .as_ref()
        .map(|g| g.0.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    {
        let mut core = c.lock();
        if let Some((id, mode)) = &grant {
            let peer = peers[0];
            if !core
                .desktop
                .prompt
                .as_ref()
                .is_some_and(|p| p.peer == peer && p.id == *id && (!p.automatic || p.mode == *mode))
            {
                return;
            }
            core.desktop.prompt = None;
            if !core.friends.iter().any(|f| f.profile.user_id == peer) || core.host.is_blocked(peer)
            {
                return;
            }
        }
        if desktop::busy(&core) {
            return;
        }
        core.desktop.standalone = grant.is_some();
        core.pending_screen = Some(PendingScreen {
            video,
            hevc,
            mode: grant.map(|g| g.1),
            started: std::time::Instant::now(),
            session_id: session_id.clone(),
            peers: peers.clone(),
            key,
            fps,
        });
    }
    let node = c.lock().node.clone();
    for peer in peers {
        let node = node.clone();
        let c = c.clone();
        let session_id = session_id.clone();
        let req = Request::ScreenOffer {
            hevc,
            session_id: session_id.clone(),
            udp_port: 0,
            width,
            height,
            fps,
            key_b64: B64.encode(key),
        };
        tokio::spawn(async move {
            if node
                .request(peer, req, std::time::Duration::from_secs(10))
                .await
                .is_err()
            {
                let mut core = c.lock();
                if let Some(p) = core
                    .pending_screen
                    .as_mut()
                    .filter(|p| p.session_id == session_id)
                {
                    p.peers.retain(|x| *x != peer);
                    if p.peers.is_empty() && core.screen_host.is_none() {
                        core.pending_screen = None;
                        core.toast("Не удалось отправить предложение", ToastKind::Error);
                    }
                }
            }
        });
    }
}

pub fn offer_received(c: &mut Core, peer: UserId, req: Request) -> Result<(), common::Error> {
    let Request::ScreenOffer {
        hevc,
        session_id,
        width,
        height,
        fps,
        key_b64,
        ..
    } = req
    else {
        return Err(common::Error::Invalid("параметры демонстрации".into()));
    };
    let Some(key) = decode_key(&key_b64) else {
        return Err(common::Error::Invalid("ключ демонстрации".into()));
    };
    if uuid::Uuid::parse_str(&session_id).is_err()
        || !(2..=3840).contains(&width)
        || !(2..=2160).contains(&height)
        || width % 2 + height % 2 != 0
        || !(1..=120).contains(&fps)
    {
        return Err(common::Error::Invalid("параметры демонстрации".into()));
    }
    let requested = c.desktop.outgoing.as_ref().is_some_and(|p| {
        p.peer == peer && p.id == session_id && p.until > std::time::Instant::now()
    });
    if !requested && desktop::busy(c) {
        return Err(common::Error::Invalid("пользователь занят".into()));
    }
    let login = c
        .friends
        .iter()
        .find(|f| f.profile.user_id == peer)
        .map(|f| f.profile.login.clone())
        .unwrap_or_else(|| format!("Узел {}", peer.short()));
    c.incoming_screen = Some(IncomingScreen {
        hevc: hevc && c.settings.video.hevc,
        session_id,
        from: ProfileInfo {
            user_id: peer,
            login: login.clone(),
            avatar_b64: String::new(),
            status: PresenceStatus::Online,
        },
        width,
        height,
        key,
        received: std::time::Instant::now(),
    });
    if requested {
        c.desktop.outgoing = None;
        c.desktop.standalone = true;
        let _ = c.cmd_tx.send(Cmd::AcceptScreen);
        return Ok(());
    }
    c.desktop.standalone = false;
    c.desktop.wake_window = true;
    c.toast(
        format!("{login} предлагает демонстрацию экрана ({width}×{height}, {fps} к/с)"),
        ToastKind::IncomingScreen,
    );
    Ok(())
}

pub async fn accept(c: &Arc<Mutex<Core>>) {
    let inc = {
        let mut core = c.lock();
        core.incoming_screen.take()
    };
    let Some(inc) = inc else { return };
    let Some(_) = c.lock().node.route(inc.from.user_id) else {
        return;
    };

    let handle = match ::screen::viewer::start_codec(0, inc.key, inc.width, inc.height, inc.hevc) {
        Ok(h) => h,
        Err(e) => {
            c.lock()
                .toast(format!("Приём видео: {e:#}"), ToastKind::Error);
            return;
        }
    };
    let hevc = handle.hevc;
    let udp_port = handle.udp_port;
    {
        let mut core = c.lock();
        if let Some(bridge) = overlay(&core.node, inc.from.user_id) {
            if let Err(e) = bridge.media_addr(MediaLane::Screen, udp_port) {
                core.toast(format!("Маршрут видео: {e}"), ToastKind::Error);
                return;
            }
        }
        core.screen_view = Some(ScreenView {
            session_id: inc.session_id.clone(),
            peer: inc.from.user_id,
            handle,
            control_allowed: false,
            mouse_only: false,
            capture_input: false,
            started: std::time::Instant::now(),
        });
        core.toasts.retain(|t| t.kind != ToastKind::IncomingScreen);
        core.sync_timer();
        core.repaint();
    }
    let node = c.lock().node.clone();
    let _ = node
        .request(
            inc.from.user_id,
            Request::ScreenAnswer {
                sound: true,
                session_id: inc.session_id,
                hevc,
                accept: true,
                udp_port,
            },
            std::time::Duration::from_secs(10),
        )
        .await;
}

pub async fn decline(c: &Arc<Mutex<Core>>) {
    let inc = {
        let mut core = c.lock();
        core.incoming_screen.take()
    };
    let Some(inc) = inc else { return };
    c.lock()
        .toasts
        .retain(|t| t.kind != ToastKind::IncomingScreen);
    let node = c.lock().node.clone();
    let _ = node
        .request(
            inc.from.user_id,
            Request::ScreenAnswer {
                sound: true,
                session_id: inc.session_id,
                hevc: false,
                accept: false,
                udp_port: 0,
            },
            std::time::Duration::from_secs(5),
        )
        .await;
}

pub fn answer_received(
    c: &mut Core,
    peer: UserId,
    session_id: &str,
    accept: bool,
    udp_port: u16,
    hevc: bool,
    sound: bool,
) {
    let (key, fps, mode, sid, expired, video, hevc) = {
        let Some(p) = c
            .pending_screen
            .as_mut()
            .filter(|p| p.session_id == session_id && p.peers.contains(&peer))
        else {
            return;
        };
        p.peers.retain(|x| *x != peer);
        (
            p.key,
            p.fps,
            p.mode,
            p.session_id.clone(),
            p.started.elapsed().as_secs() >= 45,
            p.video.clone(),
            hevc && p.hevc,
        )
    };
    let last = c
        .pending_screen
        .as_ref()
        .is_some_and(|p| p.session_id == sid && p.peers.is_empty());
    if expired {
        if last {
            c.pending_screen = None;
        }
        return;
    }
    if !accept {
        if last && c.screen_host.is_none() {
            c.pending_screen = None;
            c.toast("Демонстрация отклонена", ToastKind::Info);
        }
        return;
    }
    let Some(route) = c.node.route(peer) else {
        c.toast("Нет соединения со зрителем", ToastKind::Error);
        return;
    };
    let relayed = route.route_name() == "Ретранслятор";
    let dest = route.media_destination(MediaLane::Screen, 0, udp_port).ok();
    let bridge = route.media;
    let Some(dest) = dest else {
        c.toast("Нет маршрута видео", ToastKind::Error);
        return;
    };
    if c.screen_host.is_none() {
        let (max_width, max_height, _, rate) = video.limits();
        match ::screen::host::start_on(
            ::screen::host::HostConfig {
                dest,
                key,
                fps,
                bitrate: if relayed && video.preset == 0 {
                    3_000_000
                } else {
                    rate
                },
                max_width,
                max_height,
            },
            video.monitor,
            hevc,
        ) {
            Ok(handle) => {
                if sound {
                    handle.allow_sound(dest);
                }
                if let Some(bridge) = bridge {
                    let _ = bridge.media_addr(MediaLane::Screen, handle.udp_port);
                }
                c.desktop.standalone = mode.is_some();
                c.screen_host = Some(ScreenHost {
                    clipboard: Default::default(),
                    mode: mode.unwrap_or(DesktopMode::View),
                    session_id: sid.clone(),
                    viewers: vec![ViewerLink { peer, dest }],
                    controller: None,
                    handle,
                    started: std::time::Instant::now(),
                });
                c.sync_timer();
                c.toast("Демонстрация экрана началась", ToastKind::Info);
                if mode.is_some_and(|m| m != DesktopMode::View) {
                    grant_control(c, peer, true);
                }
            }
            Err(e) => c.toast(format!("Захват экрана: {e:#}"), ToastKind::Error),
        }
    } else if let Some(h) = c.screen_host.as_mut().filter(|h| h.session_id == sid) {
        // Ещё один зритель группы: тот же поток, управление остаётся у первого.
        if let Err(e) = h.handle.add_dest(dest) {
            c.toast(e.to_string(), ToastKind::Error);
            return;
        }
        if sound {
            h.handle.allow_sound(dest);
        }
        h.viewers.push(ViewerLink { peer, dest });
        if let Some(bridge) = bridge {
            let _ = bridge.media_addr(MediaLane::Screen, h.handle.udp_port);
        }
        c.sync_timer();
    }
    if last {
        c.pending_screen = None;
    }
}

pub async fn stop(c: &Arc<Mutex<Core>>) {
    let (host_sess, view_sess) = {
        let mut core = c.lock();
        let h = core.screen_host.take();
        let v = core.screen_view.take();
        host_stopped(&mut core);
        core.sync_timer();
        core.repaint();
        (h, v)
    };
    let node = c.lock().node.clone();
    if let Some(h) = host_sess {
        h.handle.stop();
        for v in h.viewers {
            detach(&node, v.peer);
            let n = node.clone();
            let sid = h.session_id.clone();
            tokio::spawn(async move {
                let _ = n
                    .request(
                        v.peer,
                        Request::ScreenStop { session_id: sid },
                        std::time::Duration::from_secs(5),
                    )
                    .await;
            });
        }
    }
    if let Some(v) = view_sess {
        detach(&node, v.peer);
        v.handle.stop();
        let _ = node
            .request(
                v.peer,
                Request::ScreenStop {
                    session_id: v.session_id,
                },
                std::time::Duration::from_secs(5),
            )
            .await;
    }
}

/// Немедленно гасит демонстрацию при завершении/выходе из созвона: разрешения
/// на просмотр и управление не переживают звонок и запрашиваются заново.
pub fn stop_all(c: &mut Core) {
    c.pending_screen = None;
    let h = c.screen_host.take();
    let v = c.screen_view.take();
    host_stopped(c);
    if h.is_none() && v.is_none() {
        return;
    }
    let node = c.node.clone();
    if let Some(h) = h {
        h.handle.stop();
        for v in h.viewers {
            detach(&node, v.peer);
            let n = node.clone();
            let sid = h.session_id.clone();
            tokio::spawn(async move {
                let _ = n
                    .request(
                        v.peer,
                        Request::ScreenStop { session_id: sid },
                        std::time::Duration::from_secs(3),
                    )
                    .await;
            });
        }
    }
    if let Some(v) = v {
        detach(&node, v.peer);
        v.handle.stop();
        let n = node.clone();
        tokio::spawn(async move {
            let _ = n
                .request(
                    v.peer,
                    Request::ScreenStop {
                        session_id: v.session_id,
                    },
                    std::time::Duration::from_secs(3),
                )
                .await;
        });
    }
    c.sync_timer();
    c.repaint();
}

pub fn stop_received(c: &mut Core, peer: UserId, session_id: &str) {
    if c.screen_host
        .as_ref()
        .is_some_and(|h| h.session_id == session_id && h.viewers.iter().any(|v| v.peer == peer))
    {
        let mut h = c.screen_host.take().unwrap();
        detach(&c.node, peer);
        if let Some(v) = h.viewers.iter().find(|v| v.peer == peer) {
            h.handle.remove_dest(v.dest);
        }
        h.viewers.retain(|v| v.peer != peer);
        if h.controller == Some(peer) {
            h.controller = None;
            h.handle.set_control(false);
            host_stopped(c);
        }
        if h.viewers.is_empty() {
            h.handle.stop();
            c.toast("Все зрители завершили просмотр", ToastKind::Info);
        } else {
            c.screen_host = Some(h);
        }
    }
    if c.screen_view
        .as_ref()
        .is_some_and(|v| v.peer == peer && v.session_id == session_id)
    {
        if let Some(v) = c.screen_view.take() {
            detach(&c.node, v.peer);
            v.handle.stop();
        }
        c.toast("Демонстрация завершена", ToastKind::Info);
    }
    c.sync_timer();
}

/// Разрешить/отозвать управление конкретному зрителю. Управление всегда
/// только у одного: при выдаче новому предыдущий получает запрет.
pub fn grant_control(c: &mut Core, peer: UserId, allow: bool) {
    let Some(h) = &mut c.screen_host else { return };
    if !h.viewers.iter().any(|v| v.peer == peer) {
        return;
    }
    c.desktop.prompt = None;
    let session_id = h.session_id.clone();
    let node = c.node.clone();
    if let Some(p) = node.route(peer) {
        p.clear_motion();
    }
    if allow {
        if h.mode == DesktopMode::View {
            h.mode = DesktopMode::Full;
        }
        let prev = h.controller.replace(peer);
        if prev.is_some_and(|old| old != peer) {
            h.handle.set_control(false);
            h.clipboard = Default::default();
        }
        h.handle.set_control(true);
        if c.ctrl_esc.is_none() {
            c.ctrl_esc = Some(hotkey::spawn(c.cmd_tx.clone()));
        }
        let mouse_only = h.mode == DesktopMode::Mouse;
        if let Some(prev) = prev.filter(|p| *p != peer) {
            let n = node.clone();
            let sid = session_id.clone();
            tokio::spawn(async move {
                let _ = n
                    .request(
                        prev,
                        Request::ScreenControl {
                            motion: true,
                            session_id: sid,
                            allow: false,
                            mouse_only: false,
                        },
                        std::time::Duration::from_secs(5),
                    )
                    .await;
            });
        }
        tokio::spawn(async move {
            let _ = node
                .request(
                    peer,
                    Request::ScreenControl {
                        motion: true,
                        session_id,
                        allow: true,
                        mouse_only,
                    },
                    std::time::Duration::from_secs(5),
                )
                .await;
        });
        c.toast("Управление разрешено", ToastKind::Info);
    } else {
        let prev = h.controller.take();
        h.clipboard = Default::default();
        h.mode = DesktopMode::View;
        h.handle.set_control(false);
        host_stopped(c);
        if let Some(prev) = prev {
            tokio::spawn(async move {
                let _ = node
                    .request(
                        prev,
                        Request::ScreenControl {
                            motion: true,
                            session_id,
                            allow: false,
                            mouse_only: false,
                        },
                        std::time::Duration::from_secs(5),
                    )
                    .await;
            });
        }
        c.toast("Управление запрещено", ToastKind::Info);
    }
}

pub fn set_control(c: &mut Core, allow: bool) {
    let target = c.screen_host.as_ref().and_then(|h| {
        if allow {
            h.controller.or_else(|| h.viewers.first().map(|v| v.peer))
        } else {
            h.controller
        }
    });
    match target {
        Some(peer) => grant_control(c, peer, allow),
        None => {
            if !allow {
                if let Some(h) = &mut c.screen_host {
                    h.clipboard = Default::default();
                    h.mode = DesktopMode::View;
                    h.handle.set_control(false);
                }
                c.desktop.prompt = None;
                host_stopped(c);
            }
        }
    }
}

pub fn control_received(
    c: &mut Core,
    peer: UserId,
    session_id: &str,
    allow: bool,
    mouse_only: bool,
) -> Result<(), common::Error> {
    let v = c
        .screen_view
        .as_mut()
        .filter(|v| v.peer == peer && v.session_id == session_id)
        .ok_or(common::Error::Forbidden)?;
    if v.control_allowed != allow {
        v.capture_input = allow;
    }
    v.control_allowed = allow;
    v.mouse_only = mouse_only;
    c.toast(
        if allow {
            "Вам разрешили управление"
        } else {
            "Управление запрещено"
        },
        ToastKind::Info,
    );
    Ok(())
}

pub fn input_received(
    c: &mut Core,
    peer: UserId,
    session_id: &str,
    events: &[InputEvent],
) -> Result<(), common::Error> {
    let h = c
        .screen_host
        .as_ref()
        .filter(|h| h.session_id == session_id && h.controller == Some(peer))
        .ok_or(common::Error::Forbidden)?;
    if !h.handle.control() {
        return Err(common::Error::Forbidden);
    }
    if events.len() > 2048 {
        return Err(common::Error::Forbidden);
    }
    let accepted = if h.mode == DesktopMode::Mouse {
        let mouse: Vec<_> = events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    InputEvent::MouseMove { .. }
                        | InputEvent::MouseButton { .. }
                        | InputEvent::Wheel { .. }
                )
            })
            .cloned()
            .collect();
        h.handle.input(&mouse)
    } else {
        h.handle.input(events)
    };
    if !accepted {
        // Windows (UIPI) блокирует ввод в окно с правами администратора.
        // Разрешение в приложении не даёт прав Windows, но одна блокировка
        // не должна отзывать управление: предупреждаем и продолжаем сеанс.
        let err = h.handle.last_error();
        c.screen_input_blocked = true;
        if c.screen_input_warn_at
            .is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(5))
        {
            c.screen_input_warn_at = Some(std::time::Instant::now());
            let fg = foreground_process();
            tracing::warn!(err, foreground = %fg, "Windows отклонила удалённый ввод");
            c.toast(
                if err == 5 {
                    "Windows блокирует ввод в активное окно с правами администратора. Нажмите «От администратора», чтобы перезапустить ZVONOK на этом ПК с повышенными правами.".to_string()
                } else {
                    format!("Windows отклонила удалённый ввод (код {err}). Управление сохранено.")
                },
                ToastKind::Error,
            );
        }
        return Ok(());
    }
    c.screen_input_blocked = false;
    Ok(())
}

/// Имя процесса активного окна — для диагностики блокировок ввода (UIPI).
fn foreground_process() -> String {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return String::new();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let name = if QueryFullProcessImageNameW(
            proc,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        let _ = CloseHandle(proc);
        name
    }
}

/// Хост-сессия завершена: снимаем горячую клавишу и флаг блокировки ввода.
fn host_stopped(c: &mut Core) {
    c.ctrl_esc = None;
    c.screen_input_blocked = false;
    c.screen_input_warn_at = None;
}

pub fn send_input(c: &mut Core, events: Vec<InputEvent>) {
    let Some(v) = &c.screen_view else { return };
    let releases = events.iter().all(|e| {
        matches!(
            e,
            InputEvent::Key { down: false, .. } | InputEvent::MouseButton { down: false, .. }
        )
    });
    if !v.control_allowed || (!v.capture_input && !releases) || events.is_empty() {
        return;
    }
    if !c.node.queue_input(v.peer, v.session_id.clone(), events) {
        stop_all(c);
        c.toast(
            "Канал управления перегружен, сеанс завершён",
            ToastKind::Error,
        );
    }
}

pub fn keyframe_received(c: &Core, peer: UserId, session_id: &str) -> Result<(), common::Error> {
    let h = c
        .screen_host
        .as_ref()
        .filter(|h| h.session_id == session_id && h.viewers.iter().any(|v| v.peer == peer))
        .ok_or(common::Error::Forbidden)?;
    h.handle.request_keyframe();
    if c.settings.video.adaptive {
        h.handle.adapt(true);
    }
    Ok(())
}

pub fn feedback(c: &Core) {
    if let Some(v) = &c.screen_view {
        if v.handle.take_keyframe_request() {
            let peer = v.peer;
            let session_id = v.session_id.clone();
            let node = c.node.clone();
            tokio::spawn(async move {
                let _ = node
                    .request(
                        peer,
                        Request::ScreenKeyframe { session_id },
                        std::time::Duration::from_secs(2),
                    )
                    .await;
            });
        }
    }
}
pub fn periodic(c: &mut Core) {
    if let Some(h) = c.screen_host.as_ref().filter(|_| c.settings.video.adaptive) {
        let congested = h.viewers.iter().any(|v| {
            c.node.route(v.peer).is_some_and(|p| {
                let h = p.health();
                h.consecutive > 0
                    || h.jitter > 35.
                    || h.rtt.is_some_and(|r| r >= 150.)
                    || p.backlog() > 8
            })
        });
        h.handle.adapt(congested);
    }
    let host_err = c
        .screen_host
        .as_ref()
        .and_then(|h| h.handle.stats.lock().unwrap().error.clone());
    if let Some(e) = host_err {
        if let Some(h) = c.screen_host.take() {
            for v in &h.viewers {
                detach(&c.node, v.peer);
            }
            h.handle.stop();
            host_stopped(c);
        }
        c.toast(format!("Демонстрация прервана: {e}"), ToastKind::Error);
        c.sync_timer();
    }
    if c.incoming_screen
        .as_ref()
        .is_some_and(|i| i.received.elapsed().as_secs() > 45)
    {
        c.incoming_screen = None;
        c.toasts.retain(|t| t.kind != ToastKind::IncomingScreen);
    }
}

pub fn disconnect(c: &mut Core, peer: UserId) {
    desktop::disconnect(c, peer);
    if c.screen_host
        .as_ref()
        .is_some_and(|h| h.viewers.iter().any(|v| v.peer == peer))
    {
        let mut h = c.screen_host.take().unwrap();
        detach(&c.node, peer);
        if let Some(v) = h.viewers.iter().find(|v| v.peer == peer) {
            h.handle.remove_dest(v.dest);
        }
        h.viewers.retain(|v| v.peer != peer);
        if h.controller == Some(peer) {
            h.controller = None;
            h.handle.set_control(false);
            host_stopped(c);
        }
        if h.viewers.is_empty() {
            h.handle.stop();
        } else {
            c.screen_host = Some(h);
        }
    }
    if c.screen_view.as_ref().is_some_and(|v| v.peer == peer) {
        if let Some(v) = c.screen_view.take() {
            detach(&c.node, v.peer);
            v.handle.stop();
        }
    }
    if let Some(p) = c.pending_screen.as_mut() {
        p.peers.retain(|x| *x != peer);
        if p.peers.is_empty() && c.screen_host.is_none() {
            c.pending_screen = None;
        }
    }
    if c.incoming_screen
        .as_ref()
        .is_some_and(|i| i.from.user_id == peer)
    {
        c.incoming_screen = None;
        c.toasts.retain(|t| t.kind != ToastKind::IncomingScreen);
    }
    c.sync_timer();
}
