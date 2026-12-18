pub mod config;
pub mod device;
pub mod input;
pub mod nal;
pub mod video;

pub use config::{DecoderPreference, MirrorConfig, ResolutionMode};
pub use device::{ConnectionMode, DeviceInfo, DevicePlatform, SessionState};
pub use input::{InputEvent, KeyAction, MouseButton, TouchAction};
pub use video::{
    EncodedPacket, LatestFrameSlot, PixelFormat, StreamTelemetry, TelemetryTracker, VideoCodec,
    VideoFrame,
};

use thiserror::Error;

/// Core errors shared across all VeloMirror providers and decoders.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid bitstream format: {0}")]
    InvalidBitstream(String),

    #[error("unsupported codec: {0:?}")]
    UnsupportedCodec(VideoCodec),

    #[error("device not found: {0}")]
    DeviceNotFound(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
