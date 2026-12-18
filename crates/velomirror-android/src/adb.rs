use std::net::SocketAddr;
use std::process::Stdio;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;
use tracing::{debug, info};
use velomirror_core::{ConnectionMode, DeviceInfo, DevicePlatform};

/// Default ADB daemon smart-socket address on Windows, macOS, and Linux.
pub const DEFAULT_ADB_ADDR: &str = "127.0.0.1:5037";

#[derive(Debug, Error)]
pub enum AdbError {
    #[error("ADB daemon rejected command: {0}")]
    DaemonRejected(String),

    #[error("malformed ADB protocol response: {0}")]
    Protocol(String),

    #[error("adb CLI failed: {0}")]
    CliFailed(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Pure-Rust ADB smart-socket client (`127.0.0.1:5037`) with CLI helpers for
/// `adb start-server`, `adb pair`, and `adb push`.
#[derive(Debug, Clone)]
pub struct AdbClient {
    addr: String,
    adb_binary: String,
}

impl Default for AdbClient {
    fn default() -> Self {
        Self {
            addr: DEFAULT_ADB_ADDR.to_string(),
            adb_binary: "adb".to_string(),
        }
    }
}

impl AdbClient {
    pub fn new(addr: impl Into<String>, adb_binary: impl Into<String>) -> Self {
        Self {
            addr: addr.into(),
            adb_binary: adb_binary.into(),
        }
    }

    pub fn adb_binary(&self) -> &str {
        &self.adb_binary
    }

    /// Ensures the local ADB server daemon is running on port 5037.
    pub async fn ensure_server_running(&self) -> Result<(), AdbError> {
        if TcpStream::connect(&self.addr).await.is_ok() {
            return Ok(());
        }
        info!("Starting ADB daemon via `{}` start-server", self.adb_binary);
        let mut cmd = Command::new(&self.adb_binary);
        cmd.arg("start-server")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_no_window(&mut cmd);

        let output = cmd.output().await?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(AdbError::CliFailed(err));
        }
        Ok(())
    }

    /// Sends a single length-prefixed ADB host command and returns the UTF-8 payload.
    pub async fn host_command(&self, command: &str) -> Result<String, AdbError> {
        let mut stream = TcpStream::connect(&self.addr).await?;
        send_adb_request(&mut stream, command).await?;
        read_adb_length_prefixed_string(&mut stream).await
    }

    /// Lists all connected wired (USB) and wireless (Wi-Fi) Android devices via `host:devices-l`.
    pub async fn list_devices(&self) -> Result<Vec<DeviceInfo>, AdbError> {
        self.ensure_server_running().await?;
        let raw = self.host_command("host:devices-l").await?;
        Ok(parse_devices_l_output(&raw))
    }

    /// Connects to an Android device over Wi-Fi (`ip:port`).
    pub async fn connect_wireless(&self, endpoint: &str) -> Result<String, AdbError> {
        self.ensure_server_running().await?;
        self.host_command(&format!("host:connect:{endpoint}")).await
    }

    /// Pairs with an Android 11+ Wireless Debugging device using its 6-digit pairing code.
    pub async fn pair_wireless(&self, endpoint: &str, pairing_code: &str) -> Result<String, AdbError> {
        let mut cmd = Command::new(&self.adb_binary);
        cmd.args(["pair", endpoint, pairing_code])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_no_window(&mut cmd);

        let out = cmd.output().await?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(AdbError::CliFailed(if stderr.is_empty() {
                stdout
            } else {
                stderr
            }));
        }
        Ok(stdout)
    }

    /// Switches a USB-connected Android device into TCP/IP wireless mode on the given port
    /// and returns its Wi-Fi IP address if detectable.
    pub async fn enable_tcpip(&self, serial: &str, port: u16) -> Result<Option<String>, AdbError> {
        let mut stream = TcpStream::connect(&self.addr).await?;
        send_adb_request(&mut stream, &format!("host:transport:{serial}")).await?;
        send_adb_request(&mut stream, &format!("tcpip:{port}")).await?;

        let mut resp = String::new();
        let _ = stream.read_to_string(&mut resp).await;
        debug!("ADB tcpip response: {}", resp.trim());

        // Best-effort query of wlan0 IP address so the UI can connect wirelessly with one click.
        let ip_out = self
            .shell_command(serial, "ip route get 1.1.1.1")
            .await
            .unwrap_or_default();
        Ok(extract_src_ip(&ip_out).map(|ip| format!("{ip}:{port}")))
    }

    /// Runs a shell command on the given device serial via ADB smart-socket transport.
    pub async fn shell_command(&self, serial: &str, command: &str) -> Result<String, AdbError> {
        let mut stream = TcpStream::connect(&self.addr).await?;
        send_adb_request(&mut stream, &format!("host:transport:{serial}")).await?;
        send_adb_request(&mut stream, &format!("shell:{command}")).await?;

        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    /// Sets up ADB port forwarding (`tcp:<local_port>` -> `localabstract:<socket_name>`).
    pub async fn forward_abstract(
        &self,
        serial: &str,
        local_port: u16,
        abstract_socket: &str,
    ) -> Result<(), AdbError> {
        let cmd = format!(
            "host-serial:{serial}:forward:tcp:{local_port};localabstract:{abstract_socket}"
        );
        let mut stream = TcpStream::connect(&self.addr).await?;
        send_adb_request(&mut stream, &cmd).await?;
        Ok(())
    }

    /// Removes a previously created ADB port forward.
    pub async fn remove_forward(&self, serial: &str, local_port: u16) -> Result<(), AdbError> {
        let cmd = format!("host-serial:{serial}:killforward:tcp:{local_port}");
        let mut stream = TcpStream::connect(&self.addr).await?;
        send_adb_request(&mut stream, &cmd).await?;
        Ok(())
    }

    /// Pushes a local file (such as `scrcpy-server.jar`) to the Android device.
    pub async fn push_file(
        &self,
        serial: &str,
        local_path: &str,
        remote_path: &str,
    ) -> Result<(), AdbError> {
        let mut cmd = Command::new(&self.adb_binary);
        cmd.args(["-s", serial, "push", local_path, remote_path])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_no_window(&mut cmd);

        let output = cmd.output().await?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(AdbError::CliFailed(err));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn configure_no_window(cmd: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn configure_no_window(_cmd: &mut Command) {}

/// Writes a 4-hex-digit length-prefixed ADB request and validates the `OKAY`/`FAIL` status header.
async fn send_adb_request(stream: &mut TcpStream, cmd: &str) -> Result<(), AdbError> {
    let payload = format!("{:04x}{}", cmd.len(), cmd);
    stream.write_all(payload.as_bytes()).await?;
    stream.flush().await?;

    let mut status = [0u8; 4];
    stream.read_exact(&mut status).await?;
    match &status {
        b"OKAY" => Ok(()),
        b"FAIL" => {
            let msg = read_adb_length_prefixed_string(stream)
                .await
                .unwrap_or_else(|_| "unknown error".into());
            Err(AdbError::DaemonRejected(msg))
        }
        other => Err(AdbError::Protocol(format!(
            "unexpected ADB status header: {:?}",
            String::from_utf8_lossy(other)
        ))),
    }
}

async fn read_adb_length_prefixed_string(stream: &mut TcpStream) -> Result<String, AdbError> {
    let mut len_hex = [0u8; 4];
    stream.read_exact(&mut len_hex).await?;
    let len_str = std::str::from_utf8(&len_hex)
        .map_err(|_| AdbError::Protocol("non-UTF8 ADB length prefix".into()))?;
    let len = usize::from_str_radix(len_str, 16)
        .map_err(|_| AdbError::Protocol(format!("invalid ADB hex length `{len_str}`")))?;

    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Parses `adb devices -l` / `host:devices-l` text output into structured `DeviceInfo` records.
pub fn parse_devices_l_output(raw: &str) -> Vec<DeviceInfo> {
    let mut devices = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };

        let mut model: Option<String> = None;
        for token in parts {
            if let Some(val) = token.strip_prefix("model:") {
                model = Some(val.replace('_', " "));
            }
        }

        let is_wireless = serial.parse::<SocketAddr>().is_ok()
            || serial.contains("._adb-tls-connect.")
            || serial.contains(':');

        let mode = if is_wireless {
            ConnectionMode::WirelessWifi
        } else {
            ConnectionMode::WiredUsb
        };

        let name = model.unwrap_or_else(|| serial.to_string());
        let authorized = state == "device";

        devices.push(DeviceInfo {
            id: serial.to_string(),
            name: if authorized {
                name
            } else {
                format!("{name} ({state})")
            },
            platform: DevicePlatform::Android,
            mode,
            endpoint: if is_wireless {
                Some(serial.to_string())
            } else {
                None
            },
            authorized,
        });
    }
    devices
}

fn extract_src_ip(ip_route_output: &str) -> Option<String> {
    let tokens: Vec<&str> = ip_route_output.split_whitespace().collect();
    for pair in tokens.windows(2) {
        if pair[0] == "src" {
            return Some(pair[1].to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wired_wireless_and_unauthorized_adb_devices() {
        let sample = "\
R5CW10ABCD             device product:dm3qxxx model:SM_S918B device:dm3q transport_id:1
192.168.1.42:5555      device product:panther model:Pixel_7 device:panther transport_id:2
adb-12345-abc._adb-tls-connect._tcp. device model:OnePlus_12 transport_id:3
ZX1G223344             unauthorized usb:1-2 transport_id:4
";
        let devices = parse_devices_l_output(sample);
        assert_eq!(devices.len(), 4);

        assert_eq!(devices[0].name, "SM S918B");
        assert_eq!(devices[0].mode, ConnectionMode::WiredUsb);
        assert!(devices[0].authorized);

        assert_eq!(devices[1].name, "Pixel 7");
        assert_eq!(devices[1].mode, ConnectionMode::WirelessWifi);
        assert_eq!(devices[1].endpoint.as_deref(), Some("192.168.1.42:5555"));

        assert_eq!(devices[2].mode, ConnectionMode::WirelessWifi);
        assert!(devices[2].authorized);

        assert!(!devices[3].authorized);
        assert!(devices[3].name.contains("unauthorized"));
    }

    #[test]
    fn extracts_ip_from_android_ip_route() {
        let out = "1.1.1.1 via 192.168.1.1 dev wlan0 src 192.168.1.77 uid 2000";
        assert_eq!(extract_src_ip(out).as_deref(), Some("192.168.1.77"));
    }
}
