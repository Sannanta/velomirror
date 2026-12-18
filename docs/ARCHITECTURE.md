# VeloMirror Architecture

VeloMirror is an ultra-lightweight, native-resolution and native-FPS screen mirroring application for **Windows 10 & 11**, written in **Rust**.

## Design Goals

1. **Native Resolution & Native FPS (60/90/120Hz):** No forced downscaling or frame-rate throttling. Video packets flow from hardware encoders on Android/iOS straight into hardware-accelerated decoding and GPU rendering on Windows.
2. **Ultra-Low Latency & Lightweight Footprint:** Zero Electron/Chromium runtime overhead. Native Rust binary with `wgpu` (DirectX 12 on Windows 10/11) and lock-free latest-frame queues that drop stale frames rather than accumulating latency.
3. **High Compatibility:**
   - **Android Wired (USB):** Pure-Rust ADB protocol client + `scrcpy` v2/v3 server streaming (`MediaCodec` H.264/H.265) + fallback `screenrecord` H.264 mode.
   - **Android Wireless (Wi-Fi):** ADB TCP/IP + Android 11+ Wireless Debugging mDNS discovery (`_adb-tls-connect._tcp`, `_adb-tls-pairing._tcp`) & 6-digit pairing.
   - **iOS Wireless (AirPlay):** Built-in pure-Rust AirPlay Screen Mirroring receiver (mDNS `_airplay._tcp` & `_raop._tcp`, RTSP/HTTP server, Curve25519/Ed25519 pairing, AES-128-CTR stream decryptor, AVCC-to-Annex-B NAL demuxer).
   - **iOS Wired (USB):** `usbmuxd` TCP client (`127.0.0.1:27015` via Apple Mobile Device Service on Windows) + QuickTime/CoreMediaIO USB H.264/HEVC `CMSampleBuffer` packet demuxer.

## Modular Crate Layout

```
velomirror
├── crates/velomirror-core         # Shared domain types, H.264/HEVC NAL & AVCC/HVCC parser, frame pacer
├── crates/velomirror-video        # Pluggable VideoDecoder (FFmpeg D3D11VA/DXVA2/NVDEC + built-in OpenH264), YUV->RGBA converter
├── crates/velomirror-android      # ADB protocol client (USB & Wireless), mDNS discovery, scrcpy stream & input control
├── crates/velomirror-ios-airplay  # AirPlay mDNS advertiser, RTSP server, plist handler, crypto & mirroring video demuxer
├── crates/velomirror-ios-usb      # usbmuxd plist/binary client, USB device hotplug monitor, QuickTime USB H.264 demuxer
└── crates/velomirror-app          # Native Windows 10/11 GUI (eframe + wgpu DX12), HUD telemetry, live viewport & CLI
```

## Video Pipeline Dataflow

```
[Android ADB / scrcpy]  ──┐
[iOS AirPlay :7100]     ──┼──► EncodedPacket (Annex-B H.264/HEVC)
[iOS USB QuickTime]     ──┘             │
                                        ▼
                            VideoDecoder Pipeline
                     ┌──────────────────┴──────────────────┐
                     ▼                                     ▼
        FFmpeg HWAccel (D3D11VA/NVDEC/QSV)     OpenH264 Built-in Decoder
        (H.264 + H.265, 4K 120fps on GPU)      (Zero-dependency H.264)
                     └──────────────────┬──────────────────┘
                                        ▼
                       Latest-Frame Ring Buffer (Drop-Oldest)
                                        │
                                        ▼
                   wgpu DirectX 12 Renderer (egui native UI)
```
