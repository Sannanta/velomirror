pub mod color;
pub mod decoder;
pub mod demo;
pub mod pipeline;

pub use decoder::{create_decoder, ffmpeg_available, FfmpegHwDecoder, OpenH264Decoder, VideoDecoder};
pub use demo::spawn_demo_stream;
pub use pipeline::spawn_decode_pipeline;

use thiserror::Error;
use velomirror_core::VideoCodec;

/// Errors emitted by the video decoding and conversion pipeline.
#[derive(Debug, Error)]
pub enum VideoError {
    #[error("decoder initialization failed: {0}")]
    Init(String),

    #[error("decode failure: {0}")]
    Decode(String),

    #[error("codec {0:?} requires FFmpeg hardware decoder, which was not found on PATH")]
    CodecRequiresFfmpeg(VideoCodec),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// WGSL fragment shader for zero-copy GPU NV12/YUV420P to RGBA conversion in wgpu DirectX 12 pipelines.
pub const YUV_TO_RGB_WGSL: &str = include_str!("shaders/yuv_to_rgb.wgsl");
