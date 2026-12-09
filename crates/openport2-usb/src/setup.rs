use crate::doctor::{run_doctor, DoctorReport};
#[cfg(target_os = "windows")]
use crate::doctor::{
    windows_restore_driver_ps1, windows_switch_to_usbser_ps1, windows_winusb_inf_template,
};
use serde::{Deserialize, Serialize};

/// Driver setup strategy for `openport2 setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupMode {
    /// OS-appropriate default: `usbser.sys` on Windows 10/11 (only when blocked), udev rules on Linux, CDC check on macOS.
    Auto,
    /// Windows 10/11: back up & remove blocked legacy `openport.inf` so inbox `usbser.sys` binds automatically.
    Usbser,
    /// Windows 10/11: stage Microsoft inbox `winusb.sys` INF for `0403:CC4D` and `0403:CC4C&MI_00`.
    WinUsb,
    /// Windows 10/11: restore the most recently backed-up driver (custom 64-bit or original Tactrix) from `%ProgramData%\openport2\driver-backup\`.
    Restore,
    /// Undo custom OpenPort2 WinUSB / Linux udev setup.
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
///
/// On Windows, custom/third-party drivers (such as custom 64-bit drivers) are protected by default
/// and will stop setup unless `allow_custom_driver` is `true` — and even then, a full restorable
/// backup is exported via `pnputil /export-driver` before switching.
pub fn run_setup(mode: SetupMode, apply: bool, allow_custom_driver: bool) -> SetupReport {
    let mut steps = Vec::new();
    let dry_run = !apply;

    #[cfg(target_os = "windows")]
    run_windows_setup(mode, apply, allow_custom_driver, &mut steps);

    #[cfg(target_os = "linux")]
    {
        let _ = allow_custom_driver;
        run_linux_setup(mode, apply, &mut steps);
    }

    #[cfg(target_os = "macos")]
    {
        let _ = allow_custom_driver;
        run_macos_setup(mode, apply, &mut steps);
    }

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
fn run_elevated_ps1(script_path: &std::path::Path, extra_args: &[&str]) -> std::io::Result<std::process::Output> {
    use std::process::Command;

    let is_admin = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
        ])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    if is_admin {
        let mut args = vec![
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            script_path.to_str().unwrap_or_default(),
        ];
        args.extend_from_slice(extra_args);
        Command::new("powershell").args(args).output()
    } else {
        let mut ps_arg_list = vec![
            "'-NoProfile'".to_string(),
            "'-ExecutionPolicy'".to_string(),
            "'Bypass'".to_string(),
            "'-File'".to_string(),
            format!("'{}'", script_path.display().to_string().replace('\'', "''")),
        ];
        for a in extra_args {
            ps_arg_list.push(format!("'{}'", a.replace('\'', "''")));
        }
        let elev_cmd = format!(
            "$p = Start-Process powershell -ArgumentList {} -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
            ps_arg_list.join(",")
        );
        Command::new("powershell")
            .args(["-NoProfile", "-Command", &elev_cmd])
            .output()
    }
}

#[cfg(target_os = "windows")]
fn run_windows_setup(
    mode: SetupMode,
    apply: bool,
    allow_custom_driver: bool,
    steps: &mut Vec<SetupStep>,
) {
    let effective = match mode {
        SetupMode::Auto => SetupMode::Usbser,
        other => other,
    };

    match effective {
        SetupMode::Usbser | SetupMode::Auto => {
            if !apply {
                steps.push(SetupStep {
                    name: "win_usbser_switch".into(),
                    status: "planned".into(),
                    detail: "Would check for custom/third-party drivers (stops if found unless --allow-custom-driver), export a full driver backup to %ProgramData%\\openport2\\driver-backup\\, remove blocked legacy Tactrix `openport.inf`, and rescan PnP for Microsoft inbox `usbser.sys`. Re-run with `--apply`.".into(),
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
            let extra: &[&str] = if allow_custom_driver {
                &["-AllowCustomDriver"]
            } else {
                &[]
            };
            match run_elevated_ps1(&script_path, extra) {
                Ok(out) if out.status.success() => {
                    let msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    steps.push(SetupStep {
                        name: "win_usbser_switch".into(),
                        status: "ok".into(),
                        detail: if msg.is_empty() {
                            "Backed up previous driver to %ProgramData%\\openport2\\driver-backup\\ and switched to Microsoft inbox usbser.sys (restore anytime with `openport2 setup --mode restore --apply`).".into()
                        } else {
                            msg
                        },
                    });
                }
                Ok(out) if out.status.code() == Some(2) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    steps.push(SetupStep {
                        name: "win_custom_driver_guard".into(),
                        status: "error".into(),
                        detail: if err.is_empty() {
                            "STOPPED: Custom/third-party OpenPort 2.0 driver detected and left untouched. Re-run with `--allow-custom-driver` to switch with automatic full backup (reversible via `--mode restore --apply`).".into()
                        } else {
                            err
                        },
                    });
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    steps.push(SetupStep {
                        name: "win_usbser_switch".into(),
                        status: "error".into(),
                        detail: format!("Windows driver switch failed (UAC cancelled or error): {err}"),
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
        SetupMode::Restore => {
            if !apply {
                steps.push(SetupStep {
                    name: "win_driver_restore".into(),
                    status: "planned".into(),
                    detail: "Would restore the most recent OpenPort 2.0 driver backup (original Tactrix or custom 64-bit) from %ProgramData%\\openport2\\driver-backup\\ via `pnputil /add-driver /install`. Re-run with `--apply`.".into(),
                });
                return;
            }
            let script_path = std::env::temp_dir().join("openport2_restore_driver.ps1");
            if let Err(e) = std::fs::write(&script_path, windows_restore_driver_ps1()) {
                steps.push(SetupStep {
                    name: "write_script".into(),
                    status: "error".into(),
                    detail: format!("failed writing restore script: {e}"),
                });
                return;
            }
            match run_elevated_ps1(&script_path, &[]) {
                Ok(out) if out.status.success() => {
                    let msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    steps.push(SetupStep {
                        name: "win_driver_restore".into(),
                        status: "ok".into(),
                        detail: if msg.is_empty() {
                            "Restored backed-up driver package and rescanned PnP devices.".into()
                        } else {
                            msg
                        },
                    });
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    steps.push(SetupStep {
                        name: "win_driver_restore".into(),
                        status: "error".into(),
                        detail: format!("Driver restore failed: {err}"),
                    });
                }
                Err(e) => {
                    steps.push(SetupStep {
                        name: "win_driver_restore".into(),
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
                    name: "win_winusb_inf".into(),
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
                    name: "win_winusb_inf".into(),
                    status: "error".into(),
                    detail: format!("create driver dir: {e}"),
                });
                return;
            }
            if let Err(e) = std::fs::write(&inf_path, windows_winusb_inf_template()) {
                steps.push(SetupStep {
                    name: "win_winusb_inf".into(),
                    status: "error".into(),
                    detail: format!("write INF: {e}"),
                });
                return;
            }
            steps.push(SetupStep {
                name: "win_winusb_inf".into(),
                status: "ok".into(),
                detail: format!(
                    "Staged WinUSB INF at {}. Install via Zadig (select WinUSB for 0403:CC4D or 0403:CC4C Interface 0) or pnputil.",
                    inf_path.display()
                ),
            });
        }
        SetupMode::Undo => {
            steps.push(SetupStep {
                name: "win_undo".into(),
                status: if apply { "ok" } else { "planned" }.into(),
                detail: "Run `openport2 setup --mode restore --apply` to restore your backed-up Tactrix or custom 64-bit driver package.".into(),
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
        SetupMode::Undo | SetupMode::Restore => {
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
