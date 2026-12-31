//! Which process may put its window in front.

use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

/// Passes the right of this process on; without the right nothing changes.
pub fn allow() {
    // SAFETY: no memory is involved.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}
