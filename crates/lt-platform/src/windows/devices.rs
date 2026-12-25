//! Audio endpoints of Windows. There are no virtual devices, so everything that creates or
//! keeps them is unsupported.

use async_trait::async_trait;
use lt_core::config::Device;
use lt_core::ports::{
    DeviceBackend, Endpoint, EndpointKind, Features, ObservedDevices, PlatformError,
};
use wasapi::{DeviceEnumerator, Direction, WasapiError};

/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`: there is no default device.
const NOT_FOUND: i32 = 0x8007_0490_u32.cast_signed();

pub struct WasapiDevices;

/// Active endpoints and the default output. The thread must have COM initialized.
pub fn observe(enumerator: &DeviceEnumerator) -> Result<ObservedDevices, WasapiError> {
    let mut endpoints = Vec::new();
    for (direction, kind) in [
        (Direction::Render, EndpointKind::Sink),
        (Direction::Capture, EndpointKind::Source),
    ] {
        for device in &enumerator.get_device_collection(direction)? {
            let device = device?;
            // A device that is just being installed or removed may have no name.
            let (Ok(name), Ok(description)) = (device.get_id(), device.get_friendlyname()) else {
                continue;
            };
            endpoints.push(Endpoint {
                name,
                description,
                kind,
                managed: None,
            });
        }
    }
    let default_sink = match enumerator.get_default_device(Direction::Render) {
        Ok(device) => Some(device.get_id()?),
        Err(WasapiError::Windows(e)) if e.code().0 == NOT_FOUND => None,
        Err(e) => return Err(e),
    };
    Ok(ObservedDevices {
        endpoints,
        default_sink,
        ..ObservedDevices::default()
    })
}

#[async_trait]
impl DeviceBackend for WasapiDevices {
    fn features(&self) -> Features {
        Features {
            virtual_devices: false,
            apps: false,
        }
    }

    async fn list(&self) -> Result<Vec<Endpoint>, PlatformError> {
        Ok(self.observe().await?.endpoints)
    }

    async fn observe(&self) -> Result<ObservedDevices, PlatformError> {
        tokio::task::spawn_blocking(|| {
            wasapi::initialize_mta().ok()?;
            observe(&DeviceEnumerator::new()?)
        })
        .await
        .map_err(|e| PlatformError::Failed(e.to_string()))?
        .map_err(|e: WasapiError| PlatformError::ServerUnavailable(e.to_string()))
    }

    async fn default_sink(&self) -> Result<Option<String>, PlatformError> {
        Ok(self.observe().await?.default_sink)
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
