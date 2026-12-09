//! Native Windows transport talking directly through Tactrix's original `openport.sys`
//! KMDF kernel driver (when loaded and not blocked by Windows 11 Code 39 / HVCI).
//!
//! Uses Tactrix's device interface GUID `{6D1781B7-C987-4F6C-8D4F-1EFC098BEA67}` with standard
//! Win32 overlapped `CreateFileW` / `ReadFile` / `WriteFile` — speaking the exact same
//! ASCII + binary wire protocol as CDC-ACM (`usbser.sys`) and WinUSB (`nusb`).

use crate::discovery::DiscoveredDevice;
use openport2_core::{OpenPortError, Result, Transport};
use std::time::Duration;

/// Tactrix `openport.sys` Windows Device Interface GUID:
/// `{6D1781B7-C987-4F6C-8D4F-1EFC098BEA67}`.
pub const TACTRIX_INTERFACE_GUID_STR: &str = "{6D1781B7-C987-4F6C-8D4F-1EFC098BEA67}";

#[cfg(not(windows))]
pub fn discover_tactrix_driver() -> Vec<DiscoveredDevice> {
    Vec::new()
}

#[cfg(not(windows))]
pub struct TactrixDriverTransport;

#[cfg(not(windows))]
impl TactrixDriverTransport {
    pub fn open(_hint: Option<&str>) -> Result<Self> {
        Err(OpenPortError::DeviceNotFound(
            "original Tactrix `openport.sys` transport is only available on Windows".into(),
        ))
    }
}

#[cfg(not(windows))]
impl Transport for TactrixDriverTransport {
    fn name(&self) -> &str {
        "tactrix:unsupported"
    }

    fn kind(&self) -> &str {
        "tactrix_driver"
    }

    fn write_all(&mut self, _data: &[u8]) -> Result<()> {
        Err(OpenPortError::Io("unsupported on non-Windows".into()))
    }

    fn read(&mut self, _buf: &mut [u8], _timeout: Duration) -> Result<usize> {
        Err(OpenPortError::Io("unsupported on non-Windows".into()))
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use openport2_core::{
        OPENPORT2_PID_BOOTLOADER, OPENPORT2_PID_NO_SD, OPENPORT2_PID_WITH_SD, TACTRIX_VID,
    };
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::ptr;
    use windows_sys::core::GUID;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    const TACTRIX_GUID: GUID = GUID {
        data1: 0x6D17_81B7,
        data2: 0xC987,
        data3: 0x4F6C,
        data4: [0x8D, 0x4F, 0x1E, 0xFC, 0x09, 0x8B, 0xEA, 0x67],
    };

    /// Enumerate raw Win32 device interface paths registered under Tactrix's interface GUID.
    fn enumerate_interface_paths() -> Vec<String> {
        let mut paths = Vec::new();
        unsafe {
            let hdev = SetupDiGetClassDevsW(
                &TACTRIX_GUID,
                ptr::null(),
                ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if hdev == INVALID_HANDLE_VALUE as isize || hdev == 0 {
                return paths;
            }

            let mut index: u32 = 0;
            loop {
                let mut if_data: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                if_data.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;

                if SetupDiEnumDeviceInterfaces(
                    hdev,
                    ptr::null(),
                    &TACTRIX_GUID,
                    index,
                    &mut if_data,
                ) == 0
                {
                    break;
                }
                index += 1;

                let mut required_size: u32 = 0;
                SetupDiGetDeviceInterfaceDetailW(
                    hdev,
                    &if_data,
                    ptr::null_mut(),
                    0,
                    &mut required_size,
                    ptr::null_mut(),
                );
                if required_size == 0 {
                    continue;
                }

                let mut raw = vec![0u8; required_size as usize];
                let detail = raw.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

                if SetupDiGetDeviceInterfaceDetailW(
                    hdev,
                    &if_data,
                    detail,
                    required_size,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) != 0
                {
                    let wide_ptr = ptr::addr_of!((*detail).DevicePath) as *const u16;
                    let mut len = 0usize;
                    while *wide_ptr.add(len) != 0 {
                        len += 1;
                    }
                    let slice = std::slice::from_raw_parts(wide_ptr, len);
                    let path = OsString::from_wide(slice).to_string_lossy().into_owned();
                    paths.push(path);
                }
            }

            SetupDiDestroyDeviceInfoList(hdev);
        }
        paths
    }

    fn parse_pid_from_path(path: &str) -> u16 {
        let upper = path.to_ascii_uppercase();
        if upper.contains("PID_CC4C") {
            OPENPORT2_PID_WITH_SD
        } else if upper.contains("PID_CC4B") {
            OPENPORT2_PID_BOOTLOADER
        } else {
            OPENPORT2_PID_NO_SD
        }
    }

    pub fn discover_tactrix_driver() -> Vec<DiscoveredDevice> {
        enumerate_interface_paths()
            .into_iter()
            .map(|path| {
                let pid = parse_pid_from_path(&path);
                DiscoveredDevice {
                    id: format!("tactrix:{path}"),
                    transport: "tactrix_driver".to_string(),
                    vid: TACTRIX_VID,
                    pid,
                    has_sd_card: pid == OPENPORT2_PID_WITH_SD,
                    in_bootloader: pid == OPENPORT2_PID_BOOTLOADER,
                    serial_number: None,
                    product: Some("Tactrix OpenPort 2.0 (openport.sys)".into()),
                    manufacturer: Some("Tactrix".into()),
                    notes: Some(
                        "Original Tactrix openport.sys KMDF driver (Windows 10 / legacy compatible)"
                            .into(),
                    ),
                }
            })
            .collect()
    }

    /// Overlapped Win32 handle wrapper talking directly to Tactrix's original `openport.sys`.
    pub struct TactrixDriverTransport {
        label: String,
        handle: HANDLE,
        read_event: HANDLE,
        write_event: HANDLE,
    }

    // Win32 file/event HANDLEs can safely be moved across threads when accessed via `&mut self`.
    unsafe impl Send for TactrixDriverTransport {}

    impl TactrixDriverTransport {
        pub fn open(hint: Option<&str>) -> Result<Self> {
            let device_path = if let Some(h) = hint.filter(|s| !s.is_empty()) {
                if let Some(stripped) = h.strip_prefix("tactrix:") {
                    stripped.to_string()
                } else if h.starts_with(r"\\?\") {
                    h.to_string()
                } else {
                    enumerate_interface_paths()
                        .into_iter()
                        .find(|p| p.to_ascii_lowercase().contains(&h.to_ascii_lowercase()))
                        .ok_or_else(|| {
                            OpenPortError::DeviceNotFound(format!(
                                "no Tactrix openport.sys interface matching `{h}`"
                            ))
                        })?
                }
            } else {
                enumerate_interface_paths()
                    .into_iter()
                    .find(|p| !p.to_ascii_uppercase().contains("PID_CC4B"))
                    .ok_or_else(|| {
                        OpenPortError::DeviceNotFound(
                            "no active Tactrix openport.sys device interface found".into(),
                        )
                    })?
            };

            let wide: Vec<u16> = OsString::from(&device_path)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                let err = unsafe { GetLastError() };
                return Err(OpenPortError::Io(format!(
                    "CreateFileW failed on Tactrix openport.sys device `{device_path}` (Win32 error {err})"
                )));
            }

            let read_event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            let write_event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if read_event.is_null() || write_event.is_null() {
                unsafe {
                    if !read_event.is_null() {
                        CloseHandle(read_event);
                    }
                    if !write_event.is_null() {
                        CloseHandle(write_event);
                    }
                    CloseHandle(handle);
                }
                return Err(OpenPortError::Io(
                    "CreateEventW failed for Tactrix overlapped I/O".into(),
                ));
            }

            Ok(Self {
                label: format!("tactrix:{device_path}"),
                handle,
                read_event,
                write_event,
            })
        }
    }

    impl Transport for TactrixDriverTransport {
        fn name(&self) -> &str {
            &self.label
        }

        fn kind(&self) -> &str {
            "tactrix_driver"
        }

        fn write_all(&mut self, data: &[u8]) -> Result<()> {
            if data.is_empty() {
                return Ok(());
            }
            for chunk in data.chunks(4096) {
                unsafe {
                    ResetEvent(self.write_event);
                    let mut ov: OVERLAPPED = std::mem::zeroed();
                    ov.hEvent = self.write_event;
                    let mut written: u32 = 0;

                    let ok = WriteFile(
                        self.handle,
                        chunk.as_ptr(),
                        chunk.len() as u32,
                        &mut written,
                        &mut ov,
                    );
                    if ok == 0 {
                        let err = GetLastError();
                        if err != ERROR_IO_PENDING {
                            return Err(OpenPortError::Io(format!(
                                "openport.sys WriteFile failed (Win32 error {err})"
                            )));
                        }
                        let wait = WaitForSingleObject(self.write_event, 2000);
                        if wait != WAIT_OBJECT_0 {
                            CancelIoEx(self.handle, &ov);
                            let mut ignored = 0u32;
                            GetOverlappedResult(self.handle, &ov, &mut ignored, 1);
                            return Err(OpenPortError::Timeout(2000));
                        }
                        if GetOverlappedResult(self.handle, &ov, &mut written, 0) == 0 {
                            let gerr = GetLastError();
                            return Err(OpenPortError::Io(format!(
                                "openport.sys WriteFile completion failed (Win32 error {gerr})"
                            )));
                        }
                    }
                }
            }
            Ok(())
        }

        fn read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let timeout_ms = timeout.as_millis().clamp(1, u32::MAX as u128) as u32;
            unsafe {
                ResetEvent(self.read_event);
                let mut ov: OVERLAPPED = std::mem::zeroed();
                ov.hEvent = self.read_event;
                let mut nread: u32 = 0;

                let ok = ReadFile(
                    self.handle,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut nread,
                    &mut ov,
                );
                if ok != 0 {
                    return Ok(nread as usize);
                }

                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    return Err(OpenPortError::Io(format!(
                        "openport.sys ReadFile failed (Win32 error {err})"
                    )));
                }

                let wait = WaitForSingleObject(self.read_event, timeout_ms);
                if wait == WAIT_TIMEOUT {
                    CancelIoEx(self.handle, &ov);
                    let mut ignored = 0u32;
                    GetOverlappedResult(self.handle, &ov, &mut ignored, 1);
                    return Ok(0);
                }
                if wait != WAIT_OBJECT_0 {
                    CancelIoEx(self.handle, &ov);
                    return Err(OpenPortError::Io(format!(
                        "openport.sys ReadFile wait failed ({wait})"
                    )));
                }
                if GetOverlappedResult(self.handle, &ov, &mut nread, 0) == 0 {
                    let gerr = GetLastError();
                    return Err(OpenPortError::Io(format!(
                        "openport.sys ReadFile completion failed (Win32 error {gerr})"
                    )));
                }
                Ok(nread as usize)
            }
        }
    }

    impl Drop for TactrixDriverTransport {
        fn drop(&mut self) {
            unsafe {
                CancelIoEx(self.handle, ptr::null());
                CloseHandle(self.read_event);
                CloseHandle(self.write_event);
                CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(windows)]
pub use win_impl::{discover_tactrix_driver, TactrixDriverTransport};
