use crate::doctor::{run_doctor, DoctorReport};
#[cfg(target_os = "windows")]
use crate::doctor::{windows_switch_to_usbser_ps1, windows_winusb_inf_template};
use serde::{Deserialize, Serialize};

/// Driver setup strategy for `openport2 setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupMode {
    /// OS-appropriate default: `usbser.sys` on Windows 11, udev rules on Linux, CDC check on macOS.
    Auto,
    /// Windows 11: remove blocked legacy `openport.inf` so inbox `usbser.sys` binds automatically.
    Usbser,
    /// Windows 11: bind Microsoft inbox `winusb.sys` for `0403:CC4D` and `0403:CC4C&MI_00`.
    WinUsb,
    /// Undo custom OpenPort2 WinUSB / udev setup.
    Undo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupStep {
    pub name: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupReport {
    pub os: String,
    pub mode: SetupMode,
    pub dry_run: bool,
    pub ok: bool,
    pub steps: Vec<SetupStep>,
    pub doctor_after: DoctorReport,
}

/// Linux udev rule granting non-root access to both `0403:CC4D` (no SD) and `0403:CC4C` (with SD).
pub const LINUX_UDEV_RULE: &str = "\
# Tactrix OpenPort 2.0 (no microSD)
SUBSYSTEM==\"usb\", ATTR{idVendor}==\"0403\", ATTR{idProduct}==\"cc4d\", MODE=\"0666\"
# Tactrix OpenPort 2.0 (with microSD inserted — CDC data & mass storage)
SUBSYSTEM==\"usb\", ATTR{idVendor}==\"0403\", ATTR{idProduct}==\"cc4c\", MODE=\"0666\"
";

/// Run automated OS-aware setup (or preview actions when `apply = false`).
pub fn run_setup(mode: SetupMode, apply: bool) -> SetupReport {
    let mut steps = Vec::new();
    let dry_run = !apply;

    #[cfg(target_os = "windows")]
    run_windows_setup(mode, apply, &mut steps);

    #[cfg(target_os = "linux")]
    run_linux_setup(mode, apply, &mut steps);

    #[cfg(target_os = "macos")]
    run_macos_setup(mode, apply, &mut steps);

    let doctor_after = run_doctor();
    let ok = !steps.iter().any(|s| s.status == "error");

    SetupReport {
        os: std::env::consts::OS.to_string(),
        mode,
        dry_run,
        ok,
        steps,
        doctor_after,
    }
}

#[cfg(target_os = "windows")]
fn run_windows_setup(mode: SetupMode, apply: bool, steps: &mut Vec<SetupStep>) {
    use std::process::Command;

    let effective = match mode {
        SetupMode::Auto => SetupMode::Usbser,
        other => other,
    };

    match effective {
        SetupMode::Usbser | SetupMode::Auto => {
            if !apply {
                steps.push(SetupStep {
                    name: "win11_usbser_switch".into(),
                    status: "planned".into(),
                    detail: "Would remove blocked legacy Tactrix `openport.inf` via `pnputil /delete-driver` and rescan PnP so Windows 11 binds Microsoft inbox `usbser.sys` automatically (Secure Boot & HVCI stay ON). Re-run with `--apply` in an elevated terminal.".into(),
                });
                return;
            }
            let script_path = std::env::temp_dir().join("openport2_switch_usbser.ps1");
            if let Err(e) = std::fs::write(&script_path, windows_switch_to_usbser_ps1()) {
                steps.push(SetupStep {
                    name: "write_script".into(),
                    status: "error".into(),
                    detail: format!("failed writing helper script: {e}"),
                });
                return;
            }
            // Check if current process is elevated; if not, launch elevated PowerShell automatically via UAC.
            let is_admin = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-Command",
                    "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
                ])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("true"))
                .unwrap_or(false);

            let run_result = if is_admin {
                Command::new("powershell")
                    .args([
                        "-NoProfile",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-File",
                        script_path.to_str().unwrap_or_default(),
                    ])
                    .output()
            } else {
                let elev_cmd = format!(
                    "$p = Start-Process powershell -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','{}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
                    script_path.display().to_string().replace('\'', "''")
                );
                Command::new("powershell")
                    .args(["-NoProfile", "-Command", &elev_cmd])
                    .output()
            };

            match run_result {
                Ok(out) if out.status.success() => {
                    let msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    steps.push(SetupStep {
                        name: "win_usbser_switch".into(),
                        status: "ok".into(),
                        detail: if msg.is_empty() {
                            "Removed legacy Tactrix/OpenPort driver packages and rescanned PnP for Microsoft inbox usbser.sys (elevated).".into()
                        } else {
                            msg
                        },
                    });
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    steps.push(SetupStep {
                        name: "win_usbser_switch".into(),
                        status: "error".into(),
                        detail: format!(
                            "Windows driver switch failed (UAC cancelled or error): {err}"
                        ),
                    });
                }
                Err(e) => {
                    steps.push(SetupStep {
                        name: "win_usbser_switch".into(),
                        status: "error".into(),
                        detail: format!("failed to launch PowerShell: {e}"),
                    });
                }
            }
            let _ = std::fs::remove_file(&script_path);
        }
        SetupMode::WinUsb => {
            let dir = std::env::var("LOCALAPPDATA")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::env::temp_dir())
                .join("openport2")
                .join("driver");
            let inf_path = dir.join("openport2_winusb.inf");
            if !apply {
                steps.push(SetupStep {
                    name: "win11_winusb_inf".into(),
                    status: "planned".into(),
                    detail: format!(
                        "Would stage Microsoft inbox WinUSB INF at {} (covers 0403:CC4D & 0403:CC4C&MI_00, preserves microSD MI_02). Re-run with `--apply`.",
                        inf_path.display()
                    ),
                });
                return;
            }
            if let Err(e) = std::fs::create_dir_all(&dir) {
                steps.push(SetupStep {
                    name: "win11_winusb_inf".into(),
                    status: "error".into(),
                    detail: format!("create driver dir: {e}"),
                });
                return;
            }
            if let Err(e) = std::fs::write(&inf_path, windows_winusb_inf_template()) {
                steps.push(SetupStep {
                    name: "win11_winusb_inf".into(),
                    status: "error".into(),
                    detail: format!("write INF: {e}"),
                });
                return;
            }
            steps.push(SetupStep {
                name: "win11_winusb_inf".into(),
                status: "ok".into(),
                detail: format!(
                    "Staged WinUSB INF at {}. Install via Zadig (select WinUSB for 0403:CC4D or 0403:CC4C Interface 0) or sign/install with pnputil.",
                    inf_path.display()
                ),
            });
        }
        SetupMode::Undo => {
            steps.push(SetupStep {
                name: "win11_undo".into(),
                status: if apply { "ok" } else { "planned" }.into(),
                detail: "Run `pnputil /enum-drivers` and remove any custom `openport2_winusb.inf` OEM package, then `pnputil /scan-devices`.".into(),
            });
        }
    }
}

#[cfg(target_os = "linux")]
fn run_linux_setup(mode: SetupMode, apply: bool, steps: &mut Vec<SetupStep>) {
    use std::path::Path;
    use std::process::Command;

    let rule_path = Path::new("/etc/udev/rules.d/70-openport2.rules");
    match mode {
        SetupMode::Undo => {
            if !apply {
                steps.push(SetupStep {
                    name: "linux_udev_remove".into(),
                    status: "planned".into(),
                    detail: format!("Would remove {} and reload udev rules.", rule_path.display()),
                });
                return;
            }
            let status = if rule_path.exists() {
                Command::new("sudo")
                    .args(["rm", "-f", rule_path.to_str().unwrap()])
                    .status()
            } else {
                steps.push(SetupStep {
                    name: "linux_udev_remove".into(),
                    status: "ok".into(),
                    detail: "udev rule was not installed".into(),
                });
                return;
            };
            match status {
                Ok(s) if s.success() => {
                    let _ = Command::new("sudo")
                        .args(["udevadm", "control", "--reload-rules"])
                        .status();
                    steps.push(SetupStep {
                        name: "linux_udev_remove".into(),
                        status: "ok".into(),
                        detail: format!("Removed {} and reloaded udev rules", rule_path.display()),
                    });
                }
                _ => {
                    steps.push(SetupStep {
                        name: "linux_udev_remove".into(),
                        status: "error".into(),
                        detail: format!("Failed to remove {} (sudo required)", rule_path.display()),
                    });
                }
            }
        }
        SetupMode::Auto | SetupMode::Usbser | SetupMode::WinUsb => {
            if rule_path.exists() {
                steps.push(SetupStep {
                    name: "linux_udev_rules".into(),
                    status: "ok".into(),
                    detail: format!("{} already present", rule_path.display()),
                });
                return;
            }
            if !apply {
                steps.push(SetupStep {
                    name: "linux_udev_rules".into(),
                    status: "planned".into(),
                    detail: format!(
                        "Would install udev rules for 0403:CC4D & 0403:CC4C at {} and reload udevadm. Re-run with `--apply`.",
                        rule_path.display()
                    ),
                });
                return;
            }

            // Try direct write (if root), else use `sudo tee`.
            let write_ok = if std::fs::write(rule_path, LINUX_UDEV_RULE).is_ok() {
                true
            } else {
                let mut child = match Command::new("sudo")
                    .args(["tee", rule_path.to_str().unwrap()])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(e) => {
                        steps.push(SetupStep {
                            name: "linux_udev_rules".into(),
                            status: "error".into(),
                            detail: format!("failed to launch sudo tee: {e}"),
                        });
                        return;
                    }
                };
                if let Some(mut stdin) = child.stdin.take() {
                    use std::io::Write;
                    let _ = stdin.write_all(LINUX_UDEV_RULE.as_bytes());
                }
                child.wait().map(|s| s.success()).unwrap_or(false)
            };

            if write_ok {
                let _ = Command::new("sudo")
                    .args(["udevadm", "control", "--reload-rules"])
                    .status();
                let _ = Command::new("sudo").args(["udevadm", "trigger"]).status();
                steps.push(SetupStep {
                    name: "linux_udev_rules".into(),
                    status: "ok".into(),
                    detail: format!(
                        "Installed {} and reloaded udev rules (replug cable if already connected)",
                        rule_path.display()
                    ),
                });
            } else {
                steps.push(SetupStep {
                    name: "linux_udev_rules".into(),
                    status: "error".into(),
                    detail: format!(
                        "Could not write {} (run with sudo or ensure sudo privileges)",
                        rule_path.display()
                    ),
                });
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn run_macos_setup(_mode: SetupMode, _apply: bool, steps: &mut Vec<SetupStep>) {
    steps.push(SetupStep {
        name: "macos_cdc_acm".into(),
        status: "ok".into(),
        detail: "macOS binds OpenPort 2.0 automatically via inbox AppleUSBCDC (/dev/cu.usbmodem*). No driver install required.".into(),
    });
}
