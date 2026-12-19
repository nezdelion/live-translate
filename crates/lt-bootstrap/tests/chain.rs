//! The concrete audio chain on the real PipeWire host: a tone played into a virtual sink is
//! captured, played through `PacedSpeechOutput` into a virtual microphone and heard there.
//! Creates only `lt_test_chain_*` devices and removes them.

use std::sync::Arc;
use std::time::Duration;

use lt_core::config::{Device, DeviceKind, mic_play_sink};
use lt_core::ports::{
    AudioBackend, BlockSource, CaptureEvent, CaptureStream, PlaybackTarget, SpeechOutputFactory,
};
use lt_dsp::PacedOutputFactory;
use tokio::time::{Instant, timeout};

const SINK: &str = "lt_test_chain_in";
const MIC: &str = "lt_test_chain_mic";

struct Tone {
    phase: f64,
}

impl BlockSource for Tone {
    fn fill(&mut self, out: &mut [i16]) {
        for sample in out {
            *sample = (self.phase.sin() * 16_000.0) as i16;
            self.phase += std::f64::consts::TAU * 440.0 / 24_000.0;
        }
    }
}

/// Samples captured from `stream` during `period`.
async fn record(stream: &mut Box<dyn CaptureStream>, period: Duration) -> Vec<i16> {
    let end = Instant::now() + period;
    let mut pcm = Vec::new();
    while let Ok(Some(event)) =
        timeout(end.saturating_duration_since(Instant::now()), stream.next()).await
    {
        if let CaptureEvent::Chunk(chunk) = event {
            pcm.extend(chunk.pcm);
        }
    }
    pcm
}

async fn chain(audio: Arc<dyn AudioBackend>) -> i16 {
    let ignore = Arc::new(|_| {});
    let mut heard = audio.open_capture(SINK).await.unwrap();
    let mut mic = audio.open_capture(MIC).await.unwrap();
    let _tone = audio
        .open_playback(
            &PlaybackTarget::Endpoint(SINK.into()),
            24_000,
            Box::new(Tone { phase: 0.0 }),
            ignore.clone(),
        )
        .await
        .unwrap();
    let captured = record(&mut heard, Duration::from_millis(1500)).await;
    assert!(
        captured.len() > 16_000,
        "captured {} samples",
        captured.len()
    );

    let output = PacedOutputFactory::new(audio.clone())
        .open(
            &PlaybackTarget::Endpoint(mic_play_sink(MIC)),
            1.0,
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
    output.push(0, &captured);
    output.end_turn(0);
    let played = record(&mut mic, Duration::from_secs(4)).await;
    played.iter().map(|s| s.saturating_abs()).max().unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a PipeWire host"]
async fn tone_passes_capture_paced_output_and_virtual_mic() {
    let config = tempfile::tempdir().unwrap();
    let devices = lt_platform::devices(config.path());
    let device = |id: &str, kind| Device {
        id: id.into(),
        kind,
        description: id.into(),
        persist: false,
        passthrough: None,
        original_volume: None,
    };
    devices
        .create(&device(SINK, DeviceKind::Speaker))
        .await
        .unwrap();
    devices.create(&device(MIC, DeviceKind::Mic)).await.unwrap();

    let peak = tokio::spawn(chain(lt_platform::audio())).await;
    devices.remove(MIC).await.unwrap();
    devices.remove(SINK).await.unwrap();
    let peak = peak.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
    assert!(peak > 5000, "peak {peak}");
}
