use crate::types::{ConfigParam, ObdPin, OpenPortError, Result, VoltageSpec};
use serde::{Deserialize, Serialize};

/// Minimum safe programming voltage allowed on OpenPort 2.0 (5.0 V).
pub const VPROG_MIN_MV: u32 = 5_000;
/// Maximum safe programming voltage allowed on OpenPort 2.0 (25.0 V).
pub const VPROG_MAX_MV: u32 = 25_000;
/// Default minimum vehicle battery voltage before allowing ECU flashing (12.2 V).
pub const DEFAULT_MIN_FLASH_VBATT_MV: u32 = 12_200;

/// Policy controlling high-risk hardware & ECU operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetyPolicy {
    /// Must be explicitly enabled to apply programming voltage or GND to OBD/AUX pins.
    pub allow_vprog: bool,
    /// Must be explicitly enabled to override Tactrix's SET_CONFIG blacklist.
    pub allow_blacklisted_config: bool,
    /// Minimum vehicle battery voltage (mV) required for flashing workflows.
    pub min_flash_vbatt_mv: u32,
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self {
            allow_vprog: false,
            allow_blacklisted_config: false,
            min_flash_vbatt_mv: DEFAULT_MIN_FLASH_VBATT_MV,
        }
    }
}

/// Hard-ban validation against destructive OpenPort 2.0 internal firmware commands.
///
/// The `atx` command puts the OpenPort 2.0 itself into bootloader/flash-erase mode
/// and can permanently brick the interface cable. It is unconditionally blocked.
pub fn validate_wire_command(cmd: &str) -> Result<()> {
    let trimmed = cmd.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("atx") {
        return Err(OpenPortError::SafetyViolation(
            "command `atx` (OpenPort 2.0 internal bootloader erase/flash) is permanently blocked to prevent bricking the cable".into(),
        ));
    }
    Ok(())
}

/// Validates a programming voltage request before touching hardware.
pub fn validate_vprog(pin: ObdPin, voltage: VoltageSpec, policy: &SafetyPolicy) -> Result<()> {
    // Turning voltage OFF is always permitted so cleanup / emergency release always succeeds.
    if voltage == VoltageSpec::Off {
        if !pin.supports_vprog() {
            return Err(OpenPortError::InvalidArgument(format!(
                "pin {pin:?} does not support programming voltage"
            )));
        }
        return Ok(());
    }

    if !policy.allow_vprog {
        return Err(OpenPortError::SafetyViolation(
            "applying programming voltage / GND requires explicit opt-in (`--allow-vprog` or SafetyPolicy::allow_vprog = true)".into(),
        ));
    }

    if !pin.supports_vprog() {
        return Err(OpenPortError::SafetyViolation(format!(
            "pin {pin:?} does not support programming voltage (allowed: pins 1, 3, 9, 11, 12, 13, AUX)"
        )));
    }

    if let VoltageSpec::Millivolts(mv) = voltage {
        if !(VPROG_MIN_MV..=VPROG_MAX_MV).contains(&mv) {
            return Err(OpenPortError::SafetyViolation(format!(
                "requested programming voltage {mv} mV is out of safe OpenPort 2.0 range ({VPROG_MIN_MV}..={VPROG_MAX_MV} mV)"
            )));
        }
    }

    Ok(())
}

/// Checks whether a SET_CONFIG parameter is known to be blacklisted or hazardous on Tactrix firmware.
pub fn validate_set_config(param: ConfigParam, policy: &SafetyPolicy) -> Result<()> {
    let is_restricted = matches!(
        param,
        ConfigParam::P1Min | ConfigParam::P2Min | ConfigParam::P2Max | ConfigParam::P3Max | ConfigParam::P4Max
    );
    if is_restricted && !policy.allow_blacklisted_config {
        return Err(OpenPortError::SafetyViolation(format!(
            "SET_CONFIG parameter {param:?} is restricted on Tactrix firmware (pass allow_blacklisted_config to override)"
        )));
    }
    Ok(())
}

/// Verifies battery voltage is sufficient for safe ECU flashing.
pub fn validate_flash_voltage(vbatt_mv: u32, policy: &SafetyPolicy) -> Result<()> {
    if vbatt_mv < policy.min_flash_vbatt_mv {
        return Err(OpenPortError::SafetyViolation(format!(
            "vehicle battery voltage {:.2}V ({vbatt_mv} mV) is below safe flashing minimum {:.2}V ({} mV); connect a battery maintainer before flashing",
            vbatt_mv as f64 / 1000.0,
            policy.min_flash_vbatt_mv as f64 / 1000.0,
            policy.min_flash_vbatt_mv
        )));
    }
    Ok(())
}
