use crate::crypto::{MirrorStreamDecryptor, MirrorStreamKeyMaterial};
use crate::rtsp::AirPlayEventLog;
use crate::AirPlayError;
use bytes::Bytes;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use velomirror_core::nal::{
    avcc_packet_to_annex_b, h264_contains_idr, parse_avcc_config,
};
use velomirror_core::{EncodedPacket, VideoCodec};

/// AirPlay mirroring video stream packet types (header byte 4).
///
/// Note: byte 5 carries sub-flags (for example `0x00 0x10` = IDR keyframe, `0x00 0x00` = non-IDR frame),
/// so matching MUST inspect byte 4 only — skipping `0x00 0x10` desynchronizes the continuous AES-128-CTR stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AirPlayPayloadType {
    /// Length-prefixed AVCC H.264/HEVC video access unit (AES-128-CTR encrypted).
    VideoFrame,
    /// `AVCDecoderConfigurationRecord` (SPS/PPS + NAL length size, unencrypted).
    CodecConfig,
    /// Keep-alive heartbeat packet (empty payload).
    Heartbeat,
    /// Streaming info / performance report plist.
    StreamingInfo,
    Unknown(u8),
}

impl From<u8> for AirPlayPayloadType {
    fn from(v: u8) -> Self {
        match v {
            0x00 => Self::VideoFrame,
            0x01 => Self::CodecConfig,
            0x02 => Self::Heartbeat,
            0x05 => Self::StreamingInfo,
            other => Self::Unknown(other),
        }
    }
}

/// Parsed 128-byte AirPlay Screen Mirroring TCP packet header (port 7100).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AirPlayMirrorHeader {
    pub payload_size: u32,
    pub payload_type: AirPlayPayloadType,
    pub payload_flags: u8,
    pub payload_option: u16,
    pub ntp_timestamp: u64,
    pub width_source: f32,
    pub height_source: f32,
    pub width: f32,
    pub height: f32,
}

/// Parses the fixed 128-byte little-endian AirPlay mirroring stream header.
pub fn parse_mirror_packet_header(buf: &[u8; 128]) -> AirPlayMirrorHeader {
    let payload_size = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let payload_type = AirPlayPayloadType::from(buf[4]);
    let payload_flags = buf[5];
    let payload_option = u16::from_le_bytes([buf[6], buf[7]]);
    let ntp_timestamp = u64::from_le_bytes([
        buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
    ]);
    let width_source = f32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
    let height_source = f32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
    let width = f32::from_le_bytes([buf[56], buf[57], buf[58], buf[59]]);
    let height = f32::from_le_bytes([buf[60], buf[61], buf[62], buf[63]]);

    AirPlayMirrorHeader {
        payload_size,
        payload_type,
        payload_flags,
        payload_option,
        ntp_timestamp,
        width_source,
        height_source,
        width,
        height,
    }
}

/// Spawns the AirPlay Screen Mirroring TCP video stream listener (default port 7100).
///
/// Reads the latest FairPlay + ECDH + `streamConnectionID` decryption key material prepared
/// by RTSP `SETUP 2` whenever an iPhone/iPad connects to stream video frames.
pub fn spawn_mirror_stream_listener(
    port: u16,
    shared_key: Arc<Mutex<Option<MirrorStreamKeyMaterial>>>,
    event_log: AirPlayEventLog,
    packet_tx: mpsc::Sender<EncodedPacket>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<Result<(), AirPlayError>> {
    tokio::spawn(async move {
        let listener = TcpListener::bind(("0.0.0.0", port)).await?;
        info!("AirPlay mirroring video listener bound on 0.0.0.0:{port}");

        while !stop.load(Ordering::Relaxed) {
            tokio::select! {
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, peer)) => {
                            let _ = stream.set_nodelay(true);
                            let decryptor = shared_key
                                .lock()
                                .ok()
                                .and_then(|g| *g)
                                .map(|km| {
                                    MirrorStreamDecryptor::from_stream_connection(
                                        &km.eaeskey,
                                        km.stream_connection_id,
                                    )
                                });
                            event_log.push(format!(
                                "Video stream connected from {peer} (AES-CTR: {})",
                                if decryptor.is_some() { "active" } else { "unencrypted" }
                            ));
                            info!("iOS AirPlay mirroring stream connected from {peer}");

                            let tx = packet_tx.clone();
                            let log_c = event_log.clone();
                            let stop_clone = stop.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_mirror_connection(stream, decryptor, log_c.clone(), tx, stop_clone).await {
                                    debug!("AirPlay mirroring stream from {peer} ended: {err}");
                                    log_c.push(format!("Video stream ended: {err}"));
                                }
                            });
                        }
                        Err(err) => {
                            warn!("AirPlay mirror accept error: {err}");
                        }
                    }
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {}
            }
        }
        Ok(())
    })
}

/// Reads AirPlay 128-byte framed AVCC packets from a connected iOS sender and emits
/// Annex-B `EncodedPacket`s to the shared video decoder pipeline.
pub async fn handle_mirror_connection(
    mut stream: TcpStream,
    mut decryptor: Option<MirrorStreamDecryptor>,
    event_log: AirPlayEventLog,
    packet_tx: mpsc::Sender<EncodedPacket>,
    stop: Arc<AtomicBool>,
) -> Result<(), AirPlayError> {
    let mut header_buf = [0u8; 128];
    let mut nal_length_size = 4usize;
    let mut pending_sps_pps: Option<Vec<u8>> = None;
    let mut frame_count: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        stream.read_exact(&mut header_buf).await?;
        let hdr = parse_mirror_packet_header(&header_buf);

        if hdr.payload_size > 32 * 1024 * 1024 {
            return Err(AirPlayError::Rtsp(format!(
                "AirPlay mirroring payload too large: {}",
                hdr.payload_size
            )));
        }

        let mut payload = vec![0u8; hdr.payload_size as usize];
        if !payload.is_empty() {
            stream.read_exact(&mut payload).await?;
        }

        match hdr.payload_type {
            AirPlayPayloadType::CodecConfig => {
                if payload.is_empty() {
                    continue;
                }
                let parsed = parse_avcc_config(&payload)?;
                nal_length_size = parsed.nal_length_size;
                let msg = format!(
                    "iOS video config: {}x{} (NAL prefix {}B)",
                    hdr.width_source as u32, hdr.height_source as u32, nal_length_size
                );
                info!("{msg}");
                event_log.push(msg);

                pending_sps_pps = Some(parsed.annex_b_sps_pps.clone());

                let pkt = EncodedPacket {
                    codec: VideoCodec::H264,
                    pts_us: ntp_to_micros(hdr.ntp_timestamp),
                    is_config: true,
                    is_keyframe: false,
                    data: Bytes::from(parsed.annex_b_sps_pps),
                    received_at: Instant::now(),
                };
                if packet_tx.send(pkt).await.is_err() {
                    break;
                }
            }
            AirPlayPayloadType::VideoFrame => {
                if payload.is_empty() {
                    continue;
                }
                if let Some(dec) = decryptor.as_mut() {
                    dec.decrypt_in_place(&mut payload);
                }
                let mut annex_b = match avcc_packet_to_annex_b(&payload, nal_length_size) {
                    Ok(buf) => buf,
                    Err(err) => {
                        warn!("AirPlay AVCC parse warning (frame #{frame_count}): {err}");
                        if frame_count < 3 {
                            event_log.push(format!("Decryption/AVCC parse error: {err}"));
                        }
                        continue;
                    }
                };
                let is_keyframe = hdr.payload_flags == 0x10 || h264_contains_idr(&annex_b);

                // Prepend pending SPS+PPS onto the immediately following IDR frame so decoders initialize atomically.
                if let Some(sps_pps) = pending_sps_pps.take() {
                    let mut combined = Vec::with_capacity(sps_pps.len() + annex_b.len());
                    combined.extend_from_slice(&sps_pps);
                    combined.extend_from_slice(&annex_b);
                    annex_b = combined;
                }

                frame_count += 1;
                if frame_count == 1 {
                    event_log.push(format!(
                        "First iOS video frame decrypted ({}B, keyframe={is_keyframe}) -> GPU!",
                        annex_b.len()
                    ));
                }

                let pkt = EncodedPacket {
                    codec: VideoCodec::H264,
                    pts_us: ntp_to_micros(hdr.ntp_timestamp),
                    is_config: false,
                    is_keyframe,
                    data: Bytes::from(annex_b),
                    received_at: Instant::now(),
                };
                if packet_tx.send(pkt).await.is_err() {
                    break;
                }
            }
            AirPlayPayloadType::Heartbeat | AirPlayPayloadType::StreamingInfo => {}
            AirPlayPayloadType::Unknown(code) => {
                debug!("Ignoring AirPlay mirroring packet type 0x{code:02x}");
            }
        }
    }

    Ok(())
}

fn ntp_to_micros(ntp: u64) -> u64 {
    let secs = ntp >> 32;
    let frac = ntp & 0xFFFF_FFFF;
    secs.saturating_mul(1_000_000) + ((frac * 1_000_000) >> 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_128_byte_airplay_mirror_header_for_config_and_idr_keyframe() {
        let mut raw = [0u8; 128];
        raw[0..4].copy_from_slice(&2048u32.to_le_bytes());
        raw[4] = 0x01; // CodecConfig
        raw[5] = 0x00;
        raw[16..20].copy_from_slice(&1179.0f32.to_le_bytes());
        raw[20..24].copy_from_slice(&2556.0f32.to_le_bytes());
        raw[56..60].copy_from_slice(&1179.0f32.to_le_bytes());
        raw[60..64].copy_from_slice(&2556.0f32.to_le_bytes());

        let hdr = parse_mirror_packet_header(&raw);
        assert_eq!(hdr.payload_size, 2048);
        assert_eq!(hdr.payload_type, AirPlayPayloadType::CodecConfig);
        assert_eq!(hdr.width_source as u32, 1179);
        assert_eq!(hdr.height_source as u32, 2556);

        // IDR keyframe packet uses byte 4 = 0x00, byte 5 = 0x10 (must map to VideoFrame, not Unknown!)
        let mut idr_raw = [0u8; 128];
        idr_raw[0..4].copy_from_slice(&65536u32.to_le_bytes());
        idr_raw[4] = 0x00;
        idr_raw[5] = 0x10;
        let idr_hdr = parse_mirror_packet_header(&idr_raw);
        assert_eq!(idr_hdr.payload_type, AirPlayPayloadType::VideoFrame);
        assert_eq!(idr_hdr.payload_flags, 0x10);
    }
}
