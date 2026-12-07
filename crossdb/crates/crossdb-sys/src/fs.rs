//! What kind of file system a file lives on, and whether it is local, network or volatile storage.
//!
//! Linux reports a file system type as the `f_type` magic number of `fstatfs` (values from the kernel's
//! `include/uapi/linux/magic.h`, also listed in `statfs(2)`). Windows reports a file-system name
//! (`GetVolumeInformationByHandleW`), and network storage shows up in the path form (`\\?\UNC\...`) and the drive
//! type (`GetDriveTypeW` returns `DRIVE_REMOTE`). This module turns those raw facts into [`FsInfo`]; the platform
//! modules gather them.
//!
//! This module calls no OS function, so its tests run under Miri.

use std::fmt;

/// `f_type` magic numbers from the Linux UAPI header `linux/magic.h`.
pub mod magic {
    pub const EXT4: u64 = 0xEF53;
    pub const XFS: u64 = 0x5846_5342;
    pub const BTRFS: u64 = 0x9123_683E;
    pub const TMPFS: u64 = 0x0102_1994;
    pub const RAMFS: u64 = 0x8584_58F6;
    pub const OVERLAYFS: u64 = 0x794C_7630;
    pub const NFS: u64 = 0x6969;
    pub const SMB: u64 = 0x517B;
    pub const SMB2: u64 = 0xFE53_4D42;
    pub const CIFS: u64 = 0xFF53_4D42;
    pub const FUSE: u64 = 0x6573_5546;
}

/// The file systems CrossDB recognises. Anything else is [`FsKind::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsKind {
    Ext4,
    Xfs,
    Btrfs,
    Tmpfs,
    Ramfs,
    Overlay,
    Nfs,
    Smb,
    Fuse,
    Ntfs,
    Refs,
    Fat,
    ExFat,
    Other,
}

impl FsKind {
    /// The file system type for a Linux `f_type` magic number.
    pub fn from_linux_magic(value: u64) -> FsKind {
        match value {
            magic::EXT4 => FsKind::Ext4,
            magic::XFS => FsKind::Xfs,
            magic::BTRFS => FsKind::Btrfs,
            magic::TMPFS => FsKind::Tmpfs,
            magic::RAMFS => FsKind::Ramfs,
            magic::OVERLAYFS => FsKind::Overlay,
            magic::NFS => FsKind::Nfs,
            magic::SMB | magic::SMB2 | magic::CIFS => FsKind::Smb,
            magic::FUSE => FsKind::Fuse,
            _ => FsKind::Other,
        }
    }

    /// The file system type for a Windows file-system name, as `GetVolumeInformationByHandleW` returns it.
    pub fn from_windows_name(name: &str) -> FsKind {
        match name.to_ascii_uppercase().as_str() {
            "NTFS" => FsKind::Ntfs,
            "REFS" => FsKind::Refs,
            "FAT" | "FAT32" => FsKind::Fat,
            "EXFAT" => FsKind::ExFat,
            "NFS" => FsKind::Nfs,
            _ => FsKind::Other,
        }
    }

    /// NFS or SMB/CIFS: flushes and locks may not reach the server's disk.
    pub fn is_network(self) -> bool {
        matches!(self, FsKind::Nfs | FsKind::Smb)
    }

    /// tmpfs or ramfs: the data lives in memory and is gone on reboot.
    pub fn is_volatile(self) -> bool {
        matches!(self, FsKind::Tmpfs | FsKind::Ramfs)
    }

    /// A user-space (FUSE) file system, whose flush guarantees are unknown.
    pub fn is_fuse(self) -> bool {
        self == FsKind::Fuse
    }

    pub fn label(self) -> &'static str {
        match self {
            FsKind::Ext4 => "ext4",
            FsKind::Xfs => "xfs",
            FsKind::Btrfs => "btrfs",
            FsKind::Tmpfs => "tmpfs",
            FsKind::Ramfs => "ramfs",
            FsKind::Overlay => "overlayfs",
            FsKind::Nfs => "nfs",
            FsKind::Smb => "smb",
            FsKind::Fuse => "fuse",
            FsKind::Ntfs => "ntfs",
            FsKind::Refs => "refs",
            FsKind::Fat => "fat",
            FsKind::ExFat => "exfat",
            FsKind::Other => "other",
        }
    }
}

impl fmt::Display for FsKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// One piece of evidence that a file is on network storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteSignal {
    /// Linux: `fstatfs` returned the magic number of a network file system.
    LinuxMagic(u64),
    /// Windows: the final path of the handle is a UNC path (`\\?\UNC\server\share\...`).
    UncPath,
    /// Windows: `GetDriveTypeW` returned `DRIVE_REMOTE` for the volume.
    DriveRemote,
    /// Windows: the file-system name is that of a network file system.
    FileSystemName(String),
}

impl fmt::Display for RemoteSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteSignal::LinuxMagic(value) => write!(f, "statfs f_type {value:#x}"),
            RemoteSignal::UncPath => f.write_str("UNC path"),
            RemoteSignal::DriveRemote => f.write_str("DRIVE_REMOTE"),
            RemoteSignal::FileSystemName(name) => write!(f, "file system {name}"),
        }
    }
}

/// The file system a file or directory lives on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsInfo {
    pub kind: FsKind,
    /// The OS's own name or number: `ext4 (0xef53)` on Linux, `NTFS` on Windows.
    pub name: String,
    /// Linux only: the raw `f_type`.
    pub magic: Option<u64>,
    /// Every signal that the storage is remote. Empty means local.
    pub remote_signals: Vec<RemoteSignal>,
    /// Memory-backed storage whose data is gone on reboot: tmpfs or ramfs on Linux, a RAM disk (`DRIVE_RAMDISK`) on
    /// Windows.
    pub volatile: bool,
}

impl FsInfo {
    /// The facts from a Linux `f_type`.
    pub fn from_linux_magic(value: u64) -> FsInfo {
        let kind = FsKind::from_linux_magic(value);
        let remote_signals = if kind.is_network() {
            vec![RemoteSignal::LinuxMagic(value)]
        } else {
            Vec::new()
        };
        FsInfo {
            kind,
            name: format!("{} ({value:#x})", kind.label()),
            magic: Some(value),
            remote_signals,
            volatile: kind.is_volatile(),
        }
    }

    /// The facts from Windows: the file-system name, whether the final path is UNC, and whether the drive type is
    /// `DRIVE_REMOTE` or `DRIVE_RAMDISK`. Any of the first three marks the storage as remote.
    pub fn from_windows(
        name: &str,
        unc_path: bool,
        drive_remote: bool,
        drive_ramdisk: bool,
    ) -> FsInfo {
        let kind = FsKind::from_windows_name(name);
        let mut remote_signals = Vec::new();
        if unc_path {
            remote_signals.push(RemoteSignal::UncPath);
        }
        if drive_remote {
            remote_signals.push(RemoteSignal::DriveRemote);
        }
        if kind.is_network() {
            remote_signals.push(RemoteSignal::FileSystemName(name.to_string()));
        }
        FsInfo {
            kind,
            name: name.to_string(),
            magic: None,
            remote_signals,
            volatile: drive_ramdisk,
        }
    }

    /// Whether any signal says the storage is on the network.
    pub fn is_remote(&self) -> bool {
        !self.remote_signals.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_magic_numbers_are_classified() {
        assert_eq!(FsKind::from_linux_magic(0xEF53), FsKind::Ext4);
        assert_eq!(FsKind::from_linux_magic(0x0102_1994), FsKind::Tmpfs);
        assert_eq!(FsKind::from_linux_magic(0x6969), FsKind::Nfs);
        for smb in [0x517B, 0xFE53_4D42, 0xFF53_4D42] {
            assert_eq!(FsKind::from_linux_magic(smb), FsKind::Smb);
        }
        assert_eq!(FsKind::from_linux_magic(0x6573_5546), FsKind::Fuse);
        assert_eq!(FsKind::from_linux_magic(0x1234), FsKind::Other);
    }

    #[test]
    fn network_volatile_and_fuse_are_flagged() {
        let nfs = FsInfo::from_linux_magic(magic::NFS);
        assert!(nfs.is_remote());
        assert_eq!(nfs.remote_signals, vec![RemoteSignal::LinuxMagic(0x6969)]);
        assert_eq!(nfs.name, "nfs (0x6969)");
        let ext4 = FsInfo::from_linux_magic(magic::EXT4);
        assert!(!ext4.is_remote());
        assert!(FsKind::Tmpfs.is_volatile() && FsKind::Ramfs.is_volatile());
        assert!(FsInfo::from_linux_magic(magic::TMPFS).volatile && !ext4.volatile);
        assert!(!FsKind::Ext4.is_volatile());
        assert!(FsKind::Fuse.is_fuse());
    }

    #[test]
    fn any_windows_signal_marks_remote() {
        let local = FsInfo::from_windows("NTFS", false, false, false);
        assert_eq!(local.kind, FsKind::Ntfs);
        assert!(!local.is_remote());
        // An SMB share reports the server's file system (NTFS), so only the path and drive type reveal it.
        let share = FsInfo::from_windows("NTFS", true, true, false);
        assert_eq!(
            share.remote_signals,
            vec![RemoteSignal::UncPath, RemoteSignal::DriveRemote]
        );
        let mapped_into_folder = FsInfo::from_windows("NTFS", false, true, false);
        assert!(mapped_into_folder.is_remote());
        let nfs_client = FsInfo::from_windows("NFS", false, false, false);
        assert_eq!(
            nfs_client.remote_signals,
            vec![RemoteSignal::FileSystemName("NFS".into())]
        );
        assert_eq!(FsKind::from_windows_name("refs"), FsKind::Refs);
        let ram_disk = FsInfo::from_windows("NTFS", false, false, true);
        assert!(ram_disk.volatile && !ram_disk.is_remote());
    }
}
