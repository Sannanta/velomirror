use crate::color::yuv420p_to_rgba8;
use crate::VideoError;
use crossbeam_channel::{bounded, Receiver};
use openh264::decoder::Decoder as Oh264Decoder;
use openh264::formats::YUVSource;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::Instant;
use tracing::{debug, info, warn};
use velomirror_core::{DecoderPreference, EncodedPacket, PixelFormat, VideoCodec, VideoFrame};

/// Pluggable low-latency video decoder interface.
pub trait VideoDecoder: Send {
    fn name(&self) -> &'static str;
    fn codec(&self) -> VideoCodec;
    fn decode(&mut self, packet: &EncodedPacket) -> Result<Option<VideoFrame>, VideoError>;
}

/// Checks whether `ffmpeg` (`ffmpeg.exe` on Windows) is available on `PATH`.
pub fn ffmpeg_available() -> bool {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_no_window(&mut cmd);
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn configure_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
fn configure_no_window(_cmd: &mut Command) {}

/// Selects and initializes the best available decoder for the requested codec and preference.
pub fn create_decoder(
    codec: VideoCodec,
    preference: DecoderPreference,
    expected_width: u32,
    expected_height: u32,
) -> Result<Box<dyn VideoDecoder>, VideoError> {
    match (codec, preference) {
        (VideoCodec::H264, DecoderPreference::BuiltInOpenH264) => {
            Ok(Box::new(OpenH264Decoder::new()?))
        }
        (VideoCodec::H264, DecoderPreference::AutoHardwareFirst) => {
            if ffmpeg_available() && expected_width > 0 && expected_height > 0 {
                match FfmpegHwDecoder::new(codec, expected_width, expected_height) {
                    Ok(hw) => {
                        info!("Using FFmpeg hardware decoder for H.264");
                        return Ok(Box::new(hw));
                    }
                    Err(err) => {
                        warn!("FFmpeg HW decoder failed ({err}); falling back to OpenH264");
                    }
                }
            }
            info!("Using built-in OpenH264 decoder for H.264");
            Ok(Box::new(OpenH264Decoder::new()?))
        }
        (VideoCodec::H264, DecoderPreference::FfmpegHardware) => {
            if !ffmpeg_available() {
                return Err(VideoError::CodecRequiresFfmpeg(codec));
            }
            let w = expected_width.max(1080);
            let h = expected_height.max(1920);
            Ok(Box::new(FfmpegHwDecoder::new(codec, w, h)?))
        }
        (VideoCodec::H265 | VideoCodec::Av1, _) => {
            if !ffmpeg_available() {
                return Err(VideoError::CodecRequiresFfmpeg(codec));
            }
            let w = expected_width.max(1080);
            let h = expected_height.max(1920);
            Ok(Box::new(FfmpegHwDecoder::new(codec, w, h)?))
        }
    }
}

/// Zero-dependency built-in H.264 Annex-B decoder powered by OpenH264.
///
/// Compiles directly into the Windows `.exe` so H.264 mirroring works immediately
/// with zero external DLLs or system codecs installed.
pub struct OpenH264Decoder {
    inner: Oh264Decoder,
    cached_config: Vec<u8>,
    scratch_packet: Vec<u8>,
}

impl OpenH264Decoder {
    pub fn new() -> Result<Self, VideoError> {
        let inner = Oh264Decoder::new()
            .map_err(|e| VideoError::Init(format!("OpenH264 init failed: {e}")))?;
        Ok(Self {
            inner,
            cached_config: Vec::new(),
            scratch_packet: Vec::new(),
        })
    }
}

impl VideoDecoder for OpenH264Decoder {
    fn name(&self) -> &'static str {
        "OpenH264 (Built-in)"
    }

    fn codec(&self) -> VideoCodec {
        VideoCodec::H264
    }

    fn decode(&mut self, packet: &EncodedPacket) -> Result<Option<VideoFrame>, VideoError> {
        let t0 = Instant::now();

        if packet.is_config {
            self.cached_config.clear();
            self.cached_config.extend_from_slice(&packet.data);
            // Feed config NALs directly so OpenH264 learns SPS/PPS immediately.
            let _ = self.inner.decode(&packet.data);
            return Ok(None);
        }

        let payload: &[u8] = if packet.is_keyframe && !self.cached_config.is_empty() {
            self.scratch_packet.clear();
            self.scratch_packet.extend_from_slice(&self.cached_config);
            self.scratch_packet.extend_from_slice(&packet.data);
            &self.scratch_packet
        } else {
            &packet.data
        };

        let decoded = self
            .inner
            .decode(payload)
            .map_err(|e| VideoError::Decode(format!("OpenH264 decode error: {e}")))?;

        let Some(yuv) = decoded else {
            return Ok(None);
        };

        let (width, height) = yuv.dimensions();
        let (y_stride, u_stride, v_stride) = yuv.strides();
        let mut rgba = vec![0u8; width * height * 4];
        yuv420p_to_rgba8(
            width,
            height,
            yuv.y(),
            yuv.u(),
            yuv.v(),
            y_stride,
            u_stride,
            v_stride,
            &mut rgba,
        );

        Ok(Some(VideoFrame {
            width: width as u32,
            height: height as u32,
            pts_us: packet.pts_us,
            format: PixelFormat::Rgba8,
            data: Arc::new(rgba),
            decode_time_us: t0.elapsed().as_micros() as u64,
            produced_at: Instant::now(),
        }))
    }
}

/// Hardware-accelerated low-latency decoder backed by FFmpeg (`d3d11va` on Windows 10/11).
///
/// Supports native-resolution H.264, H.265 (HEVC), and AV1 at 60/90/120fps.
pub struct FfmpegHwDecoder {
    codec: VideoCodec,
    child: Child,
    stdin: ChildStdin,
    frames_rx: Receiver<VideoFrame>,
}

impl FfmpegHwDecoder {
    pub fn new(codec: VideoCodec, width: u32, height: u32) -> Result<Self, VideoError> {
        let input_fmt = match codec {
            VideoCodec::H264 => "h264",
            VideoCodec::H265 => "hevc",
            VideoCodec::Av1 => "av1",
        };

        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-fflags",
            "nobuffer+discardcorrupt",
            "-flags",
            "low_delay",
            "-probesize",
            "32",
            "-analyzeduration",
            "0",
        ]);

        #[cfg(target_os = "windows")]
        cmd.args(["-hwaccel", "d3d11va"]);

        cmd.args([
            "-f",
            input_fmt,
            "-i",
            "pipe:0",
            "-an",
            "-sn",
            "-vf",
            &format!("scale={width}:{height}:flags=fast_bilinear"),
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        configure_no_window(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| VideoError::Init(format!("failed to spawn ffmpeg: {e}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| VideoError::Init("ffmpeg stdin unavailable".into()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| VideoError::Init("ffmpeg stdout unavailable".into()))?;

        let (tx, rx) = bounded::<VideoFrame>(2);
        let frame_bytes = (width as usize) * (height as usize) * 4;

        thread::Builder::new()
            .name("velomirror-ffmpeg-out".into())
            .spawn(move || {
                let mut frame_index = 0u64;
                loop {
                    let t0 = Instant::now();
                    let mut buf = vec![0u8; frame_bytes];
                    if let Err(err) = stdout.read_exact(&mut buf) {
                        debug!("FFmpeg stdout reader ended: {err}");
                        break;
                    }
                    frame_index += 1;
                    let frame = VideoFrame {
                        width,
                        height,
                        pts_us: frame_index * 16_666,
                        format: PixelFormat::Rgba8,
                        data: Arc::new(buf),
                        decode_time_us: t0.elapsed().as_micros() as u64,
                        produced_at: Instant::now(),
                    };
                    if tx.try_send(frame).is_err() {
                        // Drop frame rather than blocking FFmpeg stdout to keep latency minimal.
                    }
                }
            })
            .map_err(|e| VideoError::Init(format!("failed to spawn reader thread: {e}")))?;

        Ok(Self {
            codec,
            child,
            stdin,
            frames_rx: rx,
        })
    }
}

impl VideoDecoder for FfmpegHwDecoder {
    fn name(&self) -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "FFmpeg HW (D3D11VA)"
        }
        #[cfg(not(target_os = "windows"))]
        {
            "FFmpeg Low-Latency"
        }
    }

    fn codec(&self) -> VideoCodec {
        self.codec
    }

    fn decode(&mut self, packet: &EncodedPacket) -> Result<Option<VideoFrame>, VideoError> {
        self.stdin.write_all(&packet.data)?;
        self.stdin.flush()?;

        // Drain to latest available frame without blocking.
        let mut latest = None;
        while let Ok(frame) = self.frames_rx.try_recv() {
            latest = Some(frame);
        }
        Ok(latest)
    }
}

impl Drop for FfmpegHwDecoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use openh264::encoder::Encoder;
    use openh264::formats::YUVBuffer;

    #[test]
    fn openh264_roundtrip_encode_and_decode_real_h264_frame() {
        let width = 128usize;
        let height = 128usize;

        // Build a synthetic RGB frame and encode it into a real H.264 Annex-B bitstream.
        let mut rgb = vec![0u8; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                let idx = (y * width + x) * 3;
                rgb[idx] = (x * 2) as u8;
                rgb[idx + 1] = (y * 2) as u8;
                rgb[idx + 2] = 180;
            }
        }
        let yuv = YUVBuffer::from_rgb_source(openh264::formats::RgbSliceU8::new(
            &rgb,
            (width, height),
        ));
        let mut encoder = Encoder::new().expect("create OpenH264 encoder");
        let bitstream = encoder.encode(&yuv).expect("encode H.264 IDR frame");
        let annex_b = bitstream.to_vec();
        assert!(!annex_b.is_empty());

        let mut decoder = OpenH264Decoder::new().expect("create OpenH264Decoder");
        let packet = EncodedPacket {
            codec: VideoCodec::H264,
            pts_us: 16_667,
            is_config: false,
            is_keyframe: true,
            data: Bytes::from(annex_b),
            received_at: Instant::now(),
        };

        let frame = decoder
            .decode(&packet)
            .expect("decode succeeds")
            .expect("frame produced");
        assert_eq!(frame.width, width as u32);
        assert_eq!(frame.height, height as u32);
        assert_eq!(frame.data.len(), width * height * 4);
    }
}
