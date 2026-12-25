//! Errors of a program without a console.

use std::os::windows::io::AsRawHandle;

use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

/// Shows `message` when nothing reads stderr, as after a start from Explorer.
pub fn show_unread(message: &str) {
    if std::io::stderr().as_raw_handle().is_null() {
        // SAFETY: both strings live through the call.
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(message),
                w!("Live Translate"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}
