//! Independent Ford protocol add-on for `openport2`.
//!
//! Supports:
//! - **Ford HS-CAN ISO 15765 / UDS** (500 kbps): PCM (`0x7E0`/`0x7E8`), TCM (`0x7E1`/`0x7E9`),
//!   ABS (`0x760`/`0x768`), BCM (`0x726`/`0x72E`), IPC (`0x720`/`0x728`), APIM (`0x7D0`/`0x7D8`).
//! - **Identification (`identify`)**: VIN (`0xF190`), Strategy/Calibration ID (`0xF188`),
//!   Hardware Part Number (`0xF113`), CVN (`0xF124`).
//! - **Module Scan (`scan`)**: Probes standard Ford HS-CAN modules and reports responding ECUs.
//! - **DTCs (`dtcs`)**: UDS `0x19 0x02` DTC decoding per module.
//! - **FEPS (`feps`)**: Guarded OBD Pin 13 18V programming voltage helper for legacy Ford PCMs
//!   (requires explicit `SafetyPolicy::allow_vprog = true` / `--allow-vprog`).
//! - **ROM Read & SD `logcfg.txt` generator**.

use openport2_addon::uds::UdsClient;
use openport2_addon::workflow::{generate_sd_logcfg, read_rom_uds, SdLogParam};
use openport2_addon::{AddonActionSpec, AddonMetadata, ProtocolAddon};
use openport2_core::{ObdPin, OpenPort2, OpenPortError, Result, VoltageSpec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

/// Standard Ford HS-CAN UDS module address book.
pub const FORD_MODULES: &[(&str, u32, u32)] = &[
    ("PCM", 0x7E0, 0x7E8),
    ("TCM", 0x7E1, 0x7E9),
    ("ABS", 0x760, 0x768),
    ("BCM", 0x726, 0x72E),
    ("IPC", 0x720, 0x728),
    ("APIM", 0x7D0, 0x7D8),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FordModuleInfo {
    pub module: String,
    pub tx_id: String,
    pub rx_id: String,
    pub vin: Option<String>,
    pub strategy_id: Option<String>,
    pub hardware_part: Option<String>,
    pub cvn: Option<String>,
}

/// Independent Ford add-on implementing [`ProtocolAddon`].
pub struct FordAddon;

impl FordAddon {
    fn resolve_module(args: &Value) -> Result<(&'static str, u32, u32)> {
        let name = args
            .get("module")
            .and_then(|v| v.as_str())
            .unwrap_or("PCM");
        FORD_MODULES
            .iter()
            .copied()
            .find(|(m, _, _)| m.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                OpenPortError::InvalidArgument(format!(
                    "unknown Ford module `{name}` (known: PCM, TCM, ABS, BCM, IPC, APIM)"
                ))
            })
    }

    fn read_module_info(
        dev: &mut OpenPort2,
        baud: u32,
        name: &str,
        tx_id: u32,
        rx_id: u32,
        timeout_ms: u64,
    ) -> Result<Option<FordModuleInfo>> {
        let mut uds = UdsClient::connect(dev, baud, tx_id, rx_id, false)?;
        uds.set_timeout(Duration::from_millis(timeout_ms));

        let strategy_id = uds
            .read_did(0xF188)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string());
        let hardware_part = uds
            .read_did(0xF113)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string());
        let vin = uds
            .read_did(0xF190)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string());
        let cvn = uds
            .read_did(0xF124)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string());

        if strategy_id.is_none() && hardware_part.is_none() && vin.is_none() {
            return Ok(None);
        }
        Ok(Some(FordModuleInfo {
            module: name.to_string(),
            tx_id: format!("0x{tx_id:03X}"),
            rx_id: format!("0x{rx_id:03X}"),
            vin,
            strategy_id,
            hardware_part,
            cvn,
        }))
    }

    fn action_identify(dev: &mut OpenPort2, args: &Value) -> Result<Value> {
        let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
        let (name, tx, rx) = Self::resolve_module(args)?;
        let info = Self::read_module_info(dev, baud, name, tx, rx, 1500)?
            .ok_or(OpenPortError::Timeout(1500))?;
        Ok(serde_json::to_value(info).unwrap())
    }

    fn action_scan(dev: &mut OpenPort2, args: &Value) -> Result<Value> {
        let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
        let mut responding = Vec::new();
        for &(name, tx, rx) in FORD_MODULES {
            if let Ok(Some(info)) = Self::read_module_info(dev, baud, name, tx, rx, 250) {
                responding.push(info);
            }
        }
        Ok(json!({
            "make": "Ford",
            "baud": baud,
            "modules_found": responding.len(),
            "modules": responding,
        }))
    }

    fn action_dtcs(dev: &mut OpenPort2, args: &Value) -> Result<Value> {
        let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
        let (name, tx, rx) = Self::resolve_module(args)?;
        let mask = args
            .get("status_mask")
            .and_then(|v| v.as_u64())
            .unwrap_or(0xFF) as u8;
        let mut uds = UdsClient::connect(dev, baud, tx, rx, false)?;
        let dtcs = uds.read_dtcs(mask)?;
        Ok(json!({
            "make": "Ford",
            "module": name,
            "count": dtcs.len(),
            "dtcs": dtcs,
        }))
    }

    fn action_read_rom(dev: &mut OpenPort2, args: &Value) -> Result<Value> {
        let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
        let (name, tx, rx) = Self::resolve_module(args)?;
        let address = args
            .get("address")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let length = args
            .get("length")
            .and_then(|v| v.as_u64())
            .unwrap_or(512) as usize;
        let mut uds = UdsClient::connect(dev, baud, tx, rx, false)?;
        let dump = read_rom_uds(&mut uds, address, length, 128, |_| {})?;
        Ok(json!({
            "make": "Ford",
            "module": name,
            "address": format!("0x{:08X}", dump.address),
            "length": dump.length,
            "sha256": dump.sha256,
            "preview_hex": hex::encode(&dump.bytes[..dump.bytes.len().min(64)]),
        }))
    }

    fn action_feps(dev: &mut OpenPort2, args: &Value) -> Result<Value> {
        let state = args
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("off");
        let spec = match state.to_ascii_lowercase().as_str() {
            "off" => VoltageSpec::Off,
            "on" | "18v" => VoltageSpec::Millivolts(18_000),
            other => {
                return Err(OpenPortError::InvalidArgument(format!(
                    "invalid FEPS state `{other}` (use `on` for 18V on OBD Pin 13, or `off`)"
                )))
            }
        };
        dev.set_programming_voltage(ObdPin::Pin13, spec)?;
        Ok(json!({
            "pin": "OBD Pin 13 (Ford FEPS)",
            "state": state,
            "voltage": spec,
        }))
    }

    fn action_sd_logcfg(_args: &Value) -> Result<Value> {
        let params = vec![
            SdLogParam {
                name: "rpm".into(),
                address_hex: "0x010C".into(),
                bytes: 2,
                scaling_expr: Some("x,4,/".into()),
            },
            SdLogParam {
                name: "coolant_c".into(),
                address_hex: "0x0105".into(),
                bytes: 1,
                scaling_expr: Some("x,40,-".into()),
            },
            SdLogParam {
                name: "boost_kpa".into(),
                address_hex: "0x010B".into(),
                bytes: 1,
                scaling_expr: None,
            },
            SdLogParam {
                name: "throttle_pct".into(),
                address_hex: "0x0111".into(),
                bytes: 1,
                scaling_expr: Some("x,100,*,255,/".into()),
            },
        ];
        let content = generate_sd_logcfg("obd", 500_000, Some("0x7E0"), Some("0x7E8"), &params);
        Ok(json!({
            "filename": "logcfg.txt",
            "make": "Ford",
            "content": content,
        }))
    }
}

impl ProtocolAddon for FordAddon {
    fn metadata(&self) -> AddonMetadata {
        AddonMetadata {
            id: "ford".into(),
            name: "Ford HS-CAN UDS & FEPS Add-On".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Ford HS-CAN UDS diagnostics (PCM/TCM/ABS/BCM/IPC/APIM), Strategy/Part DIDs, DTCs, guarded Pin 13 FEPS, ROM read, and SD logcfg".into(),
            supported_buses: vec!["iso15765".into(), "can".into()],
            actions: vec![
                AddonActionSpec {
                    name: "identify".into(),
                    summary: "Read Ford module VIN (0xF190), Strategy ID (0xF188), HW Part (0xF113), CVN (0xF124)".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "scan".into(),
                    summary: "Scan standard Ford HS-CAN modules (PCM, TCM, ABS, BCM, IPC, APIM)".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "dtcs".into(),
                    summary: "Read UDS 0x19 DTCs for a Ford module (default PCM)".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "read-rom".into(),
                    summary: "Chunked Ford UDS memory read with SHA-256 verification".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "feps".into(),
                    summary: "Apply/release 18V FEPS programming voltage on OBD Pin 13 (requires --allow-vprog)".into(),
                    safety_tier: "high_risk".into(),
                },
                AddonActionSpec {
                    name: "sd-logcfg".into(),
                    summary: "Generate Tactrix microSD standalone logcfg.txt for Ford CAN logging".into(),
                    safety_tier: "read_only".into(),
                },
            ],
        }
    }

    fn execute(&self, dev: &mut OpenPort2, action: &str, args: &Value) -> Result<Value> {
        match action {
            "identify" => Self::action_identify(dev, args),
            "scan" => Self::action_scan(dev, args),
            "dtcs" => Self::action_dtcs(dev, args),
            "read-rom" => Self::action_read_rom(dev, args),
            "feps" => Self::action_feps(dev, args),
            "sd-logcfg" => Self::action_sd_logcfg(args),
            other => Err(OpenPortError::InvalidArgument(format!(
                "unknown ford action `{other}` (expected: identify, scan, dtcs, read-rom, feps, sd-logcfg)"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openport2_core::{MockEcuProfile, MockTransport, SafetyPolicy};

    #[test]
    fn ford_addon_scans_identifies_and_guards_feps() {
        let mock = MockTransport::new(MockEcuProfile::Ford);
        let mut dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default()).unwrap();
        let addon = FordAddon;

        let id = addon
            .execute(&mut dev, "identify", &json!({"module": "PCM"}))
            .unwrap();
        assert_eq!(id["strategy_id"], "ML3A-14C204-BDA");
        assert_eq!(id["vin"], "1FA6P8CF5M5101234");

        let scan = addon.execute(&mut dev, "scan", &json!({})).unwrap();
        assert_eq!(scan["modules_found"], 3); // PCM, TCM, BCM in Ford mock

        // FEPS 18V must be blocked without allow_vprog
        assert!(addon
            .execute(&mut dev, "feps", &json!({"state": "on"}))
            .is_err());

        // Allowed once policy explicitly opts in
        dev.policy_mut().allow_vprog = true;
        let feps = addon
            .execute(&mut dev, "feps", &json!({"state": "on"}))
            .unwrap();
        assert_eq!(feps["state"], "on");
        addon
            .execute(&mut dev, "feps", &json!({"state": "off"}))
            .unwrap();
    }
}
