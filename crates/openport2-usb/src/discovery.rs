use nusb::MaybeFuture;
use openport2_core::{
    OPENPORT2_PID_BOOTLOADER, OPENPORT2_PID_NO_SD, OPENPORT2_PID_WITH_SD, TACTRIX_VID,
};
use serde::{Deserialize, Serialize};
use serialport::SerialPortType;

/// Discovered OpenPort 2.0 endpoint on the host machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredDevice {
    /// Logical identifier passable to `--device` (e.g. `COM4`, `/dev/ttyACM0`, `usb:0403:cc4d`).
    pub id: String,
    /// Transport backend (`serial` or `usb_bulk`).
    pub transport: String,
    pub vid: u16,
    pub pid: u16,
    pub has_sd_card: bool,
    pub in_bootloader: bool,
    pub serial_number: Option<String>,
    pub product: Option<String>,
    pub manufacturer: Option<String>,
    pub notes: Option<String>,
}

/// Returns true if `(vid, pid)` belongs to a Tactrix OpenPort 2.0 interface.
pub fn is_openport2_vid_pid(vid: u16, pid: u16) -> bool {
    vid == TACTRIX_VID
        && matches!(
            pid,
            OPENPORT2_PID_NO_SD | OPENPORT2_PID_WITH_SD | OPENPORT2_PID_BOOTLOADER
        )
}

/// Enumerate all OpenPort 2.0 devices reachable via CDC-ACM serial (`usbser.sys` on Win10/11,
/// `cdc_acm` on Linux, `AppleUSBCDC` on macOS), direct USB (`nusb` / `winusb.sys` / `usbfs`),
/// and Windows original Tactrix `openport.sys` driver (when loaded).
pub fn discover_all() -> Vec<DiscoveredDevice> {
    let mut serial = discover_serial();
    let usb = discover_usb_bulk();
    let tactrix = crate::tactrix_win::discover_tactrix_driver();

    // On Windows, serialport extracts serial_number from PnP DeviceInstanceId which truncates
    // Tactrix serials containing `$` (e.g. `TAo$byMP` -> `TAO`). When an unambiguous matching
    // USB descriptor is present, fill in the full exact serial string.
    for s in &mut serial {
        let matching_usb: Vec<&str> = usb
            .iter()
            .filter(|u| u.vid == s.vid && u.pid == s.pid)
            .filter_map(|u| u.serial_number.as_deref())
            .filter(|sn| !sn.is_empty())
            .collect();
        if let Some(ref cur) = s.serial_number {
            let cur_lower = cur.to_ascii_lowercase();
            let prefix_matches: Vec<&str> = matching_usb
                .iter()
                .copied()
                .filter(|sn| {
                    sn.len() > cur.len() && sn.to_ascii_lowercase().starts_with(&cur_lower)
                })
                .collect();
            if prefix_matches.len() == 1 {
                s.serial_number = Some(prefix_matches[0].to_string());
            }
        } else if matching_usb.len() == 1 {
            s.serial_number = Some(matching_usb[0].to_string());
        }
    }

    let mut found = Vec::with_capacity(serial.len() + usb.len() + tactrix.len());
    found.extend(serial);
    found.extend(usb);
    found.extend(tactrix);
    found
}

/// Enumerate OpenPort 2.0 CDC-ACM serial ports.
pub fn discover_serial() -> Vec<DiscoveredDevice> {
    let Ok(ports) = serialport::available_ports() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for port in ports {
        if let SerialPortType::UsbPort(info) = port.port_type {
            let vid_pid_match = is_openport2_vid_pid(info.vid, info.pid);
            let name_match = info
                .product
                .as_deref()
                .map(|p| p.to_ascii_lowercase().contains("openport"))
                .unwrap_or(false)
                || info
                    .manufacturer
                    .as_deref()
                    .map(|m| m.to_ascii_lowercase().contains("tactrix"))
                    .unwrap_or(false);

            if vid_pid_match || name_match {
                out.push(DiscoveredDevice {
                    id: port.port_name,
                    transport: "serial".to_string(),
                    vid: info.vid,
                    pid: info.pid,
                    has_sd_card: info.pid == OPENPORT2_PID_WITH_SD,
                    in_bootloader: info.pid == OPENPORT2_PID_BOOTLOADER,
                    serial_number: info.serial_number,
                    product: info.product,
                    manufacturer: info.manufacturer,
                    notes: Some(
                        "Inbox CDC-ACM serial (Win11 usbser.sys / Linux ttyACM / macOS cu.*)"
                            .to_string(),
                    ),
                });
            }
        }
    }
    out
}

/// Enumerate OpenPort 2.0 devices visible via direct USB (`nusb`: WinUSB on Windows 11,
/// `usbfs` on Linux, `IOKit` on macOS).
pub fn discover_usb_bulk() -> Vec<DiscoveredDevice> {
    let Ok(iter) = nusb::list_devices().wait() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dev in iter {
        let vid = dev.vendor_id();
        let pid = dev.product_id();
        if !is_openport2_vid_pid(vid, pid) {
            continue;
        }
        let sn = dev.serial_number().map(|s| s.to_string());
        let id = match &sn {
            Some(s) if !s.is_empty() => format!("usb:{vid:04x}:{pid:04x}:{s}"),
            _ => format!("usb:{vid:04x}:{pid:04x}"),
        };
        let notes = if pid == OPENPORT2_PID_BOOTLOADER {
            Some("WARNING: Device is in bootloader PID 0xCC4B — normal OBD I/O unavailable".into())
        } else if pid == OPENPORT2_PID_WITH_SD {
            Some(
                "Composite OpenPort 2.0 with microSD (uses CDC data IF1; IF2 Mass Storage untouched)"
                    .into(),
            )
        } else {
            Some("Direct USB bulk via nusb (Win11 WinUSB / Linux usbfs / macOS IOKit)".into())
        };
        out.push(DiscoveredDevice {
            id,
            transport: "usb_bulk".to_string(),
            vid,
            pid,
            has_sd_card: pid == OPENPORT2_PID_WITH_SD,
            in_bootloader: pid == OPENPORT2_PID_BOOTLOADER,
            serial_number: sn,
            product: dev.product_string().map(|s| s.to_string()),
            manufacturer: dev.manufacturer_string().map(|s| s.to_string()),
            notes,
        });
    }
    out
}
