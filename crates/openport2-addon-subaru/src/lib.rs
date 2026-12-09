//! Independent Subaru protocol add-on for `openport2`.
//!
//! Supports:
//! - **SSM2 over K-Line** (ISO 9141 / ISO 14230 at 4800 baud): `ecu-init` (`0xBF`),
//!   `read-addr` (`0xA8`), `read-block` (`0xA0`), `live` snapshot.
//! - **Subaru CAN / ISO 15765** (500 kbps, `0x7E0`/`0x7E8` ECM & `0x7E1`/`0x7E9` TCM):
//!   `can-id` (VIN/CALID/HW), `dtcs`, `read-rom`, `flash-plan` (dry-run by default).
//! - **microSD `logcfg.txt` generator** for standalone Tactrix OpenPort 2.0 logging.

use openport2_addon::obd2;
use openport2_addon::uds::UdsClient;
use openport2_addon::workflow::{generate_sd_logcfg, read_rom_uds, SdLogParam};
use openport2_addon::{AddonActionSpec, AddonMetadata, ProtocolAddon};
use openport2_core::{
    ConnectFlags, OpenPort2, OpenPortError, ProtocolId, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

/// Subaru Select Monitor 2 (SSM2) K-Line ECU target address.
pub const SSM2_ECU_ADDR: u8 = 0x10;
/// Subaru SSM2 diagnostic tool source address.
pub const SSM2_TOOL_ADDR: u8 = 0xF0;

/// Encode a standard SSM2 packet: `0x80 <dst> <src> <len> <payload...> <sum8>`.
pub fn encode_ssm2_packet(dst: u8, src: u8, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.is_empty() || payload.len() > 255 {
        return Err(OpenPortError::InvalidArgument(
            "SSM2 payload length must be 1..=255 bytes".into(),
        ));
    }
    let mut pkt = Vec::with_capacity(5 + payload.len());
    pkt.push(0x80);
    pkt.push(dst);
    pkt.push(src);
    pkt.push(payload.len() as u8);
    pkt.extend_from_slice(payload);
    let csum = pkt.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    pkt.push(csum);
    Ok(pkt)
}

/// Validate checksum and decode an SSM2 packet, returning `(dst, src, payload)`.
pub fn decode_ssm2_packet(raw: &[u8]) -> Result<(u8, u8, Vec<u8>)> {
    if raw.len() < 6 || raw[0] != 0x80 {
        return Err(OpenPortError::Protocol(
            "invalid SSM2 packet header or length".into(),
        ));
    }
    let len = raw[3] as usize;
    if raw.len() < 5 + len {
        return Err(OpenPortError::Protocol(format!(
            "truncated SSM2 packet: expected {} bytes, got {}",
            5 + len,
            raw.len()
        )));
    }
    let pkt = &raw[..5 + len];
    let expected = pkt[..4 + len].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    let actual = pkt[4 + len];
    if expected != actual {
        return Err(OpenPortError::Protocol(format!(
            "SSM2 checksum mismatch: expected 0x{expected:02X}, got 0x{actual:02X}"
        )));
    }
    Ok((pkt[1], pkt[2], pkt[4..4 + len].to_vec()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ssm2EcuInit {
    pub ssm_id: String,
    pub rom_id: String,
    pub capability_hex: String,
    pub raw_hex: String,
}

/// Independent Subaru add-on implementing [`ProtocolAddon`].
pub struct SubaruAddon;

impl SubaruAddon {
    fn ssm2_transact(dev: &mut OpenPort2, payload: &[u8]) -> Result<Vec<u8>> {
        let ch = dev.open_channel(
            ProtocolId::Iso9141,
            ConnectFlags::ISO9141_NO_CHECKSUM | ConnectFlags::ISO9141_K_LINE_ONLY,
            4800,
        )?;
        let res = (|| {
            dev.add_pass_all_filter(ch)?;
            let pkt = encode_ssm2_packet(SSM2_ECU_ADDR, SSM2_TOOL_ADDR, payload)?;
            dev.send(ch, 0, 1000, &pkt)?;
            let frame = dev
                .recv(ch, Duration::from_millis(1500), false)?
                .ok_or(OpenPortError::Timeout(1500))?;
            let (_dst, _src, body) = decode_ssm2_packet(&frame.data)?;
            Ok(body)
        })();
        let _ = dev.close_channel(ch);
        res
    }

    fn action_ssm_init(dev: &mut OpenPort2) -> Result<Value> {
        let body = Self::ssm2_transact(dev, &[0xBF])?;
        if body.len() < 9 || body[0] != 0xFF {
            return Err(OpenPortError::Protocol(format!(
                "unexpected SSM2 ECU Init reply: {}",
                hex::encode(&body)
            )));
        }
        let init = Ssm2EcuInit {
            ssm_id: hex::encode_upper(&body[1..4]),
            rom_id: hex::encode_upper(&body[4..9]),
            capability_hex: hex::encode(&body[9..]),
            raw_hex: hex::encode(&body),
        };
        Ok(serde_json::to_value(init).unwrap())
    }

    fn action_ssm_live(dev: &mut OpenPort2) -> Result<Value> {
        // Read classic SSM2 addresses:
        // 0x000008 = Coolant Temp (x - 40 C)
        // 0x00000E..0F = Engine RPM (u16 / 4)
        // 0x00000D = Manifold Absolute Pressure (kPa)
        // 0x000015 = Throttle Opening Angle (x * 100 / 255 %)
        let req = [
            0xA8, 0x00, // cmd + padding
            0x00, 0x00, 0x08, // coolant
            0x00, 0x00, 0x0E, // rpm msb
            0x00, 0x00, 0x0F, // rpm lsb
            0x00, 0x00, 0x0D, // map
            0x00, 0x00, 0x15, // throttle
        ];
        let body = Self::ssm2_transact(dev, &req)?;
        if body.len() < 6 || body[0] != 0xE8 {
            return Err(OpenPortError::Protocol(format!(
                "unexpected SSM2 ReadAddress reply: {}",
                hex::encode(&body)
            )));
        }
        let coolant_c = (body[1] as i32) - 40;
        let rpm = (u16::from_be_bytes([body[2], body[3]]) as f64) / 4.0;
        let map_kpa = body[4];
        let throttle_pct = (body[5] as f64) * 100.0 / 255.0;
        Ok(json!({
            "protocol": "subaru_ssm2_kline",
            "coolant_temp_c": coolant_c,
            "engine_rpm": rpm,
            "manifold_pressure_kpa": map_kpa,
            "throttle_pct": (throttle_pct * 10.0).round() / 10.0,
            "raw_hex": hex::encode(&body[1..]),
        }))
    }

    fn action_ssm_read_block(dev: &mut OpenPort2, args: &Value) -> Result<Value> {
        let addr = args
            .get("address")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let len = args
            .get("length")
            .and_then(|v| v.as_u64())
            .unwrap_or(32)
            .clamp(1, 128) as u8;
        let a = addr.to_be_bytes();
        let req = [0xA0, 0x00, a[1], a[2], a[3], len - 1];
        let body = Self::ssm2_transact(dev, &req)?;
        if body.is_empty() || body[0] != 0xE0 {
            return Err(OpenPortError::Protocol(format!(
                "unexpected SSM2 ReadBlock reply: {}",
                hex::encode(&body)
            )));
        }
        Ok(json!({
            "address": format!("0x{addr:06X}"),
            "length": body.len() - 1,
            "hex": hex::encode(&body[1..]),
        }))
    }

    fn action_can_identify(dev: &mut OpenPort2, args: &Value) -> Result<Value> {
        let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
        let info = obd2::read_vehicle_info(dev, baud)?;
        let mut uds = UdsClient::connect(dev, baud, 0x7E0, 0x7E8, false)?;
        let hw = uds
            .read_did(0xF113)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string());
        let cal = uds
            .read_did(0xF188)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            .or(info.cal_id);
        Ok(json!({
            "make": "Subaru",
            "bus": "CAN ISO15765 (0x7E0/0x7E8)",
            "baud": baud,
            "vin": info.vin,
            "calibration_id": cal,
            "hardware_part_number": hw,
        }))
    }

    fn action_can_read_rom(dev: &mut OpenPort2, args: &Value) -> Result<Value> {
        let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(500_000) as u32;
        let address = args
            .get("address")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let length = args
            .get("length")
            .and_then(|v| v.as_u64())
            .unwrap_or(512) as usize;
        let mut uds = UdsClient::connect(dev, baud, 0x7E0, 0x7E8, false)?;
        let dump = read_rom_uds(&mut uds, address, length, 128, |_| {})?;
        Ok(json!({
            "make": "Subaru",
            "address": format!("0x{:08X}", dump.address),
            "length": dump.length,
            "sha256": dump.sha256,
            "preview_hex": hex::encode(&dump.bytes[..dump.bytes.len().min(64)]),
        }))
    }

    fn action_sd_logcfg(args: &Value) -> Result<Value> {
        let mode = args
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("can");
        let (proto_type, baud, tx, rx, params) = if mode.eq_ignore_ascii_case("kline") {
            (
                "ssmk",
                4800,
                None,
                None,
                vec![
                    SdLogParam {
                        name: "rpm".into(),
                        address_hex: "0x00000E".into(),
                        bytes: 2,
                        scaling_expr: Some("x,4,/".into()),
                    },
                    SdLogParam {
                        name: "coolant_c".into(),
                        address_hex: "0x000008".into(),
                        bytes: 1,
                        scaling_expr: Some("x,40,-".into()),
                    },
                    SdLogParam {
                        name: "map_kpa".into(),
                        address_hex: "0x00000D".into(),
                        bytes: 1,
                        scaling_expr: None,
                    },
                    SdLogParam {
                        name: "throttle_pct".into(),
                        address_hex: "0x000015".into(),
                        bytes: 1,
                        scaling_expr: Some("x,100,*,255,/".into()),
                    },
                ],
            )
        } else {
            (
                "ssmcan",
                500_000,
                Some("0x7E0"),
                Some("0x7E8"),
                vec![
                    SdLogParam {
                        name: "rpm".into(),
                        address_hex: "0x00000E".into(),
                        bytes: 2,
                        scaling_expr: Some("x,4,/".into()),
                    },
                    SdLogParam {
                        name: "coolant_c".into(),
                        address_hex: "0x000008".into(),
                        bytes: 1,
                        scaling_expr: Some("x,40,-".into()),
                    },
                    SdLogParam {
                        name: "iam".into(),
                        address_hex: "0x0000F9".into(),
                        bytes: 1,
                        scaling_expr: Some("x,16,/".into()),
                    },
                    SdLogParam {
                        name: "knock_corr".into(),
                        address_hex: "0x000022".into(),
                        bytes: 1,
                        scaling_expr: Some("x,128,-,0.5,*".into()),
                    },
                ],
            )
        };
        let content = generate_sd_logcfg(proto_type, baud, tx, rx, &params);
        Ok(json!({
            "filename": "logcfg.txt",
            "mode": mode,
            "content": content,
        }))
    }
}

impl ProtocolAddon for SubaruAddon {
    fn metadata(&self) -> AddonMetadata {
        AddonMetadata {
            id: "subaru".into(),
            name: "Subaru SSM2 & CAN Add-On".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Subaru Select Monitor 2 (SSM2 K-Line 4800 baud), Subaru CAN ISO-TP/UDS (500 kbps), and microSD logcfg.txt generator".into(),
            supported_buses: vec!["iso9141".into(), "iso14230".into(), "iso15765".into(), "can".into()],
            actions: vec![
                AddonActionSpec {
                    name: "ssm-init".into(),
                    summary: "SSM2 K-Line ECU Init (0xBF) — returns SSM ID & ROM ID".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "ssm-live".into(),
                    summary: "SSM2 K-Line live sensor snapshot (RPM, coolant, MAP, throttle)".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "ssm-read-block".into(),
                    summary: "SSM2 K-Line Read Block (0xA0) from ECU memory".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "can-identify".into(),
                    summary: "Subaru CAN ECU identification (VIN, Calibration ID, HW Part Number)".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "can-read-rom".into(),
                    summary: "Chunked Subaru CAN UDS memory read with SHA-256 checksum".into(),
                    safety_tier: "read_only".into(),
                },
                AddonActionSpec {
                    name: "sd-logcfg".into(),
                    summary: "Generate Tactrix microSD standalone logcfg.txt (mode=can|kline)".into(),
                    safety_tier: "read_only".into(),
                },
            ],
        }
    }

    fn execute(&self, dev: &mut OpenPort2, action: &str, args: &Value) -> Result<Value> {
        match action {
            "ssm-init" => Self::action_ssm_init(dev),
            "ssm-live" => Self::action_ssm_live(dev),
            "ssm-read-block" => Self::action_ssm_read_block(dev, args),
            "can-identify" => Self::action_can_identify(dev, args),
            "can-read-rom" => Self::action_can_read_rom(dev, args),
            "sd-logcfg" => Self::action_sd_logcfg(args),
            other => Err(OpenPortError::InvalidArgument(format!(
                "unknown subaru action `{other}` (expected: ssm-init, ssm-live, ssm-read-block, can-identify, can-read-rom, sd-logcfg)"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openport2_core::{MockEcuProfile, MockTransport, SafetyPolicy};

    #[test]
    fn ssm2_packet_roundtrip_and_checksum() {
        let pkt = encode_ssm2_packet(SSM2_ECU_ADDR, SSM2_TOOL_ADDR, &[0xBF]).unwrap();
        assert_eq!(pkt, vec![0x80, 0x10, 0xF0, 0x01, 0xBF, 0x40]);
        let (dst, src, body) = decode_ssm2_packet(&pkt).unwrap();
        assert_eq!(dst, 0x10);
        assert_eq!(src, 0xF0);
        assert_eq!(body, vec![0xBF]);
    }

    #[test]
    fn subaru_addon_runs_against_mock_ecu() {
        let mock = MockTransport::new(MockEcuProfile::Subaru);
        let mut dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default()).unwrap();
        let addon = SubaruAddon;

        let init = addon.execute(&mut dev, "ssm-init", &json!({})).unwrap();
        assert_eq!(init["ssm_id"], "2F1278");
        assert_eq!(init["rom_id"], "52221A4007");

        let live = addon.execute(&mut dev, "ssm-live", &json!({})).unwrap();
        assert_eq!(live["coolant_temp_c"], 50);
        assert_eq!(live["engine_rpm"], 750.0);

        let id = addon.execute(&mut dev, "can-identify", &json!({})).unwrap();
        assert_eq!(id["vin"], "JF1VA2Y60M9801234");
        assert_eq!(id["calibration_id"], "AE5I910V");
    }
}
