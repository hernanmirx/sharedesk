use std::path::Path;

#[cfg(not(target_os = "windows"))]
pub fn is_windows_service_running() -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn install_windows_service(_cfg_dir: &Path) -> Result<String, String> {
    Err("El servicio de pantalla de bloqueo de Windows solo aplica en Windows.".into())
}

#[cfg(not(target_os = "windows"))]
pub fn uninstall_windows_service() -> Result<String, String> {
    Err("El servicio de pantalla de bloqueo de Windows solo aplica en Windows.".into())
}

#[cfg(not(target_os = "windows"))]
pub fn run_windows_service_dispatcher() -> anyhow::Result<()> {
    anyhow::bail!("--windows-service is only supported on Windows")
}

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    const SERVICE_WIN32_OWN_PROCESS: u32 = 0x0000_0010;
    const SERVICE_ACCEPT_STOP: u32 = 0x0000_0001;
    const SERVICE_ACCEPT_SHUTDOWN: u32 = 0x0000_0004;
    const SERVICE_CONTROL_STOP: u32 = 0x0000_0001;
    const SERVICE_CONTROL_SHUTDOWN: u32 = 0x0000_0005;
    const SERVICE_RUNNING: u32 = 0x0000_0004;
    const SERVICE_STOP_PENDING: u32 = 0x0000_0003;
    const SERVICE_STOPPED: u32 = 0x0000_0001;

    const TOKEN_ALL_ACCESS: u32 = 0x000F_01FF;
    const SECURITY_IMPERSONATION: i32 = 2;
    const TOKEN_PRIMARY: i32 = 1;
    const TOKEN_SESSION_ID: i32 = 12;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const STILL_ACTIVE: u32 = 259;

    #[repr(C)]
    struct ServiceTableEntryW {
        service_name: *const u16,
        service_proc: Option<unsafe extern "system" fn(u32, *mut *mut u16)>,
    }

    #[repr(C)]
    struct ServiceStatus {
        dw_service_type: u32,
        dw_current_state: u32,
        dw_controls_accepted: u32,
        dw_win32_exit_code: u32,
        dw_service_specific_exit_code: u32,
        dw_check_point: u32,
        dw_wait_hint: u32,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: *mut c_void,
        h_std_output: *mut c_void,
        h_std_error: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: *mut c_void,
        h_thread: *mut c_void,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn StartServiceCtrlDispatcherW(lpServiceStartTable: *const ServiceTableEntryW) -> i32;
        fn RegisterServiceCtrlHandlerExW(
            lpServiceName: *const u16,
            lpHandlerProc: unsafe extern "system" fn(u32, u32, *mut c_void, *mut c_void) -> u32,
            lpContext: *mut c_void,
        ) -> *mut c_void;
        fn SetServiceStatus(hServiceStatus: *mut c_void, lpServiceStatus: *const ServiceStatus) -> i32;
        fn OpenProcessToken(
            ProcessHandle: *mut c_void,
            DesiredAccess: u32,
            TokenHandle: *mut *mut c_void,
        ) -> i32;
        fn DuplicateTokenEx(
            hExistingToken: *mut c_void,
            dwDesiredAccess: u32,
            lpTokenAttributes: *const c_void,
            ImpersonationLevel: i32,
            TokenType: i32,
            phNewToken: *mut *mut c_void,
        ) -> i32;
        fn SetTokenInformation(
            TokenHandle: *mut c_void,
            TokenInformationClass: i32,
            TokenInformation: *const c_void,
            TokenInformationLength: u32,
        ) -> i32;
        fn CreateProcessAsUserW(
            hToken: *mut c_void,
            lpApplicationName: *const u16,
            lpCommandLine: *mut u16,
            lpProcessAttributes: *const c_void,
            lpThreadAttributes: *const c_void,
            bInheritHandles: i32,
            dwCreationFlags: u32,
            lpEnvironment: *const c_void,
            lpCurrentDirectory: *const u16,
            lpStartupInfo: *const StartupInfoW,
            lpProcessInformation: *mut ProcessInformation,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn WTSGetActiveConsoleSessionId() -> u32;
        fn TerminateProcess(hProcess: *mut c_void, uExitCode: u32) -> i32;
        fn GetExitCodeProcess(hProcess: *mut c_void, lpExitCode: *mut u32) -> i32;
        fn CloseHandle(hObject: *mut c_void) -> i32;
    }

    static SERVICE_STOP: AtomicBool = AtomicBool::new(false);
    static mut STATUS_HANDLE: *mut c_void = null_mut();

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn service_data_dir() -> PathBuf {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join("ShareDesk")
    }

    pub fn install_service(user_cfg_dir: &Path) -> Result<String, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let target_dir = service_data_dir();
        let target_exe = target_dir.join("sharedesk.exe");

        let user_cfg = user_cfg_dir.join("config.json");
        let user_id = user_cfg_dir.join("identity.json");

        // Build elevated PowerShell installation script that preserves the user's Device ID & fixed password
        // and grants Modify permission on C:\ProgramData\ShareDesk\temp_password.txt so the user GUI
        // can seamlessly sync temporary passwords with the 24/7 service.
        let ps = format!(
            "$ErrorActionPreference='Stop'; \
             New-Item -ItemType Directory -Force -Path '{dir}' | Out-Null; \
             icacls.exe '{dir}' /grant '*S-1-5-32-545:(OI)(CI)M' | Out-Null; \
             sc.exe stop ShareDeskHost 2>$null | Out-Null; \
             Start-Sleep -Milliseconds 600; \
             Copy-Item -Force '{exe}' '{target_exe}'; \
             if (Test-Path '{ucfg}') {{ Copy-Item -Force '{ucfg}' '{dir}\\config.json' }}; \
             if (Test-Path '{uid}') {{ Copy-Item -Force '{uid}' '{dir}\\identity.json' }}; \
             $ff = Join-Path (Split-Path '{exe}') 'ffmpeg.exe'; \
             if (Test-Path $ff) {{ Copy-Item -Force $ff '{dir}\\ffmpeg.exe' }}; \
             sc.exe delete ShareDeskHost 2>$null | Out-Null; \
             Start-Sleep -Milliseconds 400; \
             sc.exe create ShareDeskHost binPath= '\"{target_exe}\" --windows-service' start= auto DisplayName= 'ShareDesk Remote Desktop Host' | Out-Null; \
             sc.exe failure ShareDeskHost reset= 60 actions= restart/3000/restart/3000/restart/3000 | Out-Null; \
             sc.exe start ShareDeskHost | Out-Null",
            dir = target_dir.display(),
            exe = exe.display(),
            target_exe = target_exe.display(),
            ucfg = user_cfg.display(),
            uid = user_id.display(),
        );

        let status = Command::new("powershell")
            .args([
                "-NoProfile",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &format!(
                    "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile','-Command',\"{}\"",
                    ps.replace('"', "\\\"")
                ),
            ])
            .status()
            .map_err(|e| format!("No se pudo lanzar PowerShell UAC: {e}"))?;

        if status.success() {
            Ok("Servicio ShareDeskHost instalado e iniciado (acceso activo incluso en pantalla de bloqueo de Windows).".into())
        } else {
            Err("Instalación cancelada o sin permisos de Administrador.".into())
        }
    }

    pub fn uninstall_service() -> Result<String, String> {
        let ps = "sc.exe stop ShareDeskHost 2>$null | Out-Null; sc.exe delete ShareDeskHost | Out-Null";
        let status = Command::new("powershell")
            .args([
                "-NoProfile",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &format!(
                    "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile','-Command',\"{}\"",
                    ps
                ),
            ])
            .status()
            .map_err(|e| format!("No se pudo lanzar PowerShell UAC: {e}"))?;

        if status.success() {
            Ok("Servicio ShareDeskHost desinstalado correctamente.".into())
        } else {
            Err("No se pudo desinstalar el servicio ShareDeskHost.".into())
        }
    }

    pub fn run_dispatcher() -> anyhow::Result<()> {
        let name = to_wide("ShareDeskHost");
        let table = [
            ServiceTableEntryW {
                service_name: name.as_ptr(),
                service_proc: Some(service_main),
            },
            ServiceTableEntryW {
                service_name: null(),
                service_proc: None,
            },
        ];
        let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
        if ok == 0 {
            anyhow::bail!("StartServiceCtrlDispatcherW failed (must be invoked by Windows SCM)");
        }
        Ok(())
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
            SERVICE_STOP.store(true, Ordering::SeqCst);
            report_status(SERVICE_STOP_PENDING);
        }
        0
    }

    unsafe fn report_status(state: u32) {
        if STATUS_HANDLE.is_null() {
            return;
        }
        let status = ServiceStatus {
            dw_service_type: SERVICE_WIN32_OWN_PROCESS,
            dw_current_state: state,
            dw_controls_accepted: if state == SERVICE_RUNNING {
                SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
            } else {
                0
            },
            dw_win32_exit_code: 0,
            dw_service_specific_exit_code: 0,
            dw_check_point: 0,
            dw_wait_hint: 3000,
        };
        let _ = SetServiceStatus(STATUS_HANDLE, &status);
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        let svc_name = to_wide("ShareDeskHost");
        STATUS_HANDLE = RegisterServiceCtrlHandlerExW(
            svc_name.as_ptr(),
            service_ctrl_handler,
            null_mut(),
        );
        if STATUS_HANDLE.is_null() {
            return;
        }

        SERVICE_STOP.store(false, Ordering::SeqCst);
        report_status(SERVICE_RUNNING);

        let mut active_session: u32 = 0xFFFF_FFFF;
        let mut child_proc: *mut c_void = null_mut();

        while !SERVICE_STOP.load(Ordering::SeqCst) {
            let console_sid = WTSGetActiveConsoleSessionId();
            let mut child_alive = false;
            if !child_proc.is_null() {
                let mut exit_code = 0u32;
                if GetExitCodeProcess(child_proc, &mut exit_code) != 0 && exit_code == STILL_ACTIVE
                {
                    child_alive = true;
                } else {
                    let _ = CloseHandle(child_proc);
                    child_proc = null_mut();
                }
            }

            if console_sid != 0xFFFF_FFFF && (!child_alive || console_sid != active_session) {
                if !child_proc.is_null() {
                    let _ = TerminateProcess(child_proc, 0);
                    let _ = CloseHandle(child_proc);
                    child_proc = null_mut();
                }
                if let Some(handle) = spawn_agent_in_console_session(console_sid) {
                    child_proc = handle;
                    active_session = console_sid;
                }
            }

            std::thread::sleep(Duration::from_secs(2));
        }

        if !child_proc.is_null() {
            let _ = TerminateProcess(child_proc, 0);
            let _ = CloseHandle(child_proc);
        }
        report_status(SERVICE_STOPPED);
    }

    /// Spawns `sharedesk.exe --headless-host --config-dir C:\ProgramData\ShareDesk` inside the
    /// active physical console session (`WinSta0\Default` & `WinSta0\Winlogon`) with `LocalSystem`
    /// privileges so DXGI/GDI capture and `SendInput` work seamlessly even on the Windows Lock Screen!
    unsafe fn spawn_agent_in_console_session(session_id: u32) -> Option<*mut c_void> {
        let mut proc_token: *mut c_void = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut proc_token) == 0 {
            return None;
        }

        let mut dup_token: *mut c_void = null_mut();
        let dup_ok = DuplicateTokenEx(
            proc_token,
            TOKEN_ALL_ACCESS,
            null(),
            SECURITY_IMPERSONATION,
            TOKEN_PRIMARY,
            &mut dup_token,
        );
        let _ = CloseHandle(proc_token);
        if dup_ok == 0 || dup_token.is_null() {
            return None;
        }

        let sid_ok = SetTokenInformation(
            dup_token,
            TOKEN_SESSION_ID,
            &session_id as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if sid_ok == 0 {
            let _ = CloseHandle(dup_token);
            return None;
        }

        let exe = std::env::current_exe().ok()?;
        let data_dir = service_data_dir();
        let cmd_str = format!(
            "\"{}\" --headless-host --config-dir \"{}\"",
            exe.display(),
            data_dir.display()
        );
        let mut cmd_wide = to_wide(&cmd_str);
        let mut desktop_wide = to_wide("winsta0\\default");

        let si = StartupInfoW {
            cb: std::mem::size_of::<StartupInfoW>() as u32,
            lp_reserved: null_mut(),
            lp_desktop: desktop_wide.as_mut_ptr(),
            lp_title: null_mut(),
            dw_x: 0,
            dw_y: 0,
            dw_x_size: 0,
            dw_y_size: 0,
            dw_x_count_chars: 0,
            dw_y_count_chars: 0,
            dw_fill_attribute: 0,
            dw_flags: 0,
            w_show_window: 0,
            cb_reserved2: 0,
            lp_reserved2: null_mut(),
            h_std_input: null_mut(),
            h_std_output: null_mut(),
            h_std_error: null_mut(),
        };
        let mut pi = ProcessInformation {
            h_process: null_mut(),
            h_thread: null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };

        let created = CreateProcessAsUserW(
            dup_token,
            null(),
            cmd_wide.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            null(),
            null(),
            &si,
            &mut pi,
        );
        let _ = CloseHandle(dup_token);
        if created == 0 {
            return None;
        }
        let _ = CloseHandle(pi.h_thread);
        Some(pi.h_process)
    }
}

#[cfg(target_os = "windows")]
pub fn is_windows_service_running() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("sc.exe")
        .args(["query", "ShareDeskHost"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("RUNNING"))
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
pub fn sync_service_runtime_state(temp_password: &str, unattended_hash: Option<&str>) {
    let dir = imp::service_data_dir();
    if dir.exists() {
        let _ = std::fs::write(dir.join("temp_password.txt"), temp_password.trim());
        let id_path = dir.join("identity.json");
        if let Ok(mut id) = sharedesk_proto::DeviceIdentity::load_or_create(&id_path) {
            if unattended_hash.is_some() {
                id.unattended_password_hash = unattended_hash.map(|s| s.to_string());
                let _ = id.save(&id_path);
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub fn service_shared_identity_path() -> Option<std::path::PathBuf> {
    let p = imp::service_data_dir().join("identity.json");
    if p.exists() {
        Some(p)
    } else {
        None
    }
}

#[cfg(target_os = "windows")]
pub fn install_windows_service(cfg_dir: &Path) -> Result<String, String> {
    imp::install_service(cfg_dir)
}

#[cfg(target_os = "windows")]
pub fn uninstall_windows_service() -> Result<String, String> {
    imp::uninstall_service()
}

#[cfg(target_os = "windows")]
pub fn run_windows_service_dispatcher() -> anyhow::Result<()> {
    imp::run_dispatcher()
}
