pub mod lock_screen;
pub mod synthetic;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub mod linux_kms;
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
    #[error("host desktop is currently locked")]
    DesktopLocked,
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
/// On Linux Wayland, seamlessly switches between PipeWire (when unlocked) and DRM/KMS hardware
/// scanout (`kmsgrab`) when the session is locked so the real OS unlock screen is always visible!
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
        // When KMS scanout capture is ready, prefer KMS directly whenever locked (or wrap Wayland+KMS)
        // so the real KDE Plasma / GNOME lock screen & SDDM/GDM login screen are captured live!
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            return Ok(Box::new(AdaptiveLinuxWaylandCapturer::new(
                max_width, max_height,
            )));
        }
        if lock_screen::is_host_session_locked() {
            if let Ok(kms) = linux_kms::LinuxKmsCapturer::new(max_width, max_height, 30) {
                return Ok(Box::new(kms));
            }
        }
        if let Ok(x11) = linux::X11Capturer::new() {
            return Ok(Box::new(x11));
        }
        if let Ok(kms) = linux_kms::LinuxKmsCapturer::new(max_width, max_height, 30) {
            return Ok(Box::new(kms));
        }
        tracing::warn!(
            "No Wayland, KMS, or X11 display backend available; falling back to SyntheticCapturer"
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
                tracing::warn!(
                    "DXGI Desktop Duplication failed ({err}); falling back to SyntheticCapturer"
                );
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

/// Adaptive Linux Wayland capturer that uses:
/// - `LinuxKmsCapturer` (`/dev/dri/card*` hardware scanout) whenever the OS lock screen is active
///   (or when Wayland portal hasn't been authorized), so the real KDE/GNOME lock screen is visible!
/// - `WaylandPortalCapturer` (PipeWire with embedded hardware cursor) when unlocked.
#[cfg(target_os = "linux")]
pub struct AdaptiveLinuxWaylandCapturer {
    max_width: u32,
    max_height: u32,
    active_display: usize,
    width: u32,
    height: u32,
    displays: Vec<DisplayInfo>,
    kms: Option<linux_kms::LinuxKmsCapturer>,
    portal: Option<wayland_portal::WaylandPortalCapturer>,
    portal_failures: u32,
    last_init_attempt: Option<std::time::Instant>,
}

#[cfg(target_os = "linux")]
impl AdaptiveLinuxWaylandCapturer {
    pub fn new(max_width: u32, max_height: u32) -> Self {
        let kms_outs = linux_kms::enumerate_kms_outputs(max_width, max_height);
        let displays: Vec<DisplayInfo> = if !kms_outs.is_empty() {
            kms_outs.iter().map(|o| o.display.clone()).collect()
        } else {
            vec![DisplayInfo {
                index: 0,
                name: "Wayland Display".into(),
                width: (max_width.clamp(640, 1920)) & !1,
                height: (max_height.clamp(360, 1080)) & !1,
                x: 0,
                y: 0,
                is_primary: true,
            }]
        };
        let primary = displays
            .iter()
            .position(|d| d.is_primary)
            .unwrap_or(0);
        let (w, h) = kms_outs
            .get(primary)
            .map(|o| (o.capture_width, o.capture_height))
            .unwrap_or((
                (displays[primary].width.min(max_width)).max(64) & !1,
                (displays[primary].height.min(max_height)).max(64) & !1,
            ));

        let mut this = Self {
            max_width,
            max_height,
            active_display: primary,
            width: w,
            height: h,
            displays,
            kms: None,
            portal: None,
            portal_failures: 0,
            last_init_attempt: None,
        };
        this.ensure_backend();
        this
    }

    fn can_attempt_init(&mut self) -> bool {
        let ok = self
            .last_init_attempt
            .map(|t| t.elapsed() >= std::time::Duration::from_millis(800))
            .unwrap_or(true);
        if ok {
            self.last_init_attempt = Some(std::time::Instant::now());
        }
        ok
    }

    fn ensure_backend(&mut self) {
        let locked = lock_screen::is_host_session_locked();
        if locked {
            // Drop paused PipeWire reader while locked and engage KMS hardware scanout
            self.portal = None;
            if self.kms.is_none() && self.can_attempt_init() {
                if let Ok(mut kms) =
                    linux_kms::LinuxKmsCapturer::new(self.max_width, self.max_height, 30)
                {
                    if self.active_display < kms.displays().len() && self.active_display != kms.active_display() {
                        let _ = kms.select_display(self.active_display);
                    }
                    let (w, h) = kms.dimensions();
                    self.width = w;
                    self.height = h;
                    self.displays = kms.displays();
                    self.kms = Some(kms);
                }
            }
        } else {
            // Unlocked: prefer KMS if already running smoothly, or switch to PipeWire portal
            if self.portal.is_none() && self.kms.is_none() && self.can_attempt_init() {
                if let Ok(mut p) =
                    wayland_portal::WaylandPortalCapturer::new(self.max_width, self.max_height)
                {
                    if self.active_display < p.displays().len()
                        && self.active_display != p.active_display()
                    {
                        let _ = p.select_display(self.active_display);
                    }
                    let (w, h) = p.dimensions();
                    self.width = w;
                    self.height = h;
                    self.displays = p.displays();
                    self.portal = Some(p);
                    self.portal_failures = 0;
                    return;
                }
                if let Ok(mut kms) =
                    linux_kms::LinuxKmsCapturer::new(self.max_width, self.max_height, 60)
                {
                    if self.active_display < kms.displays().len()
                        && self.active_display != kms.active_display()
                    {
                        let _ = kms.select_display(self.active_display);
                    }
                    let (w, h) = kms.dimensions();
                    self.width = w;
                    self.height = h;
                    self.displays = kms.displays();
                    self.kms = Some(kms);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl ScreenCapturer for AdaptiveLinuxWaylandCapturer {
    fn backend_name(&self) -> &'static str {
        if self.kms.is_some() {
            "linux-drm-kmsgrab"
        } else {
            "linux-wayland-pipewire"
        }
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.clone()
    }

    fn active_display(&self) -> usize {
        self.active_display
    }

    fn select_display(&mut self, index: usize) -> Result<DisplayInfo, CaptureError> {
        self.active_display = index;
        if let Some(kms) = &mut self.kms {
            let info = kms.select_display(index)?;
            let (w, h) = kms.dimensions();
            self.width = w;
            self.height = h;
            return Ok(info);
        }
        if let Some(portal) = &mut self.portal {
            let info = portal.select_display(index)?;
            let (w, h) = portal.dimensions();
            self.width = w;
            self.height = h;
            return Ok(info);
        }
        self.displays
            .get(index)
            .cloned()
            .ok_or_else(|| CaptureError::NoDisplay(format!("display index {index} out of range")))
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        self.ensure_backend();

        if let Some(kms) = &mut self.kms {
            match kms.next_frame() {
                Ok(frame) => {
                    // Once unlocked, if PipeWire portal is already pre-warmed we can keep KMS or switch cleanly
                    return Ok(frame);
                }
                Err(err) => {
                    self.kms = None;
                    return Err(err);
                }
            }
        }

        if let Some(portal) = &mut self.portal {
            match portal.next_frame() {
                Ok(frame) => {
                    self.portal_failures = 0;
                    return Ok(frame);
                }
                Err(CaptureError::DesktopLocked) => {
                    self.portal = None;
                    self.portal_failures = 0;
                    self.last_init_attempt = None;
                    self.ensure_backend();
                    if let Some(kms) = &mut self.kms {
                        return kms.next_frame();
                    }
                    return Err(CaptureError::DesktopLocked);
                }
                Err(err) => {
                    self.portal_failures = self.portal_failures.saturating_add(1);
                    // If the PipeWire pipeline exited or timed out repeatedly (e.g. stale portal
                    // node after monitor switch), drop the dead reader, refresh the portal session
                    // (preserving restore_token) and fall back to KMS if available.
                    if self.portal_failures >= 2 {
                        self.portal = None;
                        self.portal_failures = 0;
                        wayland_portal::WaylandPortalSession::invalidate_shared();
                        self.last_init_attempt = None;
                    }
                    return Err(err);
                }
            }
        }

        Err(CaptureError::CaptureFailed(
            "waiting for Linux KMS or Wayland PipeWire frame".into(),
        ))
    }
}
