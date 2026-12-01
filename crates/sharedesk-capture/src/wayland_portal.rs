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
    pub display: DisplayInfo,
}

/// Keeps the `xdg-desktop-portal` session open and exposes all shared monitor PipeWire node IDs.
pub struct WaylandPortalSession {
    pub streams: Vec<PortalPipeWireStream>,
    close_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl WaylandPortalSession {
    /// Open a Wayland `xdg-desktop-portal` ScreenCast session allowing 1 or multiple monitors.
    pub fn open(max_width: u32, max_height: u32) -> Result<Self, CaptureError> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err(CaptureError::NoDisplay("WAYLAND_DISPLAY is not set".into()));
        }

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
            .recv_timeout(Duration::from_secs(60))
            .map_err(|_| CaptureError::NoDisplay("Wayland portal request timed out".into()))?
            .map_err(CaptureError::NoDisplay)?;

        Ok(Self {
            streams,
            close_tx: Some(close_tx),
        })
    }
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
    portal: WaylandPortalSession,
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

        let portal = WaylandPortalSession::open(max_width, max_height)?;
        let first = portal.streams[0].clone();

        let mut capturer = Self {
            portal,
            active_display: 0,
            width: first.display.width,
            height: first.display.height,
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
            let _ = c.kill();
            let _ = c.wait();
        }
        self._reader_thread.take();
    }

    fn spawn_gst_reader(&mut self, stream: &PortalPipeWireStream) -> Result<(), CaptureError> {
        self.stop_gst_reader();
        let width = stream.display.width;
        let height = stream.display.height;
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
                "keepalive-time=1000",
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
        for _ in 0..50 {
            if let Ok(guard) = self.latest_frame.lock() {
                if let Some(frame) = guard.as_ref() {
                    return Ok(frame.clone());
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

    let session = proxy
        .create_session()
        .await
        .map_err(|e| format!("ScreenCast create_session failed: {e}"))?;

    let saved_token = std::fs::read_to_string(restore_token_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    proxy
        .select_sources(
            &session,
            CursorMode::Embedded,
            SourceType::Monitor.into(),
            true, // allow sharing multiple monitors
            saved_token.as_deref(),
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
            display: DisplayInfo {
                index: idx,
                name: format!("Wayland Monitor {}", idx + 1),
                width: w,
                height: h,
                x,
                y,
                is_primary: idx == 0,
            },
        });
    }

    if streams.is_empty() {
        return Err("portal returned zero PipeWire streams".to_string());
    }

    Ok((session, streams))
}

fn fit_even_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let scale_w = max_w as f64 / src_w.max(1) as f64;
    let scale_h = max_h as f64 / src_h.max(1) as f64;
    let scale = scale_w.min(scale_h).min(1.0);
    let w = (((src_w as f64 * scale).round() as u32).max(64)) & !1;
    let h = (((src_h as f64 * scale).round() as u32).max(64)) & !1;
    (w, h)
}
