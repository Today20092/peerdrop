//! Files and folders that only this user can read, from the moment they exist
//! (v2 §8.2): tokens, keys, links with a secret, and what is written to
//! replace them.
//!
//! Do not receive files through a folder made here: on Windows a file that is
//! moved out of it stays private.

use std::fs::File;
use std::io;
use std::path::Path;

/// Makes a folder for secrets, and what is missing above it. What is made in
/// it later is private too. One that is there already becomes private, with
/// what it holds.
pub fn create_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match sys::create_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => protect(path),
        made => made,
    }
}

/// Makes a new file for a secret, open for writing. Never opens one that is
/// there.
pub fn create_file(path: &Path) -> io::Result<File> {
    sys::create_file(path)
}

/// Takes everybody else's access to a file or folder away, if they have any.
pub fn protect(path: &Path) -> io::Result<()> {
    if is_private(path)? {
        return Ok(());
    }
    sys::protect(path)
}

/// Whether nobody else was given access. An administrator can still take it.
pub fn is_private(path: &Path) -> io::Result<bool> {
    sys::is_private(path)
}

#[cfg(unix)]
mod sys {
    use std::fs::{DirBuilder, File, OpenOptions, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    pub(super) fn create_dir(path: &Path) -> io::Result<()> {
        DirBuilder::new().mode(0o700).create(path)
    }

    pub(super) fn create_file(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o600).open(path)
    }

    pub(super) fn protect(path: &Path) -> io::Result<()> {
        let mode = if path.is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, Permissions::from_mode(mode))
    }

    pub(super) fn is_private(path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o077 == 0)
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
        SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
        PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// A block that Windows gave, and wants back.
    struct Local(*mut core::ffi::c_void);

    impl Drop for Local {
        fn drop(&mut self) {
            // SAFETY: each one comes from a call that asks for `LocalFree`.
            unsafe { LocalFree(self.0) };
        }
    }

    fn check(ok: i32) -> io::Result<()> {
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn check_code(code: u32) -> io::Result<()> {
        if code == 0 {
            return Ok(());
        }
        Err(io::Error::from_raw_os_error(code as i32))
    }

    /// Takes a text that Windows allocated.
    fn text(from: *mut u16) -> String {
        let _free = Local(from.cast());
        // SAFETY: a wide string that ends in 0, and lives until `_free` goes.
        unsafe {
            let len = (0..).take_while(|n| *from.add(*n) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(from, len))
        }
    }

    /// The SID of the user this process runs as.
    fn me() -> io::Result<String> {
        // Room for a `TOKEN_USER` and the longest SID, and aligned for both.
        let mut buffer = [0u64; 16];
        let (mut token, mut len, mut sid) = (null_mut(), 0, null_mut());
        // SAFETY: the buffer is as long as it says, and outlives the pointer
        // into it that `user` holds.
        unsafe {
            check(OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY,
                &mut token,
            ))?;
            let token = OwnedHandle::from_raw_handle(token);
            check(GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &mut len,
            ))?;
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            check(ConvertSidToStringSidW(user.User.Sid, &mut sid))?;
        }
        Ok(text(sid))
    }

    /// This user and nobody else, and nothing from the folder above. In a
    /// folder, also for what is made there later.
    fn only_me(folder: bool) -> io::Result<Local> {
        let inherit = if folder { "OICI" } else { "" };
        let sddl = format!("D:P(A;{inherit};FA;;;{})", me()?);
        let sddl: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        // SAFETY: `sddl` ends in 0.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Local(descriptor))
    }

    /// Unlike std, these calls take no path over the old limit as it is.
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut path = std::path::absolute(path)?;
        if path.as_os_str().encode_wide().count() >= 248
            && let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        {
            path = std::fs::canonicalize(parent)?.join(name);
        }
        Ok(path.as_os_str().encode_wide().chain([0]).collect())
    }

    fn attributes(descriptor: &Local) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        }
    }

    pub(super) fn create_dir(path: &Path) -> io::Result<()> {
        let (path, only_me) = (wide(path)?, only_me(true)?);
        // SAFETY: the path ends in 0, and the descriptor lives until the end.
        check(unsafe { CreateDirectoryW(path.as_ptr(), &attributes(&only_me)) })
    }

    pub(super) fn create_file(path: &Path) -> io::Result<File> {
        let (path, only_me) = (wide(path)?, only_me(false)?);
        // SAFETY: as above, and the handle is new and nobody else's.
        unsafe {
            let handle = CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes(&only_me),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from_raw_handle(handle))
        }
    }

    pub(super) fn protect(path: &Path) -> io::Result<()> {
        let only_me = only_me(path.is_dir())?;
        let path = wide(path)?;
        let (mut present, mut defaulted) = (0, 0);
        let mut list: *mut ACL = null_mut();
        // SAFETY: `list` points into the descriptor, which lives until the end.
        let code = unsafe {
            check(GetSecurityDescriptorDacl(
                only_me.0,
                &mut present,
                &mut list,
                &mut defaulted,
            ))?;
            SetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                list,
                null(),
            )
        };
        match code {
            // A drive such as FAT, which has no permissions at all.
            ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED => Ok(()),
            code => check_code(code),
        }
    }

    /// The access list in text, such as `D:P(A;OICI;FA;;;S-1-5-21-...)`.
    fn access(descriptor: &Local) -> io::Result<String> {
        let mut sddl = null_mut();
        // SAFETY: the descriptor lives until the end.
        check(unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut sddl,
                null_mut(),
            )
        })?;
        Ok(text(sddl))
    }

    pub(super) fn is_private(path: &Path) -> io::Result<bool> {
        let folder = path.is_dir();
        let path = wide(path)?;
        let mut found = null_mut();
        // SAFETY: the path ends in 0, and `Local` frees what was found.
        check_code(unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut found,
            )
        })?;
        let found = access(&Local(found))?;
        // Both as Windows writes them: it has short names for some users.
        let wanted = access(&only_me(folder)?)?;
        let user = |list: &str| list.rsplit(';').next().map(str::to_owned);
        let alone = found.matches('(').count() == 1 && user(&found) == user(&wanted);
        // A file may have it from its folder, which must not take it from above
        // and must pass it on.
        Ok(alone && (!folder || found.starts_with("D:P") && found.contains("OICI")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn what_is_made_here_is_private_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("a").join("home");
        create_dir(&home).unwrap();
        assert!(is_private(&home).unwrap());
        // Outside of it too, as an exported link is.
        let link = dir.path().join("a.secret");
        create_file(&link).unwrap().write_all(b"x").unwrap();
        assert!(is_private(&link).unwrap());
        assert_eq!(std::fs::read(&link).unwrap(), b"x");
        let again = create_file(&link).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn what_an_earlier_version_made_becomes_private() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let token = home.join("token");
        std::fs::write(&token, "x").unwrap();
        #[cfg(unix)]
        for (path, mode) in [(&home, 0o755), (&token, 0o644)] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        assert!(!is_private(&home).unwrap() && !is_private(&token).unwrap());
        create_dir(&home).unwrap();
        assert!(is_private(&home).unwrap());
        // On Windows that reaches what is in there.
        #[cfg(unix)]
        protect(&token).unwrap();
        assert!(is_private(&token).unwrap());
        assert_eq!(std::fs::read(&token).unwrap(), b"x");
    }

    #[test]
    fn a_long_path_is_private_too() {
        let dir = tempfile::tempdir().unwrap();
        let mut deep = dir.path().to_path_buf();
        for _ in 0..8 {
            deep.push("n".repeat(40));
        }
        create_dir(&deep).unwrap();
        drop(create_file(&deep.join("key")).unwrap());
        assert!(is_private(&deep.join("key")).unwrap());
    }
}
