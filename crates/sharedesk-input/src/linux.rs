use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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

const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTALT: u16 = 100; // AltGr (ISO Level3 Shift)

const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;

const ABS_MAX_COORD: i32 = 32767;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxKeyboardLayout {
    /// Español (España) — XKB `es` (ISO 105-key)
    Es,
    /// Español (Latinoamérica) — XKB `latam`
    Latam,
    /// English (US) — XKB `us`
    Us,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvdevStroke {
    pub code: u16,
    pub shift: bool,
    pub altgr: bool,
}

impl EvdevStroke {
    const fn new(code: u16, shift: bool, altgr: bool) -> Self {
        Self { code, shift, altgr }
    }
}

/// Auto-detect the Host's active Linux XKB keyboard layout (`es`, `latam`, or `us`)
/// across KDE Plasma (`kxkbrc`), GNOME (`gsettings`), Xorg (`00-keyboard.conf` / `setxkbmap`),
/// and systemd (`/etc/vconsole.conf`).
pub fn detect_linux_keyboard_layout() -> LinuxKeyboardLayout {
    if let Ok(env_layout) = std::env::var("SHAREDESK_KB_LAYOUT") {
        if let Some(parsed) = parse_layout_code(&env_layout) {
            return parsed;
        }
    }

    // 1. KDE Plasma Wayland/X11 user config (~/.config/kxkbrc -> LayoutList=es)
    if let Some(home) = std::env::var_os("HOME") {
        let kxkb = PathBuf::from(home).join(".config/kxkbrc");
        if let Ok(txt) = std::fs::read_to_string(kxkb) {
            for line in txt.lines() {
                if let Some(rest) = line.trim().strip_prefix("LayoutList=") {
                    let first = rest.split(',').next().unwrap_or("").trim();
                    if let Some(parsed) = parse_layout_code(first) {
                        return parsed;
                    }
                }
            }
        }
    }

    // 2. GNOME input-sources (only when running under GNOME)
    if std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .contains("GNOME")
    {
        if let Ok(out) = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.input-sources", "sources"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                if s.contains("'latam'") {
                    return LinuxKeyboardLayout::Latam;
                }
                if s.contains("'es'") {
                    return LinuxKeyboardLayout::Es;
                }
                if s.contains("'us'") {
                    return LinuxKeyboardLayout::Us;
                }
            }
        }
    }

    // 3. System-wide Xorg / systemd-localed keyboard config (/etc/X11/xorg.conf.d/*keyboard*.conf)
    if let Ok(entries) = std::fs::read_dir("/etc/X11/xorg.conf.d") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.contains("keyboard") {
                if let Ok(txt) = std::fs::read_to_string(entry.path()) {
                    for line in txt.lines() {
                        let trimmed = line.trim();
                        if trimmed.contains("XkbLayout") {
                            let parts: Vec<&str> = trimmed.split('"').collect();
                            if parts.len() >= 4 {
                                let first = parts[3].split(',').next().unwrap_or("").trim();
                                if let Some(parsed) = parse_layout_code(first) {
                                    return parsed;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 4. /etc/vconsole.conf (KEYMAP=es / KEYMAP=la-latin1 / KEYMAP=us)
    if let Ok(txt) = std::fs::read_to_string("/etc/vconsole.conf") {
        for line in txt.lines() {
            if let Some(val) = line.trim().strip_prefix("KEYMAP=") {
                let clean = val.trim_matches('"').trim();
                if let Some(parsed) = parse_layout_code(clean) {
                    return parsed;
                }
            }
        }
    }

    // 5. setxkbmap fallback
    if let Ok(out) = Command::new("setxkbmap")
        .arg("-query")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(rest) = line.strip_prefix("layout:") {
                    let first = rest.split(',').next().unwrap_or("").trim();
                    if let Some(parsed) = parse_layout_code(first) {
                        return parsed;
                    }
                }
            }
        }
    }

    // 6. Locale fallback
    let lang = std::env::var("LANG").unwrap_or_default().to_ascii_lowercase();
    if lang.starts_with("es_") || lang == "es" {
        return LinuxKeyboardLayout::Es;
    }

    LinuxKeyboardLayout::Us
}

fn parse_layout_code(code: &str) -> Option<LinuxKeyboardLayout> {
    let c = code.trim().to_ascii_lowercase();
    if c == "es" || c.starts_with("es-") || c.starts_with("es_") {
        Some(LinuxKeyboardLayout::Es)
    } else if c == "latam" || c.starts_with("la-") || c == "la" {
        Some(LinuxKeyboardLayout::Latam)
    } else if c == "us" || c.starts_with("us-") || c == "en" {
        Some(LinuxKeyboardLayout::Us)
    } else {
        None
    }
}

fn ascii_letter_evdev(ch: char) -> Option<u16> {
    Some(match ch.to_ascii_lowercase() {
        'a' => 30, 'b' => 48, 'c' => 46, 'd' => 32, 'e' => 18,
        'f' => 33, 'g' => 34, 'h' => 35, 'i' => 23, 'j' => 36,
        'k' => 37, 'l' => 38, 'm' => 50, 'n' => 49, 'o' => 24,
        'p' => 25, 'q' => 16, 'r' => 19, 's' => 31, 't' => 20,
        'u' => 22, 'v' => 47, 'w' => 17, 'x' => 45, 'y' => 21,
        'z' => 44,
        _ => return None,
    })
}

fn ascii_digit_evdev(ch: char) -> Option<u16> {
    Some(match ch {
        '1' => 2, '2' => 3, '3' => 4, '4' => 5, '5' => 6,
        '6' => 7, '7' => 8, '8' => 9, '9' => 10, '0' => 11,
        _ => return None,
    })
}

/// Translate any UTF-8 character into the exact Linux evdev physical key sequence (1 or 2 strokes)
/// for the Host's active XKB layout (`es` Español de España, `latam`, or `us`).
pub fn char_to_linux_strokes(ch: char, layout: LinuxKeyboardLayout) -> Vec<EvdevStroke> {
    match ch {
        '\n' | '\r' => return vec![EvdevStroke::new(28, false, false)],
        '\t' => return vec![EvdevStroke::new(15, false, false)],
        ' ' | '\u{00A0}' => return vec![EvdevStroke::new(57, false, false)],
        _ => {}
    }

    if let Some(code) = ascii_letter_evdev(ch) {
        return vec![EvdevStroke::new(code, ch.is_ascii_uppercase(), false)];
    }
    if let Some(code) = ascii_digit_evdev(ch) {
        return vec![EvdevStroke::new(code, false, false)];
    }

    match layout {
        LinuxKeyboardLayout::Es => char_to_strokes_es_spain(ch),
        LinuxKeyboardLayout::Latam => char_to_strokes_es_latam(ch),
        LinuxKeyboardLayout::Us => char_to_strokes_en_us(ch),
    }
}

/// Official XKB `es` (Español de España ISO 105-key) scancode table.
fn char_to_strokes_es_spain(ch: char) -> Vec<EvdevStroke> {
    let s = EvdevStroke::new;
    match ch {
        'ñ' => vec![s(39, false, false)],
        'Ñ' => vec![s(39, true, false)],
        'ç' => vec![s(43, false, false)],
        'Ç' => vec![s(43, true, false)],
        'º' | '°' => vec![s(41, false, false)],
        'ª' => vec![s(41, true, false)],
        '\\' => vec![s(41, false, true)],
        '!' => vec![s(2, true, false)],
        '|' => vec![s(2, false, true)],
        '"' | '“' | '”' => vec![s(3, true, false)],
        '@' => vec![s(3, false, true)],
        '·' => vec![s(4, true, false)],
        '#' => vec![s(4, false, true)],
        '$' => vec![s(5, true, false)],
        '~' => vec![s(5, false, true)], // <AE04> AltGr+4 = direct asciitilde in XKB es(basic)
        '%' => vec![s(6, true, false)],
        '€' => vec![s(18, false, true)], // <AD03> AltGr+E = EuroSign
        '&' => vec![s(7, true, false)],
        '¬' => vec![s(7, false, true)],
        '/' => vec![s(8, true, false)],
        '(' => vec![s(9, true, false)],
        ')' => vec![s(10, true, false)],
        '=' => vec![s(11, true, false)],
        '\'' | '’' | '‘' => vec![s(12, false, false)],
        '?' => vec![s(12, true, false)],
        '¡' => vec![s(13, false, false)],
        '¿' => vec![s(13, true, false)],
        '[' => vec![s(26, false, true)],
        '`' => vec![s(26, false, false), s(57, false, false)], // dead_grave + Space
        '^' => vec![s(26, true, false), s(57, false, false)],  // dead_circumflex + Space
        '+' => vec![s(27, false, false)],
        '*' => vec![s(27, true, false)],
        ']' => vec![s(27, false, true)],
        '{' => vec![s(40, false, true)],
        '´' => vec![s(40, false, false), s(57, false, false)], // dead_acute + Space
        '¨' => vec![s(40, true, false), s(57, false, false)],  // dead_diaeresis + Space
        '}' => vec![s(43, false, true)],
        '<' => vec![s(86, false, false)], // KEY_102ND (<LSGT>)
        '>' => vec![s(86, true, false)],  // Shift + KEY_102ND
        ',' => vec![s(51, false, false)],
        ';' => vec![s(51, true, false)],
        '.' => vec![s(52, false, false)],
        ':' => vec![s(52, true, false)],
        '-' | '–' | '—' => vec![s(53, false, false)],
        '_' => vec![s(53, true, false)],

        // Spanish acute accented vowels via dead_acute (<AC11> = 40)
        'á' => vec![s(40, false, false), s(30, false, false)],
        'é' => vec![s(40, false, false), s(18, false, false)],
        'í' => vec![s(40, false, false), s(23, false, false)],
        'ó' => vec![s(40, false, false), s(24, false, false)],
        'ú' => vec![s(40, false, false), s(22, false, false)],
        'Á' => vec![s(40, false, false), s(30, true, false)],
        'É' => vec![s(40, false, false), s(18, true, false)],
        'Í' => vec![s(40, false, false), s(23, true, false)],
        'Ó' => vec![s(40, false, false), s(24, true, false)],
        'Ú' => vec![s(40, false, false), s(22, true, false)],

        // Diaeresis (ü / Ü) via Shift + <AC11> (40)
        'ü' => vec![s(40, true, false), s(22, false, false)],
        'Ü' => vec![s(40, true, false), s(22, true, false)],

        // Grave vowels (à, è, ì, ò, ù) via dead_grave (<AD11> = 26)
        'à' => vec![s(26, false, false), s(30, false, false)],
        'è' => vec![s(26, false, false), s(18, false, false)],
        'ì' => vec![s(26, false, false), s(23, false, false)],
        'ò' => vec![s(26, false, false), s(24, false, false)],
        'ù' => vec![s(26, false, false), s(22, false, false)],
        'À' => vec![s(26, false, false), s(30, true, false)],
        'È' => vec![s(26, false, false), s(18, true, false)],
        'Ì' => vec![s(26, false, false), s(23, true, false)],
        'Ò' => vec![s(26, false, false), s(24, true, false)],
        'Ù' => vec![s(26, false, false), s(22, true, false)],
        _ => Vec::new(),
    }
}

/// Official XKB `latam` (Español Latinoamérica) scancode table.
fn char_to_strokes_es_latam(ch: char) -> Vec<EvdevStroke> {
    let s = EvdevStroke::new;
    match ch {
        'ñ' => vec![s(39, false, false)],
        'Ñ' => vec![s(39, true, false)],
        '|' => vec![s(41, false, false)],
        '°' | 'º' => vec![s(41, true, false)],
        '¬' => vec![s(41, false, true)],
        '!' => vec![s(2, true, false)],
        '"' | '“' | '”' => vec![s(3, true, false)],
        '@' => vec![s(16, false, true)], // AltGr + Q
        '#' => vec![s(4, true, false)],
        '$' => vec![s(5, true, false)],
        '~' => vec![s(27, false, true)], // AltGr + <AD12>
        '%' => vec![s(6, true, false)],
        '€' => vec![s(18, false, true)],
        '&' => vec![s(7, true, false)],
        '/' => vec![s(8, true, false)],
        '(' => vec![s(9, true, false)],
        ')' => vec![s(10, true, false)],
        '=' => vec![s(11, true, false)],
        '\'' | '’' | '‘' => vec![s(12, false, false)],
        '?' => vec![s(12, true, false)],
        '\\' => vec![s(12, false, true)],
        '¿' => vec![s(13, false, false)],
        '¡' => vec![s(13, true, false)],
        '´' => vec![s(26, false, false), s(57, false, false)],
        '¨' => vec![s(26, true, false), s(57, false, false)],
        '+' => vec![s(27, false, false)],
        '*' => vec![s(27, true, false)],
        '{' => vec![s(40, false, false)],
        '[' => vec![s(40, true, false)],
        '^' => vec![s(40, false, true), s(57, false, false)],
        '}' => vec![s(43, false, false)],
        ']' => vec![s(43, true, false)],
        '`' => vec![s(43, false, true), s(57, false, false)],
        '<' => vec![s(86, false, false)],
        '>' => vec![s(86, true, false)],
        ',' => vec![s(51, false, false)],
        ';' => vec![s(51, true, false)],
        '.' => vec![s(52, false, false)],
        ':' => vec![s(52, true, false)],
        '-' | '–' | '—' => vec![s(53, false, false)],
        '_' => vec![s(53, true, false)],

        // Accented vowels via dead_acute (<AD11> = 26 on latam)
        'á' => vec![s(26, false, false), s(30, false, false)],
        'é' => vec![s(26, false, false), s(18, false, false)],
        'í' => vec![s(26, false, false), s(23, false, false)],
        'ó' => vec![s(26, false, false), s(24, false, false)],
        'ú' => vec![s(26, false, false), s(22, false, false)],
        'Á' => vec![s(26, false, false), s(30, true, false)],
        'É' => vec![s(26, false, false), s(18, true, false)],
        'Í' => vec![s(26, false, false), s(23, true, false)],
        'Ó' => vec![s(26, false, false), s(24, true, false)],
        'Ú' => vec![s(26, false, false), s(22, true, false)],
        'ü' => vec![s(26, true, false), s(22, false, false)],
        'Ü' => vec![s(26, true, false), s(22, true, false)],
        _ => Vec::new(),
    }
}

/// Standard XKB `us` (English US) scancode table.
fn char_to_strokes_en_us(ch: char) -> Vec<EvdevStroke> {
    let s = EvdevStroke::new;
    match ch {
        '`' => vec![s(41, false, false)],
        '~' => vec![s(41, true, false)],
        '!' => vec![s(2, true, false)],
        '@' => vec![s(3, true, false)],
        '#' => vec![s(4, true, false)],
        '$' => vec![s(5, true, false)],
        '%' => vec![s(6, true, false)],
        '^' => vec![s(7, true, false)],
        '&' => vec![s(8, true, false)],
        '*' => vec![s(9, true, false)],
        '(' => vec![s(10, true, false)],
        ')' => vec![s(11, true, false)],
        '-' | '–' | '—' => vec![s(12, false, false)],
        '_' => vec![s(12, true, false)],
        '=' => vec![s(13, false, false)],
        '+' => vec![s(13, true, false)],
        '[' => vec![s(26, false, false)],
        '{' => vec![s(26, true, false)],
        ']' => vec![s(27, false, false)],
        '}' => vec![s(27, true, false)],
        '\\' => vec![s(43, false, false)],
        '|' => vec![s(43, true, false)],
        ';' => vec![s(39, false, false)],
        ':' => vec![s(39, true, false)],
        '\'' | '’' | '‘' => vec![s(40, false, false)],
        '"' | '“' | '”' => vec![s(40, true, false)],
        ',' => vec![s(51, false, false)],
        '<' => vec![s(51, true, false)],
        '.' => vec![s(52, false, false)],
        '>' => vec![s(52, true, false)],
        '/' => vec![s(53, false, false)],
        '?' => vec![s(53, true, false)],
        _ => Vec::new(),
    }
}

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

/// Kernel virtual input device via `/dev/uinput` — works identically on Wayland, Lock Screen & X11.
pub struct UinputInjector {
    file: File,
    pressed_keys: Vec<u16>,
    layout: LinuxKeyboardLayout,
    last_layout_refresh: Instant,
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

        let layout = detect_linux_keyboard_layout();
        tracing::info!(?layout, "detected Linux Host XKB keyboard layout for /dev/uinput");

        Ok(Self {
            file,
            pressed_keys: Vec::new(),
            layout,
            last_layout_refresh: Instant::now(),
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

    fn emit_stroke(&mut self, stroke: EvdevStroke) -> Result<(), InputError> {
        let shift_already_held = self.pressed_keys.contains(&KEY_LEFTSHIFT);
        let altgr_already_held = self.pressed_keys.contains(&KEY_RIGHTALT);

        let press_shift = stroke.shift && !shift_already_held;
        let release_shift_temporarily = !stroke.shift && shift_already_held;
        let press_altgr = stroke.altgr && !altgr_already_held;

        if release_shift_temporarily {
            self.emit(EV_KEY, KEY_LEFTSHIFT, 0)?;
            self.sync()?;
            thread::sleep(Duration::from_micros(1200));
        }
        if press_shift {
            self.emit(EV_KEY, KEY_LEFTSHIFT, 1)?;
            self.sync()?;
            thread::sleep(Duration::from_micros(1200));
        }
        if press_altgr {
            self.emit(EV_KEY, KEY_RIGHTALT, 1)?;
            self.sync()?;
            thread::sleep(Duration::from_micros(1200));
        }

        self.emit(EV_KEY, stroke.code, 1)?;
        self.sync()?;
        thread::sleep(Duration::from_micros(1200));
        self.emit(EV_KEY, stroke.code, 0)?;
        self.sync()?;

        if press_altgr || press_shift || release_shift_temporarily {
            thread::sleep(Duration::from_micros(1000));
            if press_altgr {
                self.emit(EV_KEY, KEY_RIGHTALT, 0)?;
            }
            if press_shift {
                self.emit(EV_KEY, KEY_LEFTSHIFT, 0)?;
            }
            if release_shift_temporarily {
                self.emit(EV_KEY, KEY_LEFTSHIFT, 1)?;
            }
            self.sync()?;
        }
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), InputError> {
        if self.last_layout_refresh.elapsed() >= Duration::from_secs(10) {
            self.layout = detect_linux_keyboard_layout();
            self.last_layout_refresh = Instant::now();
        }
        for ch in text.chars() {
            let strokes = char_to_linux_strokes(ch, self.layout);
            for (idx, stroke) in strokes.into_iter().enumerate() {
                if idx > 0 {
                    thread::sleep(Duration::from_micros(1500));
                }
                self.emit_stroke(stroke)?;
            }
        }
        Ok(())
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

    fn can_unlock_lock_screen(&self) -> bool {
        true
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
            InputEvent::Text(ref text) => {
                self.type_text(text)?;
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
    layout: LinuxKeyboardLayout,
}

impl X11TestInjector {
    pub fn new() -> Result<Self, InputError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| InputError::Unavailable(format!("X11 connect failed: {e}")))?;
        let root = conn.setup().roots[screen_num].root;
        Ok(Self {
            conn,
            root,
            layout: detect_linux_keyboard_layout(),
        })
    }

    fn emit_x11_stroke(&mut self, stroke: EvdevStroke) -> Result<(), InputError> {
        let shift_x = (KEY_LEFTSHIFT + 8) as u8;
        let altgr_x = (KEY_RIGHTALT + 8) as u8;
        let key_x = (stroke.code + 8) as u8;

        if stroke.shift {
            self.conn
                .xtest_fake_input(2, shift_x, 0, self.root, 0, 0, 0)
                .map_err(|e| InputError::InjectFailed(e.to_string()))?;
        }
        if stroke.altgr {
            self.conn
                .xtest_fake_input(2, altgr_x, 0, self.root, 0, 0, 0)
                .map_err(|e| InputError::InjectFailed(e.to_string()))?;
        }
        self.conn
            .xtest_fake_input(2, key_x, 0, self.root, 0, 0, 0)
            .map_err(|e| InputError::InjectFailed(e.to_string()))?;
        self.conn
            .xtest_fake_input(3, key_x, 0, self.root, 0, 0, 0)
            .map_err(|e| InputError::InjectFailed(e.to_string()))?;
        if stroke.altgr {
            let _ = self.conn.xtest_fake_input(3, altgr_x, 0, self.root, 0, 0, 0);
        }
        if stroke.shift {
            let _ = self.conn.xtest_fake_input(3, shift_x, 0, self.root, 0, 0, 0);
        }
        let _ = self.conn.flush();
        Ok(())
    }
}

impl InputInjector for X11TestInjector {
    fn backend_name(&self) -> &'static str {
        "linux-x11-xtest"
    }

    fn can_unlock_lock_screen(&self) -> bool {
        true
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
                    .xtest_fake_input(6, 0, 0, self.root, px, py, 0)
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
                let ev_type = if pressed { 4 } else { 5 };
                self.conn
                    .xtest_fake_input(ev_type, detail, 0, self.root, 0, 0, 0)
                    .map_err(|e| InputError::InjectFailed(e.to_string()))?;
            }
            InputEvent::MouseWheel { dy, .. } => {
                let detail = if dy > 0 { 4 } else { 5 };
                for _ in 0..dy.abs().min(10) {
                    let _ = self.conn.xtest_fake_input(4, detail, 0, self.root, 0, 0, 0);
                    let _ = self.conn.xtest_fake_input(5, detail, 0, self.root, 0, 0, 0);
                }
            }
            InputEvent::Key { code, pressed } => {
                let x_keycode = (keycode_to_linux_evdev(code) + 8) as u8;
                let ev_type = if pressed { 2 } else { 3 };
                self.conn
                    .xtest_fake_input(ev_type, x_keycode, 0, self.root, 0, 0, 0)
                    .map_err(|e| InputError::InjectFailed(e.to_string()))?;
            }
            InputEvent::Text(ref text) => {
                for ch in text.chars() {
                    for stroke in char_to_linux_strokes(ch, self.layout) {
                        self.emit_x11_stroke(stroke)?;
                    }
                }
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
        KeyCode::IntlBackslash => 86,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_spanish_spain_symbols_and_accents_to_exact_xkb_evdev_chords() {
        let es = LinuxKeyboardLayout::Es;
        // ñ / Ñ -> <AC10> (39)
        assert_eq!(char_to_linux_strokes('ñ', es), vec![EvdevStroke::new(39, false, false)]);
        assert_eq!(char_to_linux_strokes('Ñ', es), vec![EvdevStroke::new(39, true, false)]);

        // @ -> AltGr + 2 (<AE02> = 3)
        assert_eq!(char_to_linux_strokes('@', es), vec![EvdevStroke::new(3, false, true)]);

        // - and _ -> <AB10> (53) without/with Shift
        assert_eq!(char_to_linux_strokes('-', es), vec![EvdevStroke::new(53, false, false)]);
        assert_eq!(char_to_linux_strokes('_', es), vec![EvdevStroke::new(53, true, false)]);

        // / (Shift+7), ( (Shift+8), ) (Shift+9), = (Shift+0), ? (Shift+12), ¿ (Shift+13)
        assert_eq!(char_to_linux_strokes('/', es), vec![EvdevStroke::new(8, true, false)]);
        assert_eq!(char_to_linux_strokes('(', es), vec![EvdevStroke::new(9, true, false)]);
        assert_eq!(char_to_linux_strokes(')', es), vec![EvdevStroke::new(10, true, false)]);
        assert_eq!(char_to_linux_strokes('=', es), vec![EvdevStroke::new(11, true, false)]);
        assert_eq!(char_to_linux_strokes('?', es), vec![EvdevStroke::new(12, true, false)]);
        assert_eq!(char_to_linux_strokes('¿', es), vec![EvdevStroke::new(13, true, false)]);

        // < and > -> KEY_102ND (86)
        assert_eq!(char_to_linux_strokes('<', es), vec![EvdevStroke::new(86, false, false)]);
        assert_eq!(char_to_linux_strokes('>', es), vec![EvdevStroke::new(86, true, false)]);

        // á -> dead_acute (40) + a (30)
        assert_eq!(
            char_to_linux_strokes('á', es),
            vec![EvdevStroke::new(40, false, false), EvdevStroke::new(30, false, false)]
        );
    }
}
