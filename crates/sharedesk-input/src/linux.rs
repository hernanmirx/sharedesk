use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;

use sharedesk_proto::{InputEvent, KeyCode, MouseButton};
use x11rb::connection::Connection;
use x11rb::protocol::xtest::ConnectionExt as XTestExt;
use x11rb::rust_connection::RustConnection;

use crate::{InputError, InputInjector};

// Linux input event constants (linux/input-event-codes.h & linux/uinput.h)
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;

const SYN_REPORT: u16 = 0;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_SIDE: u16 = 0x113;
const BTN_EXTRA: u16 = 0x114;

const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;

const ABS_MAX_COORD: i32 = 32767;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputAbsinfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    _pad: u16,
    absinfo: InputAbsinfo,
}

#[repr(C)]
struct KernelInputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

/// Kernel virtual input device via `/dev/uinput` — works identically on Wayland & X11.
pub struct UinputInjector {
    file: File,
    pressed_keys: Vec<u16>,
}

impl UinputInjector {
    pub fn new() -> Result<Self, InputError> {
        let file = OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| InputError::Unavailable(format!("cannot open /dev/uinput: {e}")))?;

        let fd = file.as_raw_fd();
        unsafe {
            ioctl_int(fd, UI_SET_EVBIT, EV_KEY as i32)?;
            ioctl_int(fd, UI_SET_EVBIT, EV_REL as i32)?;
            ioctl_int(fd, UI_SET_EVBIT, EV_ABS as i32)?;
            ioctl_int(fd, UI_SET_EVBIT, EV_SYN as i32)?;

            for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA] {
                ioctl_int(fd, UI_SET_KEYBIT, btn as i32)?;
            }
            for key in 1..=248 {
                ioctl_int(fd, UI_SET_KEYBIT, key)?;
            }

            for rel in [REL_X, REL_Y, REL_WHEEL, REL_HWHEEL] {
                ioctl_int(fd, UI_SET_RELBIT, rel as i32)?;
            }

            for abs in [ABS_X, ABS_Y] {
                ioctl_int(fd, UI_SET_ABSBIT, abs as i32)?;
                let abs_setup = UinputAbsSetup {
                    code: abs,
                    _pad: 0,
                    absinfo: InputAbsinfo {
                        value: 0,
                        minimum: 0,
                        maximum: ABS_MAX_COORD,
                        fuzz: 0,
                        flat: 0,
                        resolution: 0,
                    },
                };
                if libc::ioctl(fd, UI_ABS_SETUP as _, &abs_setup) < 0 {
                    return Err(InputError::Unavailable("UI_ABS_SETUP ioctl failed".into()));
                }
            }

            let mut name = [0u8; 80];
            let label = b"ShareDesk Virtual Input";
            name[..label.len()].copy_from_slice(label);
            let setup = UinputSetup {
                id: InputId {
                    bustype: 0x03, // BUS_USB
                    vendor: 0x1234,
                    product: 0x5678,
                    version: 1,
                },
                name,
                ff_effects_max: 0,
            };

            if libc::ioctl(fd, UI_DEV_SETUP as _, &setup) < 0 {
                return Err(InputError::Unavailable("UI_DEV_SETUP ioctl failed".into()));
            }
            if libc::ioctl(fd, UI_DEV_CREATE as _) < 0 {
                return Err(InputError::Unavailable("UI_DEV_CREATE ioctl failed".into()));
            }
        }

        Ok(Self {
            file,
            pressed_keys: Vec::new(),
        })
    }

    fn emit(&mut self, type_: u16, code: u16, value: i32) -> Result<(), InputError> {
        let ev = KernelInputEvent {
            tv_sec: 0,
            tv_usec: 0,
            type_,
            code,
            value,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const KernelInputEvent) as *const u8,
                std::mem::size_of::<KernelInputEvent>(),
            )
        };
        self.file
            .write_all(bytes)
            .map_err(|e| InputError::InjectFailed(e.to_string()))
    }

    fn sync(&mut self) -> Result<(), InputError> {
        self.emit(EV_SYN, SYN_REPORT, 0)
    }
}

impl Drop for UinputInjector {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _);
        }
    }
}

impl InputInjector for UinputInjector {
    fn backend_name(&self) -> &'static str {
        "linux-uinput"
    }

    fn inject(
        &mut self,
        event: &InputEvent,
        _screen_w: u32,
        _screen_h: u32,
    ) -> Result<(), InputError> {
        match *event {
            InputEvent::MouseMoveAbs { x, y } => {
                let ax = (x.clamp(0.0, 1.0) * ABS_MAX_COORD as f32) as i32;
                let ay = (y.clamp(0.0, 1.0) * ABS_MAX_COORD as f32) as i32;
                self.emit(EV_ABS, ABS_X, ax)?;
                self.emit(EV_ABS, ABS_Y, ay)?;
                self.sync()?;
            }
            InputEvent::MouseMoveRel { dx, dy } => {
                if dx != 0 {
                    self.emit(EV_REL, REL_X, dx)?;
                }
                if dy != 0 {
                    self.emit(EV_REL, REL_Y, dy)?;
                }
                self.sync()?;
            }
            InputEvent::MouseButton { button, pressed } => {
                let code = match button {
                    MouseButton::Left => BTN_LEFT,
                    MouseButton::Right => BTN_RIGHT,
                    MouseButton::Middle => BTN_MIDDLE,
                    MouseButton::Back => BTN_SIDE,
                    MouseButton::Forward => BTN_EXTRA,
                };
                self.emit(EV_KEY, code, if pressed { 1 } else { 0 })?;
                self.sync()?;
            }
            InputEvent::MouseWheel { dx, dy } => {
                if dy != 0 {
                    self.emit(EV_REL, REL_WHEEL, dy)?;
                }
                if dx != 0 {
                    self.emit(EV_REL, REL_HWHEEL, dx)?;
                }
                self.sync()?;
            }
            InputEvent::Key { code, pressed } => {
                let ev_code = keycode_to_linux_evdev(code);
                if pressed {
                    if !self.pressed_keys.contains(&ev_code) {
                        self.pressed_keys.push(ev_code);
                    }
                } else {
                    self.pressed_keys.retain(|&k| k != ev_code);
                }
                self.emit(EV_KEY, ev_code, if pressed { 1 } else { 0 })?;
                self.sync()?;
            }
            InputEvent::ReleaseAllKeys => {
                let keys = std::mem::take(&mut self.pressed_keys);
                for k in keys {
                    let _ = self.emit(EV_KEY, k, 0);
                }
                let _ = self.sync();
            }
        }
        Ok(())
    }
}

unsafe fn ioctl_int(fd: i32, req: libc::c_ulong, val: i32) -> Result<(), InputError> {
    if libc::ioctl(fd, req as _, val) < 0 {
        return Err(InputError::Unavailable(format!(
            "uinput ioctl 0x{req:x} failed"
        )));
    }
    Ok(())
}

/// Pure-Rust X11 XTest fallback injector (works on X11 without root/uinput group).
pub struct X11TestInjector {
    conn: RustConnection,
    root: u32,
}

impl X11TestInjector {
    pub fn new() -> Result<Self, InputError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| InputError::Unavailable(format!("X11 connect failed: {e}")))?;
        let root = conn.setup().roots[screen_num].root;
        Ok(Self { conn, root })
    }
}

impl InputInjector for X11TestInjector {
    fn backend_name(&self) -> &'static str {
        "linux-x11-xtest"
    }

    fn inject(
        &mut self,
        event: &InputEvent,
        screen_w: u32,
        screen_h: u32,
    ) -> Result<(), InputError> {
        match *event {
            InputEvent::MouseMoveAbs { x, y } => {
                let px = (x.clamp(0.0, 1.0) * screen_w.max(1) as f32) as i16;
                let py = (y.clamp(0.0, 1.0) * screen_h.max(1) as f32) as i16;
                self.conn
                    .xtest_fake_input(6, 0, 0, self.root, px, py, 0) // MotionNotify = 6
                    .map_err(|e| InputError::InjectFailed(e.to_string()))?;
            }
            InputEvent::MouseMoveRel { dx, dy } => {
                self.conn
                    .xtest_fake_input(6, 1, 0, self.root, dx as i16, dy as i16, 0)
                    .map_err(|e| InputError::InjectFailed(e.to_string()))?;
            }
            InputEvent::MouseButton { button, pressed } => {
                let detail = match button {
                    MouseButton::Left => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Right => 3,
                    MouseButton::Back => 8,
                    MouseButton::Forward => 9,
                };
                let ev_type = if pressed { 4 } else { 5 }; // ButtonPress / ButtonRelease
                self.conn
                    .xtest_fake_input(ev_type, detail, 0, self.root, 0, 0, 0)
                    .map_err(|e| InputError::InjectFailed(e.to_string()))?;
            }
            InputEvent::MouseWheel { dy, .. } => {
                let detail = if dy > 0 { 4 } else { 5 };
                for _ in 0..dy.abs().min(10) {
                    let _ = self
                        .conn
                        .xtest_fake_input(4, detail, 0, self.root, 0, 0, 0);
                    let _ = self
                        .conn
                        .xtest_fake_input(5, detail, 0, self.root, 0, 0, 0);
                }
            }
            InputEvent::Key { code, pressed } => {
                // X11 evdev keycode = linux evdev keycode + 8
                let x_keycode = (keycode_to_linux_evdev(code) + 8) as u8;
                let ev_type = if pressed { 2 } else { 3 }; // KeyPress / KeyRelease
                self.conn
                    .xtest_fake_input(ev_type, x_keycode, 0, self.root, 0, 0, 0)
                    .map_err(|e| InputError::InjectFailed(e.to_string()))?;
            }
            InputEvent::ReleaseAllKeys => {}
        }
        let _ = self.conn.flush();
        Ok(())
    }
}

fn keycode_to_linux_evdev(code: KeyCode) -> u16 {
    match code {
        KeyCode::Escape => 1,
        KeyCode::Digit1 => 2,
        KeyCode::Digit2 => 3,
        KeyCode::Digit3 => 4,
        KeyCode::Digit4 => 5,
        KeyCode::Digit5 => 6,
        KeyCode::Digit6 => 7,
        KeyCode::Digit7 => 8,
        KeyCode::Digit8 => 9,
        KeyCode::Digit9 => 10,
        KeyCode::Digit0 => 11,
        KeyCode::Minus => 12,
        KeyCode::Equal => 13,
        KeyCode::Backspace => 14,
        KeyCode::Tab => 15,
        KeyCode::Q => 16,
        KeyCode::W => 17,
        KeyCode::E => 18,
        KeyCode::R => 19,
        KeyCode::T => 20,
        KeyCode::Y => 21,
        KeyCode::U => 22,
        KeyCode::I => 23,
        KeyCode::O => 24,
        KeyCode::P => 25,
        KeyCode::BracketLeft => 26,
        KeyCode::BracketRight => 27,
        KeyCode::Enter => 28,
        KeyCode::ControlLeft => 29,
        KeyCode::A => 30,
        KeyCode::S => 31,
        KeyCode::D => 32,
        KeyCode::F => 33,
        KeyCode::G => 34,
        KeyCode::H => 35,
        KeyCode::J => 36,
        KeyCode::K => 37,
        KeyCode::L => 38,
        KeyCode::Semicolon => 39,
        KeyCode::Quote => 40,
        KeyCode::Grave => 41,
        KeyCode::ShiftLeft => 42,
        KeyCode::Backslash => 43,
        KeyCode::Z => 44,
        KeyCode::X => 45,
        KeyCode::C => 46,
        KeyCode::V => 47,
        KeyCode::B => 48,
        KeyCode::N => 49,
        KeyCode::M => 50,
        KeyCode::Comma => 51,
        KeyCode::Period => 52,
        KeyCode::Slash => 53,
        KeyCode::ShiftRight => 54,
        KeyCode::AltLeft => 56,
        KeyCode::Space => 57,
        KeyCode::CapsLock => 58,
        KeyCode::F1 => 59,
        KeyCode::F2 => 60,
        KeyCode::F3 => 61,
        KeyCode::F4 => 62,
        KeyCode::F5 => 63,
        KeyCode::F6 => 64,
        KeyCode::F7 => 65,
        KeyCode::F8 => 66,
        KeyCode::F9 => 67,
        KeyCode::F10 => 68,
        KeyCode::ScrollLock => 70,
        KeyCode::F11 => 87,
        KeyCode::F12 => 88,
        KeyCode::ControlRight => 97,
        KeyCode::PrintScreen => 99,
        KeyCode::AltRight => 100,
        KeyCode::Home => 102,
        KeyCode::ArrowUp => 103,
        KeyCode::PageUp => 104,
        KeyCode::ArrowLeft => 105,
        KeyCode::ArrowRight => 106,
        KeyCode::End => 107,
        KeyCode::ArrowDown => 108,
        KeyCode::PageDown => 109,
        KeyCode::Insert => 110,
        KeyCode::Delete => 111,
        KeyCode::Pause => 119,
        KeyCode::SuperLeft => 125,
        KeyCode::SuperRight => 126,
    }
}

