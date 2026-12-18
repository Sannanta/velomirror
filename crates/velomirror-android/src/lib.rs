pub mod adb;
pub mod discovery;
pub mod scrcpy;

pub use adb::{AdbClient, AdbError};
pub use discovery::{discover_wireless_adb_once, WirelessAdbTarget};
pub use scrcpy::{
    encode_control_event, parse_packet_header, parse_stream_header, spawn_android_mirror_session,
    ScrcpyPacketHeader, ScrcpyStreamHeader,
};
