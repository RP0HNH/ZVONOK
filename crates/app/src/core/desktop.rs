//! Friend-only remote desktop requests on the authenticated peer channel.
use super::*;
use argon2::{password_hash::SaltString, Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use common::Error;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Prompt {
    pub peer: UserId,
    pub id: String,
    pub mode: DesktopMode,
    pub automatic: bool,
    pub control: bool,
    pub until: Instant,
}
#[derive(Default)]
pub struct State {
    pub prompt: Option<Prompt>,
    pub outgoing: Option<Prompt>,
    pub attempts: Vec<Instant>,
    pub checking: Option<(UserId, String)>,
    pub standalone: bool,
    pub wake_window: bool,
}

fn trusted(c: &Core, peer: UserId) -> bool {
    c.node.is_connected(peer)
        && !c.host.is_blocked(peer)
        && c.friends.iter().any(|f| f.profile.user_id == peer)
}
pub fn busy(c: &Core) -> bool {
    c.screen_host.is_some()
        || c.screen_view.is_some()
        || c.incoming_screen.is_some()
        || c.pending_screen.is_some()
        || c.desktop.outgoing.is_some()
        || c.desktop.prompt.is_some()
}

pub async fn set_password(core: &Arc<Mutex<Core>>, mode: DesktopMode, password: String) {
    let hash = if password.is_empty() {
        String::new()
    } else {
        if !(12..=128).contains(&password.chars().count()) || password.trim().is_empty() {
            core.lock()
                .toast("Нужно от 12 до 128 символов", ToastKind::Error);
            return;
        }
        let Ok(Some(phc)) = tokio::task::spawn_blocking(move || {
            let salt = SaltString::generate(&mut rand::rngs::OsRng);
            Argon2::default()
                .hash_password(password.as_bytes(), &salt)
                .ok()
                .map(|h| h.to_string())
        })
        .await
        else {
            core.lock()
                .toast("Не удалось защитить пароль", ToastKind::Error);
            return;
        };
        phc
    };
    let mut c = core.lock();
    c.settings.desktop_passwords[mode as usize] = hash;
    if c.desktop
        .prompt
        .as_ref()
        .is_some_and(|p| p.automatic && p.mode == mode)
    {
        reject(&mut c);
    }
    if c.pending_screen
        .as_ref()
        .is_some_and(|p| p.mode == Some(mode))
    {
        c.pending_screen = None;
    }
    c.save_settings();
    c.toast("Настройки доступа обновлены", ToastKind::Info);
}

pub async fn receive(
    core: &Arc<Mutex<Core>>,
    peer: UserId,
    id: String,
    mode: DesktopMode,
    password: Option<DesktopSecret>,
) -> Result<ResponseBody, Error> {
    if uuid::Uuid::parse_str(&id).is_err() {
        return Err(Error::Forbidden);
    }
    let automatic = password.is_some();
    let mut c = if let Some(password) = password {
        let hash = {
            let mut c = core.lock();
            if !trusted(&c, peer)
                || busy(&c)
                || c.desktop.checking.is_some()
                || password.0.len() > 512
            {
                return Err(Error::Forbidden);
            }
            c.desktop
                .attempts
                .retain(|t| t.elapsed() < Duration::from_secs(60));
            if c.desktop.attempts.len() >= 5 {
                return Err(Error::Forbidden);
            }
            c.desktop.attempts.push(Instant::now());
            let hash = c.settings.desktop_passwords[mode as usize].clone();
            if hash.is_empty() {
                return Err(Error::Forbidden);
            }
            c.desktop.checking = Some((peer, id.clone()));
            hash
        };
        let expected = hash.clone();
        let valid = tokio::task::spawn_blocking(move || {
            PasswordHash::new(&expected).is_ok_and(|h| {
                Argon2::default()
                    .verify_password(password.0.as_bytes(), &h)
                    .is_ok()
            })
        })
        .await
        .unwrap_or(false);
        let mut c = core.lock();
        if !c
            .desktop
            .checking
            .as_ref()
            .is_some_and(|(user, key)| *user == peer && *key == id)
        {
            return Err(Error::Forbidden);
        }
        c.desktop.checking = None;
        if !valid || hash != c.settings.desktop_passwords[mode as usize] {
            return Err(Error::Forbidden);
        }
        c
    } else {
        core.lock()
    };
    if !trusted(&c, peer) || busy(&c) {
        return Err(Error::Forbidden);
    }
    c.desktop.prompt = Some(Prompt {
        peer,
        id,
        mode,
        automatic,
        control: false,
        until: Instant::now() + Duration::from_secs(if automatic { 10 } else { 30 }),
    });
    c.desktop.wake_window = true;
    c.repaint();
    Ok(ResponseBody::Accepted)
}

pub async fn connect(
    core: &Arc<Mutex<Core>>,
    peer: UserId,
    mode: DesktopMode,
    password: Option<String>,
) {
    let id = uuid::Uuid::new_v4().to_string();
    let node = {
        let mut c = core.lock();
        if !trusted(&c, peer) || busy(&c) {
            c.toast("Нет подключения или экран занят", ToastKind::Error);
            return;
        }
        c.desktop.outgoing = Some(Prompt {
            peer,
            id: id.clone(),
            mode,
            automatic: password.is_some(),
            control: false,
            until: Instant::now() + Duration::from_secs(45),
        });
        c.repaint();
        c.node.clone()
    };
    let request = Request::DesktopRequest {
        id: id.clone(),
        mode,
        password: password.map(DesktopSecret),
    };
    if node
        .request(peer, request, Duration::from_secs(10))
        .await
        .is_err()
    {
        let mut c = core.lock();
        if c.desktop.outgoing.as_ref().is_some_and(|p| p.id == id) {
            c.desktop.outgoing = None;
            c.toast(
                "Доступ отклонён. Проверьте пароль, профиль и доступность ПК",
                ToastKind::Error,
            );
        }
    }
}

fn notify(c: &Core, peer: UserId, id: String) {
    let node = c.node.clone();
    tokio::spawn(async move {
        let _ = node
            .request(peer, Request::DesktopCancel { id }, Duration::from_secs(4))
            .await;
    });
}
pub fn cancel(c: &mut Core) {
    if let Some(p) = c.desktop.outgoing.take() {
        notify(c, p.peer, p.id);
    }
}
fn reject(c: &mut Core) {
    if let Some(p) = c.desktop.prompt.take() {
        if p.control {
            screen_session::set_control(c, false);
        } else {
            notify(c, p.peer, p.id);
        }
    }
}
pub fn cancelled(c: &mut Core, peer: UserId, id: &str) {
    if c.desktop
        .checking
        .as_ref()
        .is_some_and(|(user, key)| *user == peer && key == id)
    {
        c.desktop.checking = None;
    }
    let matches = |p: &Prompt| p.peer == peer && p.id == id && !p.control;
    if c.desktop.prompt.as_ref().is_some_and(matches) {
        c.desktop.prompt = None;
    }
    if let Some(p) = c
        .pending_screen
        .as_mut()
        .filter(|p| p.session_id == id && p.peers.contains(&peer))
    {
        p.peers.retain(|x| *x != peer);
        if p.peers.is_empty() && c.screen_host.is_none() {
            c.pending_screen = None;
        }
    }
    if c.desktop.outgoing.as_ref().is_some_and(matches) {
        c.desktop.outgoing = None;
        c.toast("Подключение отменено", ToastKind::Info);
    }
}
pub fn ask_received(c: &mut Core, peer: UserId, id: String) -> Result<(), Error> {
    // Запрос управления может прийти и пока управляет другой зритель:
    // хозяин решает, передать ли управление новому.
    if c.desktop.prompt.is_some()
        || !c
            .screen_host
            .as_ref()
            .is_some_and(|h| h.session_id == id && h.viewers.iter().any(|v| v.peer == peer))
    {
        return Err(Error::Forbidden);
    }
    c.desktop.prompt = Some(Prompt {
        peer,
        id,
        mode: DesktopMode::Full,
        automatic: false,
        control: true,
        until: Instant::now() + Duration::from_secs(30),
    });
    c.desktop.wake_window = true;
    Ok(())
}
pub async fn ask(core: &Arc<Mutex<Core>>) {
    let Some((node, peer, session_id)) = ({
        let c = core.lock();
        c.screen_view
            .as_ref()
            .map(|v| (c.node.clone(), v.peer, v.session_id.clone()))
    }) else {
        return;
    };
    if node
        .request(
            peer,
            Request::AskControl { session_id },
            Duration::from_secs(5),
        )
        .await
        .is_ok()
    {
        core.lock()
            .toast("Запрос управления отправлен", ToastKind::Info);
    } else {
        core.lock()
            .toast("Запрос не принят или уже отправлен", ToastKind::Error);
    }
}
pub async fn decide(core: &Arc<Mutex<Core>>, id: String, mode: Option<DesktopMode>) {
    let p = {
        let mut c = core.lock();
        let Some(p) = c.desktop.prompt.as_ref().filter(|p| p.id == id).cloned() else {
            return;
        };
        if mode.is_none() || (!p.automatic && Instant::now() >= p.until) {
            reject(&mut c);
            return;
        }
        if p.control {
            c.desktop.prompt = None;
            if c.screen_host
                .as_ref()
                .is_some_and(|h| h.session_id == id && h.viewers.iter().any(|v| v.peer == p.peer))
            {
                screen_session::grant_control(&mut c, p.peer, true);
            }
            return;
        }
        p
    };
    screen_session::offer_with(core, p.peer, Some((id, mode.unwrap()))).await;
}
pub fn tick(c: &mut Core) {
    let now = Instant::now();
    if let Some(p) = &c.desktop.prompt {
        if p.control
            && !c
                .screen_host
                .as_ref()
                .is_some_and(|h| h.session_id == p.id && h.viewers.iter().any(|v| v.peer == p.peer))
        {
            c.desktop.prompt = None;
        } else if p.until <= now {
            if p.automatic {
                let _ = c
                    .cmd_tx
                    .send(Cmd::DesktopDecide(p.id.clone(), Some(p.mode)));
            } else {
                reject(c);
            }
        }
    }
    if c.desktop.outgoing.as_ref().is_some_and(|p| p.until <= now) {
        cancel(c);
        c.toast("Время ожидания истекло", ToastKind::Info);
    }
    if c.pending_screen
        .as_ref()
        .is_some_and(|p| p.started.elapsed().as_secs() >= 45)
    {
        c.pending_screen = None;
        c.toast("Нет ответа на показ экрана", ToastKind::Info);
    }
}
pub fn disconnect(c: &mut Core, peer: UserId) {
    if c.desktop
        .checking
        .as_ref()
        .is_some_and(|(user, _)| *user == peer)
    {
        c.desktop.checking = None;
    }
    if c.desktop.prompt.as_ref().is_some_and(|p| p.peer == peer) {
        c.desktop.prompt = None;
    }
    if c.desktop.outgoing.as_ref().is_some_and(|p| p.peer == peer) {
        c.desktop.outgoing = None;
    }
}
