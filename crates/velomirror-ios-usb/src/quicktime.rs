use bytes::Bytes;
use std::time::Instant;
use velomirror_core::nal::{avcc_packet_to_annex_b, h264_contains_idr, parse_avcc_config};
use velomirror_core::{CoreError, EncodedPacket, VideoCodec};

/// QuickTime / CoreMediaIO USB bulk framing packet kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickTimePacketKind {
    /// USB keep-alive ping (`ping`).
    Ping,
    /// Synchronous control handshake (`sync`).
    Sync,
    /// Asynchronous media sample buffer (`asyn` / `sbuf`).
    AsyncSampleBuffer,
    /// Unknown fourcc packet type.
    Unknown([u8; 4]),
}

/// Parsed QuickTime USB bulk frame envelope.
#[derive(Debug, Clone)]
pub struct QtUsbFrame<'a> {
    pub kind: QuickTimePacketKind,
    pub payload: &'a [u8],
}

/// Parses a length-prefixed QuickTime USB bulk packet (`[len: u32 LE][magic: 4B][payload...]`).
pub fn parse_qt_usb_packet(raw: &[u8]) -> Result<QtUsbFrame<'_>, CoreError> {
    if raw.len() < 8 {
        return Err(CoreError::InvalidBitstream(
            "QuickTime USB packet shorter than 8 bytes".into(),
        ));
    }
    let declared_len = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if declared_len < 8 || declared_len > raw.len() {
        return Err(CoreError::InvalidBitstream(format!(
            "QuickTime USB declared length {declared_len} invalid for {}B buffer",
            raw.len()
        )));
    }

    let magic = [raw[4], raw[5], raw[6], raw[7]];
    let kind = match &magic {
        b"ping" => QuickTimePacketKind::Ping,
        b"sync" => QuickTimePacketKind::Sync,
        b"asyn" | b"sbuf" => QuickTimePacketKind::AsyncSampleBuffer,
        _ => QuickTimePacketKind::Unknown(magic),
    };

    Ok(QtUsbFrame {
        kind,
        payload: &raw[8..declared_len],
    })
}

/// Stateful demuxer converting iOS QuickTime USB `CMSampleBuffer` (`avcC` + `sdat`) payloads
/// into Annex-B H.264 `EncodedPacket`s for `velomirror-video`.
#[derive(Debug)]
pub struct QuickTimeUsbDemuxer {
    nal_length_size: usize,
    pts_counter_us: u64,
}

impl Default for QuickTimeUsbDemuxer {
    fn default() -> Self {
        Self {
            nal_length_size: 4,
            pts_counter_us: 0,
        }
    }
}

impl QuickTimeUsbDemuxer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Processes an extracted `avcC` configuration atom and emits an Annex-B config packet.
    pub fn feed_avcc_config(&mut self, avcc: &[u8]) -> Result<EncodedPacket, CoreError> {
        let parsed = parse_avcc_config(avcc)?;
        self.nal_length_size = parsed.nal_length_size;
        Ok(EncodedPacket {
            codec: VideoCodec::H264,
            pts_us: self.pts_counter_us,
            is_config: true,
            is_keyframe: false,
            data: Bytes::from(parsed.annex_b_sps_pps),
            received_at: Instant::now(),
        })
    }

    /// Processes an `sdat` length-prefixed AVCC sample buffer payload and emits an Annex-B video packet.
    pub fn feed_sample_data(
        &mut self,
        sdat: &[u8],
        pts_us: Option<u64>,
    ) -> Result<EncodedPacket, CoreError> {
        let annex_b = avcc_packet_to_annex_b(sdat, self.nal_length_size)?;
        let is_keyframe = h264_contains_idr(&annex_b);
        let pts = match pts_us {
            Some(p) => {
                self.pts_counter_us = p;
                p
            }
            None => {
                self.pts_counter_us += 16_666;
                self.pts_counter_us
            }
        };

        Ok(EncodedPacket {
            codec: VideoCodec::H264,
            pts_us: pts,
            is_config: false,
            is_keyframe,
            data: Bytes::from(annex_b),
            received_at: Instant::now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velomirror_core::nal::split_annex_b_nals;

    #[test]
    fn parses_qt_usb_envelope_and_demuxes_h264_sample() {
        let mut qt_raw = Vec::new();
        let body = b"sample_payload";
        qt_raw.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
        qt_raw.extend_from_slice(b"asyn");
        qt_raw.extend_from_slice(body);

        let frame = parse_qt_usb_packet(&qt_raw).expect("valid qt packet");
        assert_eq!(frame.kind, QuickTimePacketKind::AsyncSampleBuffer);
        assert_eq!(frame.payload, body);

        let mut demux = QuickTimeUsbDemuxer::new();
        let mut sdat = Vec::new();
        sdat.extend_from_slice(&4u32.to_be_bytes());
        sdat.extend_from_slice(&[0x65, 0x88, 0x84, 0x21]); // IDR slice

        let pkt = demux.feed_sample_data(&sdat, Some(33_333)).expect("demux ok");
        assert!(pkt.is_keyframe);
        assert_eq!(pkt.pts_us, 33_333);
        let nals = split_annex_b_nals(&pkt.data);
        assert_eq!(nals.len(), 1);
        assert_eq!(nals[0], &[0x65, 0x88, 0x84, 0x21]);
    }
}
