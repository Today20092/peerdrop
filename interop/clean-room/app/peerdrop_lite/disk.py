"""Folders that are held open, and reached one name at a time through no link (§9.2).

Every operation is below a folder that is already open. A folder that somebody swaps for a link in
the meantime leads nowhere, because nothing here opens a path again."""

import errno
import os
import stat
import sys

WINDOWS = sys.platform == "win32"
MARK = b"[ZoneTransfer]\r\nZoneId=3\r\n"


class IsLink(OSError):
    """A link or something else that is neither a file nor a folder."""


class NoMark(OSError):
    """The disk has a place for the mark of a download, and writing it failed (§9.2.1)."""


if WINDOWS:
    import ctypes as c
    import msvcrt
    from ctypes import wintypes as w

    _nt, _k = c.WinDLL("ntdll"), c.WinDLL("kernel32", use_last_error=True)

    class _Text(c.Structure):
        _fields_ = [("length", w.USHORT), ("most", w.USHORT), ("text", c.c_void_p)]

    class _Object(c.Structure):
        _fields_ = [
            ("length", w.ULONG), ("root", w.HANDLE), ("name", c.POINTER(_Text)), ("attributes", w.ULONG),
            ("security", c.c_void_p), ("quality", c.c_void_p),
        ]  # fmt: skip

    class _Status(c.Structure):
        _fields_ = [("status", c.c_void_p), ("information", c.c_void_p)]

    _nt.NtCreateFile.argtypes = [
        c.POINTER(w.HANDLE), w.DWORD, c.POINTER(_Object), c.POINTER(_Status), c.c_void_p, w.ULONG,
        w.ULONG, w.ULONG, w.ULONG, c.c_void_p, w.ULONG,
    ]  # fmt: skip
    _nt.NtSetInformationFile.argtypes = [w.HANDLE, c.POINTER(_Status), c.c_void_p, w.ULONG, c.c_int]
    _nt.RtlNtStatusToDosError.argtypes, _nt.RtlNtStatusToDosError.restype = [w.LONG], w.ULONG
    _k.CreateFileW.argtypes = [w.LPCWSTR, w.DWORD, w.DWORD, c.c_void_p, w.DWORD, w.DWORD, w.HANDLE]
    _k.CreateFileW.restype = w.HANDLE
    _k.CloseHandle.argtypes = [w.HANDLE]
    _k.GetFileInformationByHandleEx.argtypes = [w.HANDLE, c.c_int, c.c_void_p, w.DWORD]
    _k.SetFileTime.argtypes = [w.HANDLE, c.c_void_p, c.c_void_p, c.c_void_p]
    _k.GetVolumeInformationByHandleW.argtypes = [w.HANDLE, c.c_void_p, w.DWORD, *[c.c_void_p] * 4, w.DWORD]

    _SYNC, _DELETE = 0x100000, 0x10000
    _READ, _WRITE = 0x120089, 0x120116  # FILE_GENERIC_READ, FILE_GENERIC_WRITE
    _DIR = 0x1 | 0x2 | 0x4 | 0x20 | 0x80 | 0x100 | _SYNC  # list, add, traverse, attributes
    _OPEN, _CREATE = 1, 2
    _IS_DIR, _NO_DIR, _NO_LINK, _ON_CLOSE = 0x1, 0x40, 0x200000, 0x1000

    def _raise(status):
        raise c.WinError(_nt.RtlNtStatusToDosError(status))

    def _nt_open(root, name, access, how, options):
        text = c.create_unicode_buffer(name)
        size = len(name.encode("utf-16-le"))
        known = _Text(size, size + 2, c.cast(text, c.c_void_p))
        what = _Object(c.sizeof(_Object), root, c.pointer(known), 0x40, None, None)
        handle, status = w.HANDLE(), _Status()
        code = _nt.NtCreateFile(
            c.byref(handle), access | _SYNC, c.byref(what), c.byref(status), None, 0x80, 7, how,
            options | 0x20, None, 0,
        )  # fmt: skip
        if code < 0:
            _raise(code)
        return handle.value

    def _refuse_link(handle):
        about = (w.DWORD * 2)()  # attributes, reparse tag
        good = _k.GetFileInformationByHandleEx(handle, 9, about, 8)
        # A tag with this bit stands for another place: a link or a junction. Cloud files have others.
        if not good or about[0] & 0x400 and about[1] & 0x20000000:
            _k.CloseHandle(handle)
            raise IsLink(errno.ELOOP, "a link")
        return handle

    def _file(handle, flags):
        return open(
            msvcrt.open_osfhandle(handle, flags | os.O_BINARY), "rb" if flags == os.O_RDONLY else "r+b", buffering=0
        )


class Folder:
    """A folder that is open. `names` are its parts below the folder that `root` opened."""

    def __init__(self, handle, path, names=()):
        self.handle, self.path, self.names = handle, path, names

    @classmethod
    def root(cls, path, create=False):
        """The folder that a person chose. Links that lead to it are their own choice."""
        path = os.path.abspath(path)
        if create:
            os.makedirs(path, exist_ok=True)
        if not WINDOWS:
            return cls(os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC), path)
        for access in (_DIR, _DIR & ~0x106):  # one that may only be read is good enough for a sender
            handle = _k.CreateFileW(_long(path), access, 7, None, 3, 0x02000000, None)
            if handle != w.HANDLE(-1).value:
                return cls(handle, path)
        raise c.WinError(c.get_last_error())

    def close(self):
        if self.handle is not None:
            handle, self.handle = self.handle, None
            _k.CloseHandle(handle) if WINDOWS else os.close(handle)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def listed(self) -> list:
        """The names in it. A hint only: what counts is the answer when a name is taken."""
        return os.listdir(_long(self.path) if WINDOWS else self.handle)

    def sub(self, name, create=False):
        """A folder in this one. `create`: it must be new."""
        path, names = os.path.join(self.path, name), (*self.names, name)
        if WINDOWS:
            for access in (_DIR, _DIR & ~0x106):
                try:
                    handle = _nt_open(
                        self.handle, name, access, _CREATE if create else _OPEN, _IS_DIR | _NO_LINK | 0x4000
                    )
                    return Folder(_refuse_link(handle), path, names)
                except PermissionError:
                    if create or access != _DIR:
                        raise
        if create:
            os.mkdir(name, 0o777, dir_fd=self.handle)
        try:
            handle = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=self.handle)
        except OSError as e:
            if e.errno == errno.ELOOP:
                raise IsLink(errno.ELOOP, "a link") from e
            raise
        return Folder(handle, path, names)

    def create(self, name):
        """A new file to write, which no other has."""
        if WINDOWS:
            handle = _nt_open(self.handle, name, _READ | _WRITE | _DELETE, _CREATE, _NO_DIR | _NO_LINK)
            return _file(handle, os.O_RDWR)
        flags = os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC
        return open(os.open(name, flags, 0o666, dir_fd=self.handle), "r+b", buffering=0)

    def open(self, name, write=False):
        """A file that is there. Never a link, a pipe or a device."""
        if WINDOWS:
            access = _READ | (_WRITE | _DELETE if write else 0)
            handle = _refuse_link(_nt_open(self.handle, name, access, _OPEN, _NO_DIR | _NO_LINK))
            return _file(handle, os.O_RDWR if write else os.O_RDONLY)
        flags = (os.O_RDWR if write else os.O_RDONLY) | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK
        handle = os.open(name, flags, dir_fd=self.handle)
        if not stat.S_ISREG(os.fstat(handle).st_mode):
            os.close(handle)
            raise IsLink(errno.ELOOP, "not a file")
        return open(handle, "r+b" if write else "rb", buffering=0)

    def remove(self, name):
        if WINDOWS:
            _k.CloseHandle(_nt_open(self.handle, name, _DELETE, _OPEN, _NO_DIR | _NO_LINK | _ON_CLOSE))
        else:
            os.unlink(name, dir_fd=self.handle)

    def move_to(self, file, name, folder, new):
        """Gives the open `file`, which is `name` here, its final name. FileExistsError if it is taken."""
        if WINDOWS:
            text = new.encode("utf-16-le")
            room = c.create_string_buffer(24 + len(text))
            c.c_uint64.from_buffer(room, 8).value = folder.handle
            c.c_uint32.from_buffer(room, 16).value = len(text)
            c.memmove(c.addressof(room) + 20, text, len(text))
            code = _nt.NtSetInformationFile(
                msvcrt.get_osfhandle(file.fileno()), c.byref(_Status()), room, len(room), 10
            )
            if code < 0:
                _raise(code)
            os.fsync(file.fileno())
            return
        try:
            os.link(name, new, src_dir_fd=self.handle, dst_dir_fd=folder.handle, follow_symlinks=False)
            os.unlink(name, dir_fd=self.handle)
        except FileExistsError:
            raise
        except OSError:  # a disk without hard links: hold the name with an empty file, then replace that
            os.close(os.open(new, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, dir_fd=folder.handle))
            os.rename(name, new, src_dir_fd=self.handle, dst_dir_fd=folder.handle)
        folder.flush()

    def flush(self):
        if not WINDOWS:
            os.fsync(self.handle)

    def mark(self, file, name) -> bool:
        """Marks `file`, which is `name` here, as downloaded. False if the disk has no place for it."""
        if WINDOWS:
            flags = w.DWORD()
            handle = msvcrt.get_osfhandle(file.fileno())
            if not _k.GetVolumeInformationByHandleW(handle, None, 0, None, None, c.byref(flags), None, 0):
                raise NoMark(errno.EIO, "the disk does not say what it can do")
            if not flags.value & 0x40000:  # FILE_NAMED_STREAMS
                return False
            try:
                with _file(_nt_open(self.handle, f"{name}:Zone.Identifier", _WRITE, 5, _NO_DIR), os.O_WRONLY) as out:
                    out.write(MARK)
            except OSError as e:
                raise NoMark(errno.EIO, "the mark") from e
        elif sys.platform == "darwin":
            import ctypes
            import time

            value = b"0081;%08x;peerdrop-lite;" % int(time.time())
            libc = ctypes.CDLL(None, use_errno=True)
            if libc.fsetxattr(file.fileno(), b"com.apple.quarantine", value, ctypes.c_size_t(len(value)), 0, 0):
                if ctypes.get_errno() == errno.ENOTSUP:
                    return False
                raise NoMark(errno.EIO, "the mark")
        return True

    def set_time(self, ms, file=None):
        """The last change of a file in it, or of itself. A time that the disk cannot hold is left out."""
        try:
            if WINDOWS:
                ticks = (ms + 11644473600000) * 10000
                if ticks < 2**63:
                    time = c.c_uint64(ticks)
                    _k.SetFileTime(
                        msvcrt.get_osfhandle(file.fileno()) if file else self.handle, None, None, c.byref(time)
                    )
            else:
                os.utime(file.fileno() if file else self.handle, ns=(ms * 10**6, ms * 10**6))
        except (OSError, OverflowError, ValueError):
            pass


def _long(path):
    """A path that Windows takes also when it is long."""
    if path.startswith("\\\\?\\"):
        return path
    return "\\\\?\\UNC\\" + path[2:] if path.startswith("\\\\") else "\\\\?\\" + path
