//! Core Audio devices: a snapshot of the system and the properties it is read from. Virtual
//! devices cannot be created.

use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};
use std::ptr::{self, NonNull};
use std::sync::Once;

use async_trait::async_trait;
use lt_core::config::Device as ManagedDevice;
use lt_core::ports::{DeviceBackend, Endpoint, Features, ObservedDevices, PlatformError};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector,
    AudioObjectSetPropertyData, kAudioAggregateDeviceIsPrivateKey,
    kAudioAggregateDevicePropertyComposition, kAudioAggregateDevicePropertyFullSubDeviceList,
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyStreams, kAudioDevicePropertyTransportType,
    kAudioDeviceTransportTypeAggregate, kAudioDeviceTransportTypeVirtual,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyRunLoop, kAudioObjectPropertyElementMain, kAudioObjectPropertyName,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, Type};

use super::routing::{Device, Snapshot};

pub const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

pub struct CoreAudioDevices;

#[async_trait]
impl DeviceBackend for CoreAudioDevices {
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
        let snapshot = tokio::task::spawn_blocking(snapshot)
            .await
            .map_err(|e| PlatformError::Failed(e.to_string()))??;
        Ok(ObservedDevices {
            endpoints: snapshot
                .devices
                .iter()
                .flat_map(Device::endpoints)
                .collect(),
            default_sink: snapshot.default_device().and_then(Device::sink),
            ..ObservedDevices::default()
        })
    }

    async fn default_sink(&self) -> Result<Option<String>, PlatformError> {
        Ok(self.observe().await?.default_sink)
    }

    async fn create(&self, _: &ManagedDevice) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn remove(&self, _: &str) -> Result<bool, PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn check_persistence(&self) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn write_persistence(&self, _: &[ManagedDevice]) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn snapshot_persistence(&self) -> Result<Option<Vec<u8>>, PlatformError> {
        Err(PlatformError::Unsupported)
    }

    async fn restore_persistence(&self, _: Option<&[u8]>) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported)
    }
}

/// All devices except the private ones of this process, and the default output. Blocking.
pub fn snapshot() -> Result<Snapshot, PlatformError> {
    detach_from_main_loop();
    let ids: Vec<AudioObjectID> = list(
        SYSTEM,
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
    )
    .ok_or_else(|| PlatformError::ServerUnavailable("Core Audio lists no devices".into()))?;
    Ok(Snapshot {
        devices: ids.into_iter().filter_map(device).collect(),
        default_output: value(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice),
    })
}

/// `None` for a private device and for one that disappeared meanwhile.
fn device(id: AudioObjectID) -> Option<Device> {
    let transport: u32 = value(id, kAudioDevicePropertyTransportType).unwrap_or_default();
    let aggregate = transport == kAudioDeviceTransportTypeAggregate;
    if aggregate && is_private(id) {
        return None;
    }
    let uid = string(id, kAudioDevicePropertyDeviceUID)?;
    let rate: f64 = value(id, kAudioDevicePropertyNominalSampleRate)?;
    Some(Device {
        id,
        description: string(id, kAudioObjectPropertyName).unwrap_or_else(|| uid.clone()),
        uid,
        is_virtual: transport == kAudioDeviceTransportTypeVirtual,
        has_input: !streams(id, kAudioObjectPropertyScopeInput).is_empty(),
        has_output: !streams(id, kAudioObjectPropertyScopeOutput).is_empty(),
        rate: rate.round() as u32,
        parts: if aggregate { parts(id) } else { Vec::new() },
    })
}

fn is_private(aggregate: AudioObjectID) -> bool {
    // SAFETY: the property is a dictionary with string keys.
    let composition: Option<CFRetained<CFDictionary<CFString, CFType>>> =
        unsafe { object(aggregate, kAudioAggregateDevicePropertyComposition) };
    let key = kAudioAggregateDeviceIsPrivateKey
        .to_str()
        .expect("ASCII key");
    composition
        .and_then(|c| c.get(&CFString::from_str(key)))
        .and_then(|v| v.downcast_ref::<CFNumber>()?.as_i32())
        .is_some_and(|private| private != 0)
}

fn parts(aggregate: AudioObjectID) -> Vec<String> {
    // SAFETY: the property is an array of UID strings.
    let uids: Option<CFRetained<CFArray<CFString>>> =
        unsafe { object(aggregate, kAudioAggregateDevicePropertyFullSubDeviceList) };
    uids.map_or_default(|uids| uids.iter().map(|uid| uid.to_string()).collect())
}

/// Ids of the streams of `device` in one direction.
pub fn streams(device: AudioObjectID, scope: AudioObjectPropertyScope) -> Vec<AudioObjectID> {
    list(device, kAudioDevicePropertyStreams, scope).unwrap_or_default()
}

/// Lets Core Audio notify from a thread of its own. By default it uses the main run loop, and
/// without one, as in the CLI, changes of devices are never noticed.
fn detach_from_main_loop() {
    static DETACHED: Once = Once::new();
    DETACHED.call_once(|| {
        let mut address = address(
            kAudioHardwarePropertyRunLoop,
            kAudioObjectPropertyScopeGlobal,
        );
        let mut run_loop: *const c_void = ptr::null();
        // SAFETY: the property is a run loop reference, which may be null.
        let status = unsafe {
            AudioObjectSetPropertyData(
                SYSTEM,
                NonNull::from(&mut address),
                0,
                ptr::null(),
                size_of::<*const c_void>() as u32,
                NonNull::from(&mut run_loop).cast(),
            )
        };
        if status != 0 {
            tracing::warn!("Core Audio notifications: {}", status_text(status));
        }
    });
}

// ---------------------------------------------------------------- properties

pub fn address(
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// A Core Audio status, which usually is four characters.
pub fn status_text(status: i32) -> String {
    let bytes = status.to_be_bytes();
    if bytes.iter().all(u8::is_ascii_graphic) {
        format!("error '{}'", String::from_utf8_lossy(&bytes))
    } else {
        format!("error {status}")
    }
}

/// Plain C values that any bytes are valid for.
pub trait Plain: Copy {}
impl Plain for u32 {}
impl Plain for f64 {}
impl Plain for objc2_core_audio_types::AudioStreamBasicDescription {}

/// A global property of one value.
pub fn value<T: Plain>(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<T> {
    // SAFETY: any bytes are a valid `T`.
    unsafe { read(object, selector) }
}

/// A global property that is a string.
fn string(object_id: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<String> {
    // SAFETY: only used for string properties.
    let string: Option<CFRetained<CFString>> = unsafe { object(object_id, selector) };
    string.map(|s| s.to_string())
}

/// A global property that is a Core Foundation object.
///
/// # Safety
/// The property must be of type `T`.
unsafe fn object<T: Type>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
) -> Option<CFRetained<T>> {
    // SAFETY: a null reference is `None`; the caller of Core Audio owns the returned object.
    unsafe { read::<Option<NonNull<T>>>(object, selector)?.map(|o| CFRetained::from_raw(o)) }
}

/// # Safety
/// The bytes of the property must be a valid `T`.
unsafe fn read<T>(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<T> {
    let mut address = address(selector, kAudioObjectPropertyScopeGlobal);
    let mut size = size_of::<T>() as u32;
    let mut out = MaybeUninit::<T>::uninit();
    // SAFETY: `out` has room for `size` bytes and is read only when all were written.
    unsafe {
        let status = AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut out).cast(),
        );
        (status == 0 && size as usize == size_of::<T>()).then(|| out.assume_init())
    }
}

/// A property that is an array of ids.
fn list(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Option<Vec<AudioObjectID>> {
    let mut address = address(selector, scope);
    let address = NonNull::from(&mut address);
    let mut size = 0;
    // SAFETY: `ids` has room for `size` bytes, and Core Audio writes no more than that.
    unsafe {
        if AudioObjectGetPropertyDataSize(object, address, 0, ptr::null(), NonNull::from(&mut size))
            != 0
        {
            return None;
        }
        let mut ids = vec![0; size as usize / size_of::<AudioObjectID>()];
        let status = AudioObjectGetPropertyData(
            object,
            address,
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(ids.as_mut_slice()).cast(),
        );
        ids.truncate(size as usize / size_of::<AudioObjectID>());
        (status == 0).then_some(ids)
    }
}
