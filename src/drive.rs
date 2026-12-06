//! Is a path on a removable drive? Pruning deletes files on the target, so it
//! is only ever allowed on a USB stick or card, never on a computer's own disk.

use std::path::Path;

/// True when `path` is on a removable volume (a USB stick or SD card).
#[cfg(windows)]
pub fn is_removable(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOVABLE: u32 = 2;

    let Ok(full) = std::path::absolute(path) else { return false };
    let s = full.to_string_lossy();
    let mut chars = s.chars();
    let (Some(letter), Some(':')) = (chars.next(), chars.next()) else { return false };
    if !letter.is_ascii_alphabetic() {
        return false;
    }
    let system = std::env::var("SystemDrive").unwrap_or_default();
    if system.chars().next().is_some_and(|c| c.eq_ignore_ascii_case(&letter)) {
        return false;
    }
    let root: Vec<u16> = std::ffi::OsStr::new(&format!("{letter}:\\")).encode_wide().chain([0]).collect();
    // SAFETY: `root` is a NUL-terminated wide string that outlives the call.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOVABLE }
}

/// True when `path` is on a mounted external volume (`/Volumes/...`, not the startup disk).
#[cfg(target_os = "macos")]
pub fn is_removable(path: &Path) -> bool {
    // "/Volumes/Macintosh HD" is a link to "/", which canonicalising resolves.
    std::fs::canonicalize(path).is_ok_and(|p| p.starts_with("/Volumes/"))
}

/// True when `path` is under the usual mount points for removable media.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn is_removable(path: &Path) -> bool {
    std::fs::canonicalize(path)
        .is_ok_and(|p| p.starts_with("/media/") || p.starts_with("/run/media/") || p.starts_with("/mnt/"))
}

/// Free bytes on the volume holding `path`. baken reads this itself except on
/// Windows, so this fills the gap there; `None` elsewhere or when unreadable.
#[cfg(windows)]
pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = std::path::absolute(path).ok()?.as_os_str().encode_wide().chain([0]).collect();
    let mut free: u64 = 0;
    // SAFETY: `wide` is NUL-terminated and outlives the call; the two optional
    // out-pointers may be null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
pub fn free_space(_path: &Path) -> Option<u64> {
    None
}

/// `1.4 GB`, for messages.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes_read_like_a_file_manager() {
        assert_eq!(super::human_size(512), "512 bytes");
        assert_eq!(super::human_size(1_400_000_000), "1.4 GB");
    }

    #[cfg(windows)]
    #[test]
    fn the_temp_folder_has_free_space() {
        assert!(super::free_space(&std::env::temp_dir()).is_some_and(|n| n > 0));
    }

    #[test]
    fn the_temp_folder_is_not_removable() {
        assert!(!super::is_removable(&std::env::temp_dir()));
    }
}
