use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sharedesk_proto::DisplayInfo;
use tracing::{debug, info, warn};

use crate::{CaptureError, CapturedFrame, ScreenCapturer};

const DRM_MODE_CONNECTED: u32 = 1;

// Standard Linux DRM mode query ioctls (`<drm/drm.h>` & `<drm/drm_mode.h>`)
const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = 0xC040_64A0;
const DRM_IOCTL_MODE_GETCRTC: libc::c_ulong = 0xC068_64A1;
const DRM_IOCTL_MODE_GETENCODER: libc::c_ulong = 0xC014_64A6;
const DRM_IOCTL_MODE_GETCONNECTOR: libc::c_ulong = 0xC050_64A7;

#[repr(C)]
#[derive(Default)]
struct DrmModeCardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DrmModeModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

impl Default for DrmModeModeInfo {
    fn default() -> Self {
        Self {
            clock: 0,
            hdisplay: 0,
            hsync_start: 0,
            hsync_end: 0,
            htotal: 0,
            hskew: 0,
            vdisplay: 0,
            vsync_start: 0,
            vsync_end: 0,
            vtotal: 0,
            vscan: 0,
            vrefresh: 0,
            flags: 0,
            type_: 0,
            name: [0u8; 32],
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct DrmModeCrtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: DrmModeModeInfo,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[derive(Debug, Clone)]
pub struct KmsDisplayOutput {
    pub card_path: String,
    pub crtc_id: u32,
    pub capture_width: u32,
    pub capture_height: u32,
    pub display: DisplayInfo,
}

fn connector_type_name(conn_type: u32) -> &'static str {
    match conn_type {
        7 => "DVI",
        10 => "DP",
        11 | 12 => "HDMI",
        14 => "eDP",
        15 => "Virtual",
        16 => "DSI",
        _ => "Display",
    }
}

fn fit_even(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let scale = (max_w.max(64) as f64 / src_w.max(1) as f64)
        .min(max_h.max(64) as f64 / src_h.max(1) as f64)
        .min(1.0);
    let w = (((src_w as f64 * scale).round() as u32).max(64)) & !1;
    let h = (((src_h as f64 * scale).round() as u32).max(64)) & !1;
    (w, h)
}

const KMS_HELPER_PATH: &str = "/usr/local/lib/sharedesk/ffmpeg-kms";

fn kms_ffmpeg_binary() -> &'static str {
    if Path::new(KMS_HELPER_PATH).exists() {
        KMS_HELPER_PATH
    } else {
        "ffmpeg"
    }
}

/// Returns `true` when the dedicated KMS helper `/usr/local/lib/sharedesk/ffmpeg-kms`
/// is installed or the process already runs as a system service with KMS access.
pub fn is_linux_kms_ready() -> bool {
    if Path::new(KMS_HELPER_PATH).exists() {
        return true;
    }
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(hex) = line.strip_prefix("CapEff:") {
                if let Ok(mask) = u64::from_str_radix(hex.trim(), 16) {
                    // Bit 21 = CAP_SYS_ADMIN
                    if (mask & (1u64 << 21)) != 0 {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Enumerate active physical monitors and their hardware CRTC IDs across `/dev/dri/card*`.
pub fn enumerate_kms_outputs(max_width: u32, max_height: u32) -> Vec<KmsDisplayOutput> {
    let mut outputs = Vec::new();

    for card_idx in 0..8 {
        let card_path = format!("/dev/dri/card{card_idx}");
        if !Path::new(&card_path).exists() {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).open(&card_path) else {
            continue;
        };
        let fd = file.as_raw_fd();

        unsafe {
            let mut res = DrmModeCardRes::default();
            if libc::ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res) < 0 {
                continue;
            }
            if res.count_connectors == 0 || res.count_crtcs == 0 {
                continue;
            }

            let mut fbs = vec![0u32; res.count_fbs as usize];
            let mut crtcs = vec![0u32; res.count_crtcs as usize];
            let mut conns = vec![0u32; res.count_connectors as usize];
            let mut encs = vec![0u32; res.count_encoders as usize];

            res.fb_id_ptr = if fbs.is_empty() { 0 } else { fbs.as_mut_ptr() as u64 };
            res.crtc_id_ptr = crtcs.as_mut_ptr() as u64;
            res.connector_id_ptr = conns.as_mut_ptr() as u64;
            res.encoder_id_ptr = if encs.is_empty() { 0 } else { encs.as_mut_ptr() as u64 };

            if libc::ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res) < 0 {
                continue;
            }

            for &conn_id in &conns {
                let mut dummy_mode = DrmModeModeInfo::default();
                let mut conn = DrmModeGetConnector {
                    connector_id: conn_id,
                    modes_ptr: &mut dummy_mode as *mut _ as u64,
                    count_modes: 1,
                    ..Default::default()
                };
                if libc::ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut conn) < 0 {
                    continue;
                }
                if conn.connection != DRM_MODE_CONNECTED || conn.encoder_id == 0 {
                    continue;
                }

                let mut enc = DrmModeGetEncoder {
                    encoder_id: conn.encoder_id,
                    ..Default::default()
                };
                if libc::ioctl(fd, DRM_IOCTL_MODE_GETENCODER, &mut enc) < 0 || enc.crtc_id == 0 {
                    continue;
                }

                let mut crtc = DrmModeCrtc {
                    crtc_id: enc.crtc_id,
                    ..Default::default()
                };
                if libc::ioctl(fd, DRM_IOCTL_MODE_GETCRTC, &mut crtc) < 0 {
                    continue;
                }

                let src_w = (crtc.mode.hdisplay as u32) & !1;
                let src_h = (crtc.mode.vdisplay as u32) & !1;
                if crtc.mode_valid == 0 || src_w < 64 || src_h < 64 {
                    continue;
                }

                let (cap_w, cap_h) = fit_even(src_w, src_h, max_width, max_height);
                let idx = outputs.len();
                let name = format!(
                    "{}-{}",
                    connector_type_name(conn.connector_type),
                    conn.connector_type_id
                );
                let x = crtc.x as i32;
                let y = crtc.y as i32;

                outputs.push(KmsDisplayOutput {
                    card_path: card_path.clone(),
                    crtc_id: crtc.crtc_id,
                    capture_width: cap_w,
                    capture_height: cap_h,
                    display: DisplayInfo {
                        index: idx,
                        name,
                        width: src_w,
                        height: src_h,
                        x,
                        y,
                        is_primary: (x == 0 && y == 0) || idx == 0,
                    },
                });
            }
        }
    }

    outputs
}

/// Hardware DRM/KMS scanout capturer (`ffmpeg -f kmsgrab`).
/// Captures the physical display scanout directly — including native Wayland/X11 lock screens
/// (`kscreenlocker_greet`, GNOME Lock Screen, SDDM, GDM) and multi-monitor outputs.
pub struct LinuxKmsCapturer {
    outputs: Vec<KmsDisplayOutput>,
    active_display: usize,
    fps: u32,
    width: u32,
    height: u32,
    latest_frame: Arc<Mutex<Option<CapturedFrame>>>,
    stop_flag: Arc<AtomicBool>,
    child: Option<Child>,
    _reader_thread: Option<JoinHandle<()>>,
}

impl LinuxKmsCapturer {
    pub fn new(max_width: u32, max_height: u32, fps: u32) -> Result<Self, CaptureError> {
        let outputs = enumerate_kms_outputs(max_width, max_height);
        if outputs.is_empty() {
            return Err(CaptureError::NoDisplay(
                "no active DRM/KMS CRTC outputs found".into(),
            ));
        }

        let primary_idx = outputs
            .iter()
            .position(|o| o.display.is_primary)
            .unwrap_or(0);
        let first = outputs[primary_idx].clone();

        let mut cap = Self {
            outputs,
            active_display: primary_idx,
            fps: fps.clamp(15, 60),
            width: first.capture_width,
            height: first.capture_height,
            latest_frame: Arc::new(Mutex::new(None)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            child: None,
            _reader_thread: None,
        };
        cap.spawn_kms_reader(&first)?;
        // Verify first frame arrives so we know kmsgrab has permission on /dev/dri/card*
        let _ = cap.next_frame()?;
        Ok(cap)
    }

    fn stop_reader(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self._reader_thread.take();
    }

    fn spawn_kms_reader(&mut self, out: &KmsDisplayOutput) -> Result<(), CaptureError> {
        self.stop_reader();
        let width = out.capture_width;
        let height = out.capture_height;
        self.width = width;
        self.height = height;
        self.stop_flag = Arc::new(AtomicBool::new(false));
        self.latest_frame = Arc::new(Mutex::new(None));

        let vf = format!("hwdownload,format=bgr0,scale={width}:{height}:flags=fast_bilinear");
        let fps_str = self.fps.to_string();
        let crtc_str = out.crtc_id.to_string();

        info!(
            card = %out.card_path,
            crtc_id = out.crtc_id,
            display = %out.display.name,
            width,
            height,
            "starting Linux DRM/KMS scanout capture pipeline (captures native OS lock screen)"
        );

        let mut child = Command::new(kms_ffmpeg_binary())
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-device",
                &out.card_path,
                "-crtc_id",
                &crtc_str,
                "-framerate",
                &fps_str,
                "-f",
                "kmsgrab",
                "-i",
                "-",
                "-vf",
                &vf,
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| CaptureError::CaptureFailed(format!("failed to spawn ffmpeg kmsgrab: {e}")))?;

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| CaptureError::CaptureFailed("missing kmsgrab stdout".into()))?;

        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut err = String::new();
                let _ = stderr.read_to_string(&mut err);
                if !err.trim().is_empty() {
                    debug!("ffmpeg kmsgrab stderr: {}", err.trim());
                }
            });
        }

        let frame_bytes = (width * height * 4) as usize;
        let latest_c = Arc::clone(&self.latest_frame);
        let stop_c = Arc::clone(&self.stop_flag);

        let reader = thread::spawn(move || {
            let mut buf = vec![0u8; frame_bytes];
            while !stop_c.load(Ordering::SeqCst) {
                let mut offset = 0;
                while offset < frame_bytes {
                    match stdout.read(&mut buf[offset..]) {
                        Ok(0) => return,
                        Ok(n) => offset += n,
                        Err(err) => {
                            warn!("kmsgrab stdout read error: {err}");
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
        self._reader_thread = Some(reader);
        Ok(())
    }
}

impl ScreenCapturer for LinuxKmsCapturer {
    fn backend_name(&self) -> &'static str {
        "linux-drm-kmsgrab"
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        self.outputs.iter().map(|o| o.display.clone()).collect()
    }

    fn active_display(&self) -> usize {
        self.active_display
    }

    fn select_display(&mut self, index: usize) -> Result<DisplayInfo, CaptureError> {
        let Some(out) = self.outputs.get(index).cloned() else {
            return Err(CaptureError::NoDisplay(format!(
                "KMS display index {index} out of range"
            )));
        };
        self.active_display = index;
        self.spawn_kms_reader(&out)?;
        Ok(out.display)
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        for _ in 0..80 {
            if let Ok(guard) = self.latest_frame.lock() {
                if let Some(frame) = guard.as_ref() {
                    return Ok(frame.clone());
                }
            }
            if let Some(child) = self.child.as_mut() {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return Err(CaptureError::CaptureFailed(
                        "ffmpeg kmsgrab exited (requires cap_sys_admin on ffmpeg or systemd service; run scripts/enable-linux-lockscreen.sh)".into(),
                    ));
                }
            }
            thread::sleep(Duration::from_millis(15));
        }
        Err(CaptureError::CaptureFailed(
            "timed out waiting for KMS scanout frame".into(),
        ))
    }
}

impl Drop for LinuxKmsCapturer {
    fn drop(&mut self) {
        self.stop_reader();
    }
}

/// Overlay a crisp high-contrast arrow cursor onto a KMS scanout RGBA frame
/// (since hardware DRM cursors live on a separate cursor plane from the primary scanout plane).
pub fn draw_cursor_overlay(rgba: &mut [u8], width: u32, height: u32, norm_x: f32, norm_y: f32) {
    const SPRITE: [&[u8]; 16] = [
        b"X...............",
        b"XX..............",
        b"XOX.............",
        b"XOOX............",
        b"XOOOX...........",
        b"XOOOOX..........",
        b"XOOOOOX.........",
        b"XOOOOOOX........",
        b"XOOOOOOOX.......",
        b"XOOOOOOOOX......",
        b"XOOOOOXXXXX.....",
        b"XOOXOOX.........",
        b"XOX.XOOX........",
        b"XX..XOOX........",
        b"X....XOOX.......",
        b".....XXXX.......",
    ];

    let w = width as i32;
    let h = height as i32;
    if w < 16 || h < 16 || rgba.len() < (width * height * 4) as usize {
        return;
    }
    let base_x = (norm_x.clamp(0.0, 1.0) * (w - 1) as f32).round() as i32;
    let base_y = (norm_y.clamp(0.0, 1.0) * (h - 1) as f32).round() as i32;

    for (dy, row) in SPRITE.iter().enumerate() {
        let py = base_y + dy as i32;
        if py < 0 || py >= h {
            continue;
        }
        for (dx, &ch) in row.iter().enumerate() {
            let px = base_x + dx as i32;
            if px < 0 || px >= w {
                continue;
            }
            let color = match ch {
                b'X' => [15u8, 23u8, 42u8, 255u8],
                b'O' => [255u8, 255u8, 255u8, 255u8],
                _ => continue,
            };
            let idx = ((py as usize) * (width as usize) + (px as usize)) * 4;
            rgba[idx..idx + 4].copy_from_slice(&color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_overlay_draws_safely_at_edges() {
        let mut buf = vec![0u8; 128 * 128 * 4];
        draw_cursor_overlay(&mut buf, 128, 128, 0.0, 0.0);
        draw_cursor_overlay(&mut buf, 128, 128, 1.0, 1.0);
        assert!(buf.iter().any(|&b| b != 0));
    }
}
