use tracing::debug;

/// Keeps the ShareDesk Host process, CPU timers, and network sockets responsive 24/7
/// even when the user locks the screen or the physical monitor powers off — without
/// preventing the screen itself from locking.
pub struct HostKeepAwakeGuard {
    #[cfg(target_os = "linux")]
    inhibit_child: Option<std::process::Child>,
}

impl Drop for HostKeepAwakeGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(mut child) = self.inhibit_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn start_host_keep_awake() -> HostKeepAwakeGuard {
    #[cfg(target_os = "windows")]
    {
        start_windows_keep_awake();
        HostKeepAwakeGuard {}
    }

    #[cfg(target_os = "linux")]
    {
        let child = start_linux_sleep_inhibitor();
        HostKeepAwakeGuard {
            inhibit_child: child,
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        HostKeepAwakeGuard {}
    }
}

#[cfg(target_os = "linux")]
fn start_linux_sleep_inhibitor() -> Option<std::process::Child> {
    use std::process::{Command, Stdio};

    // Only inhibit system suspend (`sleep`), NEVER `idle`, so locking the screen still works normally.
    let child = Command::new("systemd-inhibit")
        .args([
            "--what=sleep",
            "--who=ShareDesk",
            "--why=ShareDesk Host online for unattended remote connections",
            "--mode=block",
            "sleep",
            "infinity",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok();
    if child.is_some() {
        debug!("acquired Linux systemd-inhibit sleep lock (screen lock remains enabled)");
    }
    child
}

#[cfg(target_os = "windows")]
fn start_windows_keep_awake() {
    use std::ffi::c_void;
    use std::time::Duration;

    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const ES_AWAYMODE_REQUIRED: u32 = 0x0000_0040;

    // ProcessPowerThrottling = 4 (Windows 10 1709+ / Windows 11 EcoQoS exemption)
    const PROCESS_POWER_THROTTLING: u32 = 4;
    const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
    const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 0x4;

    #[repr(C)]
    struct ProcessPowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(esFlags: u32) -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetModuleHandleA(lpModuleName: *const u8) -> *mut c_void;
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *mut c_void;
    }

    // Disable Windows 11 EcoQoS timer/CPU throttling when ShareDesk is behind the lock screen
    unsafe {
        let hmod = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
        if !hmod.is_null() {
            let proc_addr = GetProcAddress(hmod, b"SetProcessInformation\0".as_ptr());
            if !proc_addr.is_null() {
                type SetProcessInfoFn = unsafe extern "system" fn(
                    hProcess: *mut c_void,
                    processInformationClass: u32,
                    processInformation: *const c_void,
                    processInformationSize: u32,
                ) -> i32;
                let set_proc_info: SetProcessInfoFn = std::mem::transmute(proc_addr);
                let state = ProcessPowerThrottlingState {
                    version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                    control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                        | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
                    state_mask: 0, // 0 = disable throttling (always high responsiveness)
                };
                let _ = set_proc_info(
                    GetCurrentProcess(),
                    PROCESS_POWER_THROTTLING,
                    &state as *const _ as *const c_void,
                    std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
                );
            }
        }
    }

    // Periodically assert ES_SYSTEM_REQUIRED (without ES_DISPLAY_REQUIRED so screen lock & monitor sleep work)
    std::thread::spawn(|| loop {
        unsafe {
            let prev = SetThreadExecutionState(
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_AWAYMODE_REQUIRED,
            );
            if prev == 0 {
                let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
        }
        debug!("refreshed Windows ES_SYSTEM_REQUIRED execution state");
        std::thread::sleep(Duration::from_secs(25));
    });
}
