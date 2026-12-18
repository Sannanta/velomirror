# VeloMirror

**VeloMirror** adalah aplikasi screen mirroring **Android & iOS (Wired & Wireless)** untuk **Windows 10 & 11** yang dibangun menggunakan **Rust** — dirancang untuk **resolusi asli, FPS asli (60/90/120Hz), ultra-ringan, dan kompatibilitas tinggi**.

## Fitur Utama

- **Android Wired (USB):** Koneksi langsung via protokol ADB + `scrcpy` v2/v3 H.264/H.265 streaming (resolusi & FPS asli, kontrol mouse/keyboard, fallback `screenrecord`).
- **Android Wireless (Wi-Fi):** Auto-discovery **Wireless Debugging (Android 11+)** via mDNS, pairing 6-digit, dan koneksi ADB TCP/IP tanpa kabel.
- **iOS Wireless (AirPlay):** Built-in **AirPlay Screen Mirroring Receiver** (iklan mDNS `_airplay._tcp` & `_raop._tcp`, RTSP server, pairing, dan demuxer H.264/HEVC). Cukup buka *Control Center → Screen Mirroring* di iPhone/iPad.
- **iOS Wired (USB):** Integrasi **`usbmuxd` (`127.0.0.1:27015`)** dengan Apple Mobile Device Service di Windows + parser paket video QuickTime USB (`CMSampleBuffer`).
- **Super Ringan & Native GPU:** Dibangun dengan Rust + `eframe`/`wgpu` (DirectX 12 di Windows 10/11). Decoder pluggable: **FFmpeg Hardware Acceleration (`d3d11va`/`nvdec`/`qsv`)** untuk H.264/H.265 120fps + **OpenH264 built-in** (langsung jalan tanpa install codec tambahan).
- **HUD Telemetry & Screenshot:** Monitor real-time resolusi asli, live FPS, decode latency (ms), bitrate, dan tombol screenshot PNG.

## Prasyarat Windows 10 & 11

1. **Android Wired/Wireless:**
   - Install Android Platform Tools (`adb.exe` di `PATH` atau satu folder dengan `velomirror.exe`).
   - Aktifkan *USB Debugging* atau *Wireless Debugging* di Developer Options HP Android.
   - *(Opsional tapi disarankan untuk performa & 120fps maksimal)* Letakkan `scrcpy-server` di folder kerja atau path yang dikonfigurasi.
2. **iOS Wireless (AirPlay):**
   - Pastikan PC Windows & iPhone berada di jaringan Wi-Fi yang sama.
   - Izinkan `velomirror.exe` di Windows Defender Firewall (port UDP 5353 mDNS, TCP 7000 RTSP, TCP 7100 Mirroring).
3. **iOS Wired (USB):**
   - Install **Apple Devices** (Microsoft Store) atau **iTunes** agar *Apple Mobile Device Service (`usbmuxd`)* berjalan di Windows.
4. **Hardware Decoding H.265 / 4K 120fps (Opsional):**
   - Install `ffmpeg.exe` di `PATH` untuk mengaktifkan akselerasi GPU `d3d11va` / `nvdec` / `qsv` (tanpa FFmpeg, VeloMirror otomatis memakai decoder **OpenH264 built-in**).

## Cara Build dari Source (Windows 10/11)

```powershell
# Pastikan Rust (MSVC toolchain) sudah terinstall
cargo build --release --bin velomirror

# Jalankan aplikasi GUI
.\target\release\velomirror.exe

# Atau uji pipeline renderer & FPS meter dengan mode demo built-in
.\target\release\velomirror.exe --demo
```

## Arsitektur

Lihat detail arsitektur lengkap di [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
