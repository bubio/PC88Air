use std::ffi::CStr;

/// Makes Xlib read SDL's UTF-8 window titles as UTF-8.
///
/// Rust programs start in the "C" locale, where Xlib takes every byte of a
/// title for a Latin-1 character. SDL leaves the locale to the application.
/// Only the character type changes, so number formats stay the same. The
/// fallbacks cover a user locale that is not installed or not UTF-8.
///
/// Call this before starting SDL and other threads.
pub(crate) fn use_utf8() {
    for name in [c"", c"C.UTF-8", c"en_US.UTF-8"] {
        // SAFETY: `name` is NUL-terminated, and the caller runs this before
        // other threads that could use the locale.
        let set = unsafe { !libc::setlocale(libc::LC_CTYPE, name.as_ptr()).is_null() };
        if set && is_utf8() {
            return;
        }
    }
}

fn is_utf8() -> bool {
    // SAFETY: `nl_langinfo` returns a NUL-terminated string, which is read
    // before the locale can change again.
    let codeset = unsafe { CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) };
    codeset == c"UTF-8"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn use_utf8_selects_a_utf8_character_type() {
        use_utf8();
        assert!(is_utf8());
    }
}
