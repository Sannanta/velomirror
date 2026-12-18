#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod session;
mod ui;

use anyhow::Result;
use clap::Parser;
use std::path::Path;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use velomirror_core::{MirrorConfig, ResolutionMode, VideoCodec};
use velomirror_video::ffmpeg_available;

/// VeloMirror — Ultra-lightweight native-resolution & native-FPS Android and iOS screen mirroring for Windows 10/11.
#[derive(Debug, Parser)]
#[command(name = "velomirror", version, about)]
struct CliArgs {
    /// Start immediately with the built-in 120Hz synthetic GPU pipeline test stream.
    #[arg(long)]
    demo: bool,

    /// Print local environment diagnostics (FFmpeg HWAccel, ADB, usbmuxd) and exit.
    #[arg(long)]
    check_env: bool,

    /// Custom AirPlay receiver display name advertised to iOS devices.
    #[arg(long)]
    airplay_name: Option<String>,

    /// Target max FPS (0 = native device refresh rate: 60/90/120Hz).
    #[arg(long)]
    fps: Option<u32>,

    /// Video bitrate in Mbps (default: 16).
    #[arg(long)]
    bitrate_mbps: Option<u32>,

    /// Maximum dimension in pixels (0 = native resolution).
    #[arg(long)]
    max_size: Option<u32>,

    /// Preferred video codec: h264 or h265.
    #[arg(long)]
    codec: Option<String>,
}

const CONFIG_FILE: &str = "velomirror-config.json";

fn load_config(args: &CliArgs) -> MirrorConfig {
    let mut cfg = if Path::new(CONFIG_FILE).exists() {
        match std::fs::read_to_string(CONFIG_FILE)
            .ok()
            .and_then(|s| serde_json::from_str::<MirrorConfig>(&s).ok())
        {
            Some(loaded) => loaded,
            None => {
                warn!("Failed to parse {CONFIG_FILE}; using default configuration");
                MirrorConfig::default()
            }
        }
    } else {
        MirrorConfig::default()
    };

    if let Some(ref name) = args.airplay_name {
        cfg.airplay_name = name.clone();
    }
    if let Some(fps) = args.fps {
        cfg.max_fps = fps;
    }
    if let Some(mbps) = args.bitrate_mbps {
        cfg.bitrate_bps = mbps.clamp(2, 60) * 1_000_000;
    }
    if let Some(max_sz) = args.max_size {
        cfg.resolution = if max_sz == 0 {
            ResolutionMode::Native
        } else {
            ResolutionMode::MaxDimension(max_sz)
        };
    }
    if let Some(ref codec) = args.codec {
        cfg.codec = match codec.to_ascii_lowercase().as_str() {
            "h265" | "hevc" => VideoCodec::H265,
            "av1" => VideoCodec::Av1,
            _ => VideoCodec::H264,
        };
    }
    cfg
}

pub fn save_config(cfg: &MirrorConfig) {
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(CONFIG_FILE, json);
    }
}

fn run_env_check() {
    println!("VeloMirror v{} — Environment Check", env!("CARGO_PKG_VERSION"));
    println!("  OS / Arch       : {} / {}", std::env::consts::OS, std::env::consts::ARCH);
    println!(
        "  FFmpeg HWAccel  : {}",
        if ffmpeg_available() {
            "AVAILABLE (D3D11VA / H.264 + H.265)"
        } else {
            "not found on PATH (using built-in OpenH264 H.264 decoder)"
        }
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(async {
        let adb = velomirror_android::AdbClient::default();
        match adb.list_devices().await {
            Ok(devs) => println!("  Android ADB     : OK ({} device(s) detected)", devs.len()),
            Err(e) => println!("  Android ADB     : unavailable ({e})"),
        }

        let usbmux = velomirror_ios_usb::UsbMuxClient::default();
        match usbmux.list_devices().await {
            Ok(devs) => println!("  iOS usbmuxd     : OK ({} USB device(s) detected)", devs.len()),
            Err(e) => println!("  iOS usbmuxd     : unavailable ({e})"),
        }
    });
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = CliArgs::parse();
    if args.check_env {
        run_env_check();
        return Ok(());
    }

    let config = load_config(&args);
    info!("Launching VeloMirror GUI (wgpu hardware backend)");

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("VeloMirror — Native Android & iOS Mirroring")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([720.0, 480.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };

    let auto_demo = args.demo;
    eframe::run_native(
        "VeloMirror",
        native_options,
        Box::new(move |cc| Ok(Box::new(ui::VeloMirrorApp::new(cc, config, auto_demo)))),
    )
    .map_err(|e| anyhow::anyhow!("eframe failed: {e}"))?;

    Ok(())
}
