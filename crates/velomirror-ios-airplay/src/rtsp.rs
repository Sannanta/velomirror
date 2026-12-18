use crate::crypto::{
    mix_aes_key_with_ecdh, AirPlayIdentity, AirPlayPairingState, MirrorStreamKeyMaterial,
};
use crate::fairplay::FairPlayState;
use crate::mdns::{
    build_airplay_txt_wire, build_raop_txt_wire, AirPlayAdvertiser, AirPlayAdvertiserConfig,
    AIRPLAY_FEATURES_U64, AIRPLAY_MODEL, AIRPLAY_SRCVERS,
};
use crate::mirror_stream::spawn_mirror_stream_listener;
use crate::ntp::spawn_ntp_timing_server;
use crate::AirPlayError;
use plist::{Dictionary, Value};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use velomirror_core::EncodedPacket;

/// Thread-safe ring buffer of human-readable AirPlay handshake diagnostics shown in the GUI.
#[derive(Debug, Clone, Default)]
pub struct AirPlayEventLog {
    lines: Arc<Mutex<VecDeque<String>>>,
}

impl AirPlayEventLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, line: String) {
        if let Ok(mut q) = self.lines.lock() {
            if q.len() >= 40 {
                q.pop_front();
            }
            q.push_back(line);
        }
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// Handle to a running AirPlay Screen Mirroring receiver (mDNS + RTSP :7000 + Video :7100 + NTP).
pub struct AirPlayReceiverHandle {
    pub display_name: String,
    pub rtsp_port: u16,
    pub mirror_port: u16,
    pub timing_port: u16,
    pub advertised_ips: Vec<String>,
    pub event_log: AirPlayEventLog,
    stop: Arc<AtomicBool>,
    advertiser: Option<AirPlayAdvertiser>,
    rtsp_task: JoinHandle<Result<(), AirPlayError>>,
    video_task: JoinHandle<Result<(), AirPlayError>>,
    ntp_task: JoinHandle<()>,
}

impl AirPlayReceiverHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(adv) = self.advertiser.take() {
            adv.stop();
        }
        self.rtsp_task.abort();
        self.video_task.abort();
        self.ntp_task.abort();
    }
}

/// Starts the full iOS AirPlay Screen Mirroring receiver stack:
/// persistent Ed25519 identity, mDNS multi-NIC advertisement, UDP NTP timing server,
/// RTSP/FairPlay/SETUP signaling server, and encrypted TCP video receiver.
pub async fn spawn_airplay_receiver(
    display_name: String,
    rtsp_port: u16,
    mirror_port: u16,
    packet_tx: mpsc::Sender<EncodedPacket>,
) -> Result<AirPlayReceiverHandle, AirPlayError> {
    let identity = AirPlayIdentity::load_or_generate(Path::new("velomirror-airplay-id.json"));
    let adv_cfg = AirPlayAdvertiserConfig {
        display_name: display_name.clone(),
        rtsp_port,
        ..Default::default()
    };

    let event_log = AirPlayEventLog::new();
    let stop = Arc::new(AtomicBool::new(false));
    let shared_key = Arc::new(Mutex::new(None::<MirrorStreamKeyMaterial>));

    let (timing_port, ntp_task) = spawn_ntp_timing_server(rtsp_port.saturating_add(2), stop.clone()).await?;
    let (advertiser, advertised_ips) = match AirPlayAdvertiser::start(&identity, &adv_cfg) {
        Ok(adv) => {
            let ips = adv.advertised_ips.clone();
            event_log.push(format!(
                "mDNS advertising `{}` on {:?} (RTSP :{}, Video :{}, NTP :{})",
                display_name, ips, rtsp_port, mirror_port, timing_port
            ));
            (Some(adv), ips)
        }
        Err(err) => {
            warn!("mDNS advertisement failed ({err}); RTSP server will still listen on :{rtsp_port}");
            event_log.push(format!("mDNS warning: {err}"));
            (None, Vec::new())
        }
    };

    let video_task = spawn_mirror_stream_listener(
        mirror_port,
        shared_key.clone(),
        event_log.clone(),
        packet_tx,
        stop.clone(),
    );
    let rtsp_task = spawn_rtsp_server(
        identity,
        adv_cfg,
        rtsp_port,
        mirror_port,
        timing_port,
        shared_key,
        event_log.clone(),
        stop.clone(),
    );

    Ok(AirPlayReceiverHandle {
        display_name,
        rtsp_port,
        mirror_port,
        timing_port,
        advertised_ips,
        event_log,
        stop,
        advertiser,
        rtsp_task,
        video_task,
        ntp_task,
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_rtsp_server(
    identity: AirPlayIdentity,
    adv_cfg: AirPlayAdvertiserConfig,
    rtsp_port: u16,
    mirror_port: u16,
    timing_port: u16,
    shared_key: Arc<Mutex<Option<MirrorStreamKeyMaterial>>>,
    event_log: AirPlayEventLog,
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
                            let _ = stream.set_nodelay(true);
                            info!("AirPlay RTSP client connected from {peer}");
                            event_log.push(format!("RTSP connected from {peer}"));
                            let id = identity.clone();
                            let cfg = adv_cfg.clone();
                            let key_slot = shared_key.clone();
                            let log_c = event_log.clone();
                            let stop_c = stop.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_rtsp_client(
                                    stream, id, cfg, mirror_port, timing_port, key_slot, log_c.clone(), stop_c,
                                ).await {
                                    debug!("AirPlay RTSP client {peer} disconnected: {err}");
                                    log_c.push(format!("RTSP {peer} closed: {err}"));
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

#[allow(clippy::too_many_arguments)]
async fn handle_rtsp_client(
    mut stream: TcpStream,
    identity: AirPlayIdentity,
    adv_cfg: AirPlayAdvertiserConfig,
    mirror_port: u16,
    timing_port: u16,
    shared_key: Arc<Mutex<Option<MirrorStreamKeyMaterial>>>,
    event_log: AirPlayEventLog,
    stop: Arc<AtomicBool>,
) -> Result<(), AirPlayError> {
    let mut pairing = AirPlayPairingState::new(identity.clone());
    let mut fairplay = FairPlayState::new();
    let mut session_eaeskey: Option<[u8; 16]> = None;
    let mut audio_sink_sockets: Vec<UdpSocket> = Vec::new();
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
        let path = extract_rtsp_path(target);

        debug!("AirPlay {method} {target} (CSeq {cseq}, {}B body)", body.len());

        let (status, content_type, resp_body) = match (method, path) {
            ("GET", "/info") => {
                event_log.push(format!("GET /info ({}B body)", body.len()));
                let bytes = handle_get_info(&identity, &adv_cfg, &body)?;
                ("200 OK", Some("application/x-apple-binary-plist"), bytes)
            }
            ("POST", "/pair-setup") => {
                event_log.push("POST /pair-setup".into());
                let bytes = pairing.handle_pair_setup();
                ("200 OK", Some("application/octet-stream"), bytes)
            }
            ("POST", "/pair-verify") => match pairing.handle_pair_verify(&body) {
                Ok(bytes) => {
                    let phase = if body.first() == Some(&1) { "1" } else { "2" };
                    event_log.push(format!("POST /pair-verify phase {phase} OK"));
                    ("200 OK", Some("application/octet-stream"), bytes)
                }
                Err(err) => {
                    warn!("AirPlay pair-verify failed: {err}");
                    event_log.push(format!("pair-verify error: {err}"));
                    ("403 Forbidden", None, Vec::new())
                }
            },
            ("POST", "/fp-setup") => match fairplay.handle_fp_setup(&body) {
                Ok(bytes) => {
                    event_log.push(format!(
                        "POST /fp-setup ({}B -> {}B FairPlay SAPv3 OK)",
                        body.len(),
                        bytes.len()
                    ));
                    ("200 OK", Some("application/octet-stream"), bytes)
                }
                Err(err) => {
                    warn!("AirPlay fp-setup failed: {err}");
                    event_log.push(format!("fp-setup error: {err}"));
                    ("400 Bad Request", None, Vec::new())
                }
            },
            ("OPTIONS", _) => {
                let hdr = format!(
                    "{proto} 200 OK\r\nCSeq: {cseq}\r\nPublic: ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER, POST, GET\r\nServer: AirTunes/{AIRPLAY_SRCVERS}\r\nContent-Length: 0\r\n\r\n"
                );
                stream.write_all(hdr.as_bytes()).await?;
                stream.flush().await?;
                continue;
            }
            ("SETUP", _) => {
                match handle_setup(
                    &body,
                    &fairplay,
                    &pairing,
                    &mut session_eaeskey,
                    &shared_key,
                    mirror_port,
                    timing_port,
                    &mut audio_sink_sockets,
                    &event_log,
                )
                .await
                {
                    Ok(bytes) => ("200 OK", Some("application/x-apple-binary-plist"), bytes),
                    Err(err) => {
                        warn!("AirPlay SETUP error: {err}");
                        event_log.push(format!("SETUP error: {err}"));
                        ("400 Bad Request", None, Vec::new())
                    }
                }
            }
            ("RECORD", _) => {
                event_log.push("RECORD received — mirror session active!".into());
                let hdr = format!(
                    "{proto} 200 OK\r\nCSeq: {cseq}\r\nServer: AirTunes/{AIRPLAY_SRCVERS}\r\nAudio-Latency: 0\r\nContent-Length: 0\r\n\r\n"
                );
                stream.write_all(hdr.as_bytes()).await?;
                stream.flush().await?;
                continue;
            }
            ("GET_PARAMETER", _) => {
                let body_bytes = b"volume: 0.000000\r\n".to_vec();
                ("200 OK", Some("text/parameters"), body_bytes)
            }
            ("SET_PARAMETER", _) | ("FLUSH", _) | ("POST", "/feedback") => {
                ("200 OK", None, Vec::new())
            }
            ("TEARDOWN", _) => {
                event_log.push("TEARDOWN received".into());
                write_rtsp_response(&mut stream, proto, "200 OK", &cseq, None, &[]).await?;
                break;
            }
            _ => {
                event_log.push(format!("Unhandled {method} {target} -> 200 OK"));
                ("200 OK", None, Vec::new())
            }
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

fn extract_rtsp_path(target: &str) -> &str {
    if let Some(after_scheme) = target.strip_prefix("rtsp://") {
        if let Some(idx) = after_scheme.find('/') {
            return &after_scheme[idx..];
        }
    }
    if let Some(after_scheme) = target.strip_prefix("http://") {
        if let Some(idx) = after_scheme.find('/') {
            return &after_scheme[idx..];
        }
    }
    target
}

/// Handles both `GET /info` variants sent by iOS 13–18+:
/// 1) Qualified binary plist request (`{"qualifier": ["txtAirPlay"]}` or `["txtRAOP"]`)
/// 2) Full capability discovery request (empty body)
pub fn handle_get_info(
    identity: &AirPlayIdentity,
    adv_cfg: &AirPlayAdvertiserConfig,
    req_body: &[u8],
) -> Result<Vec<u8>, AirPlayError> {
    if !req_body.is_empty() {
        if let Ok(val) = plist::from_bytes::<Value>(req_body) {
            if let Some(qualifiers) = val
                .as_dictionary()
                .and_then(|d| d.get("qualifier"))
                .and_then(|v| v.as_array())
            {
                let mut dict = Dictionary::new();
                for q in qualifiers {
                    match q.as_string() {
                        Some("txtAirPlay") => {
                            dict.insert(
                                "txtAirPlay".into(),
                                Value::Data(build_airplay_txt_wire(identity, adv_cfg)),
                            );
                        }
                        Some("txtRAOP") => {
                            dict.insert(
                                "txtRAOP".into(),
                                Value::Data(build_raop_txt_wire(identity, adv_cfg)),
                            );
                        }
                        _ => {}
                    }
                }
                if !dict.is_empty() {
                    let mut out = Vec::new();
                    plist::to_writer_binary(&mut out, &Value::Dictionary(dict))?;
                    return Ok(out);
                }
            }
        }
    }

    build_info_plist(identity, &adv_cfg.display_name, 1920, 1080, 60)
}

#[allow(clippy::too_many_arguments)]
async fn handle_setup(
    body: &[u8],
    fairplay: &FairPlayState,
    pairing: &AirPlayPairingState,
    session_eaeskey: &mut Option<[u8; 16]>,
    shared_key: &Arc<Mutex<Option<MirrorStreamKeyMaterial>>>,
    mirror_port: u16,
    timing_port: u16,
    audio_sink_sockets: &mut Vec<UdpSocket>,
    event_log: &AirPlayEventLog,
) -> Result<Vec<u8>, AirPlayError> {
    let req_val: Value = plist::from_bytes(body)?;
    let req_dict = req_val
        .as_dictionary()
        .ok_or_else(|| AirPlayError::Rtsp("SETUP body is not a plist dictionary".into()))?;

    let mut res_dict = Dictionary::new();

    // SETUP 1: carries `ekey` (72B FairPlay-encrypted AES key) + `eiv` (16B) + `timingPort`
    if let (Some(ekey), Some(_eiv)) = (
        req_dict.get("ekey").and_then(|v| v.as_data()),
        req_dict.get("eiv").and_then(|v| v.as_data()),
    ) {
        let mut aeskey = fairplay.decrypt_ekey(ekey)?;
        if let Some(ecdh_secret) = pairing.shared_secret() {
            aeskey = mix_aes_key_with_ecdh(&aeskey, &ecdh_secret);
        }
        *session_eaeskey = Some(aeskey);

        res_dict.insert("timingPort".into(), Value::Integer((timing_port as i64).into()));
        res_dict.insert("eventPort".into(), Value::Integer(0.into()));
        event_log.push(format!(
            "SETUP 1 OK: FairPlay key decrypted (timingPort={timing_port})"
        ));
    }

    // SETUP 2 / 3: carries `streams` array (type 110 = video mirror, type 96 = audio)
    if let Some(streams) = req_dict.get("streams").and_then(|v| v.as_array()) {
        let mut res_streams = Vec::new();
        for stream_val in streams {
            let Some(sdict) = stream_val.as_dictionary() else {
                continue;
            };
            let stype = sdict
                .get("type")
                .and_then(|v| v.as_unsigned_integer())
                .unwrap_or(0);

            match stype {
                110 => {
                    let conn_id = sdict
                        .get("streamConnectionID")
                        .and_then(|v| v.as_unsigned_integer())
                        .unwrap_or(0);
                    if let Some(eaeskey) = *session_eaeskey {
                        if let Ok(mut guard) = shared_key.lock() {
                            *guard = Some(MirrorStreamKeyMaterial {
                                eaeskey,
                                stream_connection_id: conn_id,
                            });
                        }
                    }
                    event_log.push(format!(
                        "SETUP 2 (Video Mirror): streamConnectionID={conn_id} -> dataPort={mirror_port}"
                    ));

                    let mut entry = Dictionary::new();
                    entry.insert("type".into(), Value::Integer(110.into()));
                    entry.insert("dataPort".into(), Value::Integer((mirror_port as i64).into()));
                    res_streams.push(Value::Dictionary(entry));
                }
                96 => {
                    // Bind real ephemeral UDP ports for AirPlay screen audio so iOS doesn't abort mirroring.
                    let data_sock = UdpSocket::bind(("0.0.0.0", 0)).await?;
                    let ctrl_sock = UdpSocket::bind(("0.0.0.0", 0)).await?;
                    let dport = data_sock.local_addr()?.port();
                    let cport = ctrl_sock.local_addr()?.port();
                    audio_sink_sockets.push(data_sock);
                    audio_sink_sockets.push(ctrl_sock);

                    event_log.push(format!(
                        "SETUP (Audio): allocated dataPort={dport}, controlPort={cport}"
                    ));
                    let mut entry = Dictionary::new();
                    entry.insert("type".into(), Value::Integer(96.into()));
                    entry.insert("dataPort".into(), Value::Integer((dport as i64).into()));
                    entry.insert("controlPort".into(), Value::Integer((cport as i64).into()));
                    res_streams.push(Value::Dictionary(entry));
                }
                other => {
                    debug!("Ignoring unknown AirPlay SETUP stream type {other}");
                }
            }
        }
        res_dict.insert("streams".into(), Value::Array(res_streams));
    }

    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(res_dict))?;
    Ok(out)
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
        "{proto} {status}\r\nCSeq: {cseq}\r\nServer: AirTunes/{AIRPLAY_SRCVERS}\r\nContent-Length: {}\r\n",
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

/// Generates the full binary plist response for `GET /info` matching UxPlay/AppleTV3,2 fields
/// required by iPhone 13 (iOS 15–18+).
pub fn build_info_plist(
    identity: &AirPlayIdentity,
    display_name: &str,
    width: u32,
    height: u32,
    refresh_hz: u32,
) -> Result<Vec<u8>, AirPlayError> {
    let mut display = Dictionary::new();
    display.insert("uuid".into(), Value::String("e0ff8a27-6738-3d56-8a16-cc53aacee925".into()));
    display.insert("widthPhysical".into(), Value::Integer(0.into()));
    display.insert("heightPhysical".into(), Value::Integer(0.into()));
    display.insert("width".into(), Value::Integer((width as i64).into()));
    display.insert("height".into(), Value::Integer((height as i64).into()));
    display.insert("widthPixels".into(), Value::Integer((width as i64).into()));
    display.insert("heightPixels".into(), Value::Integer((height as i64).into()));
    display.insert("rotation".into(), Value::Boolean(false));
    display.insert("refreshRate".into(), Value::Real(1.0 / refresh_hz as f64));
    display.insert("maxFPS".into(), Value::Integer((refresh_hz as i64).into()));
    display.insert("overscanned".into(), Value::Boolean(false));
    display.insert("features".into(), Value::Integer(14.into()));

    let make_audio_fmt = |t: i64| {
        let mut d = Dictionary::new();
        d.insert("type".into(), Value::Integer(t.into()));
        d.insert("audioInputFormats".into(), Value::Integer(0x3ff_fffc_i64.into()));
        d.insert("audioOutputFormats".into(), Value::Integer(0x3ff_fffc_i64.into()));
        Value::Dictionary(d)
    };
    let make_audio_lat = |t: i64| {
        let mut d = Dictionary::new();
        d.insert("type".into(), Value::Integer(t.into()));
        d.insert("audioType".into(), Value::String("default".into()));
        d.insert("inputLatencyMicros".into(), Value::Integer(0.into()));
        d.insert("outputLatencyMicros".into(), Value::Integer(0.into()));
        Value::Dictionary(d)
    };

    let mut root = Dictionary::new();
    root.insert("deviceID".into(), Value::String(identity.mac_address.clone()));
    root.insert("macAddress".into(), Value::String(identity.mac_address.clone()));
    root.insert("name".into(), Value::String(display_name.to_string()));
    root.insert("model".into(), Value::String(AIRPLAY_MODEL.into()));
    root.insert("sourceVersion".into(), Value::String(AIRPLAY_SRCVERS.into()));
    root.insert("pi".into(), Value::String(identity.device_uuid.clone()));
    root.insert("pk".into(), Value::Data(identity.public_key_bytes().to_vec()));
    root.insert("features".into(), Value::Integer(AIRPLAY_FEATURES_U64.into()));
    root.insert("statusFlags".into(), Value::Integer(68.into()));
    root.insert("keepAliveLowPower".into(), Value::Boolean(true));
    root.insert("keepAliveSendStatsAsBody".into(), Value::Boolean(true));
    root.insert("vv".into(), Value::Integer(2.into()));
    root.insert("displays".into(), Value::Array(vec![Value::Dictionary(display)]));
    root.insert(
        "audioFormats".into(),
        Value::Array(vec![make_audio_fmt(100), make_audio_fmt(101)]),
    );
    root.insert(
        "audioLatencies".into(),
        Value::Array(vec![make_audio_lat(100), make_audio_lat(101)]),
    );

    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(root))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_plist_roundtrips_required_ios_fields() {
        let id = AirPlayIdentity::generate();
        let bytes = build_info_plist(&id, "VeloMirror PC", 1920, 1080, 60).expect("plist ok");
        let parsed: Value = plist::from_bytes(&bytes).expect("parse binary plist");
        let dict = parsed.as_dictionary().expect("root dict");
        assert_eq!(dict.get("name").and_then(|v| v.as_string()), Some("VeloMirror PC"));
        assert_eq!(
            dict.get("features").and_then(|v| v.as_unsigned_integer()),
            Some(AIRPLAY_FEATURES_U64)
        );
        assert!(dict.get("audioFormats").is_some());
        assert!(dict.get("audioLatencies").is_some());
        let displays = dict.get("displays").and_then(|v| v.as_array()).expect("displays");
        assert_eq!(displays.len(), 1);
    }

    #[test]
    fn qualified_get_info_returns_txt_airplay_wire_bytes() {
        let id = AirPlayIdentity::generate();
        let cfg = AirPlayAdvertiserConfig::default();

        let mut q = Dictionary::new();
        q.insert(
            "qualifier".into(),
            Value::Array(vec![Value::String("txtAirPlay".into())]),
        );
        let mut req_bin = Vec::new();
        plist::to_writer_binary(&mut req_bin, &Value::Dictionary(q)).unwrap();

        let resp_bin = handle_get_info(&id, &cfg, &req_bin).expect("qualified /info ok");
        let parsed: Value = plist::from_bytes(&resp_bin).expect("valid resp plist");
        let txt = parsed
            .as_dictionary()
            .unwrap()
            .get("txtAirPlay")
            .unwrap()
            .as_data()
            .unwrap();
        let txt_str = String::from_utf8_lossy(txt);
        assert!(txt_str.contains("features=0x5A7FFEE6,0x0"));
        assert!(txt_str.contains("model=AppleTV3,2"));
    }
}
