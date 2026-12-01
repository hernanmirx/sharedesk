use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, VIRTUAL_KEY,
};

use sharedesk_proto::{InputEvent, KeyCode, MouseButton};

use crate::{InputError, InputInjector};

/// Native Windows low-latency mouse & keyboard injector using Win32 `SendInput`.
pub struct Win32InputInjector;

impl Win32InputInjector {
    pub fn new() -> Self {
        Self
    }
}

impl InputInjector for Win32InputInjector {
    fn backend_name(&self) -> &'static str {
        "windows-sendinput"
    }

    fn inject(
        &mut self,
        event: &InputEvent,
        _screen_w: u32,
        _screen_h: u32,
    ) -> Result<(), InputError> {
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
            InputEvent::ReleaseAllKeys => return Ok(()),
        };

        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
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

