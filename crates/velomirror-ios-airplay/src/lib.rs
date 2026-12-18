pub mod crypto;
pub mod mdns;
pub mod mirror_stream;
pub mod rtsp;

pub use crypto::{AirPlayIdentity, AirPlayPairingState, MirrorStreamDecryptor};
pub use mdns::{AirPlayAdvertiser, AirPlayAdvertiserConfig};
pub use mirror_stream::{
    parse_mirror_packet_header, spawn_mirror_stream_listener, AirPlayMirrorHeader,
    AirPlayPayloadType,
};
pub use rtsp::{build_info_plist, spawn_airplay_receiver, AirPlayReceiverHandle};

use thiserror::Error;

/// Errors returned by the iOS AirPlay receiver subsystem.
#[derive(Debug, Error)]
pub enum AirPlayError {
    #[error("mDNS registration error: {0}")]
    Mdns(String),

    #[error("pairing/crypto error: {0}")]
    Crypto(String),

    #[error("RTSP protocol error: {0}")]
    Rtsp(String),

    #[error("plist serialization error: {0}")]
    Plist(#[from] plist::Error),

    #[error("core bitstream error: {0}")]
    Core(#[from] velomirror_core::CoreError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
