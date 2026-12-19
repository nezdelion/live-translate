//! Build-only backends for platforms without an implementation: every operation is
//! unsupported.

use std::path::Path;

use async_trait::async_trait;
use lt_core::config::Device;
use lt_core::ports::{
    AudioBackend, BlockSource, CaptureStream, DeviceBackend, Endpoint, Guard, HostError,
    HostServices, PassthroughControl, PassthroughStreamInfo, PlatformError, PlaybackEvents,
    PlaybackStream, PlaybackTarget, RunInfo, RunLease, WriteOutcome,
};

pub struct StubAudio;
pub struct StubDevices;
pub struct StubHost;

const UNSUPPORTED: &str = "unsupported on this platform";

#[async_trait]
impl AudioBackend for StubAudio {
    async fn open_capture(&self, _: &str) -> Result<Box<dyn CaptureStream>, PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn open_playback(
        &self,
        _: &PlaybackTarget,
        _: u32,
        _: Box<dyn BlockSource>,
        _: PlaybackEvents,
    ) -> Result<Box<dyn PlaybackStream>, PlatformError> {
        Err(PlatformError::Unsupported)
    }
}

#[async_trait]
impl DeviceBackend for StubDevices {
    async fn list(&self) -> Result<Vec<Endpoint>, PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn observe(&self) -> Result<(Vec<Endpoint>, Vec<PassthroughStreamInfo>), PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn default_sink(&self) -> Result<Option<String>, PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn create(&self, _: &Device) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn remove(&self, _: &str) -> Result<bool, PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn check_persistence(&self) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn write_persistence(&self, _: &[Device]) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn snapshot_persistence(&self) -> Result<Option<Vec<u8>>, PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn restore_persistence(&self, _: Option<&[u8]>) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }
}

#[async_trait]
impl PassthroughControl for StubDevices {
    async fn sync_passthroughs(&self, _: &[Device]) -> Result<Vec<String>, PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn set_volume(&self, _: &str, _: f64) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn get_volumes(&self) -> Result<Vec<(String, f64)>, PlatformError> {
        Err(PlatformError::Unsupported)
    }
}

impl HostServices for StubHost {
    fn acquire_run_lease(&self, _: &RunInfo) -> Result<Box<dyn RunLease>, HostError> {
        Err(HostError::Failed(UNSUPPORTED.into()))
    }

    fn active_run(&self) -> Result<Option<RunInfo>, HostError> {
        Err(HostError::Failed(UNSUPPORTED.into()))
    }

    fn state_lock(&self) -> Result<Box<dyn Guard>, HostError> {
        Err(HostError::Failed(UNSUPPORTED.into()))
    }

    fn atomic_write(&self, _: &Path, _: &[u8]) -> WriteOutcome {
        WriteOutcome::NotCommitted(UNSUPPORTED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_core::config::DeviceKind;
    use std::sync::Arc;

    struct Silence;

    impl BlockSource for Silence {
        fn fill(&mut self, out: &mut [i16]) {
            out.fill(0);
        }
    }

    #[tokio::test]
    async fn everything_is_unsupported() {
        let device = Device {
            id: "x".into(),
            kind: DeviceKind::Speaker,
            description: "X".into(),
            persist: false,
            passthrough: None,
            original_volume: None,
        };
        assert_eq!(StubDevices.list().await, Err(PlatformError::Unsupported));
        assert_eq!(
            StubDevices.create(&device).await,
            Err(PlatformError::Unsupported)
        );
        assert_eq!(
            StubDevices.remove("x").await,
            Err(PlatformError::Unsupported)
        );
        assert_eq!(
            StubDevices.write_persistence(&[]).await,
            Err(PlatformError::Unsupported)
        );
        assert!(StubAudio.open_capture("x").await.is_err());
        let playback = StubAudio
            .open_playback(
                &PlaybackTarget::Default { avoid: Vec::new() },
                24_000,
                Box::new(Silence),
                Arc::new(|_| {}),
            )
            .await;
        assert!(matches!(playback, Err(PlatformError::Unsupported)));
        assert!(StubHost.state_lock().is_err());
        assert!(StubHost.active_run().is_err());
        assert!(matches!(
            StubHost.atomic_write(Path::new("x"), b""),
            WriteOutcome::NotCommitted(_)
        ));
    }
}
