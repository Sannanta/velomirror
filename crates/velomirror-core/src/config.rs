use crate::video::VideoCodec;
use serde::{Deserialize, Serialize};

/// Target resolution policy for mirroring streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionMode {
    /// Preserve the exact native resolution of the device display (0 = unlimited in scrcpy/AirPlay).
    Native,
    /// Cap the longest side to a specific pixel budget (e.g., 1920, 2560, 3840).
    MaxDimension(u32),
}

impl ResolutionMode {
    /// Returns `0` for native (unconstrained) or the max dimension in pixels.
    pub fn as_max_size(self) -> u32 {
        match self {
            Self::Native => 0,
            Self::MaxDimension(px) => px,
        }
    }
}

/// Hardware vs built-in software video decoder selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecoderPreference {
    /// Prefer Windows hardware decode (D3D11VA/DXVA2/NVDEC via FFmpeg), fallback to built-in OpenH264.
    AutoHardwareFirst,
    /// Force FFmpeg hardware-accelerated decoding (required for H.265/HEVC).
    FfmpegHardware,
    /// Force built-in zero-dependency OpenH264 decoder (H.264 only).
    BuiltInOpenH264,
}

/// Unified mirroring configuration for Android and iOS sessions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorConfig {
    pub resolution: ResolutionMode,
    /// `0` means native device refresh rate (60/90/120Hz).
    pub max_fps: u32,
    /// Video bitrate in bits per second (default 16 Mbps for crisp native res/FPS).
    pub bitrate_bps: u32,
    pub codec: VideoCodec,
    pub decoder: DecoderPreference,
    pub audio_enabled: bool,
    pub stay_awake: bool,
    pub show_hud: bool,
    pub airplay_name: String,
    pub airplay_rtsp_port: u16,
    pub airplay_mirror_port: u16,
    pub scrcpy_server_path: Option<String>,
}

impl Default for MirrorConfig {
    fn default() -> Self {
        Self {
            resolution: ResolutionMode::Native,
            max_fps: 0,
            bitrate_bps: 16_000_000,
            codec: VideoCodec::H264,
            decoder: DecoderPreference::AutoHardwareFirst,
            audio_enabled: true,
            stay_awake: true,
            show_hud: true,
            airplay_name: "VeloMirror PC".to_string(),
            airplay_rtsp_port: 7000,
            airplay_mirror_port: 7100,
            scrcpy_server_path: None,
        }
    }
}
