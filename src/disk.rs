//! What the window wants to know about the disk of a folder before a recording starts.

use std::path::Path;

/// The default says that nothing is known, which is no reason to refuse a recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Disk {
    /// Free bytes for the current user.
    pub free: Option<u64>,
    /// Surely nothing can be written there: the drive is not plugged in, or the user may not write.
    pub unusable: bool,
    /// The disk is formatted as FAT32, which has no files above 4 GB.
    pub small_files: bool,
    /// Two folders with the same number are on the same volume.
    pub volume: Option<u64>,
}

/// The paths mean the same folder. Looks at no disk: a link to the same folder is found by its volume.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    let plain = |path: &Path| {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        // Windows and macOS do not care about upper and lower case, and a slash at the end means nothing.
        let text = path.components().collect::<std::path::PathBuf>().to_string_lossy().into_owned();
        if cfg!(any(windows, target_os = "macos")) { text.to_lowercase() } else { text }
    };
    plain(a) == plain(b)
}

/// Looks at `folder`, or at its nearest parent when it does not exist yet. May take long on a network drive.
pub fn look(folder: &Path) -> Disk {
    let Ok(absolute) = std::path::absolute(folder) else { return Disk::default() };
    // On macOS and Linux the folder of an unplugged disk has a parent that exists; only the system may write there.
    // A link to such a disk, or a file, is there as well but is no place for a folder.
    match absolute.ancestors().find(|p| p.symlink_metadata().is_ok()) {
        Some(dir) if dir.is_dir() && writable(dir) => {
            let free = crate::platform::disk_free(dir);
            Disk { free, unusable: false, small_files: is_fat32(dir), volume: volume_number(dir) }
        }
        _ => Disk { unusable: true, ..Disk::default() },
    }
}

/// Asks for the right to make a folder, which is what a recording needs first. Where that is refused, only trying it is
/// proof: a good folder must not stop a recording.
#[cfg(windows)]
fn writable(dir: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_SUBDIRECTORY, FILE_FLAG_BACKUP_SEMANTICS};
    /// `FILE_READ_ONLY_VOLUME`: a memory card with its lock on, for example.
    const READ_ONLY: u32 = 0x0008_0000;

    let mut options = std::fs::File::options();
    options.access_mode(FILE_ADD_SUBDIRECTORY).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    if options.open(dir).is_ok() && volume(dir).is_none_or(|(flags, _)| flags & READ_ONLY == 0) {
        return true;
    }
    let trial = dir.join(format!("ntj-tf5-multicoder test {}", std::process::id()));
    let made = std::fs::create_dir(&trial).is_ok();
    // One that is left behind by an error here is empty.
    let _ = std::fs::remove_dir(&trial);
    made
}

#[cfg(not(any(windows, unix)))]
fn writable(_dir: &Path) -> bool {
    true
}

#[cfg(unix)]
fn c_path(path: &Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

#[cfg(unix)]
fn writable(dir: &Path) -> bool {
    // SAFETY: the path ends with a zero.
    c_path(dir).is_some_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0)
}

/// The flags and the name of the file system of `dir`.
#[cfg(windows)]
fn volume(dir: &Path) -> Option<(u32, String)> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};

    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut root = vec![0u16; path.len() + 8];
    let mut name = [0u16; 32];
    let mut flags = 0;
    // SAFETY: `path` ends with a zero, the buffers are as long as said, and the outputs that are not wanted may be null.
    let known = unsafe {
        GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0
            && GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                name.as_mut_ptr(),
                name.len() as u32,
            ) != 0
    };
    let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    known.then(|| (flags, String::from_utf16_lossy(&name[..length])))
}

/// The name that Windows itself gives to the volume, or for a network drive its path, as a number.
#[cfg(windows)]
pub(crate) fn volume_number(dir: &Path) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW};

    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut root = vec![0u16; path.len() + 8];
    let mut name = [0u16; 64];
    // SAFETY: `path` ends with a zero, and the buffers are as long as said.
    let (found, named) = unsafe {
        (
            GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0,
            GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32) != 0,
        )
    };
    let text = if named { &name[..] } else { &root[..] };
    let length = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    let mut hasher = DefaultHasher::new();
    String::from_utf16_lossy(&text[..length]).to_lowercase().hash(&mut hasher);
    found.then(|| hasher.finish())
}

#[cfg(unix)]
pub(crate) fn volume_number(dir: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    dir.metadata().ok().map(|data| data.dev())
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn volume_number(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(windows)]
fn is_fat32(dir: &Path) -> bool {
    // "FAT" is FAT16, with an even lower limit; "exFAT" has none that matters.
    volume(dir).is_some_and(|(_, name)| matches!(name.to_ascii_uppercase().as_str(), "FAT32" | "FAT"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_fat32(dir: &Path) -> bool {
    let Some(path) = c_path(dir) else { return false };
    // SAFETY: plain data, for which zeros are valid; the path ends with a zero.
    let (known, stat) = unsafe {
        let mut stat: libc::statfs = std::mem::zeroed();
        (libc::statfs(path.as_ptr(), &mut stat) == 0, stat)
    };
    // FAT12, FAT16 and FAT32, not exFAT.
    #[cfg(target_os = "linux")]
    let fat = stat.f_type == libc::MSDOS_SUPER_MAGIC;
    #[cfg(target_os = "macos")]
    let fat = stat.f_fstypename.iter().take(6).map(|c| *c as u8).eq(*b"msdos\0");
    known && fat
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn is_fat32(_dir: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn a_folder_that_does_not_exist_yet_is_usable_when_its_parent_is() {
        let base = tempfile::tempdir().unwrap();
        for folder in [base.path().to_owned(), base.path().join("not here/nor here")] {
            let disk = look(&folder);
            assert!(!disk.unusable && !disk.small_files && disk.free.is_some_and(|free| free > 0), "{disk:?}");
        }
    }

    #[test]
    fn folders_on_one_disk_are_known_as_such() {
        let base = tempfile::tempdir().unwrap();
        let volume = look(base.path()).volume;
        assert!(volume.is_some());
        assert_eq!(volume, look(&base.path().join("not here/nor here")).volume);
        // `/dev/shm` and `/proc` are never on the disk of a folder.
        #[cfg(target_os = "linux")]
        if !look(Path::new("/dev/shm")).unusable {
            assert_ne!(volume_number(Path::new("/dev/shm")), volume_number(Path::new("/proc")));
        }
        #[cfg(target_os = "macos")]
        assert_ne!(volume_number(Path::new("/dev")), volume);
    }

    #[test]
    fn the_same_folder_is_known_however_it_is_written() {
        let base = std::env::temp_dir().join("Takes");
        assert!(same_folder(&base, &base.join("")) && same_folder(&base, &base.join(".")));
        assert!(!same_folder(&base, &base.join("copy")) && !same_folder(&base, Path::new("Takes")));
        assert!(same_folder(Path::new("Takes"), &std::env::current_dir().unwrap().join("Takes")));
        let lower = PathBuf::from(base.to_string_lossy().to_lowercase());
        assert_eq!(same_folder(&base, &lower), cfg!(any(windows, target_os = "macos")));
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_that_is_not_there_is_unusable() {
        let missing = (b'D'..=b'Z').map(|c| format!("{}:\\", char::from(c))).find(|root| !Path::new(root).exists());
        assert!(look(&Path::new(&missing.unwrap()).join("recordings")).unusable);
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_that_takes_no_folders_is_unusable() {
        let base = tempfile::tempdir().unwrap();
        let icacls = |rule: &[&str]| {
            let done = std::process::Command::new("icacls").arg(base.path()).args(rule).output().unwrap();
            assert!(done.status.success(), "{done:?}");
        };
        // Everyone may not add folders.
        icacls(&["/deny", "*S-1-1-0:(AD)"]);
        let (itself, below) = (look(base.path()), look(&base.path().join("recordings")));
        icacls(&["/remove:d", "*S-1-1-0"]);
        assert!(itself.unusable && below.unusable, "{itself:?} {below:?}");
        assert!(!look(base.path()).unusable);
        assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_file_with_the_name_of_the_folder_is_unusable() {
        let base = tempfile::tempdir().unwrap();
        let file = base.path().join("recordings");
        std::fs::write(&file, "").unwrap();
        // As every file on a memory card: without the right to run it the folder would be refused for that.
        #[cfg(unix)]
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o777)).unwrap();
        assert!(look(&file).unusable && look(&file.join("below")).unusable);
    }

    /// The link exists, its disk does not: the space of the disk with the link says nothing.
    #[cfg(unix)]
    #[test]
    fn a_link_to_an_unplugged_disk_is_unusable() {
        let base = tempfile::tempdir().unwrap();
        let (link, disk) = (base.path().join("recordings"), base.path().join("disk"));
        std::os::unix::fs::symlink(&disk, &link).unwrap();
        for folder in [link.clone(), link.join("below")] {
            assert_eq!(look(&folder), Disk { unusable: true, ..Disk::default() });
        }
        std::fs::create_dir(&disk).unwrap();
        assert!(!look(&link).unusable);
    }

    /// `/proc` takes no folders, not even from an administrator, as the parent of an unplugged disk takes none.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_place_where_nothing_can_be_written_is_unusable() {
        assert!(look(Path::new("/proc/recordings")).unusable || std::fs::create_dir("/proc/recordings").is_err());
    }
}
