use crate::crypto::AirPlayIdentity;
use crate::AirPlayError;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use tracing::info;

/// Proven AirPlay Mirroring feature bitmask (matching UxPlay / AppleTV3,2 for iOS 12–18+).
pub const AIRPLAY_FEATURES_STR: &str = "0x5A7FFEE6,0x0";
pub const AIRPLAY_FEATURES_U64: u64 = 0x5A7F_FEE6;
pub const AIRPLAY_SRCVERS: &str = "220.68";
pub const AIRPLAY_MODEL: &str = "AppleTV3,2";

/// Configuration for advertising VeloMirror as an AirPlay Screen Mirroring receiver.
#[derive(Debug, Clone)]
pub struct AirPlayAdvertiserConfig {
    pub display_name: String,
    pub rtsp_port: u16,
    pub features_hex: String,
    pub model: String,
}

impl Default for AirPlayAdvertiserConfig {
    fn default() -> Self {
        Self {
            display_name: "VeloMirror PC".to_string(),
            rtsp_port: 7000,
            features_hex: AIRPLAY_FEATURES_STR.to_string(),
            model: AIRPLAY_MODEL.to_string(),
        }
    }
}

/// Builds the `_airplay._tcp` TXT key-value pairs (no PIN/password required).
pub fn airplay_txt_entries(
    identity: &AirPlayIdentity,
    config: &AirPlayAdvertiserConfig,
) -> Vec<(String, String)> {
    vec![
        ("deviceid".into(), identity.mac_address.clone()),
        ("features".into(), config.features_hex.clone()),
        ("flags".into(), "0x4".into()),
        ("pw".into(), "false".into()),
        ("model".into(), config.model.clone()),
        ("pi".into(), identity.device_uuid.clone()),
        ("pk".into(), identity.public_key_hex()),
        ("srcvers".into(), AIRPLAY_SRCVERS.into()),
        ("vv".into(), "2".into()),
    ]
}

/// Builds the `_raop._tcp` TXT key-value pairs (no PIN/password required).
pub fn raop_txt_entries(
    identity: &AirPlayIdentity,
    config: &AirPlayAdvertiserConfig,
) -> Vec<(String, String)> {
    vec![
        ("txtvers".into(), "1".into()),
        ("ch".into(), "2".into()),
        ("cn".into(), "0,1,2,3".into()),
        ("da".into(), "true".into()),
        ("et".into(), "0,3,5".into()),
        ("ft".into(), config.features_hex.clone()),
        ("md".into(), "0,1,2".into()),
        ("pk".into(), identity.public_key_hex()),
        ("pw".into(), "false".into()),
        ("rhd".into(), "5.6.0.0".into()),
        ("sf".into(), "0x4".into()),
        ("sr".into(), "44100".into()),
        ("ss".into(), "16".into()),
        ("sv".into(), "false".into()),
        ("tp".into(), "UDP".into()),
        ("vn".into(), "65537".into()),
        ("vs".into(), AIRPLAY_SRCVERS.into()),
        ("vv".into(), "2".into()),
        ("am".into(), config.model.clone()),
    ]
}

/// Encodes TXT entries into standard DNS-SD length-prefixed wire format (`[len]key=val...`)
/// used by `GET /info` when iPhone sends `qualifier: ["txtAirPlay"]` or `["txtRAOP"]`.
pub fn encode_dns_txt_wire(entries: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, v) in entries {
        let pair = format!("{k}={v}");
        let bytes = pair.as_bytes();
        if bytes.len() <= 255 {
            out.push(bytes.len() as u8);
            out.extend_from_slice(bytes);
        }
    }
    out
}

pub fn build_airplay_txt_wire(
    identity: &AirPlayIdentity,
    config: &AirPlayAdvertiserConfig,
) -> Vec<u8> {
    encode_dns_txt_wire(&airplay_txt_entries(identity, config))
}

pub fn build_raop_txt_wire(
    identity: &AirPlayIdentity,
    config: &AirPlayAdvertiserConfig,
) -> Vec<u8> {
    encode_dns_txt_wire(&raop_txt_entries(identity, config))
}

/// Publishes `_airplay._tcp.local.` and `_raop._tcp.local.` mDNS records across all LAN IPv4
/// interfaces so iPhone/iPad discovers this Windows PC reliably even when WSL/VPN adapters exist.
pub struct AirPlayAdvertiser {
    daemon: ServiceDaemon,
    airplay_fullname: String,
    raop_fullname: String,
    pub advertised_ips: Vec<String>,
}

impl AirPlayAdvertiser {
    pub fn start(
        identity: &AirPlayIdentity,
        config: &AirPlayAdvertiserConfig,
    ) -> Result<Self, AirPlayError> {
        let daemon = ServiceDaemon::new().map_err(|e| AirPlayError::Mdns(e.to_string()))?;

        let lan_ips = detect_lan_ipv4_addrs();
        let ip_strings: Vec<String> = lan_ips.iter().map(|ip| ip.to_string()).collect();

        let host_label = format!(
            "{}.local.",
            config
                .display_name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect::<String>()
                .to_lowercase()
        );
        let host_label = if host_label == ".local." {
            "velomirror.local.".to_string()
        } else {
            host_label
        };

        // 1. Register `_airplay._tcp.local.` with auto-discovered LAN addresses
        let airplay_props: HashMap<String, String> =
            airplay_txt_entries(identity, config).into_iter().collect();
        let airplay_info = ServiceInfo::new(
            "_airplay._tcp.local.",
            &config.display_name,
            &host_label,
            "",
            config.rtsp_port,
            Some(airplay_props),
        )
        .map_err(|e| AirPlayError::Mdns(e.to_string()))?
        .enable_addr_auto();

        let airplay_fullname = airplay_info.get_fullname().to_string();
        daemon
            .register(airplay_info)
            .map_err(|e| AirPlayError::Mdns(e.to_string()))?;

        // 2. Register `_raop._tcp.local.` (`<MAC>@<Name>`)
        let raop_instance = format!("{}@{}", identity.mac_without_colons(), config.display_name);
        let raop_props: HashMap<String, String> =
            raop_txt_entries(identity, config).into_iter().collect();
        let raop_info = ServiceInfo::new(
            "_raop._tcp.local.",
            &raop_instance,
            &host_label,
            "",
            config.rtsp_port,
            Some(raop_props),
        )
        .map_err(|e| AirPlayError::Mdns(e.to_string()))?
        .enable_addr_auto();

        let raop_fullname = raop_info.get_fullname().to_string();
        daemon
            .register(raop_info)
            .map_err(|e| AirPlayError::Mdns(e.to_string()))?;

        info!(
            "Advertising AirPlay receiver `{}` on port {} (LAN IPs: {:?})",
            config.display_name, config.rtsp_port, ip_strings
        );

        Ok(Self {
            daemon,
            airplay_fullname,
            raop_fullname,
            advertised_ips: ip_strings,
        })
    }

    pub fn stop(self) {
        let _ = self.daemon.unregister(&self.airplay_fullname);
        let _ = self.daemon.unregister(&self.raop_fullname);
        let _ = self.daemon.shutdown();
    }
}

/// Returns non-loopback, non-link-local IPv4 addresses sorted so RFC1918 Wi-Fi/LAN subnets
/// (`192.168.*`, `10.*`) appear before virtual bridge subnets (`172.16-31.*`).
pub fn detect_lan_ipv4_addrs() -> Vec<Ipv4Addr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut ips: Vec<Ipv4Addr> = ifaces
        .into_iter()
        .filter(|iface| !iface.is_loopback())
        .filter_map(|iface| match iface.ip() {
            IpAddr::V4(v4) if !v4.is_link_local() && !v4.is_unspecified() => Some(v4),
            _ => None,
        })
        .collect();

    ips.sort_by_key(|ip| {
        let o = ip.octets();
        if o[0] == 192 && o[1] == 168 && o[2] != 56 {
            0
        } else if o[0] == 10 {
            1
        } else {
            2
        }
    });
    ips.dedup();
    ips
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_info_enable_addr_auto_constructs_valid_airplay_and_raop_records() {
        let id = AirPlayIdentity::generate();
        let cfg = AirPlayAdvertiserConfig::default();

        let ap_props: HashMap<String, String> =
            airplay_txt_entries(&id, &cfg).into_iter().collect();
        let ap = ServiceInfo::new(
            "_airplay._tcp.local.",
            &cfg.display_name,
            "velomirror.local.",
            "",
            cfg.rtsp_port,
            Some(ap_props),
        )
        .expect("airplay ServiceInfo")
        .enable_addr_auto();
        assert_eq!(ap.get_port(), 7000);

        let raop_props: HashMap<String, String> =
            raop_txt_entries(&id, &cfg).into_iter().collect();
        let raop = ServiceInfo::new(
            "_raop._tcp.local.",
            &format!("{}@{}", id.mac_without_colons(), cfg.display_name),
            "velomirror.local.",
            "",
            cfg.rtsp_port,
            Some(raop_props),
        )
        .expect("raop ServiceInfo")
        .enable_addr_auto();
        assert_eq!(raop.get_port(), 7000);
    }
}
