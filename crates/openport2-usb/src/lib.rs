//! Cross-platform hardware discovery, zero-block Windows 11 transports, and diagnostics.

pub mod bulk;
pub mod discovery;
pub mod doctor;
pub mod serial;
pub mod setup;

pub use bulk::NusbBulkTransport;
pub use discovery::{discover_all, discover_serial, discover_usb_bulk, is_openport2_vid_pid, DiscoveredDevice};
pub use doctor::{
    run_doctor, windows_switch_to_usbser_ps1, windows_winusb_inf_template, DoctorCheck,
    DoctorReport,
};
pub use serial::CdcSerialTransport;
pub use setup::{run_setup, SetupMode, SetupReport, SetupStep, LINUX_UDEV_RULE};

use openport2_core::{MockEcuProfile, MockTransport, OpenPortError, Result, Transport};

/// Requested transport mode for opening an OpenPort 2.0 connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    /// Prefer CDC-ACM serial (Win11 `usbser.sys`, Linux `ttyACM`, macOS `cu.*`), then fall back to `nusb` bulk (`winusb.sys` / `usbfs`).
    Auto,
    /// Force CDC-ACM serial port transport.
    Serial,
    /// Force direct USB bulk transport via pure-Rust `nusb`.
    UsbBulk,
    /// In-process virtual OpenPort 2.0 + ECU simulator.
    Mock(MockEcuProfile),
}

/// Open a transport according to `mode` and optional `device_hint` (e.g. `COM4`, `/dev/ttyACM0`, `usb:0403:cc4d`).
pub fn open_transport(mode: TransportMode, device_hint: Option<&str>) -> Result<Box<dyn Transport>> {
    match mode {
        TransportMode::Mock(profile) => Ok(Box::new(MockTransport::new(profile))),
        TransportMode::Serial => {
            let port = match device_hint {
                Some(p) if !p.is_empty() => p.to_string(),
                _ => discover_serial()
                    .into_iter()
                    .find(|d| !d.in_bootloader)
                    .map(|d| d.id)
                    .ok_or_else(|| {
                        OpenPortError::DeviceNotFound(
                            "no OpenPort 2.0 serial port found (run `openport2 doctor` or pass `--transport mock`)"
                                .into(),
                        )
                    })?,
            };
            Ok(Box::new(CdcSerialTransport::open(&port)?))
        }
        TransportMode::UsbBulk => Ok(Box::new(NusbBulkTransport::open(device_hint)?)),
        TransportMode::Auto => {
            if let Some(hint) = device_hint.filter(|s| !s.is_empty()) {
                if hint.starts_with("mock") {
                    let profile = if hint.contains("subaru") {
                        MockEcuProfile::Subaru
                    } else if hint.contains("ford") {
                        MockEcuProfile::Ford
                    } else {
                        MockEcuProfile::GenericUds
                    };
                    return Ok(Box::new(MockTransport::new(profile)));
                }
                if hint.starts_with("usb:") {
                    return Ok(Box::new(NusbBulkTransport::open(Some(hint))?));
                }
                return Ok(Box::new(CdcSerialTransport::open(hint)?));
            }

            // Auto-detect order: CDC-ACM serial first (zero-install Win11 usbser.sys & Linux/macOS),
            // then direct USB bulk via nusb (Win11 winusb.sys / Linux usbfs).
            if let Some(serial_dev) = discover_serial().into_iter().find(|d| !d.in_bootloader) {
                if let Ok(t) = CdcSerialTransport::open(&serial_dev.id) {
                    return Ok(Box::new(t));
                }
            }
            if let Ok(t) = NusbBulkTransport::open(None) {
                return Ok(Box::new(t));
            }
            Err(OpenPortError::DeviceNotFound(
                "no Tactrix OpenPort 2.0 detected on serial or USB (run `openport2 doctor` to inspect Windows 11 / Linux drivers, or test offline with `--transport mock`)"
                    .into(),
            ))
        }
    }
}
