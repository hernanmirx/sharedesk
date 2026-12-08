#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "windows")]
pub mod windows_input;

use sharedesk_proto::InputEvent;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InputError {
    #[error("input backend unavailable: {0}")]
    Unavailable(String),
    #[error("failed to inject input event: {0}")]
    InjectFailed(String),
}

pub trait InputInjector: Send {
    fn backend_name(&self) -> &'static str;
    fn inject(&mut self, event: &InputEvent, screen_w: u32, screen_h: u32) -> Result<(), InputError>;
    /// Whether this input backend has kernel/desktop permission to send keystrokes
    /// into the OS lock screen (`/dev/uinput` on Linux, or `LocalSystem` on Windows `Winlogon`).
    fn can_unlock_lock_screen(&self) -> bool {
        false
    }
}

/// Safe no-op injector used when host lacks input permissions or during headless tests.
pub struct NoopInjector;

impl InputInjector for NoopInjector {
    fn backend_name(&self) -> &'static str {
        "noop"
    }

    fn inject(&mut self, _event: &InputEvent, _screen_w: u32, _screen_h: u32) -> Result<(), InputError> {
        Ok(())
    }
}

pub fn create_default_injector() -> Box<dyn InputInjector> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(uinput) = linux::UinputInjector::new() {
            tracing::info!("using Linux uinput virtual input device (Wayland + X11 compatible)");
            return Box::new(uinput);
        }
        if let Ok(xtest) = linux::X11TestInjector::new() {
            tracing::info!("using Linux X11 XTest input injector");
            return Box::new(xtest);
        }
        tracing::warn!(
            "Neither /dev/uinput nor X11 XTest is available; input injection will be disabled (add your user to the `input` group for uinput)"
        );
        return Box::new(NoopInjector);
    }

    #[cfg(target_os = "windows")]
    {
        tracing::info!("using Windows Win32 SendInput injector");
        return Box::new(windows_input::Win32InputInjector::new());
    }

    #[allow(unreachable_code)]
    Box::new(NoopInjector)
}

