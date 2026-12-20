//! Состояние звонка принадлежит приложению и не зависит от выбранной вкладки.
//! Одновременно активна одна голосовая сессия; переход во второй звонок
//! требует явного подтверждения завершения предыдущего.

use common::{ChatId, UserId};
use protocol::{CallParticipant, ProfileInfo};
use std::time::Instant;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallPhase {
    Connecting,
    Active,
    Reconnecting,
}

#[derive(Clone, Debug)]
pub struct ActiveCall {
    pub session_id: String,
    pub chat_id: ChatId,
    pub chat_name: String,
    pub voice_key: [u8; 32],
    pub udp_port: u16,
    pub started: Instant,
    pub coordinator: UserId,
    pub frame_counter: std::sync::Arc<std::sync::atomic::AtomicU32>,
    pub phase: CallPhase,
    pub participants: Vec<CallParticipant>,
    pub mic_muted: bool,
    pub deafened: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("уже идёт разговор в другом чате — завершите его или отмените переход")]
    AlreadyInCall,
    #[error("нет активной сессии")]
    NoActiveCall,
}

#[derive(Default)]
pub struct CallState {
    pub active: Option<ActiveCall>,
}

impl CallState {
    /// Попытка начать/принять сессию. При активном звонке возвращает ошибку,
    /// UI предлагает завершить предыдущий и перейти либо отменить.
    pub fn begin(
        &mut self,
        session_id: String,
        chat_id: ChatId,
        chat_name: String,
        voice_key: [u8; 32],
        udp_port: u16,
        self_profile: ProfileInfo,
    ) -> Result<(), CallError> {
        if self.active.is_some() {
            return Err(CallError::AlreadyInCall);
        }
        self.active = Some(ActiveCall {
            session_id,
            chat_id,
            chat_name,
            voice_key,
            udp_port,
            started: Instant::now(),
            coordinator: self_profile.user_id,
            frame_counter: Default::default(),
            phase: CallPhase::Connecting,
            participants: vec![CallParticipant {
                profile: self_profile,
                network_key: None,
                address: None,
                udp_port,
                mic_muted: false,
                speaking: false,
            }],
            mic_muted: false,
            deafened: false,
        });
        Ok(())
    }

    pub fn mark_active(&mut self) {
        if let Some(c) = &mut self.active {
            c.phase = CallPhase::Active;
        }
    }

    pub fn mark_reconnecting(&mut self) {
        if let Some(c) = &mut self.active {
            c.phase = CallPhase::Reconnecting;
        }
    }

    pub fn end(&mut self) -> Option<ActiveCall> {
        self.active.take()
    }

    pub fn in_chat(&self, chat_id: ChatId) -> bool {
        self.active
            .as_ref()
            .map(|c| c.chat_id == chat_id)
            .unwrap_or(false)
    }

    /// Состав участников чата звонка обновляется независимо от вкладок.
    pub fn update_participants(&mut self, session_id: &str, participants: Vec<CallParticipant>) {
        if let Some(c) = &mut self.active {
            if c.session_id == session_id {
                c.participants = participants;
            }
        }
    }

    pub fn is_participant(&self, user: UserId) -> bool {
        self.active
            .as_ref()
            .map(|c| c.participants.iter().any(|p| p.profile.user_id == user))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(n: u8) -> ProfileInfo {
        ProfileInfo {
            user_id: UserId([n; 32]),
            login: format!("u{n}"),
            avatar_b64: String::new(),
            status: protocol::PresenceStatus::Online,
        }
    }

    #[test]
    fn single_active_session() {
        let mut s = CallState::default();
        let c1 = ChatId::new();
        let c2 = ChatId::new();
        s.begin("s1".into(), c1, "А".into(), [0; 32], 5000, profile(1))
            .unwrap();
        assert!(matches!(
            s.begin("s2".into(), c2, "Б".into(), [0; 32], 5001, profile(1)),
            Err(CallError::AlreadyInCall)
        ));
        // вкладка Б не влияет на звонок А
        assert!(s.in_chat(c1));
        assert!(!s.in_chat(c2));
        s.end();
        s.begin("s2".into(), c2, "Б".into(), [0; 32], 5001, profile(1))
            .unwrap();
        assert!(s.in_chat(c2));
    }

    #[test]
    fn timer_not_reset_by_navigation() {
        let mut s = CallState::default();
        s.begin(
            "s1".into(),
            ChatId::new(),
            "А".into(),
            [0; 32],
            5000,
            profile(1),
        )
        .unwrap();
        let started = s.active.as_ref().unwrap().started;
        s.mark_active();
        s.mark_reconnecting();
        s.mark_active();
        assert_eq!(s.active.as_ref().unwrap().started, started);
    }
}
