//! Автоматическое разрешение ZVONOK в брандмауэре Windows и исключение
//! Defender, чтобы входящий UDP (пробивка NAT) и медиа‑трафик не блокировались
//! «из коробки». Требует одного подтверждения UAC; без него правило не добавить.

use crate::core::{Core, ToastKind};
use parking_lot::Mutex;
use std::sync::Arc;

enum Outcome {
    Already,
    Prompted,
    Failed,
}

/// Не блокирует интерфейс: проверка и (при необходимости) UAC‑запрос в фоне.
pub fn spawn_allow(core: Arc<Mutex<Core>>) {
    let _ = std::thread::Builder::new()
        .name("zv-firewall".into())
        .spawn(move || match ensure_allowed() {
            Outcome::Already => {}
            Outcome::Prompted => {
                core.lock().toast(
                    "Подтвердите UAC, чтобы разрешить ZVONOK в брандмауэре Windows",
                    ToastKind::Info,
                );
            }
            Outcome::Failed => {
                core.lock().toast(
                    "Не удалось добавить правило брандмауэра — разрешите ZVONOK вручную",
                    ToastKind::Error,
                );
            }
        });
}

fn rule_exists() -> bool {
    match std::process::Command::new("netsh")
        .args(["advfirewall", "firewall", "show", "rule", "name=ZVONOK"])
        .output()
    {
        Ok(o) => o.status.success() && String::from_utf8_lossy(&o.stdout).contains("ZVONOK"),
        Err(_) => false,
    }
}

fn ensure_allowed() -> Outcome {
    if rule_exists() {
        return Outcome::Already;
    }
    let Ok(exe) = std::env::current_exe() else {
        return Outcome::Failed;
    };
    let exe = exe.to_string_lossy().replace('"', "");
    let script = format!(
        "netsh advfirewall firewall add rule name=\"ZVONOK\" dir=in action=allow program=\"{exe}\" enable=yes profile=any & \
         netsh advfirewall firewall add rule name=\"ZVONOK\" dir=out action=allow program=\"{exe}\" enable=yes profile=any & \
         powershell -NoProfile -Command \"Add-MpPreference -ExclusionPath '{exe}'\"",
    );
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let params: Vec<u16> = format!("/c {script}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            w!("cmd.exe"),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        )
    };
    if result.0 as isize > 32 {
        Outcome::Prompted
    } else {
        Outcome::Failed
    }
}
