//! Таймер 1 мс на время активных медиа-сессий (звонок, запись, передача,
//! демонстрация): timeBeginPeriod(1) плюс снятие power throttling — без него
//! Windows 11 игнорирует запрос точного таймера для фоновых процессов.

use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod, TIMERR_NOERROR};
use windows::Win32::System::Threading::{
    GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE,
};

pub struct TimerGuard {
    period: u32,
}

impl TimerGuard {
    /// Запрашивает таймер 1 мс; None, если ОС отказала.
    pub fn acquire() -> Option<Self> {
        unsafe {
            let state = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
                StateMask: 0,
            };
            let _ = SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                &state as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            );
            if timeBeginPeriod(1) == TIMERR_NOERROR {
                Some(Self { period: 1 })
            } else {
                None
            }
        }
    }
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(self.period);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn acquire_and_release() {
        let g = super::TimerGuard::acquire();
        assert!(g.is_some(), "ОС должна разрешить таймер 1 мс");
        drop(g);
    }
}
