use crate::discovery::{discover_all, DiscoveredDevice};
use serde::{Deserialize, Serialize};

/// Health & driver diagnostic report returned by `openport2 doctor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub os: String,
    pub os_detail: String,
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

/// Run OS-specific OpenPort 2.0 driver & permission diagnostics across Windows 10/11, Linux, and macOS.
///
/// On Windows 10 and Windows 11, queries PnP device status and driver service name in a
/// locale-independent way to detect blocked legacy `openport.sys` (Code 39 / Code 52 / HVCI)
/// or proprietary `openport` bindings, and verifies Microsoft inbox `usbser.sys` / `winusb.sys`
/// readiness without ever disabling Secure Boot, Core Isolation / HVCI, or enabling Test Signing.
pub fn run_doctor() -> DoctorReport {
    let devices = discover_all();
    let mut checks = Vec::new();
    let mut recommendations = Vec::new();
    let os_detail = detect_os_detail();

    let serial_count = devices.iter().filter(|d| d.transport == "serial").count();
    let usb_count = devices.iter().filter(|d| d.transport == "usb_bulk").count();
    let tactrix_count = devices
        .iter()
        .filter(|d| d.transport == "tactrix_driver")
        .count();
    let bootloader_count = devices.iter().filter(|d| d.in_bootloader).count();

    checks.push(DoctorCheck {
        name: "device_discovery".into(),
        status: if devices.is_empty() { "warn" } else { "ok" }.into(),
        detail: format!(
            "Found {serial_count} CDC-ACM serial, {usb_count} direct USB (WinUSB/usbfs), and {tactrix_count} original Tactrix openport.sys endpoint(s)"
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
    run_windows_checks(
        &os_detail,
        &mut checks,
        &mut recommendations,
        serial_count,
        usb_count,
        tactrix_count,
    );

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
        os_detail,
        arch: std::env::consts::ARCH.to_string(),
        overall_status,
        devices,
        checks,
        recommendations,
    }
}

fn detect_os_detail() -> String {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        let ps = r#"$cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue; $b = [int]($cv.CurrentBuildNumber); $name = if ($b -ge 22000) { 'Windows 11' } elseif ($b -ge 10240) { 'Windows 10' } else { 'Windows (Legacy)' }; $dv = if ($cv.DisplayVersion) { $cv.DisplayVersion } else { $cv.ReleaseId }; Write-Output "$name $dv (build $b)""#;
        if let Ok(out) = Command::new("powershell")
            .args(["-NoProfile", "-Command", ps])
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
        return "Windows 10/11".to_string();
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/etc/os-release") {
            for line in text.lines() {
                if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
                    return val.trim_matches('"').to_string();
                }
            }
        }
        return "Linux".to_string();
    }
    #[cfg(target_os = "macos")]
    {
        use std::process::Command;
        if let Ok(out) = Command::new("sw_vers").arg("-productVersion").output() {
            let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !v.is_empty() {
                return format!("macOS {v}");
            }
        }
        return "macOS".to_string();
    }
    #[allow(unreachable_code)]
    std::env::consts::OS.to_string()
}

#[cfg(target_os = "windows")]
fn run_windows_checks(
    os_detail: &str,
    checks: &mut Vec<DoctorCheck>,
    recommendations: &mut Vec<String>,
    serial_count: usize,
    usb_count: usize,
    tactrix_count: usize,
) {
    use std::process::Command;

    // Warn if running on Windows older than Windows 10 (pre-10240 lacks automatic inbox usbser.sys binding).
    if os_detail.contains("Legacy") {
        checks.push(DoctorCheck {
            name: "win_os_version".into(),
            status: "warn".into(),
            detail: format!("{os_detail} detected — automatic inbox usbser.sys requires Windows 10/11; original openport.sys or WinUSB mode is supported."),
        });
    } else {
        checks.push(DoctorCheck {
            name: "win_os_version".into(),
            status: "ok".into(),
            detail: format!("{os_detail} — supports Microsoft inbox usbser.sys, winusb.sys, and original Tactrix openport.sys (when not blocked by HVCI)."),
        });
    }

    // Locale-independent PnP inspection using PowerShell CIM/PnpDevice properties.
    let ps_query = r#"
Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue |
  Where-Object { ($_.InstanceId -match 'VID_0403&PID_CC4[BCD]') -and ($_.InstanceId -notmatch 'MI_02') } |
  ForEach-Object {
    $svc = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName 'DEVPKEY_Device_Service' -ErrorAction SilentlyContinue).Data
    $prob = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName 'DEVPKEY_Device_ProblemCode' -ErrorAction SilentlyContinue).Data
    Write-Output ("DEV|{0}|{1}|{2}|{3}" -f $_.Status, $svc, $prob, $_.InstanceId)
  }
"#;

    let mut blocked_code: Option<String> = None;
    let mut legacy_openport_bound = false;
    let mut inbox_service: Option<String> = None;

    if let Ok(out) = Command::new("powershell")
        .args(["-NoProfile", "-Command", ps_query])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() >= 5 && parts[0] == "DEV" {
                let status = parts[1].trim();
                let svc = parts[2].trim().to_ascii_lowercase();
                let prob = parts[3].trim();
                if svc.contains("openport") {
                    legacy_openport_bound = true;
                }
                if svc == "usbser" || svc == "winusb" {
                    inbox_service = Some(svc.clone());
                }
                if status.eq_ignore_ascii_case("Error") || (!prob.is_empty() && prob != "0") {
                    blocked_code = Some(if prob.is_empty() {
                        status.to_string()
                    } else {
                        format!("Code {prob}")
                    });
                }
            }
        }
    }

    // Fallback pnputil scan if PowerShell Get-PnpDevice returned nothing
    if blocked_code.is_none() && !legacy_openport_bound && inbox_service.is_none() {
        if let Ok(out) = Command::new("pnputil")
            .args(["/enum-devices", "/connected", "/instanceid"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for block in text.split("\r\n\r\n") {
                let upper = block.to_ascii_uppercase();
                if upper.contains("VID_0403&PID_CC4D") || upper.contains("VID_0403&PID_CC4C") {
                    if upper.contains("OPENPORT") || upper.contains("TACTRIX") {
                        legacy_openport_bound = true;
                    }
                    if upper.contains("PROBLEM")
                        || upper.contains("CODE 39")
                        || upper.contains("CODE 52")
                        || upper.contains("0X27")
                    {
                        blocked_code = Some("Code 39".into());
                    }
                }
            }
        }
    }

    if let Some(code) = blocked_code {
        checks.push(DoctorCheck {
            name: "win_driver_policy".into(),
            status: "error".into(),
            detail: format!(
                "{os_detail} blocked Tactrix legacy `openport.sys` ({code} / HVCI / Driver Policy)."
            ),
        });
        recommendations.push(
            "Keep Secure Boot & Core Isolation ON! Run `openport2 setup --mode usbser --apply` (auto-removes blocked `openport.sys` and switches onto Microsoft inbox `usbser.sys`), OR bind Microsoft inbox `winusb.sys` via Zadig (for CC4C with SD card, bind Interface 0 only so microSD keeps working).".into(),
        );
    } else if serial_count > 0 || usb_count > 0 {
        let drv = inbox_service.unwrap_or_else(|| "usbser.sys / winusb.sys".into());
        checks.push(DoctorCheck {
            name: "win_driver_policy".into(),
            status: "ok".into(),
            detail: format!(
                "OpenPort 2.0 is active via Microsoft inbox driver ({drv}) — {os_detail} Secure Boot & HVCI compatible."
            ),
        });
    } else if tactrix_count > 0 || legacy_openport_bound {
        checks.push(DoctorCheck {
            name: "win_driver_policy".into(),
            status: "ok".into(),
            detail: format!(
                "OpenPort 2.0 is active via original Tactrix `openport.sys` driver on {os_detail} — supported directly with no driver switch needed."
            ),
        });
    } else {
        checks.push(DoctorCheck {
            name: "win_driver_policy".into(),
            status: "ok".into(),
            detail: format!(
                "No blocked OpenPort 2.0 kernel driver detected. {os_detail} will work with inbox `usbser.sys`, `winusb.sys`, or original `openport.sys`."
            ),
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
            detail: "No /etc/udev/rules.d/70-openport2.rules installed (run `openport2 setup --apply` to install non-root udev rules for CC4D & CC4C).".into(),
        });
        recommendations.push("Run `openport2 setup --apply` to install non-root Linux udev rules.".into());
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

/// Generate a Windows 10/11-safe WinUSB INF referencing Microsoft's inbox `winusb.inf`.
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
HKR,,DeviceInterfaceGUIDs,0x10000,"{6D1781B7-C987-4F6C-8D4F-1EFC098BEA67}"

[Strings]
ManufacturerName = "OpenPort2 Direct (Inbox WinUSB)"
DeviceNameNoSD   = "Tactrix OpenPort 2.0 (Direct WinUSB)"
DeviceNameWithSD = "Tactrix OpenPort 2.0 Interface 0 (Direct WinUSB)"
"#
}

/// PowerShell remediation helper script for Windows 10 & Windows 11 users hitting Code 39/52
/// or proprietary `openport.sys` bindings.
///
/// Locale-independent: removes all legacy Tactrix/OpenPort `oem*.inf` driver packages from the
/// driver store, removes stuck PnP nodes (leaving `MI_02` microSD storage intact), and
/// triggers PnP rescan so Windows 10/11 binds Microsoft's inbox `usbser.sys` automatically.
pub fn windows_switch_to_usbser_ps1() -> &'static str {
    r#"#Requires -RunAsAdministrator
<#
.SYNOPSIS
  Switches Tactrix OpenPort 2.0 off legacy/blocked `openport.sys` (Code 39 / Code 52)
  onto Microsoft's inbox `usbser.sys` CDC-ACM serial driver on Windows 10 and Windows 11.
  Secure Boot and Core Isolation (HVCI) remain ENABLED.
#>
$ErrorActionPreference = 'Continue'

$cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue
$build = [int]($cv.CurrentBuildNumber)
$osName = if ($build -ge 22000) { "Windows 11" } elseif ($build -ge 10240) { "Windows 10" } else { "Windows (build $build)" }
Write-Host "[openport2] Detected $osName (build $build)"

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
        Write-Host "[openport2] Removing legacy driver package $oem ..."
        pnputil /delete-driver $oem /uninstall /force
    }
}

Write-Host "[openport2] 2/3 Removing stuck OpenPort 2.0 PnP nodes (preserving MI_02 microSD)..."
Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {
    ($_.InstanceId -match 'VID_0403&PID_CC4[CD]') -and ($_.InstanceId -notmatch 'MI_02')
} | ForEach-Object {
    Write-Host "[openport2] Removing device node $($_.InstanceId) (Status=$($_.Status))..."
    pnputil /remove-device $_.InstanceId
}

Write-Host "[openport2] 3/3 Rescanning Plug-and-Play USB devices..."
pnputil /scan-devices | Out-Null
Start-Sleep -Seconds 2

Write-Host "[openport2] Current OpenPort 2.0 PnP status:"
Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -match 'VID_0403&PID_CC4[CD]' } |
    Format-Table Status, Class, FriendlyName, InstanceId -AutoSize

Write-Host "[openport2] Done! Windows $osName will use Microsoft inbox usbser.sys (COM port)."
"#
}
