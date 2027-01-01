//! The home folders of the user, which no grant may reach (G7).

use std::path::PathBuf;

/// The one that the environment names and the one of the account. They differ
/// where somebody set `HOME`, and then each of them holds settings.
pub(super) fn homes() -> Vec<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(home) = crate::state::lock(&HOME).clone() {
        return vec![home];
    }
    let known = [std::env::home_dir(), of_account()].into_iter().flatten();
    known.filter(|home| !home.as_os_str().is_empty()).collect()
}

/// Debug builds only: tests receive into temporary folders, which on Windows
/// are among the settings below the real home folder.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn see_home_as(home: PathBuf) {
    *crate::state::lock(&HOME) = Some(home);
}

#[cfg(debug_assertions)]
static HOME: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(unix)]
fn of_account() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = [0; 16 * 1024];
    let mut entry = std::mem::MaybeUninit::uninit();
    let mut found = std::ptr::null_mut();
    // SAFETY: the buffer is as long as it says. Where `found` is set, `entry` is
    // too, and its texts end in 0 and live in the buffer.
    unsafe {
        let error = libc::getpwuid_r(
            libc::getuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        );
        if error != 0 {
            return None;
        }
        let dir = found.as_ref()?.pw_dir;
        if dir.is_null() {
            return None;
        }
        let home = CStr::from_ptr(dir);
        Some(OsStr::from_bytes(home.to_bytes()).into())
    }
}

#[cfg(windows)]
fn of_account() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;

    /// Stands for the token of this process, and needs no closing.
    const OF_THIS_PROCESS: isize = -4;
    let mut buffer = vec![0u16; 32 * 1024];
    let mut len = buffer.len() as u32;
    // SAFETY: the buffer is as long as it says.
    let ok =
        unsafe { GetUserProfileDirectoryW(OF_THIS_PROCESS as _, buffer.as_mut_ptr(), &mut len) };
    let end = buffer.iter().position(|unit| *unit == 0)?;
    (ok != 0).then(|| std::ffi::OsString::from_wide(&buffer[..end]).into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn the_account_has_a_home_whatever_the_environment_says() {
        let home = super::of_account().unwrap();
        assert!(home.is_absolute(), "{home:?}");
    }
}
