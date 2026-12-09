use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use ashpd::desktop::PersistMode;
use ashpd::WindowIdentifier;
use directories::ProjectDirs;
use sharedesk_proto::DisplayInfo;
use tracing::{debug, info, warn};

use crate::{CaptureError, CapturedFrame, ScreenCapturer};

/// A PipeWire stream negotiated via `xdg-desktop-portal` ScreenCast.
#[derive(Debug, Clone)]
pub struct PortalPipeWireStream {
    pub node_id: u32,
    /// Scaled capture resolution (`<= max_width x max_height`, even dimensions).
    pub capture_width: u32,
    pub capture_height: u32,
    /// True logical compositor display geometry (`x, y, width, height`) for accurate pointer mapping.
    pub display: DisplayInfo,
}

impl PortalPipeWireStream {
    /// Compute even output dimensions scaled to fit within `(max_w, max_h)`.
    pub fn scaled_dimensions(&self, max_w: u32, max_h: u32) -> (u32, u32) {
        fit_even_dimensions(self.display.width, self.display.height, max_w, max_h)
    }
}

/// Persistent process-wide Wayland ScreenCast portal session so PipeWire monitor `node_id`s
/// remain authorized and streamable across unlimited remote connections — even when the Host
/// subsequently locks its screen!
static SHARED_PORTAL_SESSION: Mutex<Option<Arc<WaylandPortalSession>>> = Mutex::new(None);

/// Keeps the `xdg-desktop-portal` session open and exposes all shared monitor PipeWire node IDs.
pub struct WaylandPortalSession {
    pub streams: Vec<PortalPipeWireStream>,
    close_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl WaylandPortalSession {
    /// Reuse the persistent authorized Wayland ScreenCast session if already open,
    /// or open and cache a new one.
    pub fn get_or_open_shared(
        max_width: u32,
        max_height: u32,
    ) -> Result<Arc<Self>, CaptureError> {
        if let Ok(guard) = SHARED_PORTAL_SESSION.lock() {
            if let Some(existing) = guard.as_ref() {
                return Ok(Arc::clone(existing));
            }
        }

        // If the session is currently locked and we don't yet have an open portal session
        // AND have no saved restore token, avoid blocking for 60s on an invisible dialog.
        if crate::lock_screen::is_host_session_locked() && !has_saved_restore_token() {
            return Err(CaptureError::DesktopLocked);
        }

        let opened = Arc::new(Self::open(max_width, max_height)?);
        if let Ok(mut guard) = SHARED_PORTAL_SESSION.lock() {
            *guard = Some(Arc::clone(&opened));
        }
        Ok(opened)
    }

    /// Close and drop the cached process-wide portal session (preserving the saved restore token
    /// on disk) so the next call to `get_or_open_shared` opens fresh PipeWire node IDs silently.
    pub fn invalidate_shared() {
        if let Ok(mut guard) = SHARED_PORTAL_SESSION.lock() {
            *guard = None;
        }
    }

    /// Open a Wayland `xdg-desktop-portal` ScreenCast session allowing 1 or multiple monitors.
    pub fn open(max_width: u32, max_height: u32) -> Result<Self, CaptureError> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err(CaptureError::NoDisplay("WAYLAND_DISPLAY is not set".into()));
        }

        let is_locked = crate::lock_screen::is_host_session_locked();
        let timeout_secs = if is_locked { 6 } else { 60 };

        let (info_tx, info_rx) =
            std::sync::mpsc::channel::<Result<Vec<PortalPipeWireStream>, String>>();
        let (close_tx, close_rx) = tokio::sync::oneshot::channel::<()>();

        thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = info_tx.send(Err(e.to_string()));
                    return;
                }
            };

            rt.block_on(async move {
                match open_portal_screencast(max_width, max_height).await {
                    Ok((session, streams)) => {
                        let _ = info_tx.send(Ok(streams));
                        let _ = close_rx.await;
                        let _ = session.close().await;
                    }
                    Err(err) => {
                        let _ = info_tx.send(Err(err));
                    }
                }
            });
        });

        let streams = info_rx
            .recv_timeout(Duration::from_secs(timeout_secs))
            .map_err(|_| {
                if is_locked {
                    CaptureError::DesktopLocked
                } else {
                    CaptureError::NoDisplay("Wayland portal request timed out".into())
                }
            })?
            .map_err(|e| {
                if is_locked {
                    CaptureError::DesktopLocked
                } else {
                    CaptureError::NoDisplay(e)
                }
            })?;

        Ok(Self {
            streams,
            close_tx: Some(close_tx),
        })
    }
}

/// Pre-warm the persistent Wayland ScreenCast session in the background at Host startup
/// so PipeWire monitor node IDs are ready before the screen is ever locked.
pub fn prewarm_wayland_portal() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    thread::spawn(|| {
        match WaylandPortalSession::get_or_open_shared(1920, 1080) {
            Ok(s) => info!(
                monitors = s.streams.len(),
                "persistent Wayland ScreenCast portal session pre-warmed and ready for unattended lock-screen access"
            ),
            Err(err) => debug!("Wayland portal pre-warm deferred: {err}"),
        }
    });
}

impl Drop for WaylandPortalSession {
    fn drop(&mut self) {
        if let Some(tx) = self.close_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Native Linux Wayland screen capturer using `xdg-desktop-portal` ScreenCast + PipeWire
/// (`gst-launch-1.0 pipewiresrc`), with multi-monitor switching and restore-token persistence.
pub struct WaylandPortalCapturer {
    portal: Arc<WaylandPortalSession>,
    max_width: u32,
    max_height: u32,
    active_display: usize,
    width: u32,
    height: u32,
    latest_frame: Arc<Mutex<Option<CapturedFrame>>>,
    stop_flag: Arc<AtomicBool>,
    child: Option<Child>,
    _reader_thread: Option<JoinHandle<()>>,
}

impl WaylandPortalCapturer {
    pub fn new(max_width: u32, max_height: u32) -> Result<Self, CaptureError> {
        let has_gst = Command::new("gst-inspect-1.0")
            .arg("pipewiresrc")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !has_gst {
            return Err(CaptureError::NoDisplay(
                "gst-launch-1.0 / pipewiresrc plugin not found".into(),
            ));
        }

        let portal = WaylandPortalSession::get_or_open_shared(max_width, max_height)?;
        let first = portal.streams[0].clone();
        let (w, h) = first.scaled_dimensions(max_width, max_height);

        let mut capturer = Self {
            portal,
            max_width,
            max_height,
            active_display: 0,
            width: w,
            height: h,
            latest_frame: Arc::new(Mutex::new(None)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            child: None,
            _reader_thread: None,
        };
        capturer.spawn_gst_reader(&first)?;
        Ok(capturer)
    }

    fn stop_gst_reader(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.take() {
            graceful_stop_child(&mut c);
        }
        self._reader_thread.take();
    }

    fn spawn_gst_reader(&mut self, stream: &PortalPipeWireStream) -> Result<(), CaptureError> {
        self.stop_gst_reader();
        let (width, height) = stream.scaled_dimensions(self.max_width, self.max_height);
        self.width = width;
        self.height = height;
        self.stop_flag = Arc::new(AtomicBool::new(false));
        self.latest_frame = Arc::new(Mutex::new(None));

        info!(
            node_id = stream.node_id,
            width,
            height,
            "starting PipeWire GStreamer RGBA capture pipeline"
        );

        let caps = format!("video/x-raw,format=RGBA,width={width},height={height}");

        let mut child = Command::new("gst-launch-1.0")
            .args([
                "-q",
                "pipewiresrc",
                &format!("path={}", stream.node_id),
                "do-timestamp=true",
                "keepalive-time=50",
                "resend-last=true",
                "!",
                "videoconvert",
                "!",
                "videoscale",
                "!",
                &caps,
                "!",
                "fdsink",
                "fd=1",
                "sync=false",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                CaptureError::CaptureFailed(format!("failed to spawn gst-launch-1.0: {e}"))
            })?;

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| CaptureError::CaptureFailed("missing gst stdout".into()))?;
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut err = String::new();
                let _ = stderr.read_to_string(&mut err);
                if !err.trim().is_empty() {
                    debug!("pipewiresrc gst stderr: {}", err.trim());
                }
            });
        }

        let frame_bytes = (width * height * 4) as usize;
        let latest_c = Arc::clone(&self.latest_frame);
        let stop_c = Arc::clone(&self.stop_flag);

        let reader_thread = thread::spawn(move || {
            let mut buf = vec![0u8; frame_bytes];
            while !stop_c.load(Ordering::SeqCst) {
                let mut offset = 0;
                while offset < frame_bytes {
                    match stdout.read(&mut buf[offset..]) {
                        Ok(0) => return,
                        Ok(n) => offset += n,
                        Err(err) => {
                            warn!("pipewiresrc read error: {err}");
                            return;
                        }
                    }
                }
                let frame = CapturedFrame {
                    width,
                    height,
                    timestamp_us: CapturedFrame::now_us(),
                    rgba: buf.clone(),
                };
                if let Ok(mut guard) = latest_c.lock() {
                    *guard = Some(frame);
                }
            }
        });

        self.child = Some(child);
        self._reader_thread = Some(reader_thread);
        Ok(())
    }
}

impl ScreenCapturer for WaylandPortalCapturer {
    fn backend_name(&self) -> &'static str {
        "linux-wayland-pipewire"
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        self.portal.streams.iter().map(|s| s.display.clone()).collect()
    }

    fn active_display(&self) -> usize {
        self.active_display
    }

    fn select_display(&mut self, index: usize) -> Result<DisplayInfo, CaptureError> {
        let Some(stream) = self.portal.streams.get(index).cloned() else {
            return Err(CaptureError::NoDisplay(format!(
                "Wayland stream index {index} out of range"
            )));
        };
        self.active_display = index;
        self.spawn_gst_reader(&stream)?;
        Ok(stream.display)
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        // When the Wayland session is locked, compositors pause PipeWire frame delivery;
        // return DesktopLocked immediately so the Host streams the interactive unlock screen.
        if crate::lock_screen::is_host_session_locked() {
            return Err(CaptureError::DesktopLocked);
        }
        // Wait up to ~2.5s for the first frame after a monitor switch (gst-launch-1.0 + PipeWire
        // negotiation on a secondary monitor often takes 350-900ms), while exiting immediately
        // if gst-launch-1.0 dies.
        for _ in 0..250 {
            if let Ok(guard) = self.latest_frame.lock() {
                if let Some(frame) = guard.as_ref() {
                    return Ok(frame.clone());
                }
            }
            if let Some(child) = self.child.as_mut() {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return Err(CaptureError::CaptureFailed(
                        "gst-launch-1.0 pipewiresrc exited unexpectedly".into(),
                    ));
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(CaptureError::CaptureFailed(
            "timed out waiting for first PipeWire Wayland frame".into(),
        ))
    }
}

impl Drop for WaylandPortalCapturer {
    fn drop(&mut self) {
        self.stop_gst_reader();
    }
}

fn restore_token_path() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("io", "sharedesk", "ShareDesk") {
        dirs.config_dir().join("wayland_restore_token")
    } else {
        PathBuf::from(".sharedesk/wayland_restore_token")
    }
}

pub fn has_saved_restore_token() -> bool {
    std::fs::read_to_string(restore_token_path())
        .ok()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// Delete the saved Wayland portal restore token and close any cached portal session
/// so the next connection (or immediate prewarm) re-opens the compositor screen selector.
pub fn clear_restore_token() -> std::io::Result<()> {
    if let Ok(mut guard) = SHARED_PORTAL_SESSION.lock() {
        *guard = None;
    }
    let path = restore_token_path();
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Query the full virtual desktop bounding box `(min_x, min_y, total_w, total_h)` across
/// ALL enabled physical monitors on Linux (KDE `kscreen-doctor` or `xrandr`), so absolute
/// `uinput` pointer coordinates map accurately onto the active monitor even if only 1 monitor
/// was shared via the Wayland portal.
pub fn query_linux_virtual_desktop_bounds() -> Option<(i32, i32, u32, u32)> {
    if let Some(bounds) = parse_kscreen_doctor_bounds() {
        return Some(bounds);
    }
    parse_xrandr_bounds()
}

fn parse_kscreen_doctor_bounds() -> Option<(i32, i32, u32, u32)> {
    let out = Command::new("kscreen-doctor")
        .arg("-o")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = strip_ansi(&String::from_utf8_lossy(&out.stdout));
    let mut rects: Vec<(i32, i32, i32, i32)> = Vec::new();
    let mut enabled = true;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Output:") {
            enabled = true;
        } else if trimmed == "disabled" {
            enabled = false;
        } else if enabled && trimmed.starts_with("Geometry:") {
            // Format: "Geometry: 1920,0 1920x1080"
            let parts: Vec<&str> = trimmed
                .trim_start_matches("Geometry:")
                .split_whitespace()
                .collect();
            if parts.len() >= 2 {
                let mut pos = parts[0].split(',');
                let mut dim = parts[1].split('x');
                if let (Some(xs), Some(ys), Some(ws), Some(hs)) =
                    (pos.next(), pos.next(), dim.next(), dim.next())
                {
                    if let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
                        xs.parse::<i32>(),
                        ys.parse::<i32>(),
                        ws.parse::<i32>(),
                        hs.parse::<i32>(),
                    ) {
                        if w > 0 && h > 0 {
                            rects.push((x, y, x + w, y + h));
                        }
                    }
                }
            }
        }
    }
    union_rects(&rects)
}

fn parse_xrandr_bounds() -> Option<(i32, i32, u32, u32)> {
    let out = Command::new("xrandr")
        .arg("--query")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut rects: Vec<(i32, i32, i32, i32)> = Vec::new();
    for line in text.lines() {
        if !line.contains(" connected") {
            continue;
        }
        for tok in line.split_whitespace() {
            // Match WxH+X+Y (e.g. 1920x1080+1920+0)
            if let Some((dim, rest)) = tok.split_once('+') {
                if let (Some((ws, hs)), Some((xs, ys))) = (dim.split_once('x'), rest.split_once('+'))
                {
                    if let (Ok(w), Ok(h), Ok(x), Ok(y)) = (
                        ws.parse::<i32>(),
                        hs.parse::<i32>(),
                        xs.parse::<i32>(),
                        ys.parse::<i32>(),
                    ) {
                        if w > 0 && h > 0 {
                            rects.push((x, y, x + w, y + h));
                            break;
                        }
                    }
                }
            }
        }
    }
    union_rects(&rects)
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ch.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn union_rects(rects: &[(i32, i32, i32, i32)]) -> Option<(i32, i32, u32, u32)> {
    if rects.is_empty() {
        return None;
    }
    let min_x = rects.iter().map(|r| r.0).min()?;
    let min_y = rects.iter().map(|r| r.1).min()?;
    let max_x = rects.iter().map(|r| r.2).max()?;
    let max_y = rects.iter().map(|r| r.3).max()?;
    let w = (max_x - min_x).max(1) as u32;
    let h = (max_y - min_y).max(1) as u32;
    Some((min_x, min_y, w, h))
}

async fn open_portal_screencast(
    max_width: u32,
    max_height: u32,
) -> Result<
    (
        ashpd::desktop::Session<'static, Screencast<'static>>,
        Vec<PortalPipeWireStream>,
    ),
    String,
> {
    let proxy = Screencast::new()
        .await
        .map_err(|e| format!("xdg-desktop-portal ScreenCast unavailable: {e}"))?;

    let saved_token = std::fs::read_to_string(restore_token_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let attempt = run_portal_screencast_once(&proxy, saved_token.as_deref(), max_width, max_height).await;
    match attempt {
        Ok(res) => Ok(res),
        Err(err) if saved_token.is_some() => {
            // Never delete a valid restore token if the failure happened simply because the screen is locked!
            if crate::lock_screen::is_host_session_locked() {
                warn!("Wayland portal start failed while host screen is locked ({err}); keeping saved restore token intact");
                return Err(err);
            }
            warn!("saved Wayland restore token failed ({err}); clearing token and retrying portal");
            let _ = std::fs::remove_file(restore_token_path());
            run_portal_screencast_once(&proxy, None, max_width, max_height).await
        }
        Err(err) => Err(err),
    }
}

async fn run_portal_screencast_once(
    proxy: &Screencast<'static>,
    restore_token: Option<&str>,
    max_width: u32,
    max_height: u32,
) -> Result<
    (
        ashpd::desktop::Session<'static, Screencast<'static>>,
        Vec<PortalPipeWireStream>,
    ),
    String,
> {
    let session = proxy
        .create_session()
        .await
        .map_err(|e| format!("ScreenCast create_session failed: {e}"))?;

    proxy
        .select_sources(
            &session,
            CursorMode::Embedded,
            SourceType::Monitor.into(),
            true, // allow sharing multiple monitors
            restore_token,
            PersistMode::ExplicitlyRevoked,
        )
        .await
        .map_err(|e| format!("ScreenCast select_sources failed: {e}"))?;

    let response = proxy
        .start(&session, &WindowIdentifier::default())
        .await
        .map_err(|e| format!("ScreenCast start failed: {e}"))?
        .response()
        .map_err(|e| format!("ScreenCast user cancelled or portal error: {e}"))?;

    if let Some(token) = response.restore_token() {
        let path = restore_token_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, token);
    }

    let mut streams = Vec::new();
    for (idx, s) in response.streams().iter().enumerate() {
        let (src_w, src_h) = s
            .size()
            .map(|(w, h)| (w.max(64) as u32, h.max(64) as u32))
            .unwrap_or((1920, 1080));
        let (w, h) = fit_even_dimensions(src_w, src_h, max_width, max_height);
        let (x, y) = s.position().unwrap_or((0, 0));
        streams.push(PortalPipeWireStream {
            node_id: s.pipe_wire_node_id(),
            capture_width: w,
            capture_height: h,
            display: DisplayInfo {
                index: idx,
                name: format!("Wayland Monitor {}", idx + 1),
                width: src_w,
                height: src_h,
                x,
                y,
                is_primary: (x == 0 && y == 0) || idx == 0,
            },
        });
    }

    if streams.is_empty() {
        return Err("portal returned zero PipeWire streams".to_string());
    }

    Ok((session, streams))
}

fn graceful_stop_child(child: &mut Child) {
    // Send SIGTERM first so gst-launch-1.0 cleanly detaches its PipeWire stream node
    // before falling back to SIGKILL (abrupt SIGKILL can leave KWin/Mutter PipeWire nodes stalled).
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    for _ in 0..20 {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn fit_even_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let scale_w = max_w as f64 / src_w.max(1) as f64;
    let scale_h = max_h as f64 / src_h.max(1) as f64;
    let scale = scale_w.min(scale_h).min(1.0);
    let w = (((src_w as f64 * scale).round() as u32).max(64)) & !1;
    let h = (((src_h as f64 * scale).round() as u32).max(64)) & !1;
    (w, h)
}
