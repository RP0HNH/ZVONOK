//! Горячая клавиша раздающей стороны: Ctrl+Esc прерывает удалённое управление.
//! Регистрируется только на ПК, который показывает свой стол, и только пока
//! управление разрешено; на зрителе ничего не перехватывается.

use super::Cmd;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_CONTROL, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE, WM_HOTKEY};

const HOTKEY_ID: i32 = 0x5A56;

pub struct Guard {
    stop: Arc<AtomicBool>,
    // registered/tid читаются только тестами; в релизе нужен лишь failed.
    #[allow(dead_code)]
    registered: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    #[allow(dead_code)]
    tid: Arc<AtomicU32>,
    thread: Option<JoinHandle<()>>,
}

impl Guard {
    /// Регистрация завершилась успешно (клавиша перехватывается).
    #[cfg(test)]
    pub fn registered(&self) -> bool {
        self.registered.load(Ordering::Relaxed)
    }
    /// Ctrl+Esc занят другим приложением — клавиша не перехватывается.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    pub fn thread_id(&self) -> u32 {
        self.tid.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    pub fn post_hotkey(&self) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        let _ = unsafe {
            PostThreadMessageW(
                self.thread_id(),
                WM_HOTKEY,
                WPARAM(HOTKEY_ID as usize),
                LPARAM(0),
            )
        };
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn spawn(cmd_tx: crossbeam_channel::Sender<Cmd>) -> Guard {
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let registered = Arc::new(AtomicBool::new(false));
    let registered2 = registered.clone();
    let failed = Arc::new(AtomicBool::new(false));
    let failed2 = failed.clone();
    let tid = Arc::new(AtomicU32::new(0));
    let tid2 = tid.clone();
    let thread = std::thread::Builder::new()
        .name("zv-ctrl-esc".into())
        .spawn(move || {
            tid2.store(
                unsafe { windows::Win32::System::Threading::GetCurrentThreadId() },
                Ordering::Relaxed,
            );
            // RegisterHotKey(NULL) постит WM_HOTKEY в очередь потока; очередь
            // появляется только после первого обращения к сообщениям — создаём её.
            let mut msg = MSG::default();
            let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) };
            // RegisterHotKey привязан к потоку: регистрация и снятие — здесь же.
            let mut registered_ok = true;
            if let Err(e) = unsafe {
                RegisterHotKey(
                    None,
                    HOTKEY_ID,
                    HOT_KEY_MODIFIERS(MOD_CONTROL.0),
                    VK_ESCAPE.0 as u32,
                )
            } {
                tracing::warn!(error = %e, "Ctrl+Esc не зарегистрирован");
                failed2.store(true, Ordering::Relaxed);
                let _ = cmd_tx.send(Cmd::HotkeyUnavailable);
                registered_ok = false;
            } else {
                registered2.store(true, Ordering::Relaxed);
            }
            while !stop2.load(Ordering::Relaxed) {
                let mut msg = MSG::default();
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_ID {
                        let _ = cmd_tx.send(Cmd::InterruptScreenControl);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            if registered_ok {
                let _ = unsafe { UnregisterHotKey(None, HOTKEY_ID) };
            }
        })
        .expect("поток Ctrl+Esc");
    Guard {
        stop,
        registered,
        failed,
        tid,
        thread: Some(thread),
    }
}
