use serde::{Deserialize, Serialize};
use std::fmt;

/// Mobile operating system of the mirrored device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DevicePlatform {
    Android,
    Ios,
}

impl fmt::Display for DevicePlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Android => write!(f, "Android"),
            Self::Ios => write!(f, "iOS"),
        }
    }
}

/// Transport medium used to mirror the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConnectionMode {
    /// USB cable (Android ADB USB or iOS usbmuxd/QuickTime USB).
    WiredUsb,
    /// Wi-Fi ADB TCP/IP or Wireless Debugging.
    WirelessWifi,
    /// iOS AirPlay Screen Mirroring over local Wi-Fi.
    AirPlay,
    /// Built-in synthetic live pipeline test stream.
    DemoSynthetic,
}

impl fmt::Display for ConnectionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WiredUsb => write!(f, "USB"),
            Self::WirelessWifi => write!(f, "Wi-Fi"),
            Self::AirPlay => write!(f, "AirPlay"),
            Self::DemoSynthetic => write!(f, "Demo"),
        }
    }
}

/// Discovered mobile device ready to connect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Unique identifier (ADB serial, iOS UDID, or AirPlay client ID).
    pub id: String,
    /// Human-readable device name / model.
    pub name: String,
    pub platform: DevicePlatform,
    pub mode: ConnectionMode,
    /// Optional IP:port address for wireless targets.
    pub endpoint: Option<String>,
    /// True if authorized and ready for mirroring immediately.
    pub authorized: bool,
}

/// High-level lifecycle state of an active mirroring session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionState {
    Idle,
    Connecting(String),
    Streaming {
        device_name: String,
        platform: DevicePlatform,
        mode: ConnectionMode,
    },
    Error(String),
}
