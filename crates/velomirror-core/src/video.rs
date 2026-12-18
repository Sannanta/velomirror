use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Supported hardware-encoded video codecs for low-latency mirroring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    H265,
    Av1,
}

impl VideoCodec {
    pub fn as_scrcpy_name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Av1 => "av1",
        }
    }

    pub fn from_fourcc(fourcc: &[u8; 4]) -> Option<Self> {
        match fourcc {
            b"h264" | b"avc1" => Some(Self::H264),
            b"h265" | b"hev1" | b"hvc1" => Some(Self::H265),
            b"av01" => Some(Self::Av1),
            _ => None,
        }
    }
}

/// Pixel memory layout produced by video decoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PixelFormat {
    /// Planar 8-bit YUV 4:2:0 (Y, U, V planes).
    Yuv420p,
    /// Semi-planar NV12 (Y plane + interleaved UV plane — native D3D11VA output).
    Nv12,
    /// Tightly packed 8-bit RGBA for direct GPU upload.
    Rgba8,
}

/// Compressed Annex-B video access unit ready for decoding.
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub codec: VideoCodec,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// True if this packet carries codec configuration (SPS/PPS/VPS).
    pub is_config: bool,
    /// True if this packet contains an IDR keyframe.
    pub is_keyframe: bool,
    /// Annex-B formatted bitstream payload (`00 00 00 01 ...`).
    pub data: Bytes,
    /// Host receive timestamp for end-to-end latency measurement.
    pub received_at: Instant,
}

/// Decoded video frame ready for GPU presentation.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
    pub format: PixelFormat,
    /// Packed pixel buffer (RGBA8 length = width * height * 4).
    pub data: Arc<Vec<u8>>,
    /// Decode duration measured in microseconds.
    pub decode_time_us: u64,
    pub produced_at: Instant,
}

/// Real-time stream telemetry shown in the HUD.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamTelemetry {
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub bitrate_mbps: f32,
    pub avg_decode_ms: f32,
    pub total_frames: u64,
    pub dropped_frames: u64,
    pub decoder_name: String,
    pub codec: Option<VideoCodec>,
}

/// Sliding-window telemetry tracker for live FPS, bitrate, and decode latency.
#[derive(Debug)]
pub struct TelemetryTracker {
    window: Duration,
    frame_times: VecDeque<Instant>,
    byte_samples: VecDeque<(Instant, usize)>,
    decode_us_samples: VecDeque<u64>,
    telemetry: StreamTelemetry,
}

impl TelemetryTracker {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            frame_times: VecDeque::with_capacity(256),
            byte_samples: VecDeque::with_capacity(256),
            decode_us_samples: VecDeque::with_capacity(64),
            telemetry: StreamTelemetry::default(),
        }
    }

    pub fn set_decoder_info(&mut self, name: impl Into<String>, codec: VideoCodec) {
        self.telemetry.decoder_name = name.into();
        self.telemetry.codec = Some(codec);
    }

    pub fn record_packet_bytes(&mut self, bytes: usize, now: Instant) {
        self.byte_samples.push_back((now, bytes));
        self.prune(now);
    }

    pub fn record_frame(&mut self, width: u32, height: u32, decode_us: u64, now: Instant) {
        self.telemetry.width = width;
        self.telemetry.height = height;
        self.telemetry.total_frames += 1;

        self.frame_times.push_back(now);
        self.decode_us_samples.push_back(decode_us);
        if self.decode_us_samples.len() > 60 {
            self.decode_us_samples.pop_front();
        }
        self.prune(now);
    }

    pub fn record_dropped_frames(&mut self, count: u64) {
        self.telemetry.dropped_frames += count;
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&front) = self.frame_times.front() {
            if now.saturating_duration_since(front) > self.window {
                self.frame_times.pop_front();
            } else {
                break;
            }
        }
        while let Some(&(ts, _)) = self.byte_samples.front() {
            if now.saturating_duration_since(ts) > self.window {
                self.byte_samples.pop_front();
            } else {
                break;
            }
        }

        let secs = self.window.as_secs_f32().max(0.001);
        self.telemetry.fps = self.frame_times.len() as f32 / secs;

        let total_bytes: usize = self.byte_samples.iter().map(|(_, b)| *b).sum();
        self.telemetry.bitrate_mbps = (total_bytes as f32 * 8.0) / (secs * 1_000_000.0);

        if !self.decode_us_samples.is_empty() {
            let sum_us: u64 = self.decode_us_samples.iter().sum();
            self.telemetry.avg_decode_ms =
                (sum_us as f32 / self.decode_us_samples.len() as f32) / 1000.0;
        }
    }

    pub fn snapshot(&self) -> StreamTelemetry {
        self.telemetry.clone()
    }
}

/// Ultra-low-latency single-slot latest-frame handoff between decoder and GPU renderer.
///
/// Whenever the decoder produces a newer frame before the UI consumes the previous one,
/// the older frame is overwritten and counted as dropped so presentation latency never builds up.
#[derive(Debug, Default, Clone)]
pub struct LatestFrameSlot {
    inner: Arc<Mutex<SlotState>>,
}

#[derive(Debug, Default)]
struct SlotState {
    frame: Option<VideoFrame>,
    generation: u64,
    overwritten_drops: u64,
    telemetry: StreamTelemetry,
}

impl LatestFrameSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes a newly decoded frame, replacing any unread older frame.
    pub fn publish(&self, frame: VideoFrame, telemetry: StreamTelemetry) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.frame.is_some() {
                guard.overwritten_drops += 1;
            }
            guard.frame = Some(frame);
            guard.generation += 1;
            guard.telemetry = telemetry;
            guard.telemetry.dropped_frames += guard.overwritten_drops;
        }
    }

    /// Updates telemetry without publishing a new video frame.
    pub fn update_telemetry(&self, telemetry: StreamTelemetry) {
        if let Ok(mut guard) = self.inner.lock() {
            let drops = guard.overwritten_drops;
            guard.telemetry = telemetry;
            guard.telemetry.dropped_frames += drops;
        }
    }

    /// Takes the latest frame if its generation is newer than `last_seen_gen`.
    pub fn take_if_newer(&self, last_seen_gen: &mut u64) -> Option<VideoFrame> {
        let mut guard = self.inner.lock().ok()?;
        if guard.generation > *last_seen_gen {
            *last_seen_gen = guard.generation;
            guard.frame.take()
        } else {
            None
        }
    }

    /// Clears buffered frames (for example when stopping a session).
    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.frame = None;
            guard.overwritten_drops = 0;
            guard.telemetry = StreamTelemetry::default();
        }
    }

    pub fn telemetry(&self) -> StreamTelemetry {
        self.inner
            .lock()
            .map(|g| g.telemetry.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_frame_slot_drops_stale_frame_instead_of_queuing() {
        let slot = LatestFrameSlot::new();
        let make_frame = |pts| VideoFrame {
            width: 1920,
            height: 1080,
            pts_us: pts,
            format: PixelFormat::Rgba8,
            data: Arc::new(vec![0u8; 16]),
            decode_time_us: 1200,
            produced_at: Instant::now(),
        };

        slot.publish(make_frame(100), StreamTelemetry::default());
        slot.publish(make_frame(200), StreamTelemetry::default());

        let mut gen = 0;
        let f = slot.take_if_newer(&mut gen).expect("frame available");
        assert_eq!(f.pts_us, 200);
        assert_eq!(gen, 2);
        assert_eq!(slot.telemetry().dropped_frames, 1);
        assert!(slot.take_if_newer(&mut gen).is_none());
    }

    #[test]
    fn telemetry_tracker_calculates_fps_and_bitrate() {
        let mut tracker = TelemetryTracker::new(Duration::from_secs(1));
        let start = Instant::now();
        for i in 0..60 {
            let ts = start + Duration::from_millis(i * 16);
            tracker.record_packet_bytes(25_000, ts);
            tracker.record_frame(1080, 2400, 1500, ts);
        }
        let snap = tracker.snapshot();
        assert_eq!(snap.width, 1080);
        assert_eq!(snap.height, 2400);
        assert_eq!(snap.total_frames, 60);
        assert!((snap.fps - 60.0).abs() < 1.0);
        assert!(snap.bitrate_mbps > 10.0);
        assert!((snap.avg_decode_ms - 1.5).abs() < 0.01);
    }
}
