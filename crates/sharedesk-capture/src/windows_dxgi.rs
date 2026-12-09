use std::time::{Duration, Instant};

use sharedesk_proto::DisplayInfo;
use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
    SRCCOPY,
};

use crate::{CaptureError, CapturedFrame, ScreenCapturer};

struct DxgiOutputEntry {
    adapter_idx: u32,
    output_idx: u32,
    info: DisplayInfo,
}

/// Hardware GPU screen capturer using Windows DXGI Desktop Duplication API
/// with multi-monitor enumeration, live monitor switching, GDI static/Winlogon fallback,
/// and automatic `IDXGIOutputDuplication` self-healing across Windows screen lock/unlock transitions.
pub struct DxgiCapturer {
    factory: IDXGIFactory1,
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    duplication: Option<IDXGIOutputDuplication>,
    staging: Option<ID3D11Texture2D>,
    entries: Vec<DxgiOutputEntry>,
    active_display: usize,
    width: u32,
    height: u32,
    last_frame: Vec<u8>,
    has_real_frame: bool,
    was_locked: bool,
    last_reopen_attempt: Option<Instant>,
}

// SAFETY: DxgiCapturer is owned exclusively by a single capture thread.
unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    pub fn new() -> Result<Self, CaptureError> {
        unsafe {
            let _ = crate::lock_screen::sync_windows_thread_desktop();
            let was_locked = crate::lock_screen::is_host_session_locked();

            let factory: IDXGIFactory1 = CreateDXGIFactory1()
                .map_err(|e| CaptureError::NoDisplay(format!("CreateDXGIFactory1 failed: {e}")))?;

            let mut entries = Vec::new();
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                let mut output_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    if let Ok(desc) = output.GetDesc() {
                        if desc.AttachedToDesktop.as_bool() {
                            let w = ((desc.DesktopCoordinates.right - desc.DesktopCoordinates.left)
                                as u32)
                                & !1;
                            let h = ((desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top)
                                as u32)
                                & !1;
                            let name_len = desc
                                .DeviceName
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(desc.DeviceName.len());
                            let name = String::from_utf16_lossy(&desc.DeviceName[..name_len]);
                            if w >= 64 && h >= 64 {
                                let idx = entries.len();
                                entries.push(DxgiOutputEntry {
                                    adapter_idx,
                                    output_idx,
                                    info: DisplayInfo {
                                        index: idx,
                                        name: if name.is_empty() {
                                            format!("Monitor {}", idx + 1)
                                        } else {
                                            name
                                        },
                                        width: w,
                                        height: h,
                                        x: desc.DesktopCoordinates.left,
                                        y: desc.DesktopCoordinates.top,
                                        is_primary: desc.DesktopCoordinates.left == 0
                                            && desc.DesktopCoordinates.top == 0,
                                    },
                                });
                            }
                        }
                    }
                    output_idx += 1;
                }
                adapter_idx += 1;
            }

            if entries.is_empty() {
                return Err(CaptureError::NoDisplay("no DXGI outputs found".into()));
            }

            let mut active_idx = entries
                .iter()
                .position(|e| e.info.is_primary)
                .unwrap_or(0);

            let mut opened = open_duplication(
                &factory,
                entries[active_idx].adapter_idx,
                entries[active_idx].output_idx,
            );
            if opened.is_err() {
                for (i, entry) in entries.iter().enumerate() {
                    if i == active_idx {
                        continue;
                    }
                    if let Ok(res) = open_duplication(&factory, entry.adapter_idx, entry.output_idx)
                    {
                        active_idx = i;
                        opened = Ok(res);
                        break;
                    }
                }
            }

            let width = entries[active_idx].info.width;
            let height = entries[active_idx].info.height;
            let mut last_frame = vec![0u8; (width * height * 4) as usize];
            let mut has_real_frame = false;

            let (device, context, duplication) = match opened {
                Ok((d, c, dup)) => (Some(d), Some(c), Some(dup)),
                Err(err) => {
                    // When Windows is locked on Winlogon (or running under RDP/GDI), allow
                    // DxgiCapturer to stay alive and self-heal automatically as soon as unlocked!
                    tracing::info!(
                        "DXGI DuplicateOutput currently unavailable ({err}); standing by for GDI/unlock recovery"
                    );
                    if let Some(gdi_rgba) = try_capture_gdi(&entries[active_idx].info) {
                        last_frame = gdi_rgba;
                        has_real_frame = true;
                    }
                    (None, None, None)
                }
            };

            Ok(Self {
                factory,
                device,
                context,
                duplication,
                staging: None,
                entries,
                active_display: active_idx,
                width,
                height,
                last_frame,
                has_real_frame,
                was_locked,
                last_reopen_attempt: Some(Instant::now()),
            })
        }
    }

    fn invalidate_duplication(&mut self) {
        self.staging = None;
        self.duplication = None;
        self.context = None;
        self.device = None;
        self.has_real_frame = false;
    }

    fn try_reopen_duplication(&mut self) {
        let can_try = self
            .last_reopen_attempt
            .map(|t| t.elapsed() >= Duration::from_millis(450))
            .unwrap_or(true);
        if !can_try {
            return;
        }
        self.last_reopen_attempt = Some(Instant::now());
        let _ = crate::lock_screen::sync_windows_thread_desktop();

        let Some(entry) = self.entries.get(self.active_display) else {
            return;
        };
        unsafe {
            // Recreate IDXGIFactory1 AFTER SetThreadDesktop so WDDM drivers bind to the
            // active desktop security context (e.g. switching between Default and Winlogon).
            if let Ok(fresh_factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
                self.factory = fresh_factory;
            }
            if let Ok((dev, ctx, dup)) =
                open_duplication(&self.factory, entry.adapter_idx, entry.output_idx)
            {
                tracing::info!(
                    display = %entry.info.name,
                    "re-acquired Windows DXGI Desktop Duplication on active desktop"
                );
                self.device = Some(dev);
                self.context = Some(ctx);
                self.duplication = Some(dup);
                self.staging = None;
                self.has_real_frame = false;
            }
        }
    }
}

unsafe fn open_duplication(
    factory: &IDXGIFactory1,
    adapter_idx: u32,
    output_idx: u32,
) -> Result<(ID3D11Device, ID3D11DeviceContext, IDXGIOutputDuplication), CaptureError> {
    let adapter1: IDXGIAdapter1 = factory
        .EnumAdapters1(adapter_idx)
        .map_err(|e| CaptureError::NoDisplay(format!("EnumAdapters1({adapter_idx}): {e}")))?;
    let adapter: IDXGIAdapter = adapter1
        .cast()
        .map_err(|e| CaptureError::NoDisplay(format!("IDXGIAdapter cast: {e}")))?;

    let mut device = None;
    let mut context = None;
    D3D11CreateDevice(
        &adapter,
        D3D_DRIVER_TYPE_UNKNOWN,
        None,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )
    .map_err(|e| CaptureError::NoDisplay(format!("D3D11CreateDevice failed: {e}")))?;

    let device = device.ok_or_else(|| CaptureError::NoDisplay("null D3D11 device".into()))?;
    let context = context.ok_or_else(|| CaptureError::NoDisplay("null D3D11 context".into()))?;

    let output = adapter1
        .EnumOutputs(output_idx)
        .map_err(|e| CaptureError::NoDisplay(format!("EnumOutputs({output_idx}): {e}")))?;
    let output1: IDXGIOutput1 = output
        .cast()
        .map_err(|e| CaptureError::NoDisplay(format!("IDXGIOutput1 cast: {e}")))?;
    let duplication = output1
        .DuplicateOutput(&device)
        .map_err(|e| CaptureError::NoDisplay(format!("DuplicateOutput({output_idx}): {e}")))?;

    Ok((device, context, duplication))
}

/// GDI `BitBlt` screen grabber used to seed static frames immediately on connect
/// and to capture `Winlogon` / RDP desktops when DXGI duplication is unavailable.
unsafe fn try_capture_gdi(disp: &DisplayInfo) -> Option<Vec<u8>> {
    let _ = crate::lock_screen::sync_windows_thread_desktop();
    let hdc_screen = GetDC(HWND::default());
    if hdc_screen.is_invalid() {
        return None;
    }
    let hdc_mem = CreateCompatibleDC(hdc_screen);
    if hdc_mem.is_invalid() {
        let _ = ReleaseDC(HWND::default(), hdc_screen);
        return None;
    }
    let w = disp.width as i32;
    let h = disp.height as i32;
    let hbm = CreateCompatibleBitmap(hdc_screen, w, h);
    if hbm.is_invalid() {
        let _ = DeleteDC(hdc_mem);
        let _ = ReleaseDC(HWND::default(), hdc_screen);
        return None;
    }
    let old = SelectObject(hdc_mem, hbm);
    let blt_ok = BitBlt(
        hdc_mem,
        0,
        0,
        w,
        h,
        hdc_screen,
        disp.x,
        disp.y,
        SRCCOPY | CAPTUREBLT,
    )
    .is_ok();
    if !blt_ok {
        let _ = SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        let _ = ReleaseDC(HWND::default(), hdc_screen);
        return None;
    }

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (disp.width * disp.height * 4) as usize];
    let lines = GetDIBits(
        hdc_mem,
        hbm,
        0,
        disp.height,
        Some(bgra.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );

    let _ = SelectObject(hdc_mem, old);
    let _ = DeleteObject(hbm);
    let _ = DeleteDC(hdc_mem);
    let _ = ReleaseDC(HWND::default(), hdc_screen);

    if lines == 0 {
        return None;
    }

    // Convert BGRA -> RGBA and verify the capture isn't an all-zero failed secure-desktop read
    let mut non_zero = false;
    for px in bgra.chunks_exact_mut(4) {
        let b = px[0];
        let g = px[1];
        let r = px[2];
        if (r | g | b) != 0 {
            non_zero = true;
        }
        px[0] = r;
        px[1] = g;
        px[2] = b;
        px[3] = 255;
    }

    if !non_zero && crate::lock_screen::is_host_session_locked() {
        return None;
    }
    Some(bgra)
}

impl ScreenCapturer for DxgiCapturer {
    fn backend_name(&self) -> &'static str {
        "windows-dxgi-duplication"
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        self.entries.iter().map(|e| e.info.clone()).collect()
    }

    fn active_display(&self) -> usize {
        self.active_display
    }

    fn select_display(&mut self, index: usize) -> Result<DisplayInfo, CaptureError> {
        let Some(entry) = self.entries.get(index) else {
            return Err(CaptureError::NoDisplay(format!(
                "DXGI display index {index} out of range"
            )));
        };
        let adapter_idx = entry.adapter_idx;
        let output_idx = entry.output_idx;
        let info = entry.info.clone();

        self.active_display = index;
        self.width = info.width;
        self.height = info.height;
        self.last_frame = vec![0u8; (self.width * self.height * 4) as usize];
        self.invalidate_duplication();

        unsafe {
            let _ = crate::lock_screen::sync_windows_thread_desktop();
            if let Ok((device, context, duplication)) =
                open_duplication(&self.factory, adapter_idx, output_idx)
            {
                self.device = Some(device);
                self.context = Some(context);
                self.duplication = Some(duplication);
            }
            Ok(info)
        }
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        let now_locked = crate::lock_screen::is_host_session_locked();
        if now_locked != self.was_locked {
            self.was_locked = now_locked;
            // Desktop switched between Default and Winlogon: invalidate old DXGI handle so we rebind cleanly.
            self.invalidate_duplication();
            self.last_reopen_attempt = None;
        }

        if self.duplication.is_none() {
            self.try_reopen_duplication();
        }

        let active_info = self.entries[self.active_display].info.clone();

        if self.duplication.is_none() {
            unsafe {
                if let Some(rgba) = try_capture_gdi(&active_info) {
                    self.last_frame = rgba.clone();
                    self.has_real_frame = true;
                    return Ok(CapturedFrame {
                        width: self.width,
                        height: self.height,
                        timestamp_us: CapturedFrame::now_us(),
                        rgba,
                    });
                }
            }
            if now_locked {
                return Err(CaptureError::DesktopLocked);
            }
            return Err(CaptureError::CaptureFailed(
                "DXGI and GDI desktop capture temporarily unavailable".into(),
            ));
        }

        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            let timeout_ms = if self.has_real_frame { 16 } else { 120 };

            let acq = self
                .duplication
                .as_ref()
                .unwrap()
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource);

            match acq {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    if !self.has_real_frame {
                        if let Some(rgba) = try_capture_gdi(&active_info) {
                            self.last_frame = rgba;
                            self.has_real_frame = true;
                        }
                    }
                    return Ok(CapturedFrame {
                        width: self.width,
                        height: self.height,
                        timestamp_us: CapturedFrame::now_us(),
                        rgba: self.last_frame.clone(),
                    });
                }
                Err(e) => {
                    // DXGI_ERROR_ACCESS_LOST / ACCESS_DENIED occurs on lock/unlock or UAC desktop switch.
                    tracing::debug!("DXGI AcquireNextFrame lost access ({e}); scheduling automatic re-open");
                    self.invalidate_duplication();
                    self.last_reopen_attempt = None;
                    if crate::lock_screen::is_host_session_locked() {
                        return Err(CaptureError::DesktopLocked);
                    }
                    return Err(CaptureError::CaptureFailed(format!(
                        "AcquireNextFrame desktop switch: {e}"
                    )));
                }
            }

            let res = match resource {
                Some(r) => r,
                None => {
                    let _ = self.duplication.as_ref().unwrap().ReleaseFrame();
                    return Ok(CapturedFrame {
                        width: self.width,
                        height: self.height,
                        timestamp_us: CapturedFrame::now_us(),
                        rgba: self.last_frame.clone(),
                    });
                }
            };

            // On a freshly opened DXGI output (e.g. right after switching to an idle secondary
            // monitor), the first AcquireNextFrame can return metadata-only with LastPresentTime == 0
            // and an uninitialized/black surface. Seed from GDI instead of locking in a black frame.
            if frame_info.LastPresentTime == 0 && !self.has_real_frame {
                let _ = self.duplication.as_ref().unwrap().ReleaseFrame();
                if let Some(rgba) = try_capture_gdi(&active_info) {
                    self.last_frame = rgba;
                    self.has_real_frame = true;
                }
                return Ok(CapturedFrame {
                    width: self.width,
                    height: self.height,
                    timestamp_us: CapturedFrame::now_us(),
                    rgba: self.last_frame.clone(),
                });
            }

            let texture: ID3D11Texture2D = match res.cast() {
                Ok(t) => t,
                Err(e) => {
                    let _ = self.duplication.as_ref().unwrap().ReleaseFrame();
                    return Err(CaptureError::CaptureFailed(format!("texture cast: {e}")));
                }
            };

            let device = self.device.as_ref().unwrap();
            let context = self.context.as_ref().unwrap();

            if self.staging.is_none() {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                let mut staging = None;
                if let Err(e) = device.CreateTexture2D(&desc, None, Some(&mut staging)) {
                    let _ = self.duplication.as_ref().unwrap().ReleaseFrame();
                    return Err(CaptureError::CaptureFailed(format!("CreateTexture2D: {e}")));
                }
                self.staging = staging;
            }

            let staging = self.staging.as_ref().unwrap();
            let mut staging_desc = D3D11_TEXTURE2D_DESC::default();
            staging.GetDesc(&mut staging_desc);
            context.CopyResource(staging, &texture);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if let Err(e) = context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) {
                let _ = self.duplication.as_ref().unwrap().ReleaseFrame();
                return Err(CaptureError::CaptureFailed(format!("Map staging: {e}")));
            }

            let pitch = mapped.RowPitch as usize;
            let src_ptr = mapped.pData as *const u8;
            let w = self.width as usize;
            let h = self.height as usize;
            let copy_w = w.min(staging_desc.Width as usize).min(pitch / 4);
            let copy_h = h.min(staging_desc.Height as usize);
            self.last_frame.resize(w * h * 4, 0);

            if !src_ptr.is_null() && copy_w > 0 && copy_h > 0 {
                for y in 0..copy_h {
                    let src_row = std::slice::from_raw_parts(src_ptr.add(y * pitch), copy_w * 4);
                    let dst_row = &mut self.last_frame[y * w * 4..y * w * 4 + copy_w * 4];
                    for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                        d[0] = s[2]; // R
                        d[1] = s[1]; // G
                        d[2] = s[0]; // B
                        d[3] = 255; // A
                    }
                }
            }

            context.Unmap(staging, 0);
            let _ = self.duplication.as_ref().unwrap().ReleaseFrame();
            self.has_real_frame = true;

            Ok(CapturedFrame {
                width: self.width,
                height: self.height,
                timestamp_us: CapturedFrame::now_us(),
                rgba: self.last_frame.clone(),
            })
        }
    }
}
