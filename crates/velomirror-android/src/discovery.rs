use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

/// Android 11+ Wireless Debugging mDNS connect service type.
pub const ADB_TLS_CONNECT_SERVICE: &str = "_adb-tls-connect._tcp.local.";
/// Android 11+ Wireless Debugging mDNS pairing service type.
pub const ADB_TLS_PAIRING_SERVICE: &str = "_adb-tls-pairing._tcp.local.";

/// Discovered Android Wireless Debugging endpoint on the local Wi-Fi network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirelessAdbTarget {
    pub instance_name: String,
    pub host_ip: String,
    pub port: u16,
    pub is_pairing_service: bool,
}

impl WirelessAdbTarget {
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.host_ip, self.port)
    }
}

/// Performs a bounded mDNS scan for Android 11+ Wireless Debugging devices on the LAN.
pub fn discover_wireless_adb_once(timeout: Duration) -> Vec<WirelessAdbTarget> {
    let daemon = match ServiceDaemon::new() {
        Ok(d) => d,
        Err(err) => {
            warn!("Failed to initialize mDNS daemon for Android wireless discovery: {err}");
            return Vec::new();
        }
    };

    let mut found: HashMap<String, WirelessAdbTarget> = HashMap::new();
    let deadline = Instant::now() + timeout;

    for (service_type, is_pairing) in [
        (ADB_TLS_CONNECT_SERVICE, false),
        (ADB_TLS_PAIRING_SERVICE, true),
    ] {
        let Ok(receiver) = daemon.browse(service_type) else {
            continue;
        };

        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let step = remaining.min(Duration::from_millis(80));
            match receiver.recv_timeout(step) {
                Ok(ServiceEvent::ServiceResolved(info)) => {
                    if let Some(ip) = info.get_addresses().iter().find(|ip| ip.is_ipv4()) {
                        let target = WirelessAdbTarget {
                            instance_name: info.get_fullname().to_string(),
                            host_ip: ip.to_string(),
                            port: info.get_port(),
                            is_pairing_service: is_pairing,
                        };
                        debug!(
                            "Discovered Android wireless ADB target {} ({})",
                            target.instance_name,
                            target.endpoint()
                        );
                        found.insert(target.endpoint(), target);
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    let _ = daemon.shutdown();
    found.into_values().collect()
}
