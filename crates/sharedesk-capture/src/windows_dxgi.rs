use sharedesk_proto::DisplayInfo;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

use crate::{CaptureError, CapturedFrame, ScreenCapturer};

/// Hardware GPU screen capturer using Windows DXGI Desktop Duplication API
/// with full multi-monitor enumeration and live monitor switching.
pub struct DxgiCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    adapter: IDXGIAdapter,
    duplication: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    displays: Vec<DisplayInfo>,
    active_display: usize,
    width: u32,
    height: u32,
    last_frame: Vec<u8>,
}

// SAFETY: DxgiCapturer is owned exclusively by a single capture thread.
unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    pub fn new() -> Result<Self, CaptureError> {
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| CaptureError::NoDisplay(format!("D3D11CreateDevice failed: {e}")))?;

            let device =
                device.ok_or_else(|| CaptureError::NoDisplay("null D3D11 device".into()))?;
            let context =
                context.ok_or_else(|| CaptureError::NoDisplay("null D3D11 context".into()))?;

            let dxgi_device: IDXGIDevice = device
                .cast()
                .map_err(|e| CaptureError::NoDisplay(format!("IDXGIDevice cast: {e}")))?;
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| CaptureError::NoDisplay(format!("GetAdapter: {e}")))?;

            let mut displays = Vec::new();
            let mut idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(idx) {
                if let Ok(desc) = output.GetDesc() {
                    let w = ((desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32)
                        & !1;
                    let h = ((desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32)
                        & !1;
                    let name_len = desc
                        .DeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc.DeviceName.len());
                    let name = String::from_utf16_lossy(&desc.DeviceName[..name_len]);
                    if w >= 64 && h >= 64 {
                        displays.push(DisplayInfo {
                            index: displays.len(),
                            name: if name.is_empty() {
                                format!("Display {}", displays.len() + 1)
                            } else {
                                name
                            },
                            width: w,
                            height: h,
                            x: desc.DesktopCoordinates.left,
                            y: desc.DesktopCoordinates.top,
                            is_primary: desc.DesktopCoordinates.left == 0
                                && desc.DesktopCoordinates.top == 0,
                        });
                    }
                }
                idx += 1;
            }

            if displays.is_empty() {
                return Err(CaptureError::NoDisplay("no DXGI outputs found".into()));
            }

            let output = adapter
                .EnumOutputs(0)
                .map_err(|e| CaptureError::NoDisplay(format!("EnumOutputs(0): {e}")))?;
            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| CaptureError::NoDisplay(format!("IDXGIOutput1 cast: {e}")))?;
            let duplication = output1
                .DuplicateOutput(&device)
                .map_err(|e| CaptureError::NoDisplay(format!("DuplicateOutput: {e}")))?;

            let width = displays[0].width;
            let height = displays[0].height;

            Ok(Self {
                device,
                context,
                adapter,
                duplication,
                staging: None,
                displays,
                active_display: 0,
                width,
                height,
                last_frame: vec![0u8; (width * height * 4) as usize],
            })
        }
    }
}

impl ScreenCapturer for DxgiCapturer {
    fn backend_name(&self) -> &'static str {
        "windows-dxgi-duplication"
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
        if index >= self.displays.len() {
            return Err(CaptureError::NoDisplay(format!(
                "DXGI display index {index} out of range"
            )));
        }
        unsafe {
            let output = self
                .adapter
                .EnumOutputs(index as u32)
                .map_err(|e| CaptureError::NoDisplay(format!("EnumOutputs({index}): {e}")))?;
            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| CaptureError::NoDisplay(format!("IDXGIOutput1 cast: {e}")))?;
            let duplication = output1
                .DuplicateOutput(&self.device)
                .map_err(|e| CaptureError::NoDisplay(format!("DuplicateOutput({index}): {e}")))?;
            self.duplication = duplication;
            self.staging = None;
            self.active_display = index;
            self.width = self.displays[index].width;
            self.height = self.displays[index].height;
            self.last_frame = vec![0u8; (self.width * self.height * 4) as usize];
            Ok(self.displays[index].clone())
        }
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;

            match self
                .duplication
                .AcquireNextFrame(16, &mut frame_info, &mut resource)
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

            let res = resource.ok_or_else(|| CaptureError::CaptureFailed("null desktop resource".into()))?;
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
            self.context.CopyResource(staging, &texture);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| CaptureError::CaptureFailed(format!("Map staging: {e}")))?;

            let pitch = mapped.RowPitch as usize;
            let src_ptr = mapped.pData as *const u8;
            let w = self.width as usize;
            let h = self.height as usize;
            self.last_frame.resize(w * h * 4, 0);

            for y in 0..h {
                let src_row = std::slice::from_raw_parts(src_ptr.add(y * pitch), w * 4);
                let dst_row = &mut self.last_frame[y * w * 4..(y + 1) * w * 4];
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    d[0] = s[2]; // R
                    d[1] = s[1]; // G
                    d[2] = s[0]; // B
                    d[3] = 255;  // A
                }
            }

            self.context.Unmap(staging, 0);
            let _ = self.duplication.ReleaseFrame();

            Ok(CapturedFrame {
                width: self.width,
                height: self.height,
                timestamp_us: CapturedFrame::now_us(),
                rgba: self.last_frame.clone(),
            })
        }
    }
}

