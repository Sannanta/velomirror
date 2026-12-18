use crate::adb::{configure_no_window, AdbClient, AdbError};
use bytes::Bytes;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use velomirror_core::nal::{h264_contains_config, h264_contains_idr, ANNEX_B_START_CODE};
use velomirror_core::{
    EncodedPacket, InputEvent, KeyAction, MirrorConfig, MouseButton, TouchAction, VideoCodec,
};

const SCRCPY_PACKET_FLAG_CONFIG: u64 = 1 << 63;
const SCRCPY_PACKET_FLAG_KEYFRAME: u64 = 1 << 62;
const SCRCPY_PTS_MASK: u64 = !(SCRCPY_PACKET_FLAG_CONFIG | SCRCPY_PACKET_FLAG_KEYFRAME);

/// Metadata header emitted by `scrcpy-server` v2/v3 at the beginning of a video stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrcpyStreamHeader {
    pub device_name: String,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
}

/// 12-byte framing header preceding each raw video packet in the `scrcpy` stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrcpyPacketHeader {
    pub is_config: bool,
    pub is_keyframe: bool,
    pub pts_us: u64,
    pub packet_size: u32,
}

/// Parses the 76-byte `scrcpy` v2/v3 stream header (64B device name + 4B codec + 4B width + 4B height).
pub fn parse_stream_header(buf: &[u8; 76]) -> Result<ScrcpyStreamHeader, AdbError> {
    let raw_name = &buf[0..64];
    let nul_pos = raw_name.iter().position(|&b| b == 0).unwrap_or(64);
    let device_name = String::from_utf8_lossy(&raw_name[..nul_pos]).into_owned();

    let fourcc: [u8; 4] = [buf[64], buf[65], buf[66], buf[67]];
    let codec = VideoCodec::from_fourcc(&fourcc).ok_or_else(|| {
        AdbError::Protocol(format!(
            "unsupported scrcpy codec fourcc: {:?}",
            String::from_utf8_lossy(&fourcc)
        ))
    })?;

    let width = u32::from_be_bytes([buf[68], buf[69], buf[70], buf[71]]);
    let height = u32::from_be_bytes([buf[72], buf[73], buf[74], buf[75]]);

    Ok(ScrcpyStreamHeader {
        device_name,
        codec,
        width,
        height,
    })
}

/// Parses a 12-byte `scrcpy` frame packet header.
pub fn parse_packet_header(buf: &[u8; 12]) -> ScrcpyPacketHeader {
    let pts_and_flags = u64::from_be_bytes([
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
    ]);
    let packet_size = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);

    ScrcpyPacketHeader {
        is_config: (pts_and_flags & SCRCPY_PACKET_FLAG_CONFIG) != 0,
        is_keyframe: (pts_and_flags & SCRCPY_PACKET_FLAG_KEYFRAME) != 0,
        pts_us: pts_and_flags & SCRCPY_PTS_MASK,
        packet_size,
    }
}

/// Serializes a VeloMirror `InputEvent` into the `scrcpy` v2/v3 binary control message format.
pub fn encode_control_event(event: &InputEvent, screen_width: u16, screen_height: u16) -> Vec<u8> {
    match event {
        InputEvent::Touch {
            action,
            pointer_id,
            x_norm,
            y_norm,
            button,
        } => {
            // Type 2: SC_CONTROL_MSG_TYPE_INJECT_TOUCH_EVENT (32 bytes total)
            let mut out = Vec::with_capacity(32);
            out.push(2u8);
            let android_action: u8 = match action {
                TouchAction::Down => 0,
                TouchAction::Up => 1,
                TouchAction::Move => 2,
            };
            out.push(android_action);
            out.extend_from_slice(&pointer_id.to_be_bytes());
            let x = (x_norm.clamp(0.0, 1.0) * screen_width as f32).round() as i32;
            let y = (y_norm.clamp(0.0, 1.0) * screen_height as f32).round() as i32;
            out.extend_from_slice(&x.to_be_bytes());
            out.extend_from_slice(&y.to_be_bytes());
            out.extend_from_slice(&screen_width.to_be_bytes());
            out.extend_from_slice(&screen_height.to_be_bytes());
            let pressure: u16 = if *action == TouchAction::Up { 0 } else { 0xFFFF };
            out.extend_from_slice(&pressure.to_be_bytes());
            let btn_mask: u32 = match button {
                MouseButton::Primary => 1 << 0,
                MouseButton::Secondary => 1 << 1,
                MouseButton::Middle => 1 << 2,
            };
            out.extend_from_slice(&btn_mask.to_be_bytes()); // action_button
            out.extend_from_slice(&btn_mask.to_be_bytes()); // buttons
            out
        }
        InputEvent::Scroll {
            x_norm,
            y_norm,
            delta_x,
            delta_y,
        } => {
            // Type 3: SC_CONTROL_MSG_TYPE_INJECT_SCROLL_EVENT (21 bytes)
            let mut out = Vec::with_capacity(21);
            out.push(3u8);
            let x = (x_norm.clamp(0.0, 1.0) * screen_width as f32).round() as i32;
            let y = (y_norm.clamp(0.0, 1.0) * screen_height as f32).round() as i32;
            out.extend_from_slice(&x.to_be_bytes());
            out.extend_from_slice(&y.to_be_bytes());
            out.extend_from_slice(&screen_width.to_be_bytes());
            out.extend_from_slice(&screen_height.to_be_bytes());
            let hscroll = (delta_x.clamp(-1.0, 1.0) * 32767.0) as i16;
            let vscroll = (delta_y.clamp(-1.0, 1.0) * 32767.0) as i16;
            out.extend_from_slice(&hscroll.to_be_bytes());
            out.extend_from_slice(&vscroll.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
            out
        }
        InputEvent::AndroidKey { action, keycode } => {
            // Type 0: SC_CONTROL_MSG_TYPE_INJECT_KEYCODE (14 bytes)
            let mut out = Vec::with_capacity(14);
            out.push(0u8);
            out.push(match action {
                KeyAction::Down => 0,
                KeyAction::Up => 1,
            });
            out.extend_from_slice(&keycode.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes()); // repeat
            out.extend_from_slice(&0u32.to_be_bytes()); // metastate
            out
        }
        InputEvent::BackOrScreenOn => {
            // Type 4: SC_CONTROL_MSG_TYPE_BACK_OR_SCREEN_ON
            vec![4u8, 0u8]
        }
        InputEvent::Home => encode_control_event(
            &InputEvent::AndroidKey {
                action: KeyAction::Down,
                keycode: 3, // KEYCODE_HOME
            },
            screen_width,
            screen_height,
        ),
        InputEvent::AppSwitch => encode_control_event(
            &InputEvent::AndroidKey {
                action: KeyAction::Down,
                keycode: 187, // KEYCODE_APP_SWITCH
            },
            screen_width,
            screen_height,
        ),
    }
}

/// Locates `scrcpy-server` JAR from config, current directory, or beside the executable.
fn resolve_scrcpy_server_path(config: &MirrorConfig) -> Option<String> {
    if let Some(ref custom) = config.scrcpy_server_path {
        if Path::new(custom).exists() {
            return Some(custom.clone());
        }
    }
    for candidate in ["scrcpy-server", "scrcpy-server.jar", "bin/scrcpy-server"] {
        if Path::new(candidate).exists() {
            return Some(candidate.to_string());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in ["scrcpy-server", "scrcpy-server.jar"] {
                let path = dir.join(name);
                if path.exists() {
                    return Some(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

/// Spawns an Android wired or wireless mirroring session.
///
/// Automatically uses `scrcpy-server` (native resolution, native 60/90/120 FPS, H.264/H.265,
/// mouse/keyboard control) when present, and falls back seamlessly to `adb exec-out screenrecord`
/// H.264 streaming when only `adb.exe` is available.
pub fn spawn_android_mirror_session(
    adb: AdbClient,
    serial: String,
    config: MirrorConfig,
    packet_tx: mpsc::Sender<EncodedPacket>,
    mut input_rx: mpsc::Receiver<InputEvent>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<Result<(), AdbError>> {
    tokio::spawn(async move {
        if let Some(server_jar) = resolve_scrcpy_server_path(&config) {
            info!("Starting Android scrcpy session on `{serial}` using {server_jar}");
            run_scrcpy_session(&adb, &serial, &server_jar, &config, packet_tx, &mut input_rx, stop)
                .await
        } else {
            info!(
                "scrcpy-server not found; starting Android fallback H.264 stream on `{serial}` via adb screenrecord"
            );
            run_screenrecord_fallback(&adb, &serial, &config, packet_tx, stop).await
        }
    })
}

async fn run_scrcpy_session(
    adb: &AdbClient,
    serial: &str,
    server_jar: &str,
    config: &MirrorConfig,
    packet_tx: mpsc::Sender<EncodedPacket>,
    input_rx: &mut mpsc::Receiver<InputEvent>,
    stop: Arc<AtomicBool>,
) -> Result<(), AdbError> {
    let remote_jar = "/data/local/tmp/velomirror-scrcpy.jar";
    let local_port = 27183u16;
    let scid = 0x1234_5678u32;
    let socket_name = format!("scrcpy_{scid:08x}");

    adb.push_file(serial, server_jar, remote_jar).await?;
    adb.forward_abstract(serial, local_port, &socket_name).await?;

    let mut server_args = vec![
        format!("CLASSPATH={remote_jar}"),
        "app_process".to_string(),
        "/".to_string(),
        "com.genymobile.scrcpy.Server".to_string(),
        "2.7".to_string(),
        format!("scid={scid:08x}"),
        "tunnel_forward=true".to_string(),
        "audio=false".to_string(),
        "control=true".to_string(),
        "send_device_meta=true".to_string(),
        "send_codec_meta=true".to_string(),
        "send_frame_meta=true".to_string(),
        format!("video_codec={}", config.codec.as_scrcpy_name()),
        format!("video_bit_rate={}", config.bitrate_bps),
        format!("max_size={}", config.resolution.as_max_size()),
        format!("stay_awake={}", config.stay_awake),
    ];
    if config.max_fps > 0 {
        server_args.push(format!("max_fps={}", config.max_fps));
    }

    let mut cmd = Command::new(adb.adb_binary());
    cmd.args(["-s", serial, "shell"])
        .args(&server_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_no_window(&mut cmd);

    let mut server_child = cmd.spawn()?;

    // Connect video socket first (with retry while app_process initializes), then control socket.
    let mut video_stream = None;
    for _ in 0..30 {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match TcpStream::connect(("127.0.0.1", local_port)).await {
            Ok(mut s) => {
                let mut dummy = [0u8; 1];
                if s.read_exact(&mut dummy).await.is_ok() {
                    video_stream = Some(s);
                    break;
                }
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }

    let mut video_stream = video_stream
        .ok_or_else(|| AdbError::Protocol("timed out connecting to scrcpy video socket".into()))?;
    let control_stream = TcpStream::connect(("127.0.0.1", local_port)).await.ok();

    let mut header_buf = [0u8; 76];
    video_stream.read_exact(&mut header_buf).await?;
    let header = parse_stream_header(&header_buf)?;
    info!(
        "scrcpy stream connected: {} ({}x{}, {:?})",
        header.device_name, header.width, header.height, header.codec
    );

    let screen_w = header.width.min(u16::MAX as u32) as u16;
    let screen_h = header.height.min(u16::MAX as u32) as u16;

    // Spawn control writer task if control socket attached.
    let mut control_stream = control_stream;
    let mut pkt_hdr_buf = [0u8; 12];

    while !stop.load(Ordering::Relaxed) {
        tokio::select! {
            read_res = video_stream.read_exact(&mut pkt_hdr_buf) => {
                if let Err(err) = read_res {
                    debug!("scrcpy video stream ended: {err}");
                    break;
                }
                let meta = parse_packet_header(&pkt_hdr_buf);
                if meta.packet_size == 0 || meta.packet_size > 16 * 1024 * 1024 {
                    warn!("Invalid scrcpy packet size: {}", meta.packet_size);
                    break;
                }
                let mut payload = vec![0u8; meta.packet_size as usize];
                video_stream.read_exact(&mut payload).await?;

                let packet = EncodedPacket {
                    codec: header.codec,
                    pts_us: meta.pts_us,
                    is_config: meta.is_config,
                    is_keyframe: meta.is_keyframe,
                    data: Bytes::from(payload),
                    received_at: Instant::now(),
                };
                if packet_tx.send(packet).await.is_err() {
                    break;
                }
            }
            maybe_evt = input_rx.recv() => {
                if let (Some(evt), Some(ctrl)) = (maybe_evt, control_stream.as_mut()) {
                    let wire = encode_control_event(&evt, screen_w, screen_h);
                    let _ = ctrl.write_all(&wire).await;
                }
            }
        }
    }

    let _ = server_child.kill().await;
    let _ = adb.remove_forward(serial, local_port).await;
    Ok(())
}

/// Zero-extra-file Android mirroring fallback using `adb exec-out screenrecord --output-format=h264 -`.
async fn run_screenrecord_fallback(
    adb: &AdbClient,
    serial: &str,
    config: &MirrorConfig,
    packet_tx: mpsc::Sender<EncodedPacket>,
    stop: Arc<AtomicBool>,
) -> Result<(), AdbError> {
    let mut pts_us: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        let mut cmd = Command::new(adb.adb_binary());
        cmd.args([
            "-s",
            serial,
            "exec-out",
            "screenrecord",
            "--output-format=h264",
            "--bit-rate",
            &config.bitrate_bps.to_string(),
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        configure_no_window(&mut cmd);

        let mut child = cmd.spawn()?;
        let Some(mut stdout) = child.stdout.take() else {
            return Err(AdbError::Protocol("screenrecord stdout unavailable".into()));
        };

        let mut acc = Vec::with_capacity(256 * 1024);
        let mut chunk = [0u8; 32 * 1024];

        while !stop.load(Ordering::Relaxed) {
            let n = stdout.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            acc.extend_from_slice(&chunk[..n]);

            // Emit complete Annex-B access units when a new start code appears.
            while let Some(next_pos) = find_next_start_code(&acc, 4) {
                let au: Vec<u8> = acc.drain(..next_pos).collect();
                pts_us += 16_666;
                let packet = EncodedPacket {
                    codec: VideoCodec::H264,
                    pts_us,
                    is_config: h264_contains_config(&au) && !h264_contains_idr(&au),
                    is_keyframe: h264_contains_idr(&au),
                    data: Bytes::from(au),
                    received_at: Instant::now(),
                };
                if packet_tx.send(packet).await.is_err() {
                    let _ = child.kill().await;
                    return Ok(());
                }
            }
        }
        let _ = child.kill().await;
    }
    Ok(())
}

fn find_next_start_code(buf: &[u8], from: usize) -> Option<usize> {
    if buf.len() <= from + 4 {
        return None;
    }
    buf[from..]
        .windows(4)
        .position(|w| w == ANNEX_B_START_CODE)
        .map(|pos| pos + from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scrcpy_v2_stream_header() {
        let mut raw = [0u8; 76];
        let name = b"Galaxy S24 Ultra";
        raw[..name.len()].copy_from_slice(name);
        raw[64..68].copy_from_slice(b"h265");
        raw[68..72].copy_from_slice(&1440u32.to_be_bytes());
        raw[72..76].copy_from_slice(&3120u32.to_be_bytes());

        let hdr = parse_stream_header(&raw).expect("valid scrcpy header");
        assert_eq!(hdr.device_name, "Galaxy S24 Ultra");
        assert_eq!(hdr.codec, VideoCodec::H265);
        assert_eq!(hdr.width, 1440);
        assert_eq!(hdr.height, 3120);
    }

    #[test]
    fn parses_scrcpy_packet_flags_and_pts() {
        let pts_and_flags = SCRCPY_PACKET_FLAG_KEYFRAME | 987_654u64;
        let mut raw = [0u8; 12];
        raw[..8].copy_from_slice(&pts_and_flags.to_be_bytes());
        raw[8..12].copy_from_slice(&4096u32.to_be_bytes());

        let pkt = parse_packet_header(&raw);
        assert!(!pkt.is_config);
        assert!(pkt.is_keyframe);
        assert_eq!(pkt.pts_us, 987_654);
        assert_eq!(pkt.packet_size, 4096);
    }

    #[test]
    fn encodes_scrcpy_touch_control_packet() {
        let bytes = encode_control_event(
            &InputEvent::Touch {
                action: TouchAction::Down,
                pointer_id: 1,
                x_norm: 0.5,
                y_norm: 0.25,
                button: MouseButton::Primary,
            },
            1080,
            2400,
        );
        assert_eq!(bytes.len(), 32);
        assert_eq!(bytes[0], 2); // INJECT_TOUCH_EVENT
        assert_eq!(bytes[1], 0); // ACTION_DOWN
        let x = i32::from_be_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
        let y = i32::from_be_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
        assert_eq!(x, 540);
        assert_eq!(y, 600);
    }
}
