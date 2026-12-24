//! What kind of disk a file lives on, how much space and RAM are free, and how
//! many physical cores there are. Windows API calls; other platforms report
//! "unknown" so the rest of the crate still works.
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Ssd,
    Hdd,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Volume {
    /// e.g. `E:\`
    pub root: String,
    pub media: MediaKind,
    /// USB / SD / other removable bus: it may be unplugged while a model is in use.
    pub removable: bool,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Memory {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Resources {
    pub memory: Memory,
    pub physical_cores: usize,
    pub logical_cores: usize,
}

/// While this exists, Windows does not go to sleep by itself (closing the lid
/// or choosing Sleep still works). Must be dropped on the thread that made it.
pub struct KeepAwake(std::marker::PhantomData<*const ()>);
impl KeepAwake {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Power::*;
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
        Self(std::marker::PhantomData)
    }
}
impl Drop for KeepAwake {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Power::*;
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

pub fn resources() -> Resources {
    Resources {
        memory: memory(),
        physical_cores: physical_cores(),
        logical_cores: std::thread::available_parallelism().map_or(1, |n| n.get()),
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumePathNameW, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR,
        STORAGE_PROPERTY_QUERY,
    };
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformation, GlobalMemoryStatusEx, RelationProcessorCore,
        MEMORYSTATUSEX, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const DRIVE_REMOVABLE: u32 = 2;
    // STORAGE_BUS_TYPE values for external buses.
    const BUS_USB: i32 = 7;
    const BUS_SD: i32 = 12;
    const BUS_MMC: i32 = 13;
    const BUS_1394: i32 = 4;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn volume(path: &Path) -> Result<Volume, String> {
        let p = wide(path.as_os_str());
        let mut root = [0u16; 512];
        if unsafe { GetVolumePathNameW(p.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
            return Err(format!("Could not find the drive for {}.", path.display()));
        }
        let len = root.iter().position(|&c| c == 0).unwrap_or(root.len());
        let root_str = String::from_utf16_lossy(&root[..len]);
        let drive_type = unsafe { GetDriveTypeW(root.as_ptr()) };
        let (mut free, mut total) = (0u64, 0u64);
        unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
        let (media, bus) = query_device(&root_str);
        Ok(Volume {
            root: root_str,
            media,
            removable: drive_type == DRIVE_REMOVABLE
                || matches!(bus, Some(BUS_USB | BUS_SD | BUS_MMC | BUS_1394)),
            free_bytes: free,
            total_bytes: total,
        })
    }

    /// Seek penalty ⇒ spinning disk. Opens the volume with zero access rights,
    /// which needs no administrator permission.
    fn query_device(root: &str) -> (MediaKind, Option<i32>) {
        let letter = root.trim_end_matches('\\');
        if !(letter.len() == 2 && letter.ends_with(':')) {
            return (MediaKind::Unknown, None); // mounted folder or network share
        }
        let device = wide(std::ffi::OsStr::new(&format!(r"\\.\{letter}")));
        let handle = unsafe {
            CreateFileW(
                device.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return (MediaKind::Unknown, None);
        }
        let ask = |property| -> STORAGE_PROPERTY_QUERY {
            let mut q: STORAGE_PROPERTY_QUERY = unsafe { std::mem::zeroed() };
            q.PropertyId = property;
            q.QueryType = PropertyStandardQuery;
            q
        };
        let mut returned = 0u32;
        let mut penalty: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let q = ask(StorageDeviceSeekPenaltyProperty);
        let media = if unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &q as *const _ as _,
                std::mem::size_of_val(&q) as u32,
                &mut penalty as *mut _ as _,
                std::mem::size_of_val(&penalty) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        } != 0
        {
            if penalty.IncursSeekPenalty != 0 {
                MediaKind::Hdd
            } else {
                MediaKind::Ssd
            }
        } else {
            MediaKind::Unknown
        };
        let mut device_desc: STORAGE_DEVICE_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let q = ask(StorageDeviceProperty);
        let bus = if unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &q as *const _ as _,
                std::mem::size_of_val(&q) as u32,
                &mut device_desc as *mut _ as _,
                std::mem::size_of_val(&device_desc) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        } != 0
        {
            Some(device_desc.BusType as i32)
        } else {
            None
        };
        unsafe { CloseHandle(handle) };
        (media, bus)
    }

    pub fn memory() -> Memory {
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
            return Memory { total_bytes: 0, available_bytes: 0 };
        }
        Memory { total_bytes: m.ullTotalPhys, available_bytes: m.ullAvailPhys }
    }

    pub fn physical_cores() -> usize {
        let mut len = 0u32;
        unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len) };
        let n = len as usize / std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
        if n == 0 {
            return fallback_cores();
        }
        let mut buf: Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> =
            vec![unsafe { std::mem::zeroed() }; n];
        if unsafe { GetLogicalProcessorInformation(buf.as_mut_ptr(), &mut len) } == 0 {
            return fallback_cores();
        }
        buf.iter().filter(|i| i.Relationship == RelationProcessorCore).count().max(1)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn volume(path: &Path) -> Result<Volume, String> {
        Ok(Volume {
            root: path.ancestors().last().unwrap_or(path).display().to_string(),
            media: MediaKind::Unknown,
            removable: false,
            free_bytes: u64::MAX,
            total_bytes: 0,
        })
    }
    pub fn memory() -> Memory {
        Memory { total_bytes: 0, available_bytes: 0 }
    }
    pub fn physical_cores() -> usize {
        fallback_cores()
    }
}

fn fallback_cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1))
}

pub use imp::{memory, physical_cores, volume};

#[cfg(test)]
mod tests {
    #[test]
    fn reads_this_machine() {
        let v = super::volume(&std::env::temp_dir()).unwrap();
        assert!(!v.root.is_empty());
        let r = super::resources();
        assert!(r.physical_cores >= 1 && r.logical_cores >= r.physical_cores);
        #[cfg(windows)]
        assert!(r.memory.total_bytes > 0 && v.total_bytes > 0);
    }
}
