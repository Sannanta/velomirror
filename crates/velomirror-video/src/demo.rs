use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use velomirror_core::{
    LatestFrameSlot, PixelFormat, TelemetryTracker, VideoCodec, VideoFrame,
};

/// Spawns a high-FPS synthetic live mirroring test stream to validate GPU upload,
/// frame pacing, native aspect ratio, and telemetry HUD without a physical device attached.
pub fn spawn_demo_stream(
    slot: LatestFrameSlot,
    stop: Arc<AtomicBool>,
    width: u32,
    height: u32,
    target_fps: u32,
) -> JoinHandle<()> {
    let fps = target_fps.clamp(30, 120);
    tokio::task::spawn_blocking(move || {
        let mut tracker = TelemetryTracker::new(Duration::from_secs(1));
        tracker.set_decoder_info("Synthetic Native Pipeline", VideoCodec::H264);

        let frame_interval = Duration::from_secs_f64(1.0 / fps as f64);
        let mut frame_idx: u64 = 0;
        let w = width as usize;
        let h = height as usize;

        while !stop.load(Ordering::Relaxed) {
            let t0 = Instant::now();
            let mut rgba = vec![0u8; w * h * 4];
            let phase = (frame_idx as f32) * 0.08;
            let bar_x = ((frame_idx as usize * 7) % w.max(1)) as isize;

            for y in 0..h {
                let ny = y as f32 / h as f32;
                for x in 0..w {
                    let nx = x as f32 / w as f32;
                    let idx = (y * w + x) * 4;

                    let is_grid = (x % 64 == 0) || (y % 64 == 0);
                    let is_bar = ((x as isize) - bar_x).abs() < 6;

                    if is_bar {
                        rgba[idx] = 56;
                        rgba[idx + 1] = 232;
                        rgba[idx + 2] = 255;
                        rgba[idx + 3] = 255;
                    } else if is_grid {
                        rgba[idx] = 48;
                        rgba[idx + 1] = 62;
                        rgba[idx + 2] = 88;
                        rgba[idx + 3] = 255;
                    } else {
                        let wave = ((nx * 6.0 + phase).sin() * 0.5 + 0.5)
                            * ((ny * 4.0 - phase * 0.7).cos() * 0.5 + 0.5);
                        rgba[idx] = (18.0 + wave * 90.0 + nx * 50.0) as u8;
                        rgba[idx + 1] = (24.0 + wave * 120.0 + ny * 70.0) as u8;
                        rgba[idx + 2] = (46.0 + wave * 170.0) as u8;
                        rgba[idx + 3] = 255;
                    }
                }
            }

            let decode_us = t0.elapsed().as_micros() as u64;
            let now = Instant::now();
            tracker.record_packet_bytes((w * h) / 6, now);
            tracker.record_frame(width, height, decode_us, now);

            let frame = VideoFrame {
                width,
                height,
                pts_us: frame_idx * (1_000_000 / fps as u64),
                format: PixelFormat::Rgba8,
                data: Arc::new(rgba),
                decode_time_us: decode_us,
                produced_at: now,
            };
            slot.publish(frame, tracker.snapshot());
            frame_idx += 1;

            let spent = t0.elapsed();
            if spent < frame_interval {
                std::thread::sleep(frame_interval - spent);
            }
        }
    })
}
