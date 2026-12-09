use crate::discovery::{discover_all, DiscoveredDevice};
use serde::{Deserialize, Serialize};

/// Health & driver diagnostic report returned by `openport2 doctor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub os: String,
    pub arch: String,
    pub overall_status: String,
    pub devices: Vec<DiscoveredDevice>,
    pub checks: Vec<DoctorCheck>,
    pub recommendations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: String,
    pub detail: String,
}

/// Run OS-specific OpenPort 2.0 driver & permission diagnostics.
///
/// On Windows 11, specifically checks for blocked Tactrix `openport.sys` (Code 39)
/// and verifies Microsoft inbox `usbser.sys` / `winusb.sys` readiness without ever
/// recommending disabling Secure Boot, Core Isolation / HVCI, or enabling Test Signing.
pub fn run_doctor() -> DoctorReport {
    let devices = discover_all();
    let mut checks = Vec::new();
    let mut recommendations = Vec::new();

    let serial_count = devices.iter().filter(|d| d.transport == "serial").count();
    let usb_count = devices.iter().filter(|d| d.transport == "usb_bulk").count();
    let bootloader_count = devices.iter().filter(|d| d.in_bootloader).count();

    checks.push(DoctorCheck {
        name: "device_discovery".into(),
        status: if devices.is_empty() { "warn" } else { "ok" }.into(),
        detail: format!(
            "Found {serial_count} CDC-ACM serial and {usb_count} direct USB OpenPort 2.0 endpoint(s)"
        ),
    });

    if bootloader_count > 0 {
        checks.push(DoctorCheck {
            name: "bootloader_mode".into(),
            status: "error".into(),
            detail: "OpenPort 2.0 detected in bootloader PID 0xCC4B — unplug/replug cable".into(),
        });
    }

    #[cfg(target_os = "windows")]
    run_windows_checks(&mut checks, &mut recommendations, serial_count, usb_count);

    #[cfg(target_os = "linux")]
    run_linux_checks(&mut checks, &mut recommendations, serial_count, usb_count);

    #[cfg(target_os = "macos")]
    run_macos_checks(&mut checks, &mut recommendations, serial_count, usb_count);

    if devices.is_empty() {
        recommendations.push(
            "Plug in your Tactrix OpenPort 2.0 cable (or test offline right now with `--transport mock`)."
                .into(),
        );
    }

    let overall_status = if checks.iter().any(|c| c.status == "error") {
        "error"
    } else if checks.iter().any(|c| c.status == "warn") {
        "warn"
    } else {
        "ok"
    }
    .to_string();

    DoctorReport {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        overall_status,
        devices,
        checks,
        recommendations,
    }
}

#[cfg(target_os = "windows")]
fn run_windows_checks(
    checks: &mut Vec<DoctorCheck>,
    recommendations: &mut Vec<String>,
    serial_count: usize,
    usb_count: usize,
) {
    use std::process::Command;

    // Query PnP devices matching Tactrix VID_0403 & PID_CC4C/CC4D using built-in pnputil.
    let pnp = Command::new("pnputil")
        .args(["/enum-devices", "/connected", "/instanceid"])
        .output();

    let mut code39_detected = false;
    let mut tactrix_driver_detected = false;

    if let Ok(out) = pnp {
        let text = String::from_utf8_lossy(&out.stdout);
        for block in text.split("\r\n\r\n") {
            let upper = block.to_ascii_uppercase();
            if upper.contains("VID_0403&PID_CC4D") || upper.contains("VID_0403&PID_CC4C") {
                if upper.contains("OPENPORT") || upper.contains("TACTRIX") {
                    tactrix_driver_detected = true;
                }
                if upper.contains("PROBLEM") || upper.contains("CODE 39") || upper.contains("0X27")
                {
                    code39_detected = true;
                }
            }
        }
    }

    if code39_detected {
        checks.push(DoctorCheck {
            name: "win11_driver_policy".into(),
            status: "error".into(),
            detail: "Windows 11 blocked Tactrix legacy `openport.sys` (Code 39 / HVCI / Driver Policy).".into(),
        });
        recommendations.push(
            "Keep Secure Boot & Core Isolation ON! Run `openport2 setup --mode usbser --apply` in an Administrator PowerShell (removes blocked `openport.sys` and re-enumerates onto Microsoft inbox `usbser.sys` automatically), OR use Zadig to bind Microsoft inbox `winusb.sys` (for CC4C with SD card, bind Interface 0 only so the microSD drive keeps working).".into(),
        );
    } else if serial_count > 0 || usb_count > 0 {
        checks.push(DoctorCheck {
            name: "win11_driver_policy".into(),
            status: "ok".into(),
            detail: "OpenPort 2.0 is accessible via Microsoft inbox driver (usbser.sys or winusb.sys) — Windows 11 Secure Boot & HVCI compatible.".into(),
        });
    } else if tactrix_driver_detected {
        checks.push(DoctorCheck {
            name: "win11_driver_policy".into(),
            status: "warn".into(),
            detail: "Cable appears bound to Tactrix proprietary `openport.sys` rather than inbox `usbser.sys` or `winusb.sys`.".into(),
        });
        recommendations.push(
            "Run `openport2 setup --mode usbser --apply` in an Administrator PowerShell to switch onto Microsoft inbox `usbser.sys`, or bind `winusb.sys` via Zadig.".into(),
        );
    } else {
        checks.push(DoctorCheck {
            name: "win11_driver_policy".into(),
            status: "ok".into(),
            detail: "No blocked OpenPort 2.0 kernel driver detected. Windows 11 will bind inbox `usbser.sys` automatically when plugged in without `openport.sys`.".into(),
        });
    }
}

#[cfg(target_os = "linux")]
fn run_linux_checks(
    checks: &mut Vec<DoctorCheck>,
    recommendations: &mut Vec<String>,
    serial_count: usize,
    usb_count: usize,
) {
    let udev_path = std::path::Path::new("/etc/udev/rules.d/70-openport2.rules");
    if udev_path.exists() {
        checks.push(DoctorCheck {
            name: "linux_udev_rules".into(),
            status: "ok".into(),
            detail: "Found /etc/udev/rules.d/70-openport2.rules".into(),
        });
    } else {
        checks.push(DoctorCheck {
            name: "linux_udev_rules".into(),
            status: if serial_count > 0 { "ok" } else { "warn" }.into(),
            detail: "No /etc/udev/rules.d/70-openport2.rules installed (optional for ttyACM if user is in `dialout`, recommended for direct `nusb` USB access).".into(),
        });
        recommendations.push(
            "Install non-root Linux udev rule (supports both CC4D no-SD and CC4C with-SD):\n  echo 'SUBSYSTEM==\"usb\", ATTR{idVendor}==\"0403\", ATTR{idProduct}==\"cc4d\", MODE=\"0666\"\nSUBSYSTEM==\"usb\", ATTR{idVendor}==\"0403\", ATTR{idProduct}==\"cc4c\", MODE=\"0666\"' | sudo tee /etc/udev/rules.d/70-openport2.rules && sudo udevadm control --reload-rules".into(),
        );
    }
    if usb_count > 0 && serial_count == 0 {
        checks.push(DoctorCheck {
            name: "linux_cdc_acm".into(),
            status: "ok".into(),
            detail: "Direct usbfs endpoint visible; `nusb` will claim Interface 1 cleanly.".into(),
        });
    }
}

#[cfg(target_os = "macos")]
fn run_macos_checks(
    checks: &mut Vec<DoctorCheck>,
    recommendations: &mut Vec<String>,
    serial_count: usize,
    _usb_count: usize,
) {
    checks.push(DoctorCheck {
        name: "macos_cdc_acm".into(),
        status: if serial_count > 0 { "ok" } else { "warn" }.into(),
        detail: "macOS binds OpenPort 2.0 natively via AppleUSBCDC as /dev/cu.usbmodem* (no sudo needed).".into(),
    });
    if serial_count == 0 {
        recommendations.push("Plug in cable and check `ls /dev/cu.usbmodem*`.".into());
    }
}

/// Generate a Windows 11-safe WinUSB INF referencing Microsoft's inbox `winusb.inf`.
///
/// Handles both `0403:CC4D` (no SD card) and `0403:CC4C&MI_00` (with SD card, leaving
/// `MI_02` USB Mass Storage untouched so the microSD drive remains accessible).
pub fn windows_winusb_inf_template() -> &'static str {
    r#"; OpenPort 2.0 Microsoft Inbox WinUSB Binding (Windows 10/11 Secure Boot & HVCI Safe)
; Uses Microsoft's inbox winusb.sys — NO custom kernel driver (.sys) is installed.
; Leaves Interface 2 (MI_02) on PID_CC4C untouched so the microSD card remains a USB drive.

[Version]
Signature   = "$Windows NT$"
Class       = USBDevice
ClassGuid   = {88BAE032-5A81-49f0-BC3D-A4FF138216D6}
Provider    = %ManufacturerName%
DriverVer   = 12/09/2026,1.0.0.0
CatalogFile = openport2_winusb.cat
PnpLockdown = 1

[Manufacturer]
%ManufacturerName% = Standard,NTamd64,NTx86,NTarm64

[Standard.NTamd64]
%DeviceNameNoSD% = USB_Install, USB\VID_0403&PID_CC4D
%DeviceNameWithSD% = USB_Install, USB\VID_0403&PID_CC4C&MI_00

[Standard.NTx86]
%DeviceNameNoSD% = USB_Install, USB\VID_0403&PID_CC4D
%DeviceNameWithSD% = USB_Install, USB\VID_0403&PID_CC4C&MI_00

[Standard.NTarm64]
%DeviceNameNoSD% = USB_Install, USB\VID_0403&PID_CC4D
%DeviceNameWithSD% = USB_Install, USB\VID_0403&PID_CC4C&MI_00

[USB_Install]
Include = winusb.inf
Needs   = WINUSB.NT

[USB_Install.Services]
Include = winusb.inf
Needs   = WINUSB.NT.Services

[USB_Install.HW]
AddReg = Dev_AddReg

[Dev_AddReg]
HKR,,DeviceInterfaceGUIDs,0x10000,"{9B6C1D1A-8E55-4E2A-9B07-2E0200403CC4}"

[Strings]
ManufacturerName = "OpenPort2 Direct (Inbox WinUSB)"
DeviceNameNoSD   = "Tactrix OpenPort 2.0 (Direct WinUSB)"
DeviceNameWithSD = "Tactrix OpenPort 2.0 Interface 0 (Direct WinUSB)"
"#
}

/// PowerShell remediation helper script for Windows 11 users hitting Code 39 on Tactrix's `openport.sys`.
///
/// Locale-independent: removes all blocked Tactrix/OpenPort `oem*.inf` driver packages from the
/// driver store, removes stuck Code 39 PnP nodes (leaving `MI_02` microSD storage intact), and
/// triggers PnP rescan so Windows 11 binds Microsoft's inbox `usbser.sys` automatically.
pub fn windows_switch_to_usbser_ps1() -> &'static str {
    r#"#Requires -RunAsAdministrator
<#
.SYNOPSIS
  Switches Tactrix OpenPort 2.0 off blocked legacy `openport.sys` (Code 39)
  onto Microsoft's inbox `usbser.sys` CDC-ACM serial driver on Windows 11.
  Secure Boot and Core Isolation (HVCI) remain ENABLED.
#>
$ErrorActionPreference = 'Continue'

Write-Host "[openport2] 1/3 Scanning Windows driver store for legacy Tactrix / OpenPort packages..."
$oems = New-Object System.Collections.Generic.HashSet[string]

# Method A: Locale-independent Get-WindowsDriver (works on any Windows language)
try {
    Get-WindowsDriver -Online -ErrorAction Stop | Where-Object {
        $_.OriginalFileName -match 'openport|op20|tactrix' -or $_.ProviderName -match 'tactrix'
    } | ForEach-Object {
        if ($_.Driver -match 'oem\d+\.inf') { [void]$oems.Add($Matches[0].ToLower()) }
    }
} catch { }

# Method B: Locale-independent pnputil block scan
$drivers = (pnputil /enum-drivers | Out-String)
foreach ($block in ($drivers -split "(\r?\n){2,}")) {
    if ($block -match '(?i)openport|tactrix|op20pt' -and $block -match '(?i)\b(oem\d+\.inf)\b') {
        [void]$oems.Add($Matches[1].ToLower())
    }
}

if ($oems.Count -eq 0) {
    Write-Host "[openport2] No legacy Tactrix/OpenPort oem*.inf packages found in driver store."
} else {
    foreach ($oem in $oems) {
        Write-Host "[openport2] Removing blocked driver package $oem ..."
        pnputil /delete-driver $oem /uninstall /force
    }
}

Write-Host "[openport2] 2/3 Removing stuck Code 39 OpenPort 2.0 PnP nodes (preserving MI_02 microSD)..."
Get-PnpDevice | Where-Object {
    ($_.InstanceId -match 'VID_0403&PID_CC4[CD]') -and ($_.InstanceId -notmatch 'MI_02')
} | ForEach-Object {
    Write-Host "[openport2] Removing device node $($_.InstanceId) (Status=$($_.Status))..."
    pnputil /remove-device $_.InstanceId
}

Write-Host "[openport2] 3/3 Rescanning Plug-and-Play USB devices..."
pnputil /scan-devices | Out-Null
Start-Sleep -Seconds 2

Write-Host "[openport2] Current OpenPort 2.0 PnP status:"
Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -match 'VID_0403&PID_CC4[CD]' } |
    Format-Table Status, Class, FriendlyName, InstanceId -AutoSize

Write-Host "[openport2] Done! If status is not OK yet, unplug and replug the cable once, then run: openport2 doctor"
"#
}
