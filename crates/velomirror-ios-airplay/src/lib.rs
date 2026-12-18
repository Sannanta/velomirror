pub mod crypto;
pub mod fairplay;
pub mod mdns;
pub mod mirror_stream;
pub mod ntp;
pub mod rtsp;

pub use crypto::{
    mix_aes_key_with_ecdh, AirPlayIdentity, AirPlayPairingState, MirrorStreamDecryptor,
    MirrorStreamKeyMaterial,
};
pub use fairplay::FairPlayState;
pub use mdns::{
    build_airplay_txt_wire, build_raop_txt_wire, detect_lan_ipv4_addrs, AirPlayAdvertiser,
    AirPlayAdvertiserConfig,
};
pub use mirror_stream::{
    parse_mirror_packet_header, spawn_mirror_stream_listener, AirPlayMirrorHeader,
    AirPlayPayloadType,
};
pub use ntp::spawn_ntp_timing_server;
pub use rtsp::{
    build_info_plist, spawn_airplay_receiver, AirPlayEventLog, AirPlayReceiverHandle,
};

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
