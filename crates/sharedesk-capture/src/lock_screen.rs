use std::sync::Mutex;
use std::time::{Duration, Instant};

static LOCK_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// Fast cached check returning `true` when the Host's graphical session is locked
/// (KDE/GNOME lock screen on Linux via `loginctl LockedHint`, or `Winlogon` secure desktop on Windows).
pub fn is_host_session_locked() -> bool {
    let ttl = Duration::from_millis(500);
    if let Ok(guard) = LOCK_CACHE.lock() {
        if let Some((ts, locked)) = *guard {
            if ts.elapsed() < ttl {
                return locked;
            }
        }
    }

    let locked = detect_session_locked_uncached();
    if let Ok(mut guard) = LOCK_CACHE.lock() {
        *guard = Some((Instant::now(), locked));
    }
    locked
}

fn detect_session_locked_uncached() -> bool {
    #[cfg(target_os = "linux")]
    {
        return detect_linux_session_locked();
    }

    #[cfg(target_os = "windows")]
    {
        return detect_windows_desktop_locked();
    }

    #[allow(unreachable_code)]
    false
}

#[cfg(target_os = "linux")]
fn detect_linux_session_locked() -> bool {
    use std::process::{Command, Stdio};

    if let Ok(sid) = std::env::var("XDG_SESSION_ID") {
        let sid = sid.trim();
        if !sid.is_empty() {
            if let Some(locked) = query_loginctl_session_locked(sid) {
                return locked;
            }
        }
    }

    let uid_str = unsafe { libc::geteuid() }.to_string();
    if let Ok(out) = Command::new("loginctl")
        .args(["list-sessions", "--no-legend"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 2 && cols[1] == uid_str {
                    if let Some(true) = query_loginctl_session_locked(cols[0]) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

#[cfg(target_os = "linux")]
fn query_loginctl_session_locked(session_id: &str) -> Option<bool> {
    use std::process::{Command, Stdio};

    let out = Command::new("loginctl")
        .args([
            "show-session",
            session_id,
            "-p",
            "LockedHint",
            "-p",
            "Type",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut is_graphical = false;
    let mut locked = None;
    for line in text.lines() {
        if let Some(val) = line.strip_prefix("Type=") {
            let v = val.trim();
            if v == "wayland" || v == "x11" || v == "mir" {
                is_graphical = true;
            }
        } else if let Some(val) = line.strip_prefix("LockedHint=") {
            locked = Some(val.trim().eq_ignore_ascii_case("yes"));
        }
    }
    if is_graphical {
        locked
    } else {
        None
    }
}

#[cfg(target_os = "windows")]
mod win_desktop {
    use std::ffi::c_void;

    const DESKTOP_READOBJECTS: u32 = 0x0001;
    const DESKTOP_SWITCHDESKTOP: u32 = 0x0100;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const UOI_NAME: i32 = 2;

    #[link(name = "user32")]
    extern "system" {
        fn OpenInputDesktop(dwFlags: u32, fInherit: i32, dwDesiredAccess: u32) -> *mut c_void;
        fn SetThreadDesktop(hDesktop: *mut c_void) -> i32;
        fn CloseDesktop(hDesktop: *mut c_void) -> i32;
        fn GetUserObjectInformationW(
            hObj: *mut c_void,
            nIndex: i32,
            pvInfo: *mut c_void,
            nLength: u32,
            lpnLengthNeeded: *mut u32,
        ) -> i32;
    }

    pub fn is_desktop_locked() -> bool {
        unsafe {
            let hdesk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS | DESKTOP_SWITCHDESKTOP);
            if hdesk.is_null() {
                return true;
            }
            let mut buf = [0u16; 128];
            let mut needed = 0u32;
            let ok = GetUserObjectInformationW(
                hdesk,
                UOI_NAME,
                buf.as_mut_ptr() as *mut c_void,
                (buf.len() * 2) as u32,
                &mut needed,
            );
            let _ = CloseDesktop(hdesk);
            if ok == 0 {
                return true;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let name = String::from_utf16_lossy(&buf[..end]);
            !name.eq_ignore_ascii_case("Default")
        }
    }

    pub fn sync_calling_thread_to_input_desktop() -> bool {
        unsafe {
            let hdesk = OpenInputDesktop(0, 0, GENERIC_ALL);
            if hdesk.is_null() {
                return false;
            }
            let ok = SetThreadDesktop(hdesk) != 0;
            let _ = CloseDesktop(hdesk);
            ok
        }
    }
}

#[cfg(target_os = "windows")]
fn detect_windows_desktop_locked() -> bool {
    win_desktop::is_desktop_locked()
}

#[cfg(target_os = "windows")]
pub fn sync_windows_thread_desktop() -> bool {
    win_desktop::sync_calling_thread_to_input_desktop()
}
