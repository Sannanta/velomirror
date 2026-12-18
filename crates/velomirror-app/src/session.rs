use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use velomirror_android::{
    discover_wireless_adb_once, spawn_android_mirror_session, AdbClient, WirelessAdbTarget,
};
use velomirror_core::{
    ConnectionMode, DeviceInfo, DevicePlatform, EncodedPacket, InputEvent, LatestFrameSlot,
    MirrorConfig, SessionState, VideoCodec, VideoFrame,
};
use velomirror_ios_airplay::{spawn_airplay_receiver, AirPlayReceiverHandle};
use velomirror_ios_usb::UsbMuxClient;
use velomirror_video::{spawn_decode_pipeline, spawn_demo_stream};

/// Snapshot of async state safely readable by the GUI render thread without blocking.
#[derive(Debug, Clone)]
pub struct SharedStatus {
    pub state: SessionState,
    pub devices: Vec<DeviceInfo>,
    pub wireless_adb_targets: Vec<WirelessAdbTarget>,
    pub last_message: String,
    pub airplay_running: bool,
    pub scanning: bool,
}

impl Default for SharedStatus {
    fn default() -> Self {
        Self {
            state: SessionState::Idle,
            devices: Vec::new(),
            wireless_adb_targets: Vec::new(),
            last_message: "Ready. Connect Android (USB/Wi-Fi) or start AirPlay Receiver for iOS."
                .to_string(),
            airplay_running: false,
            scanning: false,
        }
    }
}

/// Orchestrates background Tokio tasks for device discovery, Android ADB/scrcpy,
/// iOS AirPlay Receiver, iOS usbmuxd USB, and video decoding.
pub struct SessionManager {
    rt: Runtime,
    pub frame_slot: LatestFrameSlot,
    pub status: Arc<Mutex<SharedStatus>>,
    active_stop: Option<Arc<AtomicBool>>,
    input_tx: Option<mpsc::Sender<InputEvent>>,
    airplay_handle: Option<AirPlayReceiverHandle>,
    adb: AdbClient,
    usbmux: UsbMuxClient,
}

impl SessionManager {
    pub fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("failed to build Tokio runtime");

        Self {
            rt,
            frame_slot: LatestFrameSlot::new(),
            status: Arc::new(Mutex::new(SharedStatus::default())),
            active_stop: None,
            input_tx: None,
            airplay_handle: None,
            adb: AdbClient::default(),
            usbmux: UsbMuxClient::default(),
        }
    }

    pub fn snapshot(&self) -> SharedStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    /// Scans Android USB/Wi-Fi (ADB), Android 11+ Wireless Debugging (mDNS), and iOS USB (`usbmuxd`).
    pub fn refresh_devices(&self) {
        let status = self.status.clone();
        let adb = self.adb.clone();
        let usbmux = self.usbmux.clone();

        if let Ok(mut s) = status.lock() {
            s.scanning = true;
            s.last_message = "Scanning USB & Wi-Fi devices...".into();
        }

        self.rt.spawn(async move {
            let mut all_devices = Vec::new();
            let mut notes = Vec::new();

            match adb.list_devices().await {
                Ok(mut android_devs) => all_devices.append(&mut android_devs),
                Err(err) => notes.push(format!("ADB: {err}")),
            }

            match usbmux.list_devices().await {
                Ok(ios_devs) => {
                    for dev in ios_devs {
                        all_devices.push(dev.to_device_info());
                    }
                }
                Err(err) => notes.push(format!("iOS USB: {err}")),
            }

            let mdns_targets = tokio::task::spawn_blocking(|| {
                discover_wireless_adb_once(Duration::from_millis(600))
            })
            .await
            .unwrap_or_default();

            if let Ok(mut s) = status.lock() {
                s.scanning = false;
                s.devices = all_devices;
                s.wireless_adb_targets = mdns_targets;
                s.last_message = if s.devices.is_empty() && s.wireless_adb_targets.is_empty() {
                    if notes.is_empty() {
                        "No USB or Wi-Fi devices found. Check USB Debugging or start AirPlay."
                            .into()
                    } else {
                        format!("No devices found ({})", notes.join(" | "))
                    }
                } else {
                    format!(
                        "Found {} connected device(s), {} wireless ADB target(s).",
                        s.devices.len(),
                        s.wireless_adb_targets.len()
                    )
                };
            }
        });
    }

    /// Connects to an Android device over Wi-Fi ADB (`ip:port`).
    pub fn connect_android_wireless(&self, endpoint: String) {
        let adb = self.adb.clone();
        let status = self.status.clone();
        self.rt.spawn(async move {
            let msg = match adb.connect_wireless(&endpoint).await {
                Ok(out) => format!("ADB connect `{endpoint}`: {}", out.trim()),
                Err(err) => format!("ADB wireless connect failed: {err}"),
            };
            if let Ok(mut s) = status.lock() {
                s.last_message = msg;
            }
            if let Ok(devs) = adb.list_devices().await {
                if let Ok(mut s) = status.lock() {
                    s.devices.retain(|d| d.platform != DevicePlatform::Android);
                    s.devices.extend(devs);
                }
            }
        });
    }

    /// Pairs an Android 11+ Wireless Debugging device using its 6-digit code.
    pub fn pair_android_wireless(&self, endpoint: String, code: String) {
        let adb = self.adb.clone();
        let status = self.status.clone();
        self.rt.spawn(async move {
            let msg = match adb.pair_wireless(&endpoint, &code).await {
                Ok(out) => format!("Paired `{endpoint}`: {out}"),
                Err(err) => format!("ADB wireless pairing failed: {err}"),
            };
            if let Ok(mut s) = status.lock() {
                s.last_message = msg;
            }
        });
    }

    /// Switches a USB-connected Android device into Wi-Fi ADB mode (port 5555) and connects to it.
    pub fn switch_android_usb_to_wifi(&self, serial: String) {
        let adb = self.adb.clone();
        let status = self.status.clone();
        self.rt.spawn(async move {
            let msg = match adb.enable_tcpip(&serial, 5555).await {
                Ok(Some(endpoint)) => match adb.connect_wireless(&endpoint).await {
                    Ok(out) => format!("Switched to Wi-Fi ({endpoint}): {}", out.trim()),
                    Err(e) => format!("Enabled TCP/IP at {endpoint}, connect error: {e}"),
                },
                Ok(None) => "Enabled TCP/IP on port 5555 (connect using phone's Wi-Fi IP:5555)"
                    .to_string(),
                Err(err) => format!("Failed to enable TCP/IP on `{serial}`: {err}"),
            };
            if let Ok(mut s) = status.lock() {
                s.last_message = msg;
            }
        });
    }

    /// Starts mirroring an Android device (wired USB or wireless Wi-Fi).
    pub fn start_android_mirror(&mut self, device: DeviceInfo, config: MirrorConfig) {
        self.stop_active_session();

        let stop = Arc::new(AtomicBool::new(false));
        let (pkt_tx, pkt_rx) = mpsc::channel::<EncodedPacket>(16);
        let (input_tx, input_rx) = mpsc::channel::<InputEvent>(64);

        self.active_stop = Some(stop.clone());
        self.input_tx = Some(input_tx);

        if let Ok(mut s) = self.status.lock() {
            s.state = SessionState::Streaming {
                device_name: device.name.clone(),
                platform: DevicePlatform::Android,
                mode: device.mode,
            };
            s.last_message = format!("Mirroring Android `{}` ({})", device.name, device.mode);
        }

        let slot = self.frame_slot.clone();
        let codec = config.codec;
        let dec_pref = config.decoder;
        let adb = self.adb.clone();
        let status = self.status.clone();

        self.rt.spawn(async move {
            let _dec_handle = spawn_decode_pipeline(pkt_rx, slot, codec, dec_pref, 0, 0);
            let res = spawn_android_mirror_session(
                adb,
                device.id.clone(),
                config,
                pkt_tx,
                input_rx,
                stop,
            )
            .await;

            match res {
                Ok(Ok(())) => info!("Android mirror session for `{}` closed cleanly", device.name),
                Ok(Err(err)) => {
                    error!("Android mirror error: {err}");
                    if let Ok(mut s) = status.lock() {
                        s.state = SessionState::Error(err.to_string());
                        s.last_message = format!("Android stream error: {err}");
                    }
                }
                Err(join_err) => warn!("Android mirror task panicked/aborted: {join_err}"),
            }
        });
    }

    /// Starts or stops the built-in iOS AirPlay Screen Mirroring receiver (mDNS + RTSP + Video :7100 + NTP).
    pub fn toggle_airplay_receiver(&mut self, config: &MirrorConfig) {
        if let Some(handle) = self.airplay_handle.take() {
            handle.stop();
            self.stop_active_session();
            if let Ok(mut s) = self.status.lock() {
                s.airplay_running = false;
                s.state = SessionState::Idle;
                s.last_message = "AirPlay Receiver stopped.".into();
            }
            return;
        }

        self.stop_active_session();
        let (pkt_tx, pkt_rx) = mpsc::channel::<EncodedPacket>(16);
        let slot = self.frame_slot.clone();
        let dec_pref = config.decoder;

        let _dec = self.rt.spawn(async move {
            let _ = spawn_decode_pipeline(pkt_rx, slot, VideoCodec::H264, dec_pref, 0, 0).await;
        });

        let name = config.airplay_name.clone();
        let rtsp_port = config.airplay_rtsp_port;
        let mirror_port = config.airplay_mirror_port;

        let res = self.rt.block_on(async move {
            spawn_airplay_receiver(name, rtsp_port, mirror_port, pkt_tx).await
        });

        match res {
            Ok(handle) => {
                let display = handle.display_name.clone();
                let timing_port = handle.timing_port;
                let ips = if handle.advertised_ips.is_empty() {
                    "LAN".to_string()
                } else {
                    handle.advertised_ips.join(", ")
                };
                self.airplay_handle = Some(handle);
                if let Ok(mut s) = self.status.lock() {
                    s.airplay_running = true;
                    s.state = SessionState::Streaming {
                        device_name: format!("AirPlay: {display}"),
                        platform: DevicePlatform::Ios,
                        mode: ConnectionMode::AirPlay,
                    };
                    s.last_message = format!(
                        "AirPlay `{display}` active on {ips} (RTSP :{rtsp_port}, Video :{mirror_port}, NTP :{timing_port})."
                    );
                }
            }
            Err(err) => {
                if let Ok(mut s) = self.status.lock() {
                    s.airplay_running = false;
                    s.state = SessionState::Error(err.to_string());
                    s.last_message = format!("Failed to start AirPlay Receiver: {err}");
                }
            }
        }
    }

    /// Returns recent live AirPlay handshake/stream log lines when the receiver is active.
    pub fn airplay_logs(&self) -> Vec<String> {
        self.airplay_handle
            .as_ref()
            .map(|h| h.event_log.snapshot())
            .unwrap_or_default()
    }

    /// Returns advertised LAN IPv4 addresses and bound NTP port when AirPlay is active.
    pub fn airplay_endpoints(&self) -> Option<(Vec<String>, u16)> {
        self.airplay_handle
            .as_ref()
            .map(|h| (h.advertised_ips.clone(), h.timing_port))
    }

    /// Prompts Windows UAC to add an inbound Windows Defender Firewall rule allowing `velomirror.exe`
    /// on both Private and Public Wi-Fi networks so iPhone AirPlay connections aren't silently blocked.
    pub fn allow_windows_firewall(&self) -> String {
        #[cfg(target_os = "windows")]
        {
            let Ok(exe) = std::env::current_exe() else {
                return "Could not determine velomirror.exe path.".into();
            };
            let exe_str = exe.to_string_lossy();
            let ps_script = format!(
                "$cmd = 'netsh advfirewall firewall delete rule name=\"VeloMirror AirPlay\" & netsh advfirewall firewall add rule name=\"VeloMirror AirPlay\" dir=in action=allow program=\"{exe_str}\" enable=yes profile=any'; Start-Process cmd -Verb RunAs -ArgumentList '/c', $cmd"
            );
            match std::process::Command::new("powershell")
                .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_script])
                .spawn()
            {
                Ok(_) => "Requested Windows UAC permission to allow VeloMirror in Firewall.".into(),
                Err(e) => format!("Failed to launch Firewall prompt: {e}"),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            "Windows Firewall rule helper is only needed on Windows 10/11.".into()
        }
    }

    /// Starts the built-in 120Hz synthetic pipeline test stream.
    pub fn start_demo_stream(&mut self, fps: u32) {
        self.stop_active_session();
        let stop = Arc::new(AtomicBool::new(false));
        self.active_stop = Some(stop.clone());

        let target_fps = if fps == 0 { 120 } else { fps };
        let slot = self.frame_slot.clone();
        let _handle = self.rt.spawn(async move {
            let _ = spawn_demo_stream(slot, stop, 540, 960, target_fps).await;
        });

        if let Ok(mut s) = self.status.lock() {
            s.state = SessionState::Streaming {
                device_name: format!("Pipeline Self-Test ({target_fps}Hz)"),
                platform: DevicePlatform::Android,
                mode: ConnectionMode::DemoSynthetic,
            };
            s.last_message =
                format!("Running native GPU presentation test at {target_fps} FPS.");
        }
    }

    /// Sends a mouse/touch/key control event to the active Android `scrcpy` session.
    pub fn send_input(&self, evt: InputEvent) {
        if let Some(ref tx) = self.input_tx {
            let _ = tx.try_send(evt);
        }
    }

    /// Stops any currently active mirroring stream (does not stop AirPlay unless requested).
    pub fn stop_active_session(&mut self) {
        if let Some(stop) = self.active_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.input_tx = None;
        self.frame_slot.clear();

        if let Ok(mut s) = self.status.lock() {
            if !s.airplay_running {
                s.state = SessionState::Idle;
            }
        }
    }

    /// Stops everything including AirPlay receiver.
    pub fn stop_all(&mut self) {
        if let Some(handle) = self.airplay_handle.take() {
            handle.stop();
        }
        self.stop_active_session();
        if let Ok(mut s) = self.status.lock() {
            s.airplay_running = false;
            s.state = SessionState::Idle;
            s.last_message = "Mirroring session stopped.".into();
        }
    }

    /// Saves a PNG screenshot of the provided frame into `./screenshots/`.
    pub fn save_screenshot(&self, frame: &VideoFrame) -> anyhow::Result<String> {
        std::fs::create_dir_all("screenshots")?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let path = format!("screenshots/velomirror_{ts}.png");
        image::save_buffer(
            &path,
            &frame.data,
            frame.width,
            frame.height,
            image::ColorType::Rgba8,
        )?;
        Ok(path)
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}
