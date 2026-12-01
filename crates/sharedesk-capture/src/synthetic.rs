use sharedesk_proto::DisplayInfo;

use crate::{CaptureError, CapturedFrame, ScreenCapturer};

/// Animated synthetic RGBA test-pattern generator exposing 2 virtual monitors
/// for headless benchmarking, multi-monitor switching, and E2E tests.
pub struct SyntheticCapturer {
    width: u32,
    height: u32,
    active_display: usize,
    frame_index: u64,
    buffer: Vec<u8>,
}

impl SyntheticCapturer {
    pub fn new(width: u32, height: u32) -> Self {
        let w = (width.max(64)) & !1; // Ensure even dimensions for YUV420P
        let h = (height.max(64)) & !1;
        Self {
            width: w,
            height: h,
            active_display: 0,
            frame_index: 0,
            buffer: vec![0u8; (w * h * 4) as usize],
        }
    }
}

impl ScreenCapturer for SyntheticCapturer {
    fn backend_name(&self) -> &'static str {
        "synthetic-test-pattern"
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        vec![
            DisplayInfo {
                index: 0,
                name: "Virtual Monitor 1".into(),
                width: self.width,
                height: self.height,
                x: 0,
                y: 0,
                is_primary: true,
            },
            DisplayInfo {
                index: 1,
                name: "Virtual Monitor 2".into(),
                width: self.width,
                height: self.height,
                x: self.width as i32,
                y: 0,
                is_primary: false,
            },
        ]
    }

    fn active_display(&self) -> usize {
        self.active_display
    }

    fn select_display(&mut self, index: usize) -> Result<DisplayInfo, CaptureError> {
        let list = self.displays();
        let found = list
            .into_iter()
            .find(|d| d.index == index)
            .ok_or_else(|| CaptureError::NoDisplay(format!("display index {index} out of range")))?;
        self.active_display = index;
        Ok(found)
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        let w = self.width as usize;
        let h = self.height as usize;
        let t = self.frame_index as usize;
        let bar_x = (t * 8) % w.max(1);
        let bar_w = (w / 12).max(16);
        let is_secondary = self.active_display == 1;

        for y in 0..h {
            let row_offset = y * w * 4;
            let grad_g = ((y * 255) / h.max(1)) as u8;
            for x in 0..w {
                let idx = row_offset + x * 4;
                let in_bar = (x >= bar_x && x < bar_x + bar_w)
                    || (bar_x + bar_w > w && x < (bar_x + bar_w) - w);
                if in_bar {
                    if is_secondary {
                        self.buffer[idx] = 66;
                        self.buffer[idx + 1] = 165;
                        self.buffer[idx + 2] = 245;
                    } else {
                        self.buffer[idx] = 46;
                        self.buffer[idx + 1] = 204;
                        self.buffer[idx + 2] = 113;
                    }
                    self.buffer[idx + 3] = 255;
                } else {
                    let grad_r = ((x * 180) / w.max(1)) as u8;
                    let checker = (((x / 32) + (y / 32)) % 2 == 0) as u8 * 20;
                    self.buffer[idx] = if is_secondary {
                        36u8.saturating_add(checker)
                    } else {
                        grad_r.saturating_add(checker)
                    };
                    self.buffer[idx + 1] = (grad_g / 3).saturating_add(checker);
                    self.buffer[idx + 2] = if is_secondary {
                        grad_r.saturating_add(checker)
                    } else {
                        48u8.saturating_add(checker)
                    };
                    self.buffer[idx + 3] = 255;
                }
            }
        }

        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(CapturedFrame {
            width: self.width,
            height: self.height,
            timestamp_us: CapturedFrame::now_us(),
            rgba: self.buffer.clone(),
        })
    }
}

