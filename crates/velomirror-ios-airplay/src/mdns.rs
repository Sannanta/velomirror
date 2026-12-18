use crate::crypto::AirPlayIdentity;
use crate::AirPlayError;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::collections::HashMap;
use std::net::IpAddr;
use tracing::info;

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
            // Advertises screen mirroring, H.264/HEVC video, audio, and binary plist support.
            features_hex: "0x5A7FFFF7,0x1E".to_string(),
            model: "AppleTV3,2".to_string(),
        }
    }
}

/// Publishes `_airplay._tcp.local.` and `_raop._tcp.local.` mDNS records so iPhone/iPad
/// discovers this Windows PC natively inside Control Center -> Screen Mirroring.
pub struct AirPlayAdvertiser {
    daemon: ServiceDaemon,
    airplay_fullname: String,
    raop_fullname: String,
}

impl AirPlayAdvertiser {
    pub fn start(
        identity: &AirPlayIdentity,
        config: &AirPlayAdvertiserConfig,
    ) -> Result<Self, AirPlayError> {
        let daemon = ServiceDaemon::new().map_err(|e| AirPlayError::Mdns(e.to_string()))?;

        let host_ipv4 = detect_primary_ipv4().unwrap_or_else(|| "127.0.0.1".to_string());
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

        let pk_hex = identity.public_key_hex();

        // 1. Register `_airplay._tcp.local.`
        let mut airplay_props = HashMap::new();
        airplay_props.insert("deviceid".into(), identity.mac_address.clone());
        airplay_props.insert("features".into(), config.features_hex.clone());
        airplay_props.insert("flags".into(), "0x4".into());
        airplay_props.insert("model".into(), config.model.clone());
        airplay_props.insert("pi".into(), identity.device_uuid.clone());
        airplay_props.insert("pk".into(), pk_hex.clone());
        airplay_props.insert("srcvers".into(), "220.68".into());
        airplay_props.insert("vv".into(), "2".into());

        let airplay_info = ServiceInfo::new(
            "_airplay._tcp.local.",
            &config.display_name,
            &host_label,
            &host_ipv4,
            config.rtsp_port,
            Some(airplay_props),
        )
        .map_err(|e| AirPlayError::Mdns(e.to_string()))?;
        let airplay_fullname = airplay_info.get_fullname().to_string();
        daemon
            .register(airplay_info)
            .map_err(|e| AirPlayError::Mdns(e.to_string()))?;

        // 2. Register `_raop._tcp.local.` (`<MAC>@<Name>`)
        let raop_instance = format!("{}@{}", identity.mac_without_colons(), config.display_name);
        let mut raop_props = HashMap::new();
        raop_props.insert("am".into(), config.model.clone());
        raop_props.insert("ch".into(), "2".into());
        raop_props.insert("cn".into(), "0,1,2,3".into());
        raop_props.insert("da".into(), "true".into());
        raop_props.insert("et".into(), "0,3,5".into());
        raop_props.insert("ft".into(), config.features_hex.clone());
        raop_props.insert("md".into(), "0,1,2".into());
        raop_props.insert("pk".into(), pk_hex);
        raop_props.insert("sf".into(), "0x4".into());
        raop_props.insert("sr".into(), "44100".into());
        raop_props.insert("ss".into(), "16".into());
        raop_props.insert("tp".into(), "UDP".into());
        raop_props.insert("vn".into(), "65537".into());
        raop_props.insert("vs".into(), "220.68".into());
        raop_props.insert("vv".into(), "2".into());

        let raop_info = ServiceInfo::new(
            "_raop._tcp.local.",
            &raop_instance,
            &host_label,
            &host_ipv4,
            config.rtsp_port,
            Some(raop_props),
        )
        .map_err(|e| AirPlayError::Mdns(e.to_string()))?;
        let raop_fullname = raop_info.get_fullname().to_string();
        daemon
            .register(raop_info)
            .map_err(|e| AirPlayError::Mdns(e.to_string()))?;

        info!(
            "Advertising AirPlay receiver `{}` on {}:{}",
            config.display_name, host_ipv4, config.rtsp_port
        );

        Ok(Self {
            daemon,
            airplay_fullname,
            raop_fullname,
        })
    }

    pub fn stop(self) {
        let _ = self.daemon.unregister(&self.airplay_fullname);
        let _ = self.daemon.unregister(&self.raop_fullname);
        let _ = self.daemon.shutdown();
    }
}

fn detect_primary_ipv4() -> Option<String> {
    let ifaces = if_addrs::get_if_addrs().ok()?;
    for iface in ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let IpAddr::V4(v4) = iface.ip() {
            if !v4.is_link_local() {
                return Some(v4.to_string());
            }
        }
    }
    None
}
