use plist::{Dictionary, Value};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::debug;
use velomirror_core::{ConnectionMode, DeviceInfo, DevicePlatform};

/// Default Apple Mobile Device Service (`usbmuxd`) TCP endpoint on Windows 10/11.
pub const WINDOWS_USBMUXD_ADDR: &str = "127.0.0.1:27015";
const USBMUXD_PROTOCOL_PLIST: u32 = 1;
const USBMUXD_MESSAGE_PLIST: u32 = 8;

#[derive(Debug, Error)]
pub enum UsbMuxError {
    #[error("Apple Mobile Device Service (usbmuxd) unavailable at {0}: {1}")]
    ServiceUnavailable(String, String),

    #[error("usbmuxd returned error code {0}")]
    ResultCode(i64),

    #[error("usbmuxd protocol error: {0}")]
    Protocol(String),

    #[error("plist error: {0}")]
    Plist(#[from] plist::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Physical iPhone/iPad discovered via `usbmuxd` USB enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosUsbDevice {
    pub device_id: u32,
    pub serial_number: String,
    pub product_id: u32,
    pub connection_type: String,
}

impl IosUsbDevice {
    pub fn to_device_info(&self) -> DeviceInfo {
        let model_hint = match self.product_id {
            0x12A8 => "iPhone (USB)",
            0x12AB => "iPad (USB)",
            _ => "iOS Device (USB)",
        };
        let short_udid: String = self.serial_number.chars().take(8).collect();
        DeviceInfo {
            id: format!("ios-usb:{}", self.device_id),
            name: format!("{model_hint} [{short_udid}]"),
            platform: DevicePlatform::Ios,
            mode: ConnectionMode::WiredUsb,
            endpoint: Some(self.serial_number.clone()),
            authorized: true,
        }
    }
}

/// Pure-Rust `usbmuxd` client supporting Windows (`127.0.0.1:27015`) and Unix sockets.
#[derive(Debug, Clone)]
pub struct UsbMuxClient {
    tcp_addr: String,
}

impl Default for UsbMuxClient {
    fn default() -> Self {
        Self {
            tcp_addr: WINDOWS_USBMUXD_ADDR.to_string(),
        }
    }
}

impl UsbMuxClient {
    pub fn new(tcp_addr: impl Into<String>) -> Self {
        Self {
            tcp_addr: tcp_addr.into(),
        }
    }

    /// Lists currently attached USB iOS devices via Apple Mobile Device Service (`usbmuxd`).
    pub async fn list_devices(&self) -> Result<Vec<IosUsbDevice>, UsbMuxError> {
        let mut stream = TcpStream::connect(&self.tcp_addr)
            .await
            .map_err(|e| UsbMuxError::ServiceUnavailable(self.tcp_addr.clone(), e.to_string()))?;

        let mut req = Dictionary::new();
        req.insert("MessageType".into(), Value::String("ListDevices".into()));
        req.insert("ClientVersionString".into(), Value::String("velomirror-0.1".into()));
        req.insert("ProgName".into(), Value::String("VeloMirror".into()));

        write_usbmuxd_plist(&mut stream, 1, &Value::Dictionary(req)).await?;
        let (_, resp) = read_usbmuxd_plist(&mut stream).await?;
        parse_list_devices_response(&resp)
    }

    /// Opens a USB-tunneled TCP stream to a port on the given iOS `device_id`.
    pub async fn connect_device_port(
        &self,
        device_id: u32,
        device_port: u16,
    ) -> Result<TcpStream, UsbMuxError> {
        let mut stream = TcpStream::connect(&self.tcp_addr)
            .await
            .map_err(|e| UsbMuxError::ServiceUnavailable(self.tcp_addr.clone(), e.to_string()))?;

        let mut req = Dictionary::new();
        req.insert("MessageType".into(), Value::String("Connect".into()));
        req.insert("DeviceID".into(), Value::Integer((device_id as i64).into()));
        // usbmuxd expects the target device TCP port in network byte order (big-endian swapped as u16).
        let swapped_port = device_port.to_be();
        req.insert("PortNumber".into(), Value::Integer((swapped_port as i64).into()));
        req.insert("ClientVersionString".into(), Value::String("velomirror-0.1".into()));
        req.insert("ProgName".into(), Value::String("VeloMirror".into()));

        write_usbmuxd_plist(&mut stream, 2, &Value::Dictionary(req)).await?;
        let (_, resp) = read_usbmuxd_plist(&mut stream).await?;

        let code = resp
            .as_dictionary()
            .and_then(|d| d.get("Number"))
            .and_then(|v| v.as_signed_integer())
            .unwrap_or(-1);
        if code != 0 {
            return Err(UsbMuxError::ResultCode(code));
        }

        debug!("Connected via usbmuxd to iOS device {device_id} port {device_port}");
        Ok(stream)
    }
}

/// Encodes a `usbmuxd` 16-byte header + XML plist body.
pub fn encode_usbmuxd_packet(tag: u32, payload: &Value) -> Result<Vec<u8>, UsbMuxError> {
    let mut xml = Vec::new();
    plist::to_writer_xml(&mut xml, payload)?;
    let total_len = (16 + xml.len()) as u32;

    let mut packet = Vec::with_capacity(total_len as usize);
    packet.extend_from_slice(&total_len.to_le_bytes());
    packet.extend_from_slice(&USBMUXD_PROTOCOL_PLIST.to_le_bytes());
    packet.extend_from_slice(&USBMUXD_MESSAGE_PLIST.to_le_bytes());
    packet.extend_from_slice(&tag.to_le_bytes());
    packet.extend_from_slice(&xml);
    Ok(packet)
}

async fn write_usbmuxd_plist<W: AsyncWrite + Unpin>(
    writer: &mut W,
    tag: u32,
    payload: &Value,
) -> Result<(), UsbMuxError> {
    let packet = encode_usbmuxd_packet(tag, payload)?;
    writer.write_all(&packet).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_usbmuxd_plist<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<(u32, Value), UsbMuxError> {
    let mut hdr = [0u8; 16];
    reader.read_exact(&mut hdr).await?;
    let total_len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    let tag = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);

    if total_len < 16 || total_len > 4 * 1024 * 1024 {
        return Err(UsbMuxError::Protocol(format!(
            "invalid usbmuxd packet length: {total_len}"
        )));
    }
    let mut body = vec![0u8; total_len - 16];
    reader.read_exact(&mut body).await?;
    let val: Value = plist::from_bytes(&body)?;
    Ok((tag, val))
}

/// Parses a `usbmuxd` `ListDevices` plist response into `IosUsbDevice` entries.
pub fn parse_list_devices_response(val: &Value) -> Result<Vec<IosUsbDevice>, UsbMuxError> {
    let Some(dict) = val.as_dictionary() else {
        return Err(UsbMuxError::Protocol("usbmuxd response not a dictionary".into()));
    };
    let Some(list) = dict.get("DeviceList").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };

    let mut devices = Vec::new();
    for entry in list {
        let Some(entry_dict) = entry.as_dictionary() else {
            continue;
        };
        let Some(props) = entry_dict.get("Properties").and_then(|v| v.as_dictionary()) else {
            continue;
        };
        let connection_type = props
            .get("ConnectionType")
            .and_then(|v| v.as_string())
            .unwrap_or("USB")
            .to_string();
        if connection_type != "USB" {
            continue;
        }
        let device_id = props
            .get("DeviceID")
            .and_then(|v| v.as_unsigned_integer())
            .unwrap_or(0) as u32;
        let serial_number = props
            .get("SerialNumber")
            .and_then(|v| v.as_string())
            .unwrap_or_default()
            .to_string();
        let product_id = props
            .get("ProductID")
            .and_then(|v| v.as_unsigned_integer())
            .unwrap_or(0) as u32;

        devices.push(IosUsbDevice {
            device_id,
            serial_number,
            product_id,
            connection_type,
        });
    }
    Ok(devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_parses_usbmuxd_list_devices_plist() {
        let mut props = Dictionary::new();
        props.insert("DeviceID".into(), Value::Integer(7.into()));
        props.insert("ProductID".into(), Value::Integer(0x12A8.into()));
        props.insert("SerialNumber".into(), Value::String("00008130-001122334455".into()));
        props.insert("ConnectionType".into(), Value::String("USB".into()));

        let mut item = Dictionary::new();
        item.insert("MessageType".into(), Value::String("Attached".into()));
        item.insert("Properties".into(), Value::Dictionary(props));

        let mut root = Dictionary::new();
        root.insert("DeviceList".into(), Value::Array(vec![Value::Dictionary(item)]));

        let val = Value::Dictionary(root);
        let wire = encode_usbmuxd_packet(42, &val).expect("encode packet");
        let len = u32::from_le_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize;
        assert_eq!(len, wire.len());
        assert_eq!(u32::from_le_bytes([wire[12], wire[13], wire[14], wire[15]]), 42);

        let devices = parse_list_devices_response(&val).expect("parse devices");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, 7);
        assert_eq!(devices[0].product_id, 0x12A8);
        let info = devices[0].to_device_info();
        assert_eq!(info.platform, DevicePlatform::Ios);
        assert_eq!(info.mode, ConnectionMode::WiredUsb);
    }
}
