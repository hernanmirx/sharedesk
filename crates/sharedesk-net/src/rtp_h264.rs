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
    }
}

