//! Detects what kind of drive holds a folder, to pick the scan thread count.
//!
//! Every check here only reads system information. Nothing is written, and
//! any failure returns `DriveKind::Unknown`.
//!   macOS    `df -P` gives the device, `diskutil info -plist` gives SolidState.
//!   Linux    /sys/dev/block/<major>:<minor>/queue/rotational.
//!   Windows  IOCTL_STORAGE_QUERY_PROPERTY, StorageDeviceSeekPenaltyProperty.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum DriveKind {
    Ssd,
    Spinning,
    Network,
    Unknown,
}

impl DriveKind {
    pub fn label(self) -> &'static str {
        match self {
            DriveKind::Ssd => "SSD",
            DriveKind::Spinning => "spinning disk",
            DriveKind::Network => "network drive",
            DriveKind::Unknown => "unknown drive type",
        }
    }

    /// A spinning disk has one read head: 2 parallel reads avoid making it
    /// jump between folders. SSDs and network drives gain from more.
    pub fn threads(self) -> usize {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        match self {
            DriveKind::Spinning => 2,
            DriveKind::Unknown => 4,
            DriveKind::Network => 8,
            DriveKind::Ssd => (cores * 2).min(16),
        }
    }
}

/// Same drive type as `detect`, looked up once per drive per app run.
/// Folders on a drive already seen reuse the answer and skip detection.
pub fn detect_cached(path: &Path) -> DriveKind {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, DriveKind>>> = OnceLock::new();

    let Some(key) = drive_key(path) else { return detect(path) };
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(kind) = cache.lock().ok().and_then(|c| c.get(&key).copied()) {
        return kind;
    }
    let kind = detect(path);
    if let Ok(mut c) = cache.lock() {
        c.insert(key, kind);
    }
    kind
}

/// Identifies the drive holding `path`. Unix: the device number from one
/// stat call. Windows: the drive letter or network share prefix.
#[cfg(unix)]
fn drive_key(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.dev().to_string())
}

#[cfg(windows)]
fn drive_key(path: &Path) -> Option<String> {
    let absolute = std::path::absolute(path).ok()?;
    match absolute.components().next()? {
        std::path::Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().to_uppercase()),
        _ => None,
    }
}

#[cfg(not(any(unix, windows)))]
fn drive_key(_path: &Path) -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
pub fn detect(path: &Path) -> DriveKind {
    use std::process::{Command, Stdio};

    let run = |program: &str, args: &[&std::ffi::OsStr]| -> Option<String> {
        let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let Some(df) = run("/bin/df", &["-P".as_ref(), path.as_os_str()]) else {
        return DriveKind::Unknown;
    };
    // Second line, first column: the device. It never contains spaces.
    let Some(device) = df.lines().nth(1).and_then(|l| l.split_whitespace().next()) else {
        return DriveKind::Unknown;
    };
    if !device.starts_with("/dev/") {
        // smbfs, nfs and afp mounts show a server address here.
        return if device.contains(':') || device.starts_with("//") { DriveKind::Network } else { DriveKind::Unknown };
    }
    let Some(plist) = run("/usr/sbin/diskutil", &["info".as_ref(), "-plist".as_ref(), device.as_ref()]) else {
        return DriveKind::Unknown;
    };
    let flag = |key: &str| -> Option<bool> {
        let rest = &plist[plist.find(&format!("<key>{key}</key>"))?..];
        let true_at = rest.find("<true/>");
        let false_at = rest.find("<false/>");
        match (true_at, false_at) {
            (Some(t), Some(f)) => Some(t < f),
            (Some(_), None) => Some(true),
            (None, Some(_)) => Some(false),
            (None, None) => None,
        }
    };
    match (flag("SolidState"), flag("Internal")) {
        (Some(true), _) => DriveKind::Ssd,
        (Some(false), _) => DriveKind::Spinning,
        // Many USB bridges hide the drive type. External drives without the
        // flag are treated as spinning: slower on a USB SSD, never thrashing.
        (None, Some(false)) => DriveKind::Spinning,
        _ => DriveKind::Unknown,
    }
}

#[cfg(target_os = "linux")]
pub fn detect(path: &Path) -> DriveKind {
    use std::os::unix::fs::MetadataExt;

    let Ok(meta) = std::fs::metadata(path) else { return DriveKind::Unknown };
    let dev = meta.dev();
    // glibc's encoding of major and minor numbers in dev_t.
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    if major == 0 {
        // Anonymous device: nfs, cifs, tmpfs, fuse or a btrfs subvolume.
        return DriveKind::Unknown;
    }
    let Ok(mut sys) = std::fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")) else {
        return DriveKind::Unknown;
    };
    // A partition (sdb1) keeps its queue settings on the parent disk (sdb).
    if sys.join("partition").exists() {
        sys.pop();
    }
    match std::fs::read_to_string(sys.join("queue/rotational")).map(|s| s.trim().to_string()).as_deref() {
        Ok("1") => DriveKind::Spinning,
        Ok("0") => DriveKind::Ssd,
        _ => DriveKind::Unknown,
    }
}

#[cfg(target_os = "windows")]
pub fn detect(path: &Path) -> DriveKind {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetVolumePathNameW(file_name: *const u16, volume_path: *mut u16, len: u32) -> i32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            disposition: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn DeviceIoControl(
            device: *mut c_void,
            code: u32,
            in_buf: *const c_void,
            in_len: u32,
            out_buf: *mut c_void,
            out_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[repr(C)]
    struct StoragePropertyQuery {
        property_id: i32,
        query_type: i32,
        additional: [u8; 1],
    }
    #[repr(C)]
    #[derive(Default)]
    struct SeekPenaltyDescriptor {
        version: u32,
        size: u32,
        incurs_seek_penalty: u8,
    }
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: i32 = 7;
    const PROPERTY_STANDARD_QUERY: i32 = 0;
    const DRIVE_REMOTE: u32 = 4;
    const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    const OPEN_EXISTING: u32 = 3;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut volume = [0u16; 512];
    // SAFETY: `wide` is NUL-terminated and `volume` is 512 u16s long.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0 {
        return DriveKind::Unknown;
    }
    // SAFETY: `volume` was NUL-terminated by the call above.
    if unsafe { GetDriveTypeW(volume.as_ptr()) } == DRIVE_REMOTE {
        return DriveKind::Network;
    }
    let len = volume.iter().position(|&c| c == 0).unwrap_or(0);
    let root = String::from_utf16_lossy(&volume[..len]);
    // Only drive letters ("E:\") map to a device name. Folder mounts are skipped.
    let letter = root.trim_end_matches('\\');
    if letter.len() != 2 || !letter.ends_with(':') {
        return DriveKind::Unknown;
    }
    let device: Vec<u16> = format!("\\\\.\\{letter}").encode_utf16().chain(Some(0)).collect();
    // Access 0 asks for no read or write rights: device queries need none,
    // and it works without administrator rights.
    // SAFETY: `device` is NUL-terminated; null pointers are allowed here.
    let handle = unsafe {
        CreateFileW(device.as_ptr(), 0, FILE_SHARE_READ_WRITE, std::ptr::null_mut(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if handle.is_null() || handle as isize == -1 {
        return DriveKind::Unknown;
    }
    let query = StoragePropertyQuery {
        property_id: STORAGE_DEVICE_SEEK_PENALTY_PROPERTY,
        query_type: PROPERTY_STANDARD_QUERY,
        additional: [0],
    };
    let mut answer = SeekPenaltyDescriptor::default();
    let mut returned = 0u32;
    // SAFETY: buffers are live locals with the sizes passed; no overlapped I/O.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const c_void,
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            &mut answer as *mut _ as *mut c_void,
            std::mem::size_of::<SeekPenaltyDescriptor>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: `handle` came from CreateFileW and is closed exactly once.
    unsafe { CloseHandle(handle) };
    if ok == 0 || (returned as usize) < std::mem::size_of::<SeekPenaltyDescriptor>() - 3 {
        return DriveKind::Unknown;
    }
    if answer.incurs_seek_penalty != 0 {
        DriveKind::Spinning
    } else {
        DriveKind::Ssd
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn detect(_path: &Path) -> DriveKind {
    DriveKind::Unknown
}
