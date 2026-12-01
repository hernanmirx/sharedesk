use std::process::Command;

use sharedesk_proto::DisplayInfo;
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as RandrExt;
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};
use x11rb::rust_connection::RustConnection;

use crate::{CaptureError, CapturedFrame, ScreenCapturer};

/// Pure-Rust X11 screen capturer with XRandR multi-monitor support
/// (works on Xorg and XWayland without libclang/C bindings).
pub struct X11Capturer {
    conn: RustConnection,
    root: u32,
    displays: Vec<DisplayInfo>,
    active_display: usize,
}

impl X11Capturer {
    pub fn new() -> Result<Self, CaptureError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| CaptureError::NoDisplay(format!("X11 connect failed: {e}")))?;
        let (root, root_w, root_h) = {
            let screen = &conn.setup().roots[screen_num];
            (
                screen.root,
                (screen.width_in_pixels as u32) & !1,
                (screen.height_in_pixels as u32) & !1,
            )
        };
        if root_w < 16 || root_h < 16 {
            return Err(CaptureError::NoDisplay("invalid X11 screen dimensions".into()));
        }

        let mut displays = enumerate_xrandr_displays(&conn, root);
        if displays.is_empty() {
            displays.push(DisplayInfo {
                index: 0,
                name: "X11 Root".into(),
                width: root_w,
                height: root_h,
                x: 0,
                y: 0,
                is_primary: true,
            });
        }

        Ok(Self {
            conn,
            root,
            displays,
            active_display: 0,
        })
    }

    fn current_display(&self) -> &DisplayInfo {
        &self.displays[self.active_display.min(self.displays.len() - 1)]
    }
}

fn enumerate_xrandr_displays(conn: &RustConnection, root: u32) -> Vec<DisplayInfo> {
    let Ok(res_cookie) = conn.randr_get_screen_resources_current(root) else {
        return Vec::new();
    };
    let Ok(res) = res_cookie.reply() else {
        return Vec::new();
    };
    let primary_output = conn
        .randr_get_output_primary(root)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.output)
        .unwrap_or(0);

    let mut displays = Vec::new();
    for &output in &res.outputs {
        let Some(out_info) = conn
            .randr_get_output_info(output, res.config_timestamp)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            continue;
        };
        if out_info.crtc == 0 {
            continue;
        }
        let Some(crtc) = conn
            .randr_get_crtc_info(out_info.crtc, res.config_timestamp)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            continue;
        };
        let w = (crtc.width as u32) & !1;
        let h = (crtc.height as u32) & !1;
        if w < 64 || h < 64 {
            continue;
        }
        let name = String::from_utf8_lossy(&out_info.name).to_string();
        displays.push(DisplayInfo {
            index: displays.len(),
            name: if name.is_empty() {
                format!("Monitor {}", displays.len() + 1)
            } else {
                name
            },
            width: w,
            height: h,
            x: crtc.x as i32,
            y: crtc.y as i32,
            is_primary: output == primary_output || displays.is_empty(),
        });
    }
    displays
}

impl ScreenCapturer for X11Capturer {
    fn backend_name(&self) -> &'static str {
        "linux-x11rb-randr"
    }

    fn dimensions(&self) -> (u32, u32) {
        let d = self.current_display();
        (d.width, d.height)
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.clone()
    }

    fn active_display(&self) -> usize {
        self.active_display
    }

    fn select_display(&mut self, index: usize) -> Result<DisplayInfo, CaptureError> {
        if index >= self.displays.len() {
            return Err(CaptureError::NoDisplay(format!(
                "X11 display index {index} out of range"
            )));
        }
        self.active_display = index;
        Ok(self.displays[index].clone())
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        let d = self.current_display().clone();
        let reply = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                d.x as i16,
                d.y as i16,
                d.width as u16,
                d.height as u16,
                !0u32,
            )
            .map_err(|e| CaptureError::CaptureFailed(e.to_string()))?
            .reply()
            .map_err(|e| CaptureError::CaptureFailed(e.to_string()))?;

        // X11 ZPixmap 24/32-bit is typically BGRX little-endian -> convert to RGBA.
        let expected = (d.width * d.height * 4) as usize;
        if reply.data.len() < expected {
            return Err(CaptureError::CaptureFailed(format!(
                "short X11 buffer: got {}, expected {}",
                reply.data.len(),
                expected
            )));
        }

        let mut rgba = vec![0u8; expected];
        for (src, dst) in reply.data[..expected]
            .chunks_exact(4)
            .zip(rgba.chunks_exact_mut(4))
        {
            dst[0] = src[2]; // R
            dst[1] = src[1]; // G
            dst[2] = src[0]; // B
            dst[3] = 255;    // A
        }

        Ok(CapturedFrame {
            width: d.width,
            height: d.height,
            timestamp_us: CapturedFrame::now_us(),
            rgba,
        })
    }
}

/// Wayland fallback capturer using `grim` (wlroots) or `ffmpeg` KMS/Wayland if available.
/// For full 60+ FPS zero-copy Wayland capture on GNOME/KDE, a PipeWire portal backend
/// can be plugged directly into the `ScreenCapturer` trait.
pub struct WaylandCliCapturer {
    width: u32,
    height: u32,
}

impl WaylandCliCapturer {
    pub fn new(max_width: u32, max_height: u32) -> Result<Self, CaptureError> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err(CaptureError::NoDisplay("WAYLAND_DISPLAY not set".into()));
        }
        let has_grim = Command::new("which")
            .arg("grim")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !has_grim {
            return Err(CaptureError::NoDisplay(
                "Wayland session detected without grim/PipeWire backend".into(),
            ));
        }

        // Probe first frame to validate compositor supports wlr-screencopy.
        let out = Command::new("grim")
            .args(["-t", "ppm", "-"])
            .output()
            .map_err(|e| CaptureError::CaptureFailed(e.to_string()))?;
        if !out.status.success() {
            return Err(CaptureError::NoDisplay(
                "compositor does not expose wlr-screencopy to grim".into(),
            ));
        }
        let (w, h, _) = parse_ppm_rgba(&out.stdout)?;
        Ok(Self {
            width: w.min(max_width) & !1,
            height: h.min(max_height) & !1,
        })
    }
}

impl ScreenCapturer for WaylandCliCapturer {
    fn backend_name(&self) -> &'static str {
        "linux-wayland-grim"
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        let out = Command::new("grim")
            .args(["-t", "ppm", "-"])
            .output()
            .map_err(|e| CaptureError::CaptureFailed(e.to_string()))?;
        if !out.status.success() {
            return Err(CaptureError::CaptureFailed("grim failed".into()));
        }
        let (w, h, rgba) = parse_ppm_rgba(&out.stdout)?;
        self.width = w & !1;
        self.height = h & !1;
        Ok(CapturedFrame {
            width: self.width,
            height: self.height,
            timestamp_us: CapturedFrame::now_us(),
            rgba,
        })
    }
}

fn parse_ppm_rgba(data: &[u8]) -> Result<(u32, u32, Vec<u8>), CaptureError> {
    if !data.starts_with(b"P6") {
        return Err(CaptureError::CaptureFailed("invalid PPM header".into()));
    }
    let mut idx = 2usize;
    let mut tokens = Vec::with_capacity(3);
    while tokens.len() < 3 && idx < data.len() {
        while idx < data.len() && data[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx < data.len() && data[idx] == b'#' {
            while idx < data.len() && data[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        let start = idx;
        while idx < data.len() && !data[idx].is_ascii_whitespace() {
            idx += 1;
        }
        tokens.push(
            std::str::from_utf8(&data[start..idx])
                .map_err(|_| CaptureError::CaptureFailed("invalid utf8 in PPM".into()))?,
        );
    }
    if tokens.len() < 3 || idx >= data.len() {
        return Err(CaptureError::CaptureFailed("truncated PPM header".into()));
    }
    idx += 1; // single whitespace delimiter before raw RGB bytes
    let width: u32 = tokens[0]
        .parse()
        .map_err(|_| CaptureError::CaptureFailed("bad PPM width".into()))?;
    let height: u32 = tokens[1]
        .parse()
        .map_err(|_| CaptureError::CaptureFailed("bad PPM height".into()))?;

    let w = width & !1;
    let h = height & !1;
    let rgb = &data[idx..];
    if rgb.len() < (width * height * 3) as usize {
        return Err(CaptureError::CaptureFailed("truncated PPM pixel data".into()));
    }
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let row = y * (width as usize) * 3;
        for x in 0..w as usize {
            let p = row + x * 3;
            rgba.push(rgb[p]);
            rgba.push(rgb[p + 1]);
            rgba.push(rgb[p + 2]);
            rgba.push(255);
        }
    }
    Ok((w, h, rgba))
}

