use crate::decoder::create_decoder;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};
use velomirror_core::{
    DecoderPreference, EncodedPacket, LatestFrameSlot, TelemetryTracker, VideoCodec,
};

/// Spawns a dedicated decoding task that transforms incoming Annex-B packets
/// into RGBA frames published into `LatestFrameSlot` with real-time telemetry.
pub fn spawn_decode_pipeline(
    mut packet_rx: mpsc::Receiver<EncodedPacket>,
    slot: LatestFrameSlot,
    codec: VideoCodec,
    preference: DecoderPreference,
    initial_width: u32,
    initial_height: u32,
) -> JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        let mut decoder = match create_decoder(codec, preference, initial_width, initial_height) {
            Ok(dec) => dec,
            Err(err) => {
                error!("Failed to initialize video decoder: {err}");
                return;
            }
        };

        let mut tracker = TelemetryTracker::new(Duration::from_secs(1));
        tracker.set_decoder_info(decoder.name(), codec);
        info!("Video decode pipeline active using {}", decoder.name());

        while let Some(packet) = packet_rx.blocking_recv() {
            let now = Instant::now();
            tracker.record_packet_bytes(packet.data.len(), now);

            match decoder.decode(&packet) {
                Ok(Some(frame)) => {
                    tracker.record_frame(frame.width, frame.height, frame.decode_time_us, now);
                    slot.publish(frame, tracker.snapshot());
                }
                Ok(None) => {
                    slot.update_telemetry(tracker.snapshot());
                }
                Err(err) => {
                    warn!("Dropping malformed/corrupt video packet: {err}");
                    tracker.record_dropped_frames(1);
                    slot.update_telemetry(tracker.snapshot());
                }
            }
        }

        info!("Video decode pipeline stopped");
    })
}
