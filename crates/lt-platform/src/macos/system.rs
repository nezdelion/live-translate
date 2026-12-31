//! Settings of macOS.

use objc2_core_foundation::{CFArray, CFLocale, CFString};

/// The first of the preferred languages, for example `zh-Hans-CN`.
pub fn preferred_language() -> Option<String> {
    let languages = CFLocale::preferred_languages()?;
    // SAFETY: the array holds language names.
    let languages: &CFArray<CFString> = unsafe { languages.cast_unchecked() };
    languages.get(0).map(|language| language.to_string())
}
