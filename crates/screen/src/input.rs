//! Удалённый ввод: SendInput с абсолютными координатами в границах
//! захваченного монитора. Зажатые клавиши и
//! кнопки отслеживаются и отпускаются при завершении сессии, чтобы у
//! демонстрирующей стороны не оставались «залипшие» модификаторы.

use protocol::InputEvent;
use std::cell::RefCell;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
    DESKTOP_READOBJECTS, DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS, HDESK,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
};

fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0xA3 | 0xA5
    )
}

thread_local! {
    static DESK: RefCell<(Option<HDESK>, Option<Instant>)> =
        const { RefCell::new((None, None)) };
}

/// Привязывает поток к активному входному рабочему столу: после UAC,
/// блокировки или переключения сессии поток может остаться на старом desktop,
/// и SendInput молча возвращает 0.
fn sync_input_desktop(force: bool) {
    DESK.with(|cell| {
        let mut st = cell.borrow_mut();
        let now = Instant::now();
        if !force
            && st
                .1
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(500))
        {
            return;
        }
        st.1 = Some(now);
        unsafe {
            let Ok(input) = OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(
                    DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_SWITCHDESKTOP.0,
                ),
            ) else {
                return;
            };
            if SetThreadDesktop(input).is_ok() {
                if let Some(old) = st.0.replace(input) {
                    let _ = CloseDesktop(old);
                }
            } else {
                let _ = CloseDesktop(input);
            }
        }
    });
}

pub struct Injector {
    bounds: (i32, i32, i32, i32),
    virtual_rect: Option<(i32, i32, i32, i32)>,
    held_keys: HashSet<u16>,
    held_buttons: HashSet<u8>,
    last_error: u32,
}

impl Injector {
    pub fn new(bounds: (i32, i32, i32, i32)) -> Self {
        Self {
            bounds,
            virtual_rect: None,
            held_keys: HashSet::new(),
            held_buttons: HashSet::new(),
            last_error: 0,
        }
    }

    pub fn desktop(bounds: (i32, i32, i32, i32)) -> Self {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let mut injector = Self::new(bounds);
        unsafe {
            injector.virtual_rect = Some((
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            ));
        }
        injector
    }

    /// Код GetLastError последней отклонённой пачки (0 — отказа не было).
    pub fn last_error(&self) -> u32 {
        self.last_error
    }

    fn mouse_position(&self, x: f32, y: f32) -> INPUT {
        let (left, top, right, bottom) = self.bounds;
        let (vx, vy, vw, vh) = self
            .virtual_rect
            .unwrap_or((left, top, right - left, bottom - top));
        fn absolute(t: f32, start: i32, end: i32, origin: i32, size: i32) -> i32 {
            let extent = (end - start).max(1);
            let pixel = (t.clamp(0., 1.) * extent as f32) as i32;
            let position = i64::from(start - origin + pixel.min(extent - 1));
            ((position * 2 + 1) * 32768 / i64::from(size.max(1))).clamp(0, 65535) as i32
        }
        let mut flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE;
        if self.virtual_rect.is_some() {
            flags |= windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_VIRTUALDESK;
        }
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: absolute(x, left, right, vx, vw),
                    dy: absolute(y, top, bottom, vy, vh),
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        }
    }

    fn mouse_button(button: u8, down: bool) -> Option<INPUT> {
        let flags = match (button, down) {
            (0, true) => MOUSEEVENTF_LEFTDOWN,
            (0, false) => MOUSEEVENTF_LEFTUP,
            (1, true) => MOUSEEVENTF_RIGHTDOWN,
            (1, false) => MOUSEEVENTF_RIGHTUP,
            (2, true) => MOUSEEVENTF_MIDDLEDOWN,
            (2, false) => MOUSEEVENTF_MIDDLEUP,
            (3 | 4, true) => MOUSEEVENTF_XDOWN,
            (3 | 4, false) => MOUSEEVENTF_XUP,
            _ => return None,
        };
        Some(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    mouseData: button.saturating_sub(2) as u32,
                    ..Default::default()
                },
            },
        })
    }

    pub fn apply_batch(&mut self, events: &[InputEvent]) -> bool {
        sync_input_desktop(false);
        let mut err = 0u32;
        let ok = self.dispatch(events, |inputs| unsafe {
            let size = std::mem::size_of::<INPUT>() as i32;
            let sent = SendInput(inputs, size) as usize;
            if sent == inputs.len() {
                return true;
            }
            if sent == 0 {
                // Пачка не вставлена целиком: возможно, поток на старом
                // рабочем столе — привязываем к активному и повторяем.
                sync_input_desktop(true);
                if SendInput(inputs, size) as usize == inputs.len() {
                    return true;
                }
            }
            err = windows::Win32::Foundation::GetLastError().0;
            false
        });
        if !ok {
            self.last_error = err;
        }
        ok
    }

    fn dispatch(
        &mut self,
        events: &[InputEvent],
        mut send_mouse: impl FnMut(&[INPUT]) -> bool,
    ) -> bool {
        // Queue the move and click together so another pointer event cannot
        // land between them. Never retry a partially accepted batch.
        let mut events = events.iter().copied().peekable();
        while let Some(ev) = events.next() {
            match ev {
                InputEvent::MouseMove { x, y } => {
                    let pos = self.mouse_position(x, y);
                    if let Some(InputEvent::MouseButton { button, down }) = events.peek().copied() {
                        events.next();
                        if !self.click(Some(pos), button, down, &mut send_mouse) {
                            return false;
                        }
                    } else {
                        if !send_mouse(&[pos]) {
                            return false;
                        }
                    }
                }
                InputEvent::MouseButton { button, down } => {
                    if !self.click(None, button, down, &mut send_mouse) {
                        return false;
                    }
                }
                _ => self.apply_non_pointer(ev),
            }
        }
        true
    }

    fn click(
        &mut self,
        pos: Option<INPUT>,
        button: u8,
        down: bool,
        send: &mut impl FnMut(&[INPUT]) -> bool,
    ) -> bool {
        let Some(click) = Self::mouse_button(button, down) else {
            return false;
        };
        let sent = match pos {
            Some(movement) => send(&[movement, click]),
            None => send(&[click]),
        };
        if sent {
            if down {
                self.held_buttons.insert(button);
            } else {
                self.held_buttons.remove(&button);
            }
        }
        sent
    }

    fn apply_non_pointer(&mut self, ev: InputEvent) {
        sync_input_desktop(false);
        unsafe {
            match ev {
                InputEvent::MouseMove { .. } | InputEvent::MouseButton { .. } => unreachable!(),
                InputEvent::Wheel { dx, dy } => {
                    if dy != 0 {
                        let input = INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: 0,
                                    dy: 0,
                                    mouseData: dy as u32,
                                    dwFlags: MOUSEEVENTF_WHEEL,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        };
                        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                    }
                    if dx != 0 {
                        let input = INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: 0,
                                    dy: 0,
                                    mouseData: dx as u32,
                                    dwFlags: MOUSEEVENTF_HWHEEL,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        };
                        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                    }
                }
                InputEvent::Unicode { unit } => {
                    use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_UNICODE;
                    let pair =
                        [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP].map(|flags| {
                            INPUT {
                                r#type: INPUT_KEYBOARD,
                                Anonymous: INPUT_0 {
                                    ki: KEYBDINPUT {
                                        wScan: unit,
                                        dwFlags: flags,
                                        ..Default::default()
                                    },
                                },
                            }
                        });
                    SendInput(&pair, std::mem::size_of::<INPUT>() as i32);
                }
                InputEvent::Key { vk, down } => {
                    if down {
                        self.held_keys.insert(vk);
                    } else {
                        self.held_keys.remove(&vk);
                    }
                    let mut flags = KEYBD_EVENT_FLAGS(0);
                    if !down {
                        flags |= KEYEVENTF_KEYUP;
                    }
                    if is_extended(vk) {
                        flags |= KEYEVENTF_EXTENDEDKEY;
                    }
                    let input = INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk),
                                wScan: 0,
                                dwFlags: flags,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    };
                    SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                }
            }
        }
    }

    /// Отпускает всё зажатое — вызывается при остановке сессии.
    pub fn release(&mut self) {
        let keys: Vec<u16> = self.held_keys.drain().collect();
        for vk in keys {
            self.apply_non_pointer(InputEvent::Key { vk, down: false });
        }
        let buttons: Vec<_> = self
            .held_buttons
            .iter()
            .map(|&button| InputEvent::MouseButton {
                button,
                down: false,
            })
            .collect();
        for button in buttons {
            self.apply_batch(&[button]);
        }
    }
}

#[test]
fn desktop_click_targets_exact_pixels_and_buttons() {
    let inj = Injector::new((0, 0, 2560, 1440));
    for (x, y) in [(0, 0), (2559, 1439), (2540, 15), (1280, 720)] {
        let m = unsafe {
            inj.mouse_position(x as f32 / 2560., y as f32 / 1440.)
                .Anonymous
                .mi
        };
        assert_eq!((m.dx * 2560 / 65536, m.dy * 1440 / 65536), (x, y));
    }
    for (number, press, release) in [
        (0, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        (1, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    ] {
        for (down, flags) in [(true, press), (false, release)] {
            let m = unsafe { Injector::mouse_button(number, down).unwrap().Anonymous.mi };
            assert_eq!(m.dwFlags, flags);
            assert_eq!(m.mouseData, 0);
        }
    }
}

#[test]
fn desktop_click_delivery_is_ordered_and_failure_is_reported() {
    let mut inj = Injector::new((0, 0, 1920, 1080));
    let events = [
        InputEvent::MouseMove { x: 0.99, y: 0.01 },
        InputEvent::MouseButton {
            button: 0,
            down: true,
        },
        InputEvent::MouseButton {
            button: 0,
            down: false,
        },
        InputEvent::MouseMove { x: 0.3, y: 0.7 },
        InputEvent::MouseButton {
            button: 1,
            down: true,
        },
        InputEvent::MouseButton {
            button: 1,
            down: false,
        },
    ];
    let mut batches = Vec::new();
    assert!(inj.dispatch(&events, |batch| {
        batches.push(
            batch
                .iter()
                .map(|i| unsafe { i.Anonymous.mi.dwFlags })
                .collect::<Vec<_>>(),
        );
        true
    }));
    let movement = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE;
    assert_eq!(
        batches,
        [
            vec![movement, MOUSEEVENTF_LEFTDOWN],
            vec![MOUSEEVENTF_LEFTUP],
            vec![movement, MOUSEEVENTF_RIGHTDOWN],
            vec![MOUSEEVENTF_RIGHTUP]
        ]
    );
    assert!(inj.held_buttons.is_empty());
    assert!(!inj.dispatch(&events, |_| false));
    assert!(inj.held_buttons.is_empty());
}

#[test]
fn negative_monitor_coordinates() {
    let mut i = Injector::new((-1920, 0, 0, 1080));
    i.virtual_rect = Some((-1920, 0, 3840, 1080));
    let p = unsafe { i.mouse_position(1., 0.5).Anonymous.mi };
    assert_eq!(p.dx * 3840 / 65536, 1919);
    assert_eq!(p.dy * 1080 / 65536, 540);
}
