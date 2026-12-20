use crate::core::{Cmd, ToastKind};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::path::Path;
extern "C" {
    fn zv_install(hwnd: isize, name: *const u16, callback: extern "C" fn(i32) -> i32) -> i32;
    fn zv_activate(name: *const u16);
    fn zv_poll(show: i32) -> i32;
    fn zv_file_paste() -> bool;
    fn zv_startup(command: *const u16, enable: i32) -> i32;
}
fn file_paste() -> bool {
    unsafe { zv_file_paste() }
}

struct Menu {
    core: std::sync::Weak<parking_lot::Mutex<crate::core::Core>>,
    commands: crossbeam_channel::Sender<Cmd>,
}
static MENU: std::sync::OnceLock<Menu> = std::sync::OnceLock::new();
extern "C" fn menu_action(action: i32) -> i32 {
    MENU.get().map_or(0, |menu| menu.dispatch(action))
}
impl Menu {
    fn dispatch(&self, action: i32) -> i32 {
        let cmd = match action {
            0 => {
                let Some(shared) = self.core.upgrade() else {
                    return 0;
                };
                let c = shared.lock();
                let call = c.call.active.as_ref();
                return i32::from(call.map_or(c.settings.mic_muted, |a| a.mic_muted))
                    + 2 * i32::from(call.is_some())
                    + 4 * i32::from(call.is_some_and(|a| a.deafened))
                    + 8 * i32::from(c.screen_host.is_some() || c.screen_view.is_some());
            }
            3 => Cmd::ToggleMic,
            4 => Cmd::ToggleDeafen,
            5 => Cmd::LeaveCall,
            6 => Cmd::StopScreen,
            _ => return 0,
        };
        let _ = self.commands.try_send(cmd);
        0
    }
}
fn wide(s: String) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn message(dir: &Path) -> Vec<u16> {
    use sha2::{Digest, Sha256};
    wide(format!(
        "ZVONOK.Show.{:x}",
        Sha256::digest(dir.to_string_lossy().to_lowercase())
    ))
}
pub fn activate(dir: &Path) {
    unsafe { zv_activate(message(dir).as_ptr()) }
}
pub fn startup(dir: &Path, change: Option<bool>) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let cmd = wide(format!(
        r#""{}" --tray --data-dir "{}""#,
        exe.display(),
        dir.display()
    ));
    unsafe { zv_startup(cmd.as_ptr(), change.map_or(-1, i32::from)) != 0 }
}

#[derive(Default)]
pub struct Tray {
    init: bool,
    pub active: bool,
    hide: bool,
    pub startup: bool,
    pub file_paste: bool,
}
impl crate::ui::ZvonokApp {
    pub fn tray_update(&mut self, frame: &eframe::Frame) {
        let mut c = self.core.lock();
        if !self.tray.init {
            self.tray.init = true;
            if let Ok(handle) = frame.window_handle() {
                if let RawWindowHandle::Win32(win) = handle.as_raw() {
                    let _ = MENU.set(Menu {
                        core: std::sync::Arc::downgrade(&self.core),
                        commands: self.cmd_tx.clone(),
                    });
                    self.tray.active = unsafe {
                        zv_install(win.hwnd.get(), message(&c.data_dir).as_ptr(), menu_action) != 0
                    };
                }
            }
            self.tray.startup = startup(&c.data_dir, None);
            self.tray.hide = std::env::args().any(|a| a == "--tray");
            if !self.tray.active {
                c.toast("Значок трея недоступен", ToastKind::Error);
            }
            c.repaint();
            return;
        }
        if !self.tray.active {
            return;
        }
        self.tray.file_paste = file_paste()
            && c.screen_view
                .as_ref()
                .is_some_and(|v| v.capture_input && v.control_allowed);
        let hide = std::mem::take(&mut self.tray.hide);
        let show = if std::mem::take(&mut c.desktop.wake_window) {
            1
        } else if hide {
            -1
        } else {
            0
        };
        drop(c);
        match unsafe { zv_poll(show) } {
            2 => self.core.lock().show_settings = true,
            8 => self.core.lock().exit_dialog = true,
            _ => {}
        }
    }
    pub fn hide_to_tray(&mut self) {
        self.tray.hide = true;
        self.core.lock().repaint();
    }
}

#[test]
fn tray_mic_works_without_a_frame() {
    use crate::core::{build_core, Settings};
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let identity = std::sync::Arc::new(crypto::Identity::load_or_create(dir.path()).unwrap());
    let (core, backend) = build_core(
        dir.path().into(),
        identity,
        storage::Storage::open_memory().unwrap(),
        Settings {
            tcp_port: 0,
            discovery: false,
            ..Default::default()
        },
        [0; 32],
        &rt,
    )
    .unwrap();
    let menu = Menu {
        core: std::sync::Arc::downgrade(&core),
        commands: core.lock().cmd_tx.clone(),
    };
    backend.run();
    let original = menu.dispatch(0) & 1;
    for expected in [1 - original, original] {
        menu.dispatch(3);
        for _ in 0..100 {
            if menu.dispatch(0) & 1 == expected {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(menu.dispatch(0) & 1, expected);
    }
}
