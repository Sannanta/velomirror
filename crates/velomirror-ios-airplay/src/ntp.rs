use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

/// Seconds between NTP epoch (1900-01-01) and Unix epoch (1970-01-01).
const NTP_UNIX_EPOCH_OFFSET: u64 = 2_208_988_800;

/// Converts current wall-clock time to 64-bit Q32.32 NTP timestamp format.
pub fn current_ntp_timestamp() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs().wrapping_add(NTP_UNIX_EPOCH_OFFSET);
    let frac = ((dur.subsec_nanos() as u64) << 32) / 1_000_000_000;
    (secs << 32) | (frac & 0xFFFF_FFFF)
}

/// Builds a 32-byte AirPlay NTP Timing Response (`0x80 0xD3`) from a 32-byte Timing Request (`0x80 0xD2`).
pub fn build_ntp_timing_response(req: &[u8; 32], recv_ntp: u64, send_ntp: u64) -> [u8; 32] {
    let mut resp = [0u8; 32];
    resp[0] = 0x80;
    resp[1] = 0xD3; // Timing Response (PT 83 + marker bit)
    resp[2] = 0x00;
    resp[3] = 0x07;
    // Reference timestamp (bytes 8..16) echoes client's send timestamp (req[24..32]).
    resp[8..16].copy_from_slice(&req[24..32]);
    // Receive timestamp (bytes 16..24).
    resp[16..24].copy_from_slice(&recv_ntp.to_be_bytes());
    // Transmit timestamp (bytes 24..32).
    resp[24..32].copy_from_slice(&send_ntp.to_be_bytes());
    resp
}

/// Spawns a real UDP NTP Timing server required by iPhone 13 / iOS 15–18 during AirPlay `SETUP 1`.
///
/// Returns `(bound_port, task_handle)`.
pub async fn spawn_ntp_timing_server(
    preferred_port: u16,
    stop: Arc<AtomicBool>,
) -> std::io::Result<(u16, JoinHandle<()>)> {
    let socket = match UdpSocket::bind(("0.0.0.0", preferred_port)).await {
        Ok(s) => s,
        Err(_) => UdpSocket::bind(("0.0.0.0", 0)).await?,
    };
    let bound_port = socket.local_addr()?.port();
    info!("AirPlay UDP NTP timing server listening on 0.0.0.0:{bound_port}");

    let handle = tokio::spawn(async move {
        let mut buf = [0u8; 64];
        while !stop.load(Ordering::Relaxed) {
            tokio::select! {
                res = socket.recv_from(&mut buf) => {
                    match res {
                        Ok((n, peer)) if n >= 32 => {
                            let recv_ntp = current_ntp_timestamp();
                            let ptype = buf[1] & 0x7F;
                            if ptype == 0x52 {
                                // 0x52 (82) = Timing Request -> reply with 0xD3 (Timing Response)
                                let mut req = [0u8; 32];
                                req.copy_from_slice(&buf[..32]);
                                let send_ntp = current_ntp_timestamp();
                                let resp = build_ntp_timing_response(&req, recv_ntp, send_ntp);
                                if let Err(err) = socket.send_to(&resp, peer).await {
                                    debug!("AirPlay NTP reply failed: {err}");
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            warn!("AirPlay NTP recv error: {err}");
                        }
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    });

    Ok((bound_port, handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_airplay_ntp_timing_response() {
        let mut req = [0u8; 32];
        req[0] = 0x80;
        req[1] = 0xD2;
        let client_ts = 0xE123_4567_89AB_CDEFu64;
        req[24..32].copy_from_slice(&client_ts.to_be_bytes());

        let resp = build_ntp_timing_response(&req, 0x1111_2222_3333_4444, 0x5555_6666_7777_8888);
        assert_eq!(resp[0], 0x80);
        assert_eq!(resp[1], 0xD3);
        assert_eq!(&resp[8..16], &client_ts.to_be_bytes());
        assert_eq!(&resp[16..24], &0x1111_2222_3333_4444u64.to_be_bytes());
        assert_eq!(&resp[24..32], &0x5555_6666_7777_8888u64.to_be_bytes());
    }
}
