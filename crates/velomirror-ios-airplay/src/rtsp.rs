use crate::crypto::{AirPlayIdentity, AirPlayPairingState};
use crate::mdns::{AirPlayAdvertiser, AirPlayAdvertiserConfig};
use crate::mirror_stream::spawn_mirror_stream_listener;
use crate::AirPlayError;
use plist::{Dictionary, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use velomirror_core::EncodedPacket;

/// Handle to a running AirPlay Screen Mirroring receiver (mDNS + RTSP :7000 + Video :7100).
pub struct AirPlayReceiverHandle {
    pub display_name: String,
    pub rtsp_port: u16,
    pub mirror_port: u16,
    stop: Arc<AtomicBool>,
    advertiser: Option<AirPlayAdvertiser>,
    rtsp_task: JoinHandle<Result<(), AirPlayError>>,
    video_task: JoinHandle<Result<(), AirPlayError>>,
}

impl AirPlayReceiverHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(adv) = self.advertiser.take() {
            adv.stop();
        }
        self.rtsp_task.abort();
        self.video_task.abort();
    }
}

/// Starts the full AirPlay receiver stack: mDNS advertisement, RTSP signaling server,
/// and the mirroring video TCP listener.
pub fn spawn_airplay_receiver(
    display_name: String,
    rtsp_port: u16,
    mirror_port: u16,
    packet_tx: mpsc::Sender<EncodedPacket>,
) -> Result<AirPlayReceiverHandle, AirPlayError> {
    let identity = AirPlayIdentity::generate();
    let adv_cfg = AirPlayAdvertiserConfig {
        display_name: display_name.clone(),
        rtsp_port,
        ..Default::default()
    };

    let advertiser = match AirPlayAdvertiser::start(&identity, &adv_cfg) {
        Ok(adv) => Some(adv),
        Err(err) => {
            warn!("mDNS advertisement failed ({err}); RTSP server will still listen on :{rtsp_port}");
            None
        }
    };

    let stop = Arc::new(AtomicBool::new(false));
    let video_task = spawn_mirror_stream_listener(mirror_port, packet_tx, stop.clone());
    let rtsp_task = spawn_rtsp_server(
        identity,
        display_name.clone(),
        rtsp_port,
        mirror_port,
        stop.clone(),
    );

    Ok(AirPlayReceiverHandle {
        display_name,
        rtsp_port,
        mirror_port,
        stop,
        advertiser,
        rtsp_task,
        video_task,
    })
}

fn spawn_rtsp_server(
    identity: AirPlayIdentity,
    display_name: String,
    rtsp_port: u16,
    mirror_port: u16,
    stop: Arc<AtomicBool>,
) -> JoinHandle<Result<(), AirPlayError>> {
    tokio::spawn(async move {
        let listener = TcpListener::bind(("0.0.0.0", rtsp_port)).await?;
        info!("AirPlay RTSP signaling server listening on 0.0.0.0:{rtsp_port}");

        while !stop.load(Ordering::Relaxed) {
            tokio::select! {
                res = listener.accept() => {
                    match res {
                        Ok((stream, peer)) => {
                            info!("AirPlay RTSP client connected from {peer}");
                            let id = identity.clone();
                            let name = display_name.clone();
                            let stop_c = stop.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_rtsp_client(stream, id, name, mirror_port, stop_c).await {
                                    debug!("AirPlay RTSP client {peer} disconnected: {err}");
                                }
                            });
                        }
                        Err(err) => warn!("AirPlay RTSP accept error: {err}"),
                    }
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {}
            }
        }
        Ok(())
    })
}

async fn handle_rtsp_client(
    mut stream: TcpStream,
    identity: AirPlayIdentity,
    display_name: String,
    mirror_port: u16,
    stop: Arc<AtomicBool>,
) -> Result<(), AirPlayError> {
    let mut pairing = AirPlayPairingState::new(identity.clone());
    let mut read_buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];

    while !stop.load(Ordering::Relaxed) {
        let Some((req_line, headers, body)) =
            read_rtsp_message(&mut stream, &mut read_buf, &mut tmp).await?
        else {
            break;
        };

        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        let proto = parts.next().unwrap_or("RTSP/1.0");
        let cseq = headers.get("cseq").cloned().unwrap_or_else(|| "1".into());
        debug!("AirPlay {method} {target} (CSeq {cseq}, {}B body)", body.len());

        let (status, content_type, resp_body) = match (method, target) {
            ("GET", "/info") => {
                let bytes = build_info_plist(&identity, &display_name, 1920, 1080, 60)?;
                ("200 OK", Some("application/x-apple-binary-plist"), bytes)
            }
            ("POST", "/pair-setup") => {
                let bytes = pairing.handle_pair_setup();
                ("200 OK", Some("application/octet-stream"), bytes)
            }
            ("POST", "/pair-verify") => match pairing.handle_pair_verify(&body) {
                Ok(bytes) => ("200 OK", Some("application/octet-stream"), bytes),
                Err(err) => {
                    warn!("AirPlay pair-verify failed: {err}");
                    ("403 Forbidden", None, Vec::new())
                }
            },
            ("POST", "/fp-setup") => {
                // FairPlay v2/v3 setup framing: accept handshake frame cleanly.
                let bytes = build_fairplay_stub_response(&body);
                ("200 OK", Some("application/octet-stream"), bytes)
            }
            ("OPTIONS", _) => {
                let mut hdr = format!(
                    "{proto} 200 OK\r\nCSeq: {cseq}\r\nPublic: ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER, POST, GET\r\nServer: AirTunes/220.68\r\nContent-Length: 0\r\n\r\n"
                );
                stream.write_all(hdr.as_bytes()).await?;
                hdr.clear();
                continue;
            }
            ("SETUP", _) => {
                let bytes = build_setup_response_plist(mirror_port)?;
                ("200 OK", Some("application/x-apple-binary-plist"), bytes)
            }
            ("RECORD", _)
            | ("GET_PARAMETER", _)
            | ("SET_PARAMETER", _)
            | ("FLUSH", _)
            | ("POST", "/feedback") => ("200 OK", None, Vec::new()),
            ("TEARDOWN", _) => {
                write_rtsp_response(&mut stream, proto, "200 OK", &cseq, None, &[]).await?;
                break;
            }
            _ => ("200 OK", None, Vec::new()),
        };

        write_rtsp_response(
            &mut stream,
            proto,
            status,
            &cseq,
            content_type,
            &resp_body,
        )
        .await?;
    }

    Ok(())
}

async fn read_rtsp_message(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    tmp: &mut [u8],
) -> Result<Option<(String, HashMap<String, String>, Vec<u8>)>, AirPlayError> {
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(tmp).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 1024 * 1024 {
            return Err(AirPlayError::Rtsp("RTSP header exceeded 1MB".into()));
        }
    };

    let header_bytes: Vec<u8> = buf.drain(..header_end + 4).collect();
    let header_str = String::from_utf8_lossy(&header_bytes[..header_end]);
    let mut lines = header_str.lines();
    let req_line = lines.next().unwrap_or("").trim().to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    while buf.len() < content_length {
        let n = stream.read(tmp).await?;
        if n == 0 {
            return Err(AirPlayError::Rtsp("unexpected EOF reading RTSP body".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    let body: Vec<u8> = buf.drain(..content_length).collect();
    Ok(Some((req_line, headers, body)))
}

async fn write_rtsp_response(
    stream: &mut TcpStream,
    proto: &str,
    status: &str,
    cseq: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<(), AirPlayError> {
    let mut header = format!(
        "{proto} {status}\r\nCSeq: {cseq}\r\nServer: AirTunes/220.68\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(ct) = content_type {
        header.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    header.push_str("\r\n");

    stream.write_all(header.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    Ok(())
}

/// Generates the binary plist response for `GET /info` advertising native resolution & 60Hz support.
pub fn build_info_plist(
    identity: &AirPlayIdentity,
    display_name: &str,
    width: u32,
    height: u32,
    refresh_hz: u32,
) -> Result<Vec<u8>, AirPlayError> {
    let mut display = Dictionary::new();
    display.insert("widthPixels".into(), Value::Integer((width as i64).into()));
    display.insert("heightPixels".into(), Value::Integer((height as i64).into()));
    display.insert("maxFPS".into(), Value::Integer((refresh_hz as i64).into()));
    display.insert("refreshRate".into(), Value::Real(1.0 / refresh_hz as f64));
    display.insert("features".into(), Value::Integer(14.into()));
    display.insert("overscanned".into(), Value::Boolean(false));
    display.insert("rotation".into(), Value::Boolean(true));
    display.insert("uuid".into(), Value::String(identity.device_uuid.clone()));

    let mut root = Dictionary::new();
    root.insert("deviceID".into(), Value::String(identity.mac_address.clone()));
    root.insert("macAddress".into(), Value::String(identity.mac_address.clone()));
    root.insert("name".into(), Value::String(display_name.to_string()));
    root.insert("model".into(), Value::String("AppleTV3,2".into()));
    root.insert("sourceVersion".into(), Value::String("220.68".into()));
    root.insert("pi".into(), Value::String(identity.device_uuid.clone()));
    root.insert("pk".into(), Value::Data(identity.public_key_bytes().to_vec()));
    root.insert("statusFlags".into(), Value::Integer(0x44.into()));
    root.insert("vv".into(), Value::Integer(2.into()));
    root.insert("displays".into(), Value::Array(vec![Value::Dictionary(display)]));

    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(root))?;
    Ok(out)
}

fn build_setup_response_plist(mirror_port: u16) -> Result<Vec<u8>, AirPlayError> {
    let mut stream_entry = Dictionary::new();
    stream_entry.insert("type".into(), Value::Integer(110.into())); // Video mirroring stream
    stream_entry.insert("dataPort".into(), Value::Integer((mirror_port as i64).into()));

    let mut root = Dictionary::new();
    root.insert("eventPort".into(), Value::Integer(0.into()));
    root.insert("timingPort".into(), Value::Integer(0.into()));
    root.insert(
        "streams".into(),
        Value::Array(vec![Value::Dictionary(stream_entry)]),
    );

    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(root))?;
    Ok(out)
}

fn build_fairplay_stub_response(request: &[u8]) -> Vec<u8> {
    // FairPlay stage 1 requests are 16 bytes -> 142-byte reply; stage 2 are 164 bytes -> 32-byte reply.
    if request.len() == 16 {
        let mut resp = vec![0u8; 142];
        resp[..4].copy_from_slice(b"FPLY");
        resp[4] = 0x03;
        resp[5] = 0x01;
        resp[6] = 0x02;
        resp
    } else if request.len() >= 164 {
        let mut resp = vec![0u8; 32];
        resp[..4].copy_from_slice(b"FPLY");
        resp[4] = 0x03;
        resp[5] = 0x01;
        resp[6] = 0x04;
        resp
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_plist_roundtrips_native_display_capabilities() {
        let id = AirPlayIdentity::generate();
        let bytes = build_info_plist(&id, "VeloMirror PC", 2560, 1440, 60).expect("plist ok");
        let parsed: Value = plist::from_bytes(&bytes).expect("parse binary plist");
        let dict = parsed.as_dictionary().expect("root dict");
        assert_eq!(dict.get("name").and_then(|v| v.as_string()), Some("VeloMirror PC"));
        let displays = dict.get("displays").and_then(|v| v.as_array()).expect("displays");
        assert_eq!(displays.len(), 1);
        let d0 = displays[0].as_dictionary().unwrap();
        assert_eq!(d0.get("widthPixels").and_then(|v| v.as_unsigned_integer()), Some(2560));
        assert_eq!(d0.get("maxFPS").and_then(|v| v.as_unsigned_integer()), Some(60));
    }

    #[test]
    fn setup_response_plist_advertises_mirror_port() {
        let bytes = build_setup_response_plist(7100).expect("setup plist");
        let parsed: Value = plist::from_bytes(&bytes).expect("parse setup plist");
        let streams = parsed
            .as_dictionary()
            .unwrap()
            .get("streams")
            .unwrap()
            .as_array()
            .unwrap();
        let port = streams[0]
            .as_dictionary()
            .unwrap()
            .get("dataPort")
            .unwrap()
            .as_unsigned_integer();
        assert_eq!(port, Some(7100));
    }
}
