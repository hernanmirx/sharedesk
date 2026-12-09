/// RFC 6184 H.264 RTP Depacketizer converting RTP payloads (Single NAL, STAP-A, FU-A)
/// back into Annex-B Access Units ready for low-latency decoding.
pub struct H264RtpDepacketizer {
    current_au: Vec<u8>,
    fu_buffer: Vec<u8>,
    in_fu: bool,
    last_timestamp: Option<u32>,
}

impl Default for H264RtpDepacketizer {
    fn default() -> Self {
        Self::new()
    }
}

impl H264RtpDepacketizer {
    pub fn new() -> Self {
        Self {
            current_au: Vec::with_capacity(256 * 1024),
            fu_buffer: Vec::with_capacity(128 * 1024),
            in_fu: false,
            last_timestamp: None,
        }
    }

    /// Clear any partially assembled NAL/FU-A state (used on display switch or decoder reset).
    pub fn reset(&mut self) {
        self.current_au.clear();
        self.fu_buffer.clear();
        self.in_fu = false;
        self.last_timestamp = None;
    }

    /// Push one RTP packet payload + header metadata.
    /// Returns `Some(annex_b_frame)` whenever a complete Access Unit finishes.
    pub fn push_rtp(
        &mut self,
        payload: &[u8],
        rtp_timestamp: u32,
        marker: bool,
    ) -> Option<Vec<u8>> {
        if payload.is_empty() {
            return None;
        }

        let mut completed = None;
        if let Some(prev_ts) = self.last_timestamp {
            if prev_ts != rtp_timestamp && !self.current_au.is_empty() {
                completed = Some(std::mem::take(&mut self.current_au));
                self.fu_buffer.clear();
                self.in_fu = false;
            }
        }
        self.last_timestamp = Some(rtp_timestamp);

        let nal_type = payload[0] & 0x1f;
        match nal_type {
            // Single NAL unit packet
            1..=23 => {
                self.in_fu = false;
                self.fu_buffer.clear();
                self.current_au.extend_from_slice(&[0, 0, 0, 1]);
                self.current_au.extend_from_slice(payload);
            }
            // STAP-A (Single-time aggregation packet)
            24 => {
                self.in_fu = false;
                self.fu_buffer.clear();
                let mut offset = 1;
                while offset + 2 <= payload.len() {
                    let nal_size =
                        u16::from_be_bytes([payload[offset], payload[offset + 1]]) as usize;
                    offset += 2;
                    if offset + nal_size > payload.len() {
                        break;
                    }
                    self.current_au.extend_from_slice(&[0, 0, 0, 1]);
                    self.current_au
                        .extend_from_slice(&payload[offset..offset + nal_size]);
                    offset += nal_size;
                }
            }
            // FU-A (Fragmentation unit)
            28 => {
                if payload.len() < 2 {
                    return completed;
                }
                let fu_indicator = payload[0];
                let fu_header = payload[1];
                let start = (fu_header & 0x80) != 0;
                let end = (fu_header & 0x40) != 0;
                let orig_nal_header = (fu_indicator & 0xe0) | (fu_header & 0x1f);

                if start {
                    self.fu_buffer.clear();
                    self.fu_buffer.extend_from_slice(&[0, 0, 0, 1]);
                    self.fu_buffer.push(orig_nal_header);
                    self.fu_buffer.extend_from_slice(&payload[2..]);
                    self.in_fu = true;
                } else if self.in_fu {
                    self.fu_buffer.extend_from_slice(&payload[2..]);
                }

                if end && self.in_fu {
                    self.current_au.extend_from_slice(&self.fu_buffer);
                    self.fu_buffer.clear();
                    self.in_fu = false;
                }
            }
            _ => {}
        }

        if marker && !self.current_au.is_empty() {
            let au = std::mem::take(&mut self.current_au);
            // If a timestamp transition already produced an AU, prefer returning the newest complete frame
            return Some(au);
        }

        completed
    }
}

/// Iterate over raw NAL units (excluding Annex-B start codes) in an Annex-B Access Unit.
fn iter_annex_b_nals(annex_b: &[u8]) -> Vec<&[u8]> {
    let mut positions = Vec::new();
    let mut i = 0;
    while i + 3 <= annex_b.len() {
        if annex_b[i] == 0 && annex_b[i + 1] == 0 {
            if annex_b[i + 2] == 1 {
                positions.push((i, 3usize));
                i += 3;
                continue;
            } else if i + 4 <= annex_b.len() && annex_b[i + 2] == 0 && annex_b[i + 3] == 1 {
                positions.push((i, 4usize));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut out = Vec::with_capacity(positions.len());
    for (idx, &(pos, sc_len)) in positions.iter().enumerate() {
        let start = pos + sc_len;
        let end = positions
            .get(idx + 1)
            .map(|&(next_pos, _)| next_pos)
            .unwrap_or(annex_b.len());
        if start < end {
            out.push(&annex_b[start..end]);
        }
    }
    out
}

/// Returns true if an Annex-B H.264 Access Unit contains an IDR keyframe slice (NAL type 5).
pub fn annex_b_contains_idr(annex_b: &[u8]) -> bool {
    iter_annex_b_nals(annex_b)
        .into_iter()
        .any(|nal| !nal.is_empty() && (nal[0] & 0x1f) == 5)
}

/// Returns true if an Annex-B H.264 Access Unit already contains both SPS (7) and PPS (8).
pub fn annex_b_has_sps_pps(annex_b: &[u8]) -> bool {
    let mut has_sps = false;
    let mut has_pps = false;
    for nal in iter_annex_b_nals(annex_b) {
        if nal.is_empty() {
            continue;
        }
        match nal[0] & 0x1f {
            7 => has_sps = true,
            8 => has_pps = true,
            _ => {}
        }
    }
    has_sps && has_pps
}

/// Extract the latest SPS (type 7) and PPS (type 8) NAL units prefixed with 4-byte Annex-B start codes.
pub fn extract_sps_pps(annex_b: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let mut sps = None;
    let mut pps = None;
    for nal in iter_annex_b_nals(annex_b) {
        if nal.is_empty() {
            continue;
        }
        match nal[0] & 0x1f {
            7 => {
                let mut v = Vec::with_capacity(4 + nal.len());
                v.extend_from_slice(&[0, 0, 0, 1]);
                v.extend_from_slice(nal);
                sps = Some(v);
            }
            8 => {
                let mut v = Vec::with_capacity(4 + nal.len());
                v.extend_from_slice(&[0, 0, 0, 1]);
                v.extend_from_slice(nal);
                pps = Some(v);
            }
            _ => {}
        }
    }
    (sps, pps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reassembles_stap_a_and_fu_a() {
        let mut depkt = H264RtpDepacketizer::new();

        // STAP-A containing SPS (4 bytes) + PPS (3 bytes)
        let stap_a = vec![
            24, // STAP-A
            0, 4, 0x67, 0x42, 0x00, 0x1f, // SPS
            0, 3, 0x68, 0xce, 0x38, // PPS
        ];
        assert!(depkt.push_rtp(&stap_a, 9000, false).is_none());

        // FU-A start + end for IDR (nal header 0x65 => F/NRI=0x60, type=5)
        let fu_start = vec![0x60 | 28, 0x80 | 5, 0xaa, 0xbb];
        let fu_end = vec![0x60 | 28, 0x40 | 5, 0xcc, 0xdd];
        assert!(depkt.push_rtp(&fu_start, 9000, false).is_none());
        let au = depkt.push_rtp(&fu_end, 9000, true).expect("complete AU");

        let expected: Vec<u8> = vec![
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f,
            0, 0, 0, 1, 0x68, 0xce, 0x38,
            0, 0, 0, 1, 0x65, 0xaa, 0xbb, 0xcc, 0xdd,
        ];
        assert_eq!(au, expected);
        assert!(annex_b_contains_idr(&au));
        assert!(annex_b_has_sps_pps(&au));
        let (sps, pps) = extract_sps_pps(&au);
        assert_eq!(sps.unwrap(), vec![0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f]);
        assert_eq!(pps.unwrap(), vec![0, 0, 0, 1, 0x68, 0xce, 0x38]);

        // Non-IDR P-frame check & reset
        let p_frame = vec![0, 0, 0, 1, 0x41, 0x9a, 0x01];
        assert!(!annex_b_contains_idr(&p_frame));
        assert!(!annex_b_has_sps_pps(&p_frame));
        depkt.reset();
        assert!(depkt.push_rtp(&fu_end, 9001, true).is_none());
    }
}

