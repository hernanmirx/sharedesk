pub mod synthetic;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub mod wayland_portal;

#[cfg(target_os = "windows")]
pub mod windows_dxgi;

use std::time::{SystemTime, UNIX_EPOCH};
use sharedesk_proto::DisplayInfo;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("no display backend available: {0}")]
    NoDisplay(String),
    #[error("frame capture failed: {0}")]
    CaptureFailed(String),
    #[error("unsupported platform")]
    Unsupported,
}

/// Raw captured RGBA8 frame ready for zero-latency hardware/software encoding.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
    /// Tightly packed RGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

impl CapturedFrame {
    pub fn now_us() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0)
    }
}

pub trait ScreenCapturer: Send {
    fn backend_name(&self) -> &'static str;
    fn dimensions(&self) -> (u32, u32);
    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError>;

    /// Return all available monitors/displays exposed by this backend.
    fn displays(&self) -> Vec<DisplayInfo> {
        let (w, h) = self.dimensions();
        vec![DisplayInfo {
            index: 0,
            name: "Primary Display".into(),
            width: w,
            height: h,
            x: 0,
            y: 0,
            is_primary: true,
        }]
    }

    fn active_display(&self) -> usize {
        0
    }

    fn select_display(&mut self, index: usize) -> Result<DisplayInfo, CaptureError> {
        let list = self.displays();
        list.into_iter()
            .find(|d| d.index == index)
            .ok_or_else(|| CaptureError::NoDisplay(format!("display index {index} out of range")))
    }
}

/// Create the best available screen capturer for the current OS & session.
/// If `force_synthetic` is true (or no display is accessible), returns `SyntheticCapturer`.
pub fn create_default_capturer(
    max_width: u32,
    max_height: u32,
    force_synthetic: bool,
) -> Result<Box<dyn ScreenCapturer>, CaptureError> {
    if force_synthetic {
        return Ok(Box::new(synthetic::SyntheticCapturer::new(
            max_width.min(1280),
            max_height.min(720),
        )));
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            match wayland_portal::WaylandPortalCapturer::new(max_width, max_height) {
                Ok(portal) => return Ok(Box::new(portal)),
                Err(err) => {
                    tracing::warn!(
                        "Wayland xdg-desktop-portal PipeWire capture unavailable ({err}); trying fallbacks"
                    );
                }
            }
            if let Ok(wl) = linux::WaylandCliCapturer::new(max_width, max_height) {
                return Ok(Box::new(wl));
            }
        }
        if let Ok(x11) = linux::X11Capturer::new() {
            return Ok(Box::new(x11));
        }
        tracing::warn!(
            "No Wayland PipeWire or X11 display backend available; falling back to SyntheticCapturer"
        );
        return Ok(Box::new(synthetic::SyntheticCapturer::new(
            max_width.min(1280),
            max_height.min(720),
        )));
    }

    #[cfg(target_os = "windows")]
    {
        match windows_dxgi::DxgiCapturer::new() {
            Ok(dxgi) => return Ok(Box::new(dxgi)),
            Err(err) => {
                tracing::warn!("DXGI Desktop Duplication failed ({err}); falling back to SyntheticCapturer");
                return Ok(Box::new(synthetic::SyntheticCapturer::new(
                    max_width.min(1280),
                    max_height.min(720),
                )));
            }
        }
    }

    #[allow(unreachable_code)]
    Ok(Box::new(synthetic::SyntheticCapturer::new(
        max_width.min(1280),
        max_height.min(720),
    )))
}

