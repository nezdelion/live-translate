//! Language of the Windows interface.

use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows::core::PWSTR;

/// The first of the preferred languages, for example `de-DE`.
pub fn preferred() -> Option<String> {
    let (mut count, mut len) = (0, 0);
    // SAFETY: without a buffer the call only writes the length it needs.
    unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &raw mut count, None, &raw mut len) }
        .ok()?;
    let mut names = vec![0; len as usize];
    let buffer = PWSTR(names.as_mut_ptr());
    // SAFETY: the buffer has `len` characters.
    unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &raw mut count,
            Some(buffer),
            &raw mut len,
        )
    }
    .ok()?;
    // Every name ends with a zero.
    let first = names.split(|&c| c == 0).next()?;
    String::from_utf16(first).ok()
}
