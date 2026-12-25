//! Microphone permission. macOS gives silence instead of any input, a loopback driver
//! included, to an app without it.

use std::sync::Mutex;

use block2::RcBlock;
use lt_core::ports::PlatformError;
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_foundation::NSProcessInfo;
use tokio::sync::oneshot;

/// Checks the permission and asks the user when they have not decided yet.
pub async fn microphone() -> Result<(), PlatformError> {
    // SAFETY: reads a constant of the framework.
    let audio = unsafe { AVMediaTypeAudio }.expect("AVFoundation has the audio type");
    // SAFETY: `audio` is one of the two types allowed here.
    let allowed = match unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) } {
        AVAuthorizationStatus::Authorized => true,
        AVAuthorizationStatus::NotDetermined => {
            let (tx, rx) = oneshot::channel();
            let tx = Mutex::new(Some(tx));
            {
                let answer = RcBlock::new(move |granted: Bool| {
                    if let Some(tx) = tx.lock().expect("permission answer").take() {
                        let _ = tx.send(granted.as_bool());
                    }
                });
                // SAFETY: as above; the block may run on any thread.
                unsafe {
                    AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &answer);
                }
            }
            rx.await.unwrap_or(false)
        }
        _ => false,
    };
    if allowed {
        return Ok(());
    }
    let major = NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion;
    let place = if major >= 13 {
        "System Settings, Privacy & Security, Microphone"
    } else {
        "System Preferences, Security & Privacy, Privacy, Microphone"
    };
    Err(PlatformError::Failed(format!(
        "the microphone is not allowed, and macOS needs that for any input; allow it for this \
         app, or for the terminal it runs in, in {place}"
    )))
}
