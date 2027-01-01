//! Folders held open by handle. Every step below one takes a single name and
//! follows no link, so a folder that is swapped for a link while a transfer
//! runs cannot lead outside.
//!
//! What this reaches: a link is refused at the call that would go through it,
//! on every system. On Windows a folder also cannot be moved while something
//! below it is held. On Unix it can: someone with write access here who moves
//! a real folder away in the moment between entering it and the final rename
//! takes that one file along.

use std::fs::File;
use std::io;
use std::path::{Component, Path};

#[derive(Debug)]
pub(crate) struct Dir(File);

/// Tells one folder from every other.
#[cfg(feature = "unstable-receive-grants")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    /// Of the drive it is on. May be another one after a restart.
    pub(crate) drive: u64,
    /// Its file number on that drive.
    pub(crate) number: String,
    /// When it was made, in nanoseconds since 1970, if the system says so. A
    /// file number can be given to a new folder; the two together cannot.
    pub(crate) made_ns: Option<u64>,
}

impl Dir {
    /// Opens the folder a person named, also through a link.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        sys::open(path).map(Self)
    }

    /// Opens the folder at `path`, unless a link is there.
    #[cfg(feature = "unstable-receive-grants")]
    pub(crate) fn open_itself(path: &Path) -> io::Result<Self> {
        sys::open_itself(path).map(Self)
    }

    /// What this folder is, whatever its name.
    #[cfg(feature = "unstable-receive-grants")]
    pub(crate) fn identity(&self) -> io::Result<Identity> {
        let (drive, number) = sys::number(&self.0)?;
        // Some systems say 1970 when they do not know.
        let made = self.0.metadata()?.created().ok();
        let made = made.and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
        let made_ns = made.and_then(|at| u64::try_from(at.as_nanos()).ok());
        Ok(Identity {
            drive,
            number,
            made_ns: made_ns.filter(|ns| *ns != 0),
        })
    }

    /// The folder `name` in this one, made if it is missing and `make` says
    /// so. A link, a file, or (on Windows) the short name of another folder is
    /// [`io::ErrorKind::NotADirectory`].
    pub(crate) fn enter(&self, name: &str, make: bool) -> io::Result<Self> {
        sys::enter(&self.0, plain(name)?, make, true).map(Self)
    }

    /// Like [`enter`](Self::enter), without syncing the parent directory when
    /// creating a new folder. For temporary staging folders whose entries are
    /// never reported as saved until published elsewhere.
    pub(crate) fn enter_temp(&self, name: &str, make: bool) -> io::Result<Self> {
        sys::enter(&self.0, plain(name)?, make, false).map(Self)
    }

    /// Opens the file `name` for reading. A link is an error.
    pub(crate) fn read(&self, name: &str) -> io::Result<File> {
        sys::read(&self.0, plain(name)?)
    }

    /// Opens the file at `path` below this folder for reading.
    pub(crate) fn read_below(&self, path: &Path) -> io::Result<File> {
        let mut names = path.components().map(|part| match part {
            Component::Normal(name) => name.to_str().ok_or_else(bad_name),
            _ => Err(bad_name()),
        });
        let file = names.next_back().ok_or_else(bad_name)??;
        let mut at = None;
        for name in names {
            at = Some(at.as_ref().unwrap_or(self).enter(name?, false)?);
        }
        at.as_ref().unwrap_or(self).read(file)
    }

    /// Makes the file `name`, or opens the one there when `new` is false.
    pub(crate) fn write(self, name: &str, new: bool) -> io::Result<Unpublished> {
        let file = sys::write(&self.0, plain(name)?, new)?;
        Ok(Unpublished {
            file,
            #[cfg(unix)]
            at: (self, name.to_owned()),
        })
    }

    pub(crate) fn remove_file(&self, name: &str) -> io::Result<()> {
        sys::remove(&self.0, plain(name)?, false)
    }

    /// Removes the folder `name` if it is empty.
    pub(crate) fn remove_dir(&self, name: &str) -> io::Result<()> {
        sys::remove(&self.0, plain(name)?, true)
    }

    /// Makes the link `name` to `target` in this folder, which it never
    /// replaces. Only on Unix: Windows makes links by path alone.
    pub(crate) fn link(&self, name: &str, target: &str) -> io::Result<()> {
        #[cfg(unix)]
        return sys::link(&self.0, plain(name)?, target);
        #[cfg(windows)]
        {
            let _ = (name, target);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// Makes new names in this folder last through a power cut. Windows has
    /// no such call for a folder: there a sync of the file keeps its name.
    #[cfg(unix)]
    pub(crate) fn sync(&self) -> io::Result<()> {
        sys::sync(&self.0)
    }
}

/// A file under its temporary name.
#[derive(Debug)]
pub(crate) struct Unpublished {
    pub(crate) file: File,
    #[cfg(unix)]
    at: (Dir, String),
}

impl Unpublished {
    /// Marks the file as one that came from somebody else. `false`: this
    /// system has such a mark and this disk has no place for it.
    pub(crate) fn mark(&self) -> io::Result<bool> {
        sys::mark(&self.file)
    }

    /// Gives the file its final name. A name that is taken is
    /// [`io::ErrorKind::AlreadyExists`], unless `replace` is set. Until
    /// [`Dir::sync`] (Unix) or a sync of the file (Windows), a power cut may
    /// undo it.
    pub(crate) fn publish(&self, to: &Dir, name: &str, replace: bool) -> io::Result<()> {
        let name = plain(name)?;
        // shortcut: another process can still take the name between this check
        // and the rename. Hold a lock on the file if two must share a folder.
        #[cfg(unix)]
        if !sys::is_at(&self.file, &self.at.0.0, &self.at.1)? {
            return Err(io::Error::other("another program took the temporary name"));
        }
        #[cfg(unix)]
        sys::rename(&self.at.0.0, &self.at.1, &to.0, name, replace)?;
        #[cfg(windows)]
        sys::rename(&self.file, &to.0, name, replace)?;
        // The caller makes the name last: one sync can serve many files.
        Ok(())
    }

    /// Writing far behind the end then costs no room for what is between, where
    /// the disk can do that. Unix files always do.
    pub(crate) fn sparse(&self, on: bool) {
        #[cfg(windows)]
        sys::sparse(&self.file, on);
        #[cfg(not(windows))]
        let _ = on;
    }

    pub(crate) fn remove(&self) -> io::Result<()> {
        #[cfg(unix)]
        return self.at.0.remove_file(&self.at.1);
        #[cfg(windows)]
        sys::remove_open(&self.file)
    }
}

/// The room that a file takes on its disk, which holes make less than its
/// length. It may grow by itself, as APFS fills short holes some time after
/// the write, and that room is then gone from the disk as well.
pub(crate) fn taken(file: &File) -> io::Result<u64> {
    #[cfg(unix)]
    return Ok(std::os::unix::fs::MetadataExt::blocks(&file.metadata()?) * 512);
    #[cfg(windows)]
    sys::taken(file)
}

fn bad_name() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}

/// `name`, if it is one name and nothing the system reads as more.
fn plain(name: &str) -> io::Result<&str> {
    let separates = |c| matches!(c, '/' | '\0') || (cfg!(windows) && matches!(c, '\\' | ':'));
    if matches!(name, "" | "." | "..") || name.contains(separates) {
        return Err(bad_name());
    }
    Ok(name)
}

#[cfg(unix)]
mod sys {
    use std::ffi::{CStr, CString, c_int};
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // Needs no right to list the folder, where the system has such a flag.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const FOLDER: c_int = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    const FOLDER: c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    const IN: c_int = libc::O_NOFOLLOW | libc::O_CLOEXEC;

    fn done(result: c_int) -> io::Result<c_int> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result)
        }
    }

    fn file(fd: c_int) -> io::Result<File> {
        // SAFETY: `fd` was just opened, and nobody else has it.
        done(fd).map(|fd| unsafe { File::from_raw_fd(fd) })
    }

    fn openat(dir: &File, name: &CStr, flags: c_int) -> io::Result<File> {
        let mode: libc::c_uint = 0o666;
        // SAFETY: `name` is a C string, and `dir` is open.
        file(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) })
    }

    pub(super) fn open(path: &Path) -> io::Result<File> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: `path` is a C string.
        file(unsafe { libc::open(path.as_ptr(), FOLDER) })
    }

    #[cfg(feature = "unstable-receive-grants")]
    pub(super) fn open_itself(path: &Path) -> io::Result<File> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: `path` is a C string.
        file(unsafe { libc::open(path.as_ptr(), FOLDER | IN) })
    }

    /// The drive and the file number.
    #[cfg(feature = "unstable-receive-grants")]
    pub(super) fn number(dir: &File) -> io::Result<(u64, String)> {
        use std::os::unix::fs::MetadataExt;
        let told = dir.metadata()?;
        Ok((told.dev(), told.ino().to_string()))
    }

    pub(super) fn enter(dir: &File, name: &str, make: bool, sync_parent: bool) -> io::Result<File> {
        let name = CString::new(name)?;
        if make {
            // SAFETY: `name` is a C string, and `dir` is open.
            match done(unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o777) }) {
                Ok(_) if sync_parent => sync(dir)?,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        openat(dir, &name, FOLDER | IN).map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => io::ErrorKind::NotADirectory.into(),
            _ => e,
        })
    }

    pub(super) fn read(dir: &File, name: &str) -> io::Result<File> {
        // A pipe in the file's place must not keep us waiting.
        let flags = libc::O_RDONLY | libc::O_NONBLOCK | IN;
        regular(openat(dir, &CString::new(name)?, flags)?)
    }

    pub(super) fn write(dir: &File, name: &str, new: bool) -> io::Result<File> {
        let new = if new { libc::O_CREAT | libc::O_EXCL } else { 0 };
        let flags = libc::O_RDWR | libc::O_NONBLOCK | new | IN;
        regular(openat(dir, &CString::new(name)?, flags)?)
    }

    fn regular(file: File) -> io::Result<File> {
        if file.metadata()?.is_file() {
            Ok(file)
        } else {
            Err(io::Error::other("not a file"))
        }
    }

    pub(super) fn remove(dir: &File, name: &str, folder: bool) -> io::Result<()> {
        let name = CString::new(name)?;
        let flags = if folder { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: `name` is a C string, and `dir` is open.
        done(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) }).map(drop)
    }

    /// Whether `name` in `dir` is this very file.
    pub(super) fn is_at(file: &File, dir: &File, name: &str) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        let mine = file.metadata()?;
        let there = read(dir, name)?.metadata()?;
        Ok((mine.dev(), mine.ino()) == (there.dev(), there.ino()))
    }

    pub(super) fn link(dir: &File, name: &str, target: &str) -> io::Result<()> {
        let (name, target) = (CString::new(name)?, CString::new(target)?);
        // SAFETY: both are C strings, and `dir` is open.
        let made = unsafe { libc::symlinkat(target.as_ptr(), dir.as_raw_fd(), name.as_ptr()) };
        done(made).map(drop)
    }

    pub(super) fn sync(dir: &File) -> io::Result<()> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        openat(dir, c".", flags)?.sync_all()
    }

    pub(super) fn rename(
        from: &File,
        old: &str,
        to: &File,
        new: &str,
        replace: bool,
    ) -> io::Result<()> {
        let (old, new) = (CString::new(old)?, CString::new(new)?);
        let (from, to) = (from.as_raw_fd(), to.as_raw_fd());
        // SAFETY: both names are C strings, and both folders are open.
        let over = || done(unsafe { libc::renameat(from, old.as_ptr(), to, new.as_ptr()) });
        if replace {
            return over().map(drop);
        }
        match rename_new(from, &old, to, &new) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {}
            ended => return ended,
        }
        // A hard link fails on a taken name too.
        // SAFETY: as above.
        let linked = unsafe { libc::linkat(from, old.as_ptr(), to, new.as_ptr(), 0) };
        match done(linked) {
            Ok(_) => {
                // SAFETY: as above.
                let _ = unsafe { libc::unlinkat(from, old.as_ptr(), 0) };
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            // This filesystem has neither: hold the name with an empty file,
            // then replace that.
            Err(_) => {
                let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | IN;
                // SAFETY: as above.
                file(unsafe { libc::openat(to, new.as_ptr(), flags, 0o666 as libc::c_uint) })?;
                over().map(drop).inspect_err(|_| {
                    // SAFETY: as above.
                    let _ = unsafe { libc::unlinkat(to, new.as_ptr(), 0) };
                })
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn rename_new(from: c_int, old: &CStr, to: c_int, new: &CStr) -> io::Result<()> {
        // SAFETY: both names are C strings, and both folders are open.
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                from,
                old.as_ptr(),
                to,
                new.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        done(result as c_int).map(drop)
    }

    #[cfg(target_vendor = "apple")]
    fn rename_new(from: c_int, old: &CStr, to: c_int, new: &CStr) -> io::Result<()> {
        // SAFETY: both names are C strings, and both folders are open.
        let result =
            unsafe { libc::renameatx_np(from, old.as_ptr(), to, new.as_ptr(), libc::RENAME_EXCL) };
        done(result).map(drop)
    }

    /// Android's older versions end a process that makes this call.
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    fn rename_new(_: c_int, _: &CStr, _: c_int, _: &CStr) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(target_os = "macos")]
    pub(super) fn mark(file: &File) -> io::Result<bool> {
        use std::time::SystemTime;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs());
        // Flags (downloaded, not opened yet), time in hex, app, event id.
        let value = format!("0081;{now:x};PeerDrop;");
        // SAFETY: the name is a C string, and `value` is as long as it says.
        let result = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"com.apple.quarantine".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        match done(result) {
            Ok(_) => Ok(true),
            Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// No such mark exists here.
    #[cfg(not(target_os = "macos"))]
    #[allow(clippy::unnecessary_wraps)]
    pub(super) fn mark(_: &File) -> io::Result<bool> {
        Ok(true)
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::{self, Write};
    use std::mem::{offset_of, size_of};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::ptr;

    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
        FILE_OPEN_REPARSE_POINT, FILE_OVERWRITE_IF, FILE_RENAME_INFORMATION,
        FILE_SYNCHRONOUS_IO_NONALERT, FileRenameInformation, NtCreateFile, NtSetInformationFile,
    };
    use windows_sys::Win32::Foundation::{
        ERROR_DELETE_PENDING, ERROR_INVALID_PARAMETER, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE, NTSTATUS, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError,
        STATUS_DELETE_PENDING, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_TRAVERSE, FileAttributeTagInfo,
        FileDispositionInfo, FileDispositionInfoEx, FileStandardInfo, GetFileInformationByHandleEx,
        GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, ReOpenFile, SYNCHRONIZE,
        SetFileInformationByHandle,
    };
    #[cfg(feature = "unstable-receive-grants")]
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FileIdInfo,
    };
    use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
    use windows_sys::Win32::System::Ioctl::{FILE_SET_SPARSE_BUFFER, FSCTL_SET_SPARSE};
    use windows_sys::Win32::System::SystemServices::{
        FILE_NAMED_STREAMS, FILE_SUPPORTS_REPARSE_POINTS,
    };

    /// `FILE_TRAVERSE` also makes the share mode count.
    const FOLDER: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    /// Without `FILE_SHARE_DELETE`: a folder that is held cannot be moved.
    const SHARE_FOLDER: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

    fn done(status: NTSTATUS) -> io::Result<()> {
        if status >= 0 {
            return Ok(());
        }
        let code = if status == STATUS_DELETE_PENDING {
            // Windows would call it "access denied", but this one passes.
            ERROR_DELETE_PENDING
        } else {
            // SAFETY: takes any status.
            unsafe { RtlNtStatusToDosError(status) }
        };
        Err(io::Error::from_raw_os_error(code as i32))
    }

    fn yes(result: windows_sys::core::BOOL) -> io::Result<()> {
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    struct How {
        access: u32,
        share: u32,
        disposition: u32,
        options: u32,
    }

    /// Opens `name` relative to `at`, and the link itself if it is one.
    fn open_in(at: &File, name: &str, how: &How) -> io::Result<File> {
        let mut name: Vec<u16> = name.encode_utf16().collect();
        let bytes = u16::try_from(name.len() * 2).map_err(|_| super::bad_name())?;
        let name = UNICODE_STRING {
            Length: bytes,
            MaximumLength: bytes,
            Buffer: name.as_mut_ptr(),
        };
        let object = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: at.as_raw_handle(),
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: ptr::null(),
            SecurityQualityOfService: ptr::null(),
        };
        let mut status = IO_STATUS_BLOCK::default();
        let mut handle: HANDLE = ptr::null_mut();
        // SAFETY: every pointer is to a value that outlives the call.
        done(unsafe {
            NtCreateFile(
                &mut handle,
                how.access | SYNCHRONIZE,
                &object,
                &mut status,
                ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                how.share,
                how.disposition,
                how.options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                ptr::null(),
                0,
            )
        })?;
        // SAFETY: `handle` was just opened, and nobody else has it.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// A second handle to the same file, whatever is at its name now.
    fn reopen(file: &File, access: u32) -> io::Result<File> {
        // SAFETY: `file` is open.
        let handle = unsafe { ReOpenFile(file.as_raw_handle(), access, SHARE_ALL, 0) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `handle` was just opened, and nobody else has it.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// The reparse tag, or 0.
    fn tag(file: &File) -> io::Result<u32> {
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: `info` is as large as the call is told.
        let told = yes(unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileAttributeTagInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        });
        if let Err(error) = told {
            // exFAT does not know this question, and has no links.
            let unknown = error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
            return if unknown && lacks(file, FILE_SUPPORTS_REPARSE_POINTS) {
                Ok(0)
            } else {
                Err(error)
            };
        }
        let tagged = info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        Ok(if tagged { info.ReparseTag } else { 0 })
    }

    /// A symlink, a junction or another name for something elsewhere. Other
    /// tags, such as OneDrive's, are on the file itself.
    fn is_link(tag: u32) -> bool {
        tag & 0x2000_0000 != 0
    }

    pub(super) fn open(path: &Path) -> io::Result<File> {
        File::options()
            .access_mode(FOLDER)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .and_then(|dir| {
                if dir.metadata()?.is_dir() {
                    Ok(dir)
                } else {
                    Err(io::ErrorKind::NotADirectory.into())
                }
            })
    }

    #[cfg(feature = "unstable-receive-grants")]
    pub(super) fn open_itself(path: &Path) -> io::Result<File> {
        let found = File::options()
            .access_mode(FOLDER)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if is_link(tag(&found)?) || !found.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(found)
    }

    /// The drive and the file number. FAT has no lasting one, and says so.
    #[cfg(feature = "unstable-receive-grants")]
    pub(super) fn number(dir: &File) -> io::Result<(u64, String)> {
        let mut info = FILE_ID_INFO::default();
        // SAFETY: `info` is as large as the call is told.
        yes(unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                FileIdInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        })?;
        let number = data_encoding::HEXLOWER.encode(&info.FileId.Identifier);
        Ok((info.VolumeSerialNumber, number))
    }

    pub(super) fn enter(
        dir: &File,
        name: &str,
        make: bool,
        _sync_parent: bool,
    ) -> io::Result<File> {
        let how = How {
            access: FOLDER,
            share: SHARE_FOLDER,
            disposition: if make { FILE_OPEN_IF } else { FILE_OPEN },
            options: FILE_DIRECTORY_FILE,
        };
        let found = open_in(dir, name, &how)?;
        if is_link(tag(&found)?) || !named(&found, name) {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(found)
    }

    /// Whether `name` is the folder's own name, and not its short one.
    fn named(dir: &File, name: &str) -> bool {
        if !name.contains('~') {
            return true;
        }
        let mut path = vec![0; 32 * 1024];
        // SAFETY: `path` is as long as the call is told.
        let len = unsafe {
            GetFinalPathNameByHandleW(dir.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0)
        };
        let path = path.get(..len as usize).unwrap_or_default();
        let path = String::from_utf16_lossy(path);
        let real = path.rsplit('\\').next().unwrap_or_default();
        crate::path::fold(real) == crate::path::fold(name)
    }

    pub(super) fn read(dir: &File, name: &str) -> io::Result<File> {
        let how = How {
            access: GENERIC_READ,
            share: SHARE_ALL,
            disposition: FILE_OPEN,
            options: FILE_NON_DIRECTORY_FILE,
        };
        let file = open_in(dir, name, &how)?;
        match tag(&file)? {
            0 => Ok(file),
            tag if is_link(tag) => Err(io::Error::other("a link")),
            // Opened as it is, OneDrive's placeholder has no contents.
            _ => reopen(&file, GENERIC_READ),
        }
    }

    pub(super) fn write(dir: &File, name: &str, new: bool) -> io::Result<File> {
        let how = How {
            access: GENERIC_READ | GENERIC_WRITE | DELETE,
            // Nobody else writes: the bytes that were checked are published.
            share: FILE_SHARE_READ | FILE_SHARE_DELETE,
            disposition: if new { FILE_CREATE } else { FILE_OPEN },
            options: FILE_NON_DIRECTORY_FILE,
        };
        let file = open_in(dir, name, &how)?;
        if is_link(tag(&file)?) {
            return Err(io::Error::other("a link"));
        }
        Ok(file)
    }

    pub(super) fn remove(dir: &File, name: &str, folder: bool) -> io::Result<()> {
        let kind = if folder {
            FILE_DIRECTORY_FILE
        } else {
            FILE_NON_DIRECTORY_FILE
        };
        let how = How {
            access: DELETE,
            share: SHARE_ALL,
            disposition: FILE_OPEN,
            options: kind,
        };
        delete(&open_in(dir, name, &how)?)
    }

    pub(super) fn remove_open(file: &File) -> io::Result<()> {
        // The name goes when the handle that deletes it closes, and others
        // may still have this one.
        delete(&reopen(file, DELETE)?)
    }

    fn delete(file: &File) -> io::Result<()> {
        let now = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        };
        // SAFETY: `now` is what this class takes, and as large.
        let result = yes(unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfoEx,
                (&raw const now).cast(),
                size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
            )
        });
        match result {
            Err(e) if e.kind() != io::ErrorKind::DirectoryNotEmpty => {}
            ended => return ended,
        }
        // FAT knows only the older way.
        let soon = FILE_DISPOSITION_INFO {
            DeleteFile: true.into(),
        };
        // SAFETY: `soon` is what this class takes, and as large.
        yes(unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const soon).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        })
    }

    /// The native call: the Win32 one refuses a folder handle.
    pub(super) fn rename(file: &File, to: &File, name: &str, replace: bool) -> io::Result<()> {
        let name: Vec<u16> = name.encode_utf16().collect();
        let at = offset_of!(FILE_RENAME_INFORMATION, FileName);
        let len = (at + name.len() * 2).max(size_of::<FILE_RENAME_INFORMATION>());
        // Of u64, so that it is aligned for the struct.
        let mut buffer = vec![0u64; len.div_ceil(8)];
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: `buffer` holds the struct and the whole name after it.
        done(unsafe {
            (*info).Anonymous.ReplaceIfExists = replace.into();
            (*info).RootDirectory = to.as_raw_handle();
            (*info).FileNameLength = (name.len() * 2) as u32;
            let place = info.cast::<u8>().add(at).cast::<u16>();
            ptr::copy_nonoverlapping(name.as_ptr(), place, name.len());
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut status,
                info.cast::<c_void>(),
                len as u32,
                FileRenameInformation,
            )
        })
    }

    /// FAT has no sparse files: there the system writes zeros.
    pub(super) fn sparse(file: &File, on: bool) {
        let wish = FILE_SET_SPARSE_BUFFER {
            SetSparse: on.into(),
        };
        let mut returned = 0;
        // SAFETY: `wish` is what this code takes, and as large.
        unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_SPARSE,
                (&raw const wish).cast(),
                size_of::<FILE_SET_SPARSE_BUFFER>() as u32,
                ptr::null_mut(),
                0,
                &mut returned,
                ptr::null_mut(),
            )
        };
    }

    pub(super) fn taken(file: &File) -> io::Result<u64> {
        let mut info = FILE_STANDARD_INFO::default();
        // SAFETY: `info` is as large as the call is told.
        yes(unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStandardInfo,
                (&raw mut info).cast(),
                size_of::<FILE_STANDARD_INFO>() as u32,
            )
        })?;
        Ok(info.AllocationSize.try_into().unwrap_or(0))
    }

    /// Writes the Mark of the Web, zone 3: from the internet.
    pub(super) fn mark(file: &File) -> io::Result<bool> {
        let how = How {
            access: GENERIC_WRITE,
            share: SHARE_ALL,
            disposition: FILE_OVERWRITE_IF,
            options: FILE_NON_DIRECTORY_FILE,
        };
        let written = open_in(file, ":Zone.Identifier", &how)
            .and_then(|mut stream| stream.write_all(b"[ZoneTransfer]\r\nZoneId=3\r\n"));
        match written {
            Ok(()) => Ok(true),
            Err(error) => failed_mark(file, error),
        }
    }

    fn failed_mark(file: &File, error: io::Error) -> io::Result<bool> {
        if lacks(file, FILE_NAMED_STREAMS) {
            Ok(false)
        } else {
            Err(error)
        }
    }

    /// Whether the volume of `file` says that it does not have `feature`. A
    /// volume that does not answer says nothing.
    fn lacks(file: &File, feature: u32) -> bool {
        let mut flags = 0;
        // SAFETY: `flags` is writable, and null leaves the rest out.
        let known = unsafe {
            GetVolumeInformationByHandleW(
                file.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
                ptr::null_mut(),
                0,
            )
        };
        known != 0 && flags & feature == 0
    }

    #[cfg(test)]
    fn root(volume: &str) -> io::Result<File> {
        File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(volume)
    }

    #[test]
    fn only_a_volume_that_says_it_has_no_links_may_not_know_about_them() -> io::Result<()> {
        // Both answer the question for the tag as exFAT does. The pipes are a
        // volume without links. The null device has no volume to ask.
        assert_eq!(tag(&root(r"\\.\pipe\")?)?, 0);
        let error = tag(&File::open(r"\\.\NUL")?).map_err(|e| e.raw_os_error());
        assert_eq!(error, Err(Some(ERROR_INVALID_PARAMETER as i32)));
        Ok(())
    }

    #[test]
    fn an_unknown_volume_does_not_excuse_a_failed_mark() -> io::Result<()> {
        // The null device has a valid file handle but no volume to query.
        let file = File::open(r"\\.\NUL")?;
        let denied = io::ErrorKind::PermissionDenied;
        let result = failed_mark(&file, denied.into());
        assert_eq!(result.map_err(|e| e.kind()), Err(denied));
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A folder that this user may write to but not read, such as an inbox
    /// that others drop files in, cannot be synced (v2 §9.2).
    #[test]
    fn a_file_with_its_name_is_saved_also_where_the_folder_cannot_be_synced() {
        let folder = tempfile::tempdir().unwrap();
        let inbox = folder.path().join("inbox");
        std::fs::create_dir(&inbox).unwrap();
        let to = Dir::open(&inbox).unwrap();
        let parts = Dir::open(folder.path()).unwrap();
        let file = parts.write("a.part", true).unwrap();
        std::fs::set_permissions(&inbox, std::fs::Permissions::from_mode(0o300)).unwrap();
        // Root may list it anyway, and then this shows nothing.
        if std::fs::read_dir(&inbox).is_ok() {
            std::fs::set_permissions(&inbox, std::fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        let published = file.publish(&to, "a.txt", false);
        std::fs::set_permissions(&inbox, std::fs::Permissions::from_mode(0o700)).unwrap();
        published.unwrap();
        assert!(inbox.join("a.txt").exists());
    }

    /// Two programs that save into one folder: what one of them checked is
    /// not what the other left under the temporary name.
    #[test]
    fn a_file_whose_temporary_name_was_taken_is_not_published() {
        let folder = tempfile::tempdir().unwrap();
        let open = || Dir::open(folder.path()).unwrap();
        let checked = open().write("a.part", true).unwrap();
        std::fs::remove_file(folder.path().join("a.part")).unwrap();
        let other = open().write("a.part", true).unwrap();
        checked.publish(&open(), "a.txt", false).unwrap_err();
        assert!(!folder.path().join("a.txt").exists());
        other.publish(&open(), "a.txt", false).unwrap();
        assert!(folder.path().join("a.txt").exists());
    }
}
