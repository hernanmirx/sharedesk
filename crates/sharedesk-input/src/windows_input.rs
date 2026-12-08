use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VIRTUAL_KEY,
};

use sharedesk_proto::{InputEvent, KeyCode, MouseButton};

use crate::{InputError, InputInjector};

const GENERIC_ALL: u32 = 0x1000_0000;
const DESKTOP_WRITEOBJECTS: u32 = 0x0080;
const DESKTOP_JOURNALPLAYBACK: u32 = 0x0020;

#[link(name = "user32")]
extern "system" {
    fn OpenInputDesktop(dwFlags: u32, fInherit: i32, dwDesiredAccess: u32) -> *mut c_void;
    fn OpenDesktopW(
        lpszDesktop: *const u16,
        dwFlags: u32,
        fInherit: i32,
        dwDesiredAccess: u32,
    ) -> *mut c_void;
    fn SetThreadDesktop(hDesktop: *mut c_void) -> i32;
    fn CloseDesktop(hDesktop: *mut c_void) -> i32;
}

fn sync_thread_to_active_desktop() {
    unsafe {
        let hdesk = OpenInputDesktop(0, 0, GENERIC_ALL);
        if !hdesk.is_null() {
            let _ = SetThreadDesktop(hdesk);
            let _ = CloseDesktop(hdesk);
        }
    }
}

fn probe_winlogon_write_access() -> bool {
    // "Winlogon\0" in UTF-16
    let name: [u16; 9] = [
        b'W' as u16,
        b'i' as u16,
        b'n' as u16,
        b'l' as u16,
        b'o' as u16,
        b'g' as u16,
        b'o' as u16,
        b'n' as u16,
        0,
    ];
    unsafe {
        let hdesk = OpenDesktopW(
            name.as_ptr(),
            0,
            0,
            DESKTOP_WRITEOBJECTS | DESKTOP_JOURNALPLAYBACK,
        );
        if hdesk.is_null() {
            false
        } else {
            let _ = CloseDesktop(hdesk);
            true
        }
    }
}

/// Native Windows low-latency mouse & keyboard injector using Win32 `SendInput`,
/// automatically binding to `Winlogon` when running in Windows Service (`LocalSystem`) mode.
pub struct Win32InputInjector {
    can_unlock_winlogon: bool,
    last_desktop_sync: Option<Instant>,
    pressed_vks: Vec<u16>,
}

impl Win32InputInjector {
    pub fn new() -> Self {
        Self {
            can_unlock_winlogon: probe_winlogon_write_access(),
            last_desktop_sync: None,
            pressed_vks: Vec::new(),
        }
    }

    fn maybe_sync_desktop(&mut self) {
        let should_sync = self
            .last_desktop_sync
            .map(|t| t.elapsed() >= Duration::from_millis(350))
            .unwrap_or(true);
        if should_sync {
            self.last_desktop_sync = Some(Instant::now());
            sync_thread_to_active_desktop();
        }
    }
}

impl InputInjector for Win32InputInjector {
    fn backend_name(&self) -> &'static str {
        "windows-sendinput"
    }

    fn can_unlock_lock_screen(&self) -> bool {
        self.can_unlock_winlogon
    }

    fn inject(
        &mut self,
        event: &InputEvent,
        _screen_w: u32,
        _screen_h: u32,
    ) -> Result<(), InputError> {
        self.maybe_sync_desktop();

        let input = match *event {
            InputEvent::MouseMoveAbs { x, y } => INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: (x.clamp(0.0, 1.0) * 65535.0) as i32,
                        dy: (y.clamp(0.0, 1.0) * 65535.0) as i32,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            InputEvent::MouseMoveRel { dx, dy } => INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx,
                        dy,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            InputEvent::MouseButton { button, pressed } => {
                let (flags, data) = match (button, pressed) {
                    (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                    (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                    (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                    (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                    (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                    (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                    (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, 1),
                    (MouseButton::Back, false) => (MOUSEEVENTF_XUP, 1),
                    (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, 2),
                    (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, 2),
                };
                INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: 0,
                            dy: 0,
                            mouseData: data,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }
            }
            InputEvent::MouseWheel { dx, dy } => {
                let (flags, delta) = if dy != 0 {
                    (MOUSEEVENTF_WHEEL, (dy * 120) as u32)
                } else {
                    (MOUSEEVENTF_HWHEEL, (dx * 120) as u32)
                };
                INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: 0,
                            dy: 0,
                            mouseData: delta,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }
            }
            InputEvent::Key { code, pressed } => {
                let vk = keycode_to_vk(code);
                if pressed {
                    if !self.pressed_vks.contains(&vk) {
                        self.pressed_vks.push(vk);
                    }
                } else {
                    self.pressed_vks.retain(|&k| k != vk);
                }
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if pressed {
                                Default::default()
                            } else {
                                KEYEVENTF_KEYUP
                            },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }
            }
            InputEvent::Text(ref text) => {
                for ch in text.chars() {
                    match ch {
                        '\n' | '\r' => {
                            let _ = self.inject(
                                &InputEvent::Key {
                                    code: KeyCode::Enter,
                                    pressed: true,
                                },
                                0,
                                0,
                            );
                            let _ = self.inject(
                                &InputEvent::Key {
                                    code: KeyCode::Enter,
                                    pressed: false,
                                },
                                0,
                                0,
                            );
                        }
                        '\t' => {
                            let _ = self.inject(
                                &InputEvent::Key {
                                    code: KeyCode::Tab,
                                    pressed: true,
                                },
                                0,
                                0,
                            );
                            let _ = self.inject(
                                &InputEvent::Key {
                                    code: KeyCode::Tab,
                                    pressed: false,
                                },
                                0,
                                0,
                            );
                        }
                        _ => {
                            // Inject exact UTF-16 character via KEYEVENTF_UNICODE (layout-independent!)
                            let mut utf16 = [0u16; 2];
                            for &unit in ch.encode_utf16(&mut utf16).iter() {
                                let down = INPUT {
                                    r#type: INPUT_KEYBOARD,
                                    Anonymous: INPUT_0 {
                                        ki: KEYBDINPUT {
                                            wVk: VIRTUAL_KEY(0),
                                            wScan: unit,
                                            dwFlags: KEYEVENTF_UNICODE,
                                            time: 0,
                                            dwExtraInfo: 0,
                                        },
                                    },
                                };
                                let up = INPUT {
                                    r#type: INPUT_KEYBOARD,
                                    Anonymous: INPUT_0 {
                                        ki: KEYBDINPUT {
                                            wVk: VIRTUAL_KEY(0),
                                            wScan: unit,
                                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                            time: 0,
                                            dwExtraInfo: 0,
                                        },
                                    },
                                };
                                unsafe {
                                    let sent = SendInput(
                                        &[down, up],
                                        std::mem::size_of::<INPUT>() as i32,
                                    );
                                    if sent == 0 {
                                        sync_thread_to_active_desktop();
                                        let _ = SendInput(
                                            &[down, up],
                                            std::mem::size_of::<INPUT>() as i32,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                return Ok(());
            }
            InputEvent::ReleaseAllKeys => {
                let vks = std::mem::take(&mut self.pressed_vks);
                for vk in vks {
                    let up = INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VIRTUAL_KEY(vk),
                                wScan: 0,
                                dwFlags: KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    };
                    unsafe {
                        let _ = SendInput(&[up], std::mem::size_of::<INPUT>() as i32);
                    }
                }
                return Ok(());
            }
        };

        unsafe {
            let sent = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            if sent == 0 {
                // Retry once after forcing a desktop sync (e.g. desktop just switched to/from Winlogon)
                sync_thread_to_active_desktop();
                let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
        }
        Ok(())
    }
}

fn keycode_to_vk(code: KeyCode) -> u16 {
    match code {
        KeyCode::A => 0x41, KeyCode::B => 0x42, KeyCode::C => 0x43, KeyCode::D => 0x44,
        KeyCode::E => 0x45, KeyCode::F => 0x46, KeyCode::G => 0x47, KeyCode::H => 0x48,
        KeyCode::I => 0x49, KeyCode::J => 0x4A, KeyCode::K => 0x4B, KeyCode::L => 0x4C,
        KeyCode::M => 0x4D, KeyCode::N => 0x4E, KeyCode::O => 0x4F, KeyCode::P => 0x50,
        KeyCode::Q => 0x51, KeyCode::R => 0x52, KeyCode::S => 0x53, KeyCode::T => 0x54,
        KeyCode::U => 0x55, KeyCode::V => 0x56, KeyCode::W => 0x57, KeyCode::X => 0x58,
        KeyCode::Y => 0x59, KeyCode::Z => 0x5A,
        KeyCode::Digit0 => 0x30, KeyCode::Digit1 => 0x31, KeyCode::Digit2 => 0x32,
        KeyCode::Digit3 => 0x33, KeyCode::Digit4 => 0x34, KeyCode::Digit5 => 0x35,
        KeyCode::Digit6 => 0x36, KeyCode::Digit7 => 0x37, KeyCode::Digit8 => 0x38,
        KeyCode::Digit9 => 0x39,
        KeyCode::Enter => 0x0D, KeyCode::Escape => 0x1B, KeyCode::Backspace => 0x08,
        KeyCode::Tab => 0x09, KeyCode::Space => 0x20,
        KeyCode::Minus => 0xBD, KeyCode::Equal => 0xBB, KeyCode::BracketLeft => 0xDB,
        KeyCode::BracketRight => 0xDD, KeyCode::Backslash => 0xDC,
        KeyCode::Semicolon => 0xBA, KeyCode::Quote => 0xDE, KeyCode::Grave => 0xC0,
        KeyCode::IntlBackslash => 0xE2,
        KeyCode::Comma => 0xBC, KeyCode::Period => 0xBE, KeyCode::Slash => 0xBF,
        KeyCode::CapsLock => 0x14,
        KeyCode::F1 => 0x70, KeyCode::F2 => 0x71, KeyCode::F3 => 0x72, KeyCode::F4 => 0x73,
        KeyCode::F5 => 0x74, KeyCode::F6 => 0x75, KeyCode::F7 => 0x76, KeyCode::F8 => 0x77,
        KeyCode::F9 => 0x78, KeyCode::F10 => 0x79, KeyCode::F11 => 0x7A, KeyCode::F12 => 0x7B,
        KeyCode::PrintScreen => 0x2C, KeyCode::ScrollLock => 0x91, KeyCode::Pause => 0x13,
        KeyCode::Insert => 0x2D, KeyCode::Home => 0x24, KeyCode::PageUp => 0x21,
        KeyCode::Delete => 0x2E, KeyCode::End => 0x23, KeyCode::PageDown => 0x22,
        KeyCode::ArrowLeft => 0x25, KeyCode::ArrowUp => 0x26,
        KeyCode::ArrowRight => 0x27, KeyCode::ArrowDown => 0x28,
        KeyCode::ShiftLeft => 0xA0, KeyCode::ShiftRight => 0xA1,
        KeyCode::ControlLeft => 0xA2, KeyCode::ControlRight => 0xA3,
        KeyCode::AltLeft => 0xA4, KeyCode::AltRight => 0xA5,
        KeyCode::SuperLeft => 0x5B, KeyCode::SuperRight => 0x5C,
    }
}
