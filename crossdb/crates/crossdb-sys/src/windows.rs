//! Windows bindings: hand-written `extern "system"` declarations against `kernel32.dll` and `bcrypt.dll`, linked with
//! `raw-dylib` so no import library from the Windows SDK is needed.
//!
//! Constants and layouts come from the Win32 documentation on learn.microsoft.com (`CreateFileW`, `VirtualAlloc`,
//! `VirtualFree`, `CreateFileMappingW`, `MapViewOfFile`, `UnmapViewOfFile`, memory protection constants, system
//! error codes, `BCryptGenRandom`, `FILE_INFO_BY_HANDLE_CLASS`,
//! `FILE_STORAGE_INFO`, `STORAGE_PROPERTY_QUERY`, `STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR`, `GetDriveTypeW`,
//! `GetFinalPathNameByHandleW`). Values the documentation does not print (`IOCTL_STORAGE_QUERY_PROPERTY`,
//! `STATUS_SUCCESS`) are checked against the running system by tests.
//!
//! Errors are read from `GetLastError` through `std::io::Error::last_os_error`.

use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};

pub type Handle = RawHandle;
pub type Bool = i32;
pub type Dword = u32;

pub const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

pub const GENERIC_READ: Dword = 0x8000_0000;
pub const GENERIC_WRITE: Dword = 0x4000_0000;
pub const FILE_SHARE_READ: Dword = 0x1;
pub const FILE_SHARE_WRITE: Dword = 0x2;
pub const FILE_SHARE_DELETE: Dword = 0x4;
pub const CREATE_NEW: Dword = 1;
pub const CREATE_ALWAYS: Dword = 2;
pub const OPEN_EXISTING: Dword = 3;
pub const OPEN_ALWAYS: Dword = 4;
pub const FILE_ATTRIBUTE_NORMAL: Dword = 0x80;
pub const FILE_FLAG_WRITE_THROUGH: Dword = 0x8000_0000;
pub const FILE_FLAG_OVERLAPPED: Dword = 0x4000_0000;
pub const FILE_FLAG_NO_BUFFERING: Dword = 0x2000_0000;
pub const FILE_FLAG_BACKUP_SEMANTICS: Dword = 0x0200_0000;

pub const ERROR_HANDLE_EOF: i32 = 38;
pub const ERROR_IO_PENDING: i32 = 997;
pub const ERROR_LOCK_VIOLATION: i32 = 33;
pub const LOCKFILE_FAIL_IMMEDIATELY: Dword = 0x1;
pub const LOCKFILE_EXCLUSIVE_LOCK: Dword = 0x2;
/// `COMPUTER_NAME_FORMAT::ComputerNameDnsHostname` (the enum counts from 0: `ComputerNameNetBIOS` = 0).
pub const COMPUTER_NAME_DNS_HOSTNAME: i32 = 1;

pub const MEM_COMMIT: Dword = 0x0000_1000;
pub const MEM_RESERVE: Dword = 0x0000_2000;
pub const MEM_RELEASE: Dword = 0x0000_8000;
pub const PAGE_READWRITE: Dword = 0x04;
pub const FILE_MAP_WRITE: Dword = 0x0002;

pub const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
pub const STATUS_SUCCESS: i32 = 0;

/// `FILE_INFO_BY_HANDLE_CLASS` positions (the enum counts from 0: `FileBasicInfo` = 0).
pub const FILE_ALLOCATION_INFO_CLASS: i32 = 5;
pub const FILE_END_OF_FILE_INFO_CLASS: i32 = 6;
pub const FILE_STORAGE_INFO_CLASS: i32 = 16;

/// `CTL_CODE(IOCTL_STORAGE_BASE (0x2D), 0x500, METHOD_BUFFERED (0), FILE_ANY_ACCESS (0))`; a test checks that the
/// running system answers it with a well-formed descriptor.
pub const IOCTL_STORAGE_QUERY_PROPERTY: Dword = (0x2D << 16) | (0x500 << 2);
pub const STORAGE_ACCESS_ALIGNMENT_PROPERTY: i32 = 6;
pub const PROPERTY_STANDARD_QUERY: i32 = 0;

pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_RAMDISK: u32 = 6;
pub const VOLUME_NAME_DOS: Dword = 0x0;

const MAX_PATH_BUF: usize = 32_768;

/// `OVERLAPPED` (32 bytes on 64-bit Windows).
#[repr(C)]
pub struct Overlapped {
    pub internal: usize,
    pub internal_high: usize,
    pub offset: Dword,
    pub offset_high: Dword,
    pub h_event: Handle,
}

/// `FILE_STORAGE_INFO`: seven `ULONG`s.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileStorageInfo {
    pub logical_bytes_per_sector: u32,
    pub physical_bytes_per_sector_for_atomicity: u32,
    pub physical_bytes_per_sector_for_performance: u32,
    pub file_system_effective_physical_bytes_per_sector_for_atomicity: u32,
    pub flags: u32,
    pub byte_offset_for_sector_alignment: u32,
    pub byte_offset_for_partition_alignment: u32,
}

/// `STORAGE_PROPERTY_QUERY`: `PropertyId`, `QueryType`, `AdditionalParameters[1]`.
#[repr(C)]
pub struct StoragePropertyQuery {
    pub property_id: i32,
    pub query_type: i32,
    pub additional_parameters: [u8; 1],
}

/// `STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR`: seven `DWORD`s.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageAccessAlignmentDescriptor {
    pub version: u32,
    pub size: u32,
    pub bytes_per_cache_line: u32,
    pub bytes_offset_for_cache_alignment: u32,
    pub bytes_per_logical_sector: u32,
    pub bytes_per_physical_sector: u32,
    pub bytes_offset_for_sector_alignment: u32,
}

// SAFETY: each declaration matches the documented Win32 prototype in `fileapi.h`, `ioapiset.h`, `memoryapi.h`,
// `synchapi.h`, `winbase.h`, `processthreadsapi.h`, `fileapi.h`, `sysinfoapi.h` and `consoleapi.h`, with the `WINAPI` (`system`) calling convention:
// `HANDLE` and pointers are pointer-sized, `BOOL` is `i32`, `DWORD` and `UINT` are `u32`, `SIZE_T` and `DWORD_PTR`
// are `usize` and `LPCWSTR` is a pointer to NUL-terminated UTF-16.
#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    pub fn CreateFileW(
        file_name: *const u16,
        desired_access: Dword,
        share_mode: Dword,
        security_attributes: *mut c_void,
        creation_disposition: Dword,
        flags_and_attributes: Dword,
        template_file: Handle,
    ) -> Handle;
    pub fn ReadFile(
        file: Handle,
        buffer: *mut c_void,
        to_read: Dword,
        read: *mut Dword,
        overlapped: *mut Overlapped,
    ) -> Bool;
    pub fn WriteFile(
        file: Handle,
        buffer: *const c_void,
        to_write: Dword,
        written: *mut Dword,
        overlapped: *mut Overlapped,
    ) -> Bool;
    pub fn GetOverlappedResult(
        file: Handle,
        overlapped: *mut Overlapped,
        transferred: *mut Dword,
        wait: Bool,
    ) -> Bool;
    pub fn CreateEventW(
        attributes: *mut c_void,
        manual_reset: Bool,
        initial_state: Bool,
        name: *const u16,
    ) -> Handle;
    pub fn SetEvent(event: Handle) -> Bool;
    #[cfg(test)]
    pub fn WaitForSingleObject(handle: Handle, milliseconds: Dword) -> Dword;
    pub fn ResetEvent(event: Handle) -> Bool;
    pub fn FlushFileBuffers(file: Handle) -> Bool;
    pub fn SetFileInformationByHandle(
        file: Handle,
        class: i32,
        info: *const c_void,
        size: Dword,
    ) -> Bool;
    pub fn GetFileInformationByHandleEx(
        file: Handle,
        class: i32,
        info: *mut c_void,
        size: Dword,
    ) -> Bool;
    pub fn GetFileSizeEx(file: Handle, size: *mut i64) -> Bool;
    pub fn DeviceIoControl(
        device: Handle,
        code: Dword,
        in_buffer: *const c_void,
        in_size: Dword,
        out_buffer: *mut c_void,
        out_size: Dword,
        returned: *mut Dword,
        overlapped: *mut Overlapped,
    ) -> Bool;
    pub fn GetVolumeInformationByHandleW(
        file: Handle,
        volume_name: *mut u16,
        volume_name_size: Dword,
        serial: *mut Dword,
        max_component: *mut Dword,
        flags: *mut Dword,
        fs_name: *mut u16,
        fs_name_size: Dword,
    ) -> Bool;
    pub fn GetVolumePathNameW(file_name: *const u16, volume_path: *mut u16, size: Dword) -> Bool;
    pub fn GetFinalPathNameByHandleW(
        file: Handle,
        path: *mut u16,
        size: Dword,
        flags: Dword,
    ) -> Dword;
    pub fn GetDriveTypeW(root: *const u16) -> u32;
    pub fn VirtualAlloc(
        address: *mut c_void,
        size: usize,
        kind: Dword,
        protect: Dword,
    ) -> *mut c_void;
    pub fn VirtualFree(address: *mut c_void, size: usize, kind: Dword) -> Bool;
    pub fn CreateFileMappingW(
        file: Handle,
        attributes: *mut c_void,
        protect: Dword,
        maximum_size_high: Dword,
        maximum_size_low: Dword,
        name: *const u16,
    ) -> Handle;
    pub fn MapViewOfFile(
        mapping: Handle,
        desired_access: Dword,
        offset_high: Dword,
        offset_low: Dword,
        bytes: usize,
    ) -> *mut c_void;
    pub fn UnmapViewOfFile(base: *const c_void) -> Bool;
    pub fn GetCurrentThread() -> Handle;
    pub fn SetThreadAffinityMask(thread: Handle, mask: usize) -> usize;
    pub fn LockFileEx(
        file: Handle,
        flags: Dword,
        reserved: Dword,
        bytes_low: Dword,
        bytes_high: Dword,
        overlapped: *mut Overlapped,
    ) -> Bool;
    pub fn UnlockFileEx(
        file: Handle,
        reserved: Dword,
        bytes_low: Dword,
        bytes_high: Dword,
        overlapped: *mut Overlapped,
    ) -> Bool;
    pub fn GetComputerNameExW(name_type: i32, buffer: *mut u16, size: *mut Dword) -> Bool;
    /// `SetConsoleCtrlHandler` (`consoleapi.h`): a `PHANDLER_ROUTINE` (`BOOL WINAPI (DWORD)`) and `BOOL Add`.
    pub fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(Dword) -> Bool>,
        add: Bool,
    ) -> Bool;
}

// SAFETY: matches `BCryptGenRandom` in `bcrypt.h`: an algorithm handle (pointer-sized, null with
// `BCRYPT_USE_SYSTEM_PREFERRED_RNG`), a byte buffer and its `ULONG` length, `ULONG` flags, returning `NTSTATUS` (`i32`).
#[link(name = "bcrypt", kind = "raw-dylib")]
unsafe extern "system" {
    pub fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, len: u32, flags: u32) -> i32;
}

/// `path` as NUL-terminated UTF-16.
pub fn wide(path: &OsStr) -> io::Result<Vec<u16>> {
    let mut out: Vec<u16> = path.encode_wide().collect();
    if out.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a path given to crossdb-sys contains a NUL character",
        ));
    }
    out.push(0);
    Ok(out)
}

fn from_wide(buf: &[u16]) -> OsString {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end])
}

fn check(ok: Bool) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn dword_len(len: usize) -> io::Result<Dword> {
    Dword::try_from(len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "transfer larger than 4 GiB"))
}

/// An open file handle. `OwnedHandle` closes it on drop.
pub struct File {
    handle: OwnedHandle,
    overlapped: bool,
}

impl File {
    pub fn open(
        path: &Path,
        access: Dword,
        share: Dword,
        disposition: Dword,
        flags: Dword,
    ) -> io::Result<File> {
        let name = wide(path.as_os_str())?;
        // SAFETY: `name` is NUL-terminated UTF-16 that outlives the call; null security attributes and template are
        // allowed by the documentation.
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                share,
                std::ptr::null_mut(),
                disposition,
                flags,
                std::ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(File {
            // SAFETY: `CreateFileW` just returned this valid handle, owned by nobody else.
            handle: unsafe { OwnedHandle::from_raw_handle(raw) },
            overlapped: flags & FILE_FLAG_OVERLAPPED != 0,
        })
    }

    pub fn raw(&self) -> Handle {
        self.handle.as_raw_handle()
    }

    /// Positional transfer through an `OVERLAPPED` that carries the offset. On a synchronous handle the call
    /// completes before returning; on an overlapped handle it may return `ERROR_IO_PENDING`, and
    /// `GetOverlappedResult` waits for its event.
    fn transfer(&self, ptr: *mut c_void, len: usize, at: u64, write: bool) -> io::Result<usize> {
        let len = dword_len(len)?;
        let event = if self.overlapped {
            // SAFETY: null attributes and name are allowed; a manual-reset, initially non-signalled event.
            let raw = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `CreateEventW` just returned this valid handle, owned by nobody else.
            Some(unsafe { OwnedHandle::from_raw_handle(raw) })
        } else {
            None
        };
        let mut overlapped = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: at as u32,
            offset_high: (at >> 32) as u32,
            h_event: event
                .as_ref()
                .map_or(std::ptr::null_mut(), |e| e.as_raw_handle()),
        };
        let mut done: Dword = 0;
        // SAFETY: `ptr` is valid for `len` bytes (the callers pass a live slice), `overlapped` and `done` live until the
        // operation has completed: either the call returns synchronously, or `GetOverlappedResult` below waits for it.
        let ok = unsafe {
            if write {
                WriteFile(self.raw(), ptr, len, &mut done, &mut overlapped)
            } else {
                ReadFile(self.raw(), ptr, len, &mut done, &mut overlapped)
            }
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(ERROR_HANDLE_EOF) => return Ok(0),
                Some(ERROR_IO_PENDING) => done = self.wait(&mut overlapped)?,
                _ => return Err(error),
            }
        }
        Ok(done as usize)
    }

    /// Waits for a pending overlapped call. The caller's buffer and `overlapped` must still be alive (they are: the
    /// caller is blocked here).
    fn wait(&self, overlapped: &mut Overlapped) -> io::Result<Dword> {
        let mut done: Dword = 0;
        // SAFETY: `overlapped` belongs to the pending call on this handle; `wait` = TRUE blocks until it completes,
        // so the buffer and `overlapped` outlive the operation.
        let ok = unsafe { GetOverlappedResult(self.raw(), overlapped, &mut done, 1) };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_HANDLE_EOF) {
                return Ok(0);
            }
            return Err(error);
        }
        Ok(done)
    }

    pub fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        self.transfer(buf.as_mut_ptr().cast(), buf.len(), at, false)
    }

    pub fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize> {
        self.transfer(buf.as_ptr().cast_mut().cast(), buf.len(), at, true)
    }

    /// `FlushFileBuffers`. Never retried.
    pub fn flush(&self) -> io::Result<()> {
        // SAFETY: `self.handle` is open; the call takes no pointers.
        check(unsafe { FlushFileBuffers(self.raw()) })
    }

    fn set_info(&self, class: i32, value: i64) -> io::Result<()> {
        // SAFETY: `FILE_ALLOCATION_INFO` and `FILE_END_OF_FILE_INFO` are both a single `LARGE_INTEGER` (`i64`); `value`
        // lives for the call and the size passed is its size.
        check(unsafe {
            SetFileInformationByHandle(
                self.raw(),
                class,
                (&value as *const i64).cast(),
                std::mem::size_of::<i64>() as Dword,
            )
        })
    }

    /// Reserves disk space up to `size` bytes (`FileAllocationInfo`). The file size does not change.
    pub fn set_allocation(&self, size: u64) -> io::Result<()> {
        self.set_info(FILE_ALLOCATION_INFO_CLASS, size as i64)
    }

    /// Sets the file size (`FileEndOfFileInfo`).
    pub fn set_len(&self, len: u64) -> io::Result<()> {
        self.set_info(FILE_END_OF_FILE_INFO_CLASS, len as i64)
    }

    pub fn len(&self) -> io::Result<u64> {
        let mut size = 0i64;
        // SAFETY: `size` is a valid, writable `LARGE_INTEGER`.
        check(unsafe { GetFileSizeEx(self.raw(), &mut size) })?;
        Ok(size as u64)
    }

    pub fn storage_info(&self) -> io::Result<FileStorageInfo> {
        let mut info = FileStorageInfo::default();
        // SAFETY: `info` is a writable `FILE_STORAGE_INFO` and its exact size is passed.
        check(unsafe {
            GetFileInformationByHandleEx(
                self.raw(),
                FILE_STORAGE_INFO_CLASS,
                (&mut info as *mut FileStorageInfo).cast(),
                std::mem::size_of::<FileStorageInfo>() as Dword,
            )
        })?;
        Ok(info)
    }

    /// The file-system name of the volume (`NTFS`, `ReFS`, ...).
    pub fn file_system_name(&self) -> io::Result<String> {
        let mut name = [0u16; 261];
        // SAFETY: only the file-system name buffer is requested; it is writable and its length in characters is
        // passed; every other output is null, which the documentation allows.
        check(unsafe {
            GetVolumeInformationByHandleW(
                self.raw(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as Dword,
            )
        })?;
        Ok(from_wide(&name).to_string_lossy().into_owned())
    }

    /// The final path with a DOS volume name: `\\?\C:\...` locally, `\\?\UNC\server\share\...` for a share.
    pub fn final_path(&self) -> io::Result<PathBuf> {
        let mut buf = vec![0u16; MAX_PATH_BUF];
        // SAFETY: `buf` is writable and its length in characters is passed.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                self.raw(),
                buf.as_mut_ptr(),
                buf.len() as Dword,
                VOLUME_NAME_DOS,
            )
        };
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if n as usize >= buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "final path longer than 32767 characters",
            ));
        }
        Ok(PathBuf::from(from_wide(&buf[..n as usize])))
    }
}

/// The mount point of the volume holding `path`: `C:\`, or `\\server\share\`.
pub fn volume_path(path: &Path) -> io::Result<PathBuf> {
    let name = wide(path.as_os_str())?;
    let mut buf = vec![0u16; MAX_PATH_BUF];
    // SAFETY: `name` is NUL-terminated UTF-16 and `buf` is writable with its length in characters passed.
    check(unsafe { GetVolumePathNameW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as Dword) })?;
    Ok(PathBuf::from(from_wide(&buf)))
}

pub fn drive_type(root: &Path) -> io::Result<u32> {
    let name = wide(root.as_os_str())?;
    // SAFETY: `name` is NUL-terminated UTF-16 that outlives the call.
    Ok(unsafe { GetDriveTypeW(name.as_ptr()) })
}

/// `IOCTL_STORAGE_QUERY_PROPERTY` with `StorageAccessAlignmentProperty`, sent to the volume `\\.\X:`. Needs no
/// access rights (the volume is opened with access 0).
pub fn access_alignment(volume: &Path) -> io::Result<StorageAccessAlignmentDescriptor> {
    let device = File::open(
        volume,
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        OPEN_EXISTING,
        0,
    )?;
    let query = StoragePropertyQuery {
        property_id: STORAGE_ACCESS_ALIGNMENT_PROPERTY,
        query_type: PROPERTY_STANDARD_QUERY,
        additional_parameters: [0],
    };
    let mut out = StorageAccessAlignmentDescriptor::default();
    let mut returned: Dword = 0;
    // SAFETY: the input is a readable `STORAGE_PROPERTY_QUERY` and the output a writable descriptor, each with its
    // exact size; the handle is synchronous, so a null `OVERLAPPED` is allowed.
    check(unsafe {
        DeviceIoControl(
            device.raw(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const StoragePropertyQuery).cast(),
            std::mem::size_of::<StoragePropertyQuery>() as Dword,
            (&mut out as *mut StorageAccessAlignmentDescriptor).cast(),
            std::mem::size_of::<StorageAccessAlignmentDescriptor>() as Dword,
            &mut returned,
            std::ptr::null_mut(),
        )
    })?;
    Ok(out)
}

/// Pins the calling thread to logical processor `cpu` of its processor group (0..64).
pub fn pin_current_thread(cpu: usize) -> io::Result<()> {
    if cpu >= usize::BITS as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CPU index beyond the 64 of a processor group",
        ));
    }
    // SAFETY: `GetCurrentThread` returns a pseudo-handle for the calling thread that needs no closing;
    // `SetThreadAffinityMask` takes no pointers and returns 0 on failure.
    let previous = unsafe { SetThreadAffinityMask(GetCurrentThread(), 1usize << cpu) };
    if previous == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn overlapped_at(at: u64) -> Overlapped {
    Overlapped {
        internal: 0,
        internal_high: 0,
        offset: at as Dword,
        offset_high: (at >> 32) as Dword,
        h_event: std::ptr::null_mut(),
    }
}

/// `LockFileEx` on byte `at` of `file`, exclusive and failing at once. Returns `Ok(false)` when another handle holds
/// the byte (`ERROR_LOCK_VIOLATION`). `file` must be a synchronous handle, so the call completes before it returns.
pub fn lock_byte(file: Handle, at: u64) -> io::Result<bool> {
    let mut overlapped = overlapped_at(at);
    // SAFETY: `file` is an open synchronous handle the caller owns; `overlapped` is live for the call, which on a
    // synchronous handle completes before returning, and carries only the offset.
    let ok = unsafe {
        LockFileEx(
            file,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// `UnlockFileEx` on byte `at` of `file`, which this handle locked with [`lock_byte`].
pub fn unlock_byte(file: Handle, at: u64) -> io::Result<()> {
    let mut overlapped = overlapped_at(at);
    // SAFETY: as in `lock_byte`.
    check(unsafe { UnlockFileEx(file, 0, 1, 0, &mut overlapped) })
}

/// The DNS host name (`GetComputerNameExW` with `ComputerNameDnsHostname`).
pub fn host_name() -> io::Result<String> {
    // 255 UTF-16 units and the NUL; a longer name fails with `ERROR_MORE_DATA`.
    let mut buf = [0u16; 256];
    let mut size = buf.len() as Dword;
    // SAFETY: `buf` is writable for `size` UTF-16 units, the size passed; on success `size` is the length without
    // the NUL.
    check(unsafe { GetComputerNameExW(COMPUTER_NAME_DNS_HOSTNAME, buf.as_mut_ptr(), &mut size) })?;
    let len = (size as usize).min(buf.len());
    Ok(String::from_utf16_lossy(&buf[..len]))
}

pub fn fill_random(buf: &mut [u8]) -> io::Result<()> {
    for chunk in buf.chunks_mut(u32::MAX as usize) {
        // SAFETY: `chunk` is writable for its length, which fits in a `ULONG`; a null algorithm handle is valid
        // together with `BCRYPT_USE_SYSTEM_PREFERRED_RNG`.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != STATUS_SUCCESS {
            return Err(io::Error::other(format!(
                "BCryptGenRandom failed with NTSTATUS {status:#x}"
            )));
        }
    }
    Ok(())
}

/// Reserves and commits `len` bytes of zeroed, read-write memory.
pub fn map_anonymous(len: usize) -> io::Result<*mut u8> {
    // SAFETY: a null address lets the system choose; the call takes no other pointers.
    let ptr = unsafe {
        VirtualAlloc(
            std::ptr::null_mut(),
            len,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    if ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(ptr.cast())
}

/// # Safety
///
/// `ptr` must be an address returned by [`map_anonymous`] that has not been released, and no reference into the
/// region may be used afterwards.
pub unsafe fn unmap(ptr: *mut u8, _len: usize) -> io::Result<()> {
    // SAFETY: the caller guarantees `ptr` is the base of a live `VirtualAlloc` region; `MEM_RELEASE` requires size 0.
    check(unsafe { VirtualFree(ptr.cast(), 0, MEM_RELEASE) })
}

/// A shared, read-write view of the first `len` bytes of `file` (DB 6, JAM-733): a section object over the file
/// (`CreateFileMappingW`) and a view of it (`MapViewOfFile`). Returns the section handle, which must outlive the view,
/// and the view's base address. Stores through the view reach the file's cache, so other processes mapping the same
/// file see them, and they survive the death of the process that made them.
pub fn map_shared_file(file: &std::fs::File, len: usize) -> io::Result<(OwnedHandle, *mut u8)> {
    let size = len as u64;
    // SAFETY: `file` is an open handle with read and write access for the duration of the call; null attributes and
    // a null name create an unnamed section with default security. A failed call returns null.
    let section = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            PAGE_READWRITE,
            (size >> 32) as Dword,
            size as Dword,
            std::ptr::null(),
        )
    };
    if section.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `section` is the valid handle just returned, owned by nobody else; `OwnedHandle` closes it once.
    let section = unsafe { OwnedHandle::from_raw_handle(section) };
    // SAFETY: `section` is a live read-write section at least `len` bytes long, offset 0 is aligned to the allocation
    // granularity, and a failed call returns null.
    let view = unsafe { MapViewOfFile(section.as_raw_handle(), FILE_MAP_WRITE, 0, 0, len) };
    if view.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok((section, view.cast()))
}

/// # Safety
///
/// `ptr` must be the base address returned by [`map_shared_file`] that has not been unmapped, and no reference into
/// the view may be used afterwards.
pub unsafe fn unmap_view(ptr: *mut u8) -> io::Result<()> {
    // SAFETY: the caller guarantees `ptr` is the base of a live view that nothing references any more.
    check(unsafe { UnmapViewOfFile(ptr.cast()) })
}

// ---- glue for `crate::file` ----

use crate::events::AlignmentSource;
use crate::file::{AlignmentHint, Create, OpenOptions, WindowsIo};
use crate::fs::FsInfo;

const SHARE_ALL: Dword = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const UNC_PREFIX: &str = r"\\?\UNC\";

pub(crate) fn open(path: &Path, options: &OpenOptions) -> io::Result<File> {
    let access = if options.write {
        GENERIC_READ | GENERIC_WRITE
    } else {
        GENERIC_READ
    };
    let disposition = match options.create {
        Create::New => CREATE_NEW,
        Create::Truncate => CREATE_ALWAYS,
        Create::Existing => OPEN_EXISTING,
        Create::OpenOrCreate => OPEN_ALWAYS,
    };
    let mut flags = FILE_ATTRIBUTE_NORMAL;
    if options.direct {
        flags |= FILE_FLAG_NO_BUFFERING;
    }
    if options.write_through {
        flags |= FILE_FLAG_WRITE_THROUGH;
    }
    if options.windows_io == WindowsIo::Overlapped {
        flags |= FILE_FLAG_OVERLAPPED;
    }
    File::open(path, access, SHARE_ALL, disposition, flags)
}

pub(crate) fn fs_info(file: &File, path: &Path) -> io::Result<FsInfo> {
    let name = file.file_system_name()?;
    let unc = file
        .final_path()?
        .as_os_str()
        .to_string_lossy()
        .to_ascii_uppercase()
        .starts_with(UNC_PREFIX);
    let root = volume_path(&std::path::absolute(path)?)?;
    let kind = drive_type(&root)?;
    Ok(FsInfo::from_windows(
        &name,
        unc,
        kind == DRIVE_REMOTE,
        kind == DRIVE_RAMDISK,
    ))
}

/// `\\.\C:` for a volume mounted at `C:\`; `None` for a share or a folder mount.
fn volume_device(root: &Path) -> Option<PathBuf> {
    let text = root.to_str()?;
    let bytes = text.as_bytes();
    (bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..] == b":\\")
        .then(|| PathBuf::from(format!(r"\\.\{}", &text[..2])))
}

pub(crate) fn alignment_hint(file: &File, path: &Path) -> io::Result<AlignmentHint> {
    let info = file.storage_info()?;
    let mut physical = info.physical_bytes_per_sector_for_atomicity;
    let device = volume_path(&std::path::absolute(path)?)
        .ok()
        .and_then(|root| volume_device(&root));
    if let Some(device) = device
        && let Ok(descriptor) = access_alignment(&device)
    {
        physical = physical.max(descriptor.bytes_per_physical_sector);
    }
    Ok(AlignmentHint {
        memory: Some(physical),
        offset: Some(info.logical_bytes_per_sector),
        logical_sector: Some(info.logical_bytes_per_sector),
        physical_sector: Some(physical),
        source: AlignmentSource::StorageInfo,
    })
}

pub(crate) fn sync_data(file: &File) -> io::Result<()> {
    file.flush()
}

pub(crate) fn sync_all(file: &File) -> io::Result<()> {
    file.flush()
}

pub(crate) fn allocate(file: &File, at: u64, len: u64) -> io::Result<()> {
    let end = at
        .checked_add(len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "allocation end overflows"))?;
    file.set_allocation(end)?;
    if file.len()? < end {
        file.set_len(end)?;
    }
    Ok(())
}

pub(crate) fn len(file: &File) -> io::Result<u64> {
    file.len()
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(
        dir,
        GENERIC_READ | GENERIC_WRITE,
        SHARE_ALL,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS,
    )?
    .flush()
}

/// `WAIT_OBJECT_0` and `WAIT_TIMEOUT` (`WaitForSingleObject`'s documented return values).
#[cfg(test)]
const WAIT_OBJECT_0: Dword = 0;
#[cfg(test)]
const WAIT_TIMEOUT: Dword = 0x102;

/// Whether `handle` is signalled within `milliseconds` (0: now, without waiting).
#[cfg(test)]
pub(crate) fn wait_signalled(handle: Handle, milliseconds: Dword) -> io::Result<bool> {
    // SAFETY: the caller passes a valid waitable handle it owns; the call reads no memory of ours.
    match unsafe { WaitForSingleObject(handle, milliseconds) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_documented_structures() {
        assert_eq!(std::mem::size_of::<Overlapped>(), 32);
        assert_eq!(std::mem::offset_of!(Overlapped, offset), 16);
        assert_eq!(std::mem::offset_of!(Overlapped, h_event), 24);
        assert_eq!(std::mem::size_of::<FileStorageInfo>(), 28);
        assert_eq!(std::mem::size_of::<StorageAccessAlignmentDescriptor>(), 28);
        assert_eq!(IOCTL_STORAGE_QUERY_PROPERTY, 0x002D_1400);
    }

    /// `IOCTL_STORAGE_QUERY_PROPERTY` is not printed on learn.microsoft.com; the running system answering it with a
    /// descriptor whose `Size` is the structure's size proves the code is right.
    #[test]
    #[cfg_attr(miri, ignore = "calls the OS")]
    fn the_volume_answers_the_alignment_query() {
        let root = volume_path(&std::env::current_dir().unwrap()).unwrap();
        let Some(device) = volume_device(&root) else {
            return; // the tests run from a share or a folder mount: no volume device to ask.
        };
        let descriptor = access_alignment(&device).unwrap();
        assert_eq!(
            descriptor.size as usize,
            std::mem::size_of::<StorageAccessAlignmentDescriptor>()
        );
        assert!(descriptor.bytes_per_logical_sector.is_power_of_two());
        assert!(descriptor.bytes_per_physical_sector >= descriptor.bytes_per_logical_sector);
    }

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS")]
    fn a_local_volume_is_a_drive_letter_root() {
        let root = volume_path(Path::new(r"C:\Windows")).unwrap();
        assert_eq!(root, PathBuf::from(r"C:\"));
        assert_eq!(volume_device(&root), Some(PathBuf::from(r"\\.\C:")));
        assert_ne!(drive_type(&root).unwrap(), DRIVE_REMOTE);
    }
}
