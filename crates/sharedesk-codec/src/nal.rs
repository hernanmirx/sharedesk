use sharedesk_proto::VideoCodec;

/// A single NAL unit without its Annex-B start code (`00 00 01` or `00 00 00 01`).
#[derive(Debug, Clone)]
pub struct NalUnit {
    pub data: Vec<u8>,
}

impl NalUnit {
    /// H.264 NAL unit type (lower 5 bits of header byte).
    pub fn h264_type(&self) -> u8 {
        self.data.first().map(|b| b & 0x1f).unwrap_or(0)
    }

    /// True if this H.264 NAL unit is a VCL slice (coded video frame data).
    pub fn is_h264_vcl(&self) -> bool {
        matches!(self.h264_type(), 1..=5)
    }

    /// True if this H.264 VCL slice starts a new frame (`first_mb_in_slice == 0`,
    /// which in Exp-Golomb is encoded as a leading `1` bit => MSB `0x80` set).
    pub fn is_h264_first_slice_of_frame(&self) -> bool {
        self.is_h264_vcl() && self.data.get(1).map(|b| (b & 0x80) != 0).unwrap_or(false)
    }

    /// HEVC NAL unit type (`(header >> 1) & 0x3f`).
    pub fn hevc_type(&self) -> u8 {
        self.data.first().map(|b| (b >> 1) & 0x3f).unwrap_or(0)
    }
}

/// Complete Annex-B Access Unit (one video frame, optionally prefixed with SPS/PPS).
#[derive(Debug, Clone)]
pub struct AccessUnit {
    pub annex_b: Vec<u8>,
    pub is_keyframe: bool,
}

/// Streaming Annex-B parser that splits raw encoder output into frame-aligned Access Units
/// with zero buffering delay beyond the next NAL start code.
pub struct AnnexBAccessUnitAssembler {
    codec: VideoCodec,
    raw_buf: Vec<u8>,
    current_au: Vec<NalUnit>,
    current_has_vcl: bool,
    current_is_keyframe: bool,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
}

impl AnnexBAccessUnitAssembler {
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            raw_buf: Vec::with_capacity(256 * 1024),
            current_au: Vec::new(),
            current_has_vcl: false,
            current_is_keyframe: false,
            cached_sps: None,
            cached_pps: None,
        }
    }

    /// Push raw bytes read from encoder stdout and collect any completed Access Units.
    pub fn push_bytes(&mut self, chunk: &[u8]) -> Vec<AccessUnit> {
        self.raw_buf.extend_from_slice(chunk);
        let mut completed = Vec::new();

        // Extract every complete NAL unit delimited by two start codes.
        while let Some((first_pos, first_len)) = find_start_code(&self.raw_buf, 0) {
            let nal_start = first_pos + first_len;
            let Some((next_pos, _)) = find_start_code(&self.raw_buf, nal_start) else {
                // Keep from first start code onward until more bytes arrive.
                if first_pos > 0 {
                    self.raw_buf.drain(..first_pos);
                }
                break;
            };

            let nal_bytes = self.raw_buf[nal_start..next_pos].to_vec();
            self.raw_buf.drain(..next_pos);

            if !nal_bytes.is_empty() {
                if let Some(au) = self.ingest_nal(NalUnit { data: nal_bytes }) {
                    completed.push(au);
                }
            }
        }

        completed
    }

    /// Flush any remaining buffered NAL unit (e.g. on EOF).
    pub fn flush(&mut self) -> Vec<AccessUnit> {
        let mut out = Vec::new();
        if let Some((pos, len)) = find_start_code(&self.raw_buf, 0) {
            let rem = self.raw_buf[pos + len..].to_vec();
            self.raw_buf.clear();
            if !rem.is_empty() {
                if let Some(au) = self.ingest_nal(NalUnit { data: rem }) {
                    out.push(au);
                }
            }
        }
        if let Some(au) = self.finalize_current_au() {
            out.push(au);
        }
        out
    }

    fn ingest_nal(&mut self, nal: NalUnit) -> Option<AccessUnit> {
        match self.codec {
            VideoCodec::H264 => self.ingest_h264_nal(nal),
            VideoCodec::Hevc => self.ingest_hevc_nal(nal),
            VideoCodec::Av1 => {
                // For AV1 raw OBU streams, emit immediately.
                let mut annex_b = Vec::with_capacity(nal.data.len() + 4);
                annex_b.extend_from_slice(&[0, 0, 0, 1]);
                annex_b.extend_from_slice(&nal.data);
                Some(AccessUnit {
                    annex_b,
                    is_keyframe: true,
                })
            }
        }
    }

    fn ingest_h264_nal(&mut self, nal: NalUnit) -> Option<AccessUnit> {
        let ntype = nal.h264_type();
        let mut emitted = None;

        // Access Unit Delimiter (9), SPS (7), PPS (8), SEI (6) or first slice of a new frame
        // terminates the previous frame if we already collected VCL slice data.
        let starts_new_au = self.current_has_vcl
            && (matches!(ntype, 6 | 7 | 8 | 9) || nal.is_h264_first_slice_of_frame());

        if starts_new_au {
            emitted = self.finalize_current_au();
        }

        match ntype {
            7 => self.cached_sps = Some(nal.data.clone()),
            8 => self.cached_pps = Some(nal.data.clone()),
            5 => {
                self.current_has_vcl = true;
                self.current_is_keyframe = true;
            }
            1..=4 => {
                self.current_has_vcl = true;
            }
            _ => {}
        }

        // Skip AUD (9) in RTP payload to save bytes, keep all parameter sets & slices.
        if ntype != 9 {
            self.current_au.push(nal);
        }

        emitted
    }

    fn ingest_hevc_nal(&mut self, nal: NalUnit) -> Option<AccessUnit> {
        let ntype = nal.hevc_type();
        let mut emitted = None;
        let is_vcl = ntype <= 31;
        let is_idr = matches!(ntype, 16..=21);
        let starts_new_au = self.current_has_vcl && (matches!(ntype, 32..=35) || is_vcl);

        if starts_new_au {
            emitted = self.finalize_current_au();
        }
        if is_vcl {
            self.current_has_vcl = true;
        }
        if is_idr {
            self.current_is_keyframe = true;
        }
        if ntype != 35 {
            self.current_au.push(nal);
        }
        emitted
    }

    fn finalize_current_au(&mut self) -> Option<AccessUnit> {
        if !self.current_has_vcl || self.current_au.is_empty() {
            return None;
        }
        let nals = std::mem::take(&mut self.current_au);
        let is_keyframe = self.current_is_keyframe;
        self.current_has_vcl = false;
        self.current_is_keyframe = false;

        let mut annex_b = Vec::new();
        if self.codec == VideoCodec::H264 && is_keyframe {
            let has_sps = nals.iter().any(|n| n.h264_type() == 7);
            let has_pps = nals.iter().any(|n| n.h264_type() == 8);
            if !has_sps {
                if let Some(sps) = &self.cached_sps {
                    annex_b.extend_from_slice(&[0, 0, 0, 1]);
                    annex_b.extend_from_slice(sps);
                }
            }
            if !has_pps {
                if let Some(pps) = &self.cached_pps {
                    annex_b.extend_from_slice(&[0, 0, 0, 1]);
                    annex_b.extend_from_slice(pps);
                }
            }
        }

        for nal in nals {
            annex_b.extend_from_slice(&[0, 0, 0, 1]);
            annex_b.extend_from_slice(&nal.data);
        }

        Some(AccessUnit {
            annex_b,
            is_keyframe,
        })
    }
}

/// Find the next Annex-B start code (`00 00 01` or `00 00 00 01`) starting at `offset`.
pub fn find_start_code(buf: &[u8], offset: usize) -> Option<(usize, usize)> {
    if buf.len() < offset + 3 {
        return None;
    }
    let mut i = offset;
    while i + 2 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 {
            if buf[i + 2] == 1 {
                return Some((i, 3));
            }
            if i + 3 < buf.len() && buf[i + 2] == 0 && buf[i + 3] == 1 {
                return Some((i, 4));
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_two_h264_frames_with_cached_sps_pps() {
        let mut assembler = AnnexBAccessUnitAssembler::new(VideoCodec::H264);
        // Frame 1: SPS(7) + PPS(8) + IDR(5, first_mb=0 -> 0x88)
        // Frame 2: non-IDR(1, first_mb=0 -> 0x9a)
        let stream: Vec<u8> = vec![
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, // SPS
            0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0xaa, 0xbb, // IDR
            0, 0, 0, 1, 0x41, 0x9a, 0xcc, 0xdd, // P-frame
        ];
        let mut aus = assembler.push_bytes(&stream);
        aus.extend(assembler.flush());
        assert_eq!(aus.len(), 2);
        assert!(aus[0].is_keyframe);
        assert!(!aus[1].is_keyframe);
    }
}

