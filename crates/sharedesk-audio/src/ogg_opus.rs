/// Pure-Rust RFC 3533 Ogg page extractor & muxer for wrapping/unwrapping raw Opus packets
/// sent over WebRTC RTP (`audio/opus`).

const OGG_CAPTURE: &[u8; 4] = b"OggS";

/// Compute RFC 3533 Ogg CRC-32 (polynomial 0x04C11DB7, MSB-first, init 0, no final XOR).
pub fn ogg_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0;
    for &byte in data {
        crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Streaming extractor that parses Ogg/Opus bytes from FFmpeg and yields raw Opus packets
/// (skipping the `OpusHead` and `OpusTags` identification headers).
pub struct OggOpusExtractor {
    buf: Vec<u8>,
    pending_packet: Vec<u8>,
}

impl Default for OggOpusExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl OggOpusExtractor {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(16 * 1024),
            pending_packet: Vec::with_capacity(2048),
        }
    }

    pub fn push_bytes(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(chunk);
        let mut packets = Vec::new();

        loop {
            // Find OggS capture pattern
            let Some(pos) = self.buf.windows(4).position(|w| w == OGG_CAPTURE) else {
                if self.buf.len() > 3 {
                    let keep = self.buf.len() - 3;
                    self.buf.drain(..keep);
                }
                break;
            };
            if pos > 0 {
                self.buf.drain(..pos);
            }

            // Need at least 27-byte fixed Ogg page header
            if self.buf.len() < 27 {
                break;
            }

            let num_segments = self.buf[26] as usize;
            let header_len = 27 + num_segments;
            if self.buf.len() < header_len {
                break;
            }

            let payload_len: usize = self.buf[27..header_len].iter().map(|&b| b as usize).sum();
            let page_len = header_len + payload_len;
            if self.buf.len() < page_len {
                break;
            }

            let header_type = self.buf[5];
            let is_continuation = (header_type & 0x01) != 0;
            if !is_continuation {
                self.pending_packet.clear();
            }

            let lacing: Vec<u8> = self.buf[27..header_len].to_vec();
            let mut cursor = header_len;

            for seg_len in lacing {
                let len = seg_len as usize;
                self.pending_packet
                    .extend_from_slice(&self.buf[cursor..cursor + len]);
                cursor += len;

                if seg_len < 255 {
                    let pkt = std::mem::take(&mut self.pending_packet);
                    if !pkt.is_empty()
                        && !pkt.starts_with(b"OpusHead")
                        && !pkt.starts_with(b"OpusTags")
                    {
                        packets.push(pkt);
                    }
                }
            }

            self.buf.drain(..page_len);
        }

        packets
    }
}

/// Minimal Ogg/Opus muxer wrapping raw WebRTC Opus packets into valid Ogg pages
/// so FFmpeg's low-delay Opus decoder can decode them immediately.
pub struct OggOpusMuxer {
    serial: u32,
    page_seq: u32,
    granule_pos: u64,
    headers_emitted: bool,
}

impl Default for OggOpusMuxer {
    fn default() -> Self {
        Self::new()
    }
}

impl OggOpusMuxer {
    pub fn new() -> Self {
        Self {
            serial: 0x5344_4F50, // "SDOP"
            page_seq: 0,
            granule_pos: 0,
            headers_emitted: false,
        }
    }

    /// Build the mandatory `OpusHead` + `OpusTags` Ogg preamble once.
    pub fn build_headers(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        // RFC 7845 OpusHead (48 kHz, 2 channels, pre-skip 312 samples)
        let mut opus_head = Vec::with_capacity(19);
        opus_head.extend_from_slice(b"OpusHead");
        opus_head.push(1); // version
        opus_head.push(2); // channels
        opus_head.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
        opus_head.extend_from_slice(&48_000u32.to_le_bytes()); // input sample rate
        opus_head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        opus_head.push(0); // channel mapping family 0

        out.extend_from_slice(&self.make_page(0x02, 0, &opus_head));

        // RFC 7845 OpusTags
        let vendor = b"ShareDesk";
        let mut opus_tags = Vec::new();
        opus_tags.extend_from_slice(b"OpusTags");
        opus_tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        opus_tags.extend_from_slice(vendor);
        opus_tags.extend_from_slice(&0u32.to_le_bytes()); // 0 user comments

        out.extend_from_slice(&self.make_page(0x00, 0, &opus_tags));
        self.headers_emitted = true;
        out
    }

    /// Wrap one raw 20 ms Opus packet into an Ogg page (prepends headers on first call).
    pub fn wrap_packet(&mut self, opus_packet: &[u8], samples_48k: u64) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.headers_emitted {
            out.extend_from_slice(&self.build_headers());
        }
        self.granule_pos = self.granule_pos.saturating_add(samples_48k);
        out.extend_from_slice(&self.make_page(0x00, self.granule_pos, opus_packet));
        out
    }

    fn make_page(&mut self, header_type: u8, granule: u64, payload: &[u8]) -> Vec<u8> {
        let mut segments = Vec::new();
        let mut rem = payload.len();
        while rem >= 255 {
            segments.push(255u8);
            rem -= 255;
        }
        segments.push(rem as u8);

        let mut page = Vec::with_capacity(27 + segments.len() + payload.len());
        page.extend_from_slice(OGG_CAPTURE);
        page.push(0); // stream_structure_version
        page.push(header_type);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&self.serial.to_le_bytes());
        page.extend_from_slice(&self.page_seq.to_le_bytes());
        page.extend_from_slice(&0u32.to_le_bytes()); // CRC placeholder
        page.push(segments.len() as u8);
        page.extend_from_slice(&segments);
        page.extend_from_slice(payload);

        let crc = ogg_crc32(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        self.page_seq = self.page_seq.wrapping_add(1);
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ogg_mux_and_extract_roundtrip() {
        let mut muxer = OggOpusMuxer::new();
        let mut extractor = OggOpusExtractor::new();

        let p1 = vec![0xFC, 0x01, 0x02, 0x03, 0x04];
        let p2 = vec![0xFC; 300]; // spans > 255 bytes (2 Ogg lacing segments)

        let bytes1 = muxer.wrap_packet(&p1, 960);
        let bytes2 = muxer.wrap_packet(&p2, 960);

        let mut extracted = extractor.push_bytes(&bytes1);
        extracted.extend(extractor.push_bytes(&bytes2));

        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0], p1);
        assert_eq!(extracted[1], p2);
    }
}

