use sharedesk_proto::DisplayInfo;
use windows::core::Interface;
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

use crate::{CaptureError, CapturedFrame, ScreenCapturer};

struct DxgiOutputEntry {
    adapter_idx: u32,
    output_idx: u32,
    info: DisplayInfo,
}

/// Hardware GPU screen capturer using Windows DXGI Desktop Duplication API
/// with full multi-adapter / multi-monitor enumeration and live monitor switching.
pub struct DxgiCapturer {
    factory: IDXGIFactory1,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    entries: Vec<DxgiOutputEntry>,
    active_display: usize,
    width: u32,
    height: u32,
    last_frame: Vec<u8>,
    has_real_frame: bool,
}

// SAFETY: DxgiCapturer is owned exclusively by a single capture thread.
unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    pub fn new() -> Result<Self, CaptureError> {
        unsafe {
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
                    if let Ok(res) = open_duplication(&factory, entry.adapter_idx, entry.output_idx) {
                        active_idx = i;
                        opened = Ok(res);
                        break;
                    }
                }
            }
            let (device, context, duplication) = opened?;

            let width = entries[active_idx].info.width;
            let height = entries[active_idx].info.height;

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
                last_frame: vec![0u8; (width * height * 4) as usize],
                has_real_frame: false,
            })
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

        unsafe {
            let (device, context, duplication) =
                open_duplication(&self.factory, adapter_idx, output_idx)?;
            self.device = device;
            self.context = context;
            self.duplication = duplication;
            self.staging = None;
            self.active_display = index;
            self.width = info.width;
            self.height = info.height;
            self.last_frame = vec![0u8; (self.width * self.height * 4) as usize];
            self.has_real_frame = false;
            Ok(info)
        }
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            let timeout_ms = if self.has_real_frame { 16 } else { 250 };

            match self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
            {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return Ok(CapturedFrame {
                        width: self.width,
                        height: self.height,
                        timestamp_us: CapturedFrame::now_us(),
                        rgba: self.last_frame.clone(),
                    });
                }
                Err(e) => {
                    return Err(CaptureError::CaptureFailed(format!(
                        "AcquireNextFrame failed: {e}"
                    )));
                }
            }

            let res = resource
                .ok_or_else(|| CaptureError::CaptureFailed("null desktop resource".into()))?;
            let texture: ID3D11Texture2D = res
                .cast()
                .map_err(|e| CaptureError::CaptureFailed(format!("texture cast: {e}")))?;

            if self.staging.is_none() {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                let mut staging = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut staging))
                    .map_err(|e| CaptureError::CaptureFailed(format!("CreateTexture2D: {e}")))?;
                self.staging = staging;
            }

            let staging = self.staging.as_ref().unwrap();
            let mut staging_desc = D3D11_TEXTURE2D_DESC::default();
            staging.GetDesc(&mut staging_desc);
            self.context.CopyResource(staging, &texture);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| CaptureError::CaptureFailed(format!("Map staging: {e}")))?;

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
                        d[3] = 255;  // A
                    }
                }
            }

            self.context.Unmap(staging, 0);
            let _ = self.duplication.ReleaseFrame();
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
