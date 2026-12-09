//! Automated end-to-end self-test runner (`openport2 selftest`).
//!
//! Runs either:
//! - **Offline suite** (virtual OpenPort 2.0 + Generic/Subaru/Ford ECUs + IPC daemon + safety guards),
//! - **Hardware suite** (strictly read-only live verification of driver, cable, firmware, VBatt,
//!   channels, and optional vehicle ECU probe), or
//! - **Auto** (always runs offline verification, plus hardware suite whenever a cable is detected).

use openport2_addon::obd2;
use openport2_addon::uds::{MockXorSeedKey, UdsClient};
use openport2_addon::workflow::{flash_rom_uds, read_rom_uds, sha256_hex};
use openport2_addon::AddonRegistry;
use openport2_core::{
    MockEcuProfile, MockTransport, ObdPin, OpenPort2, ProtocolId, SafetyPolicy, VoltageSpec,
    WireEncoder, WireTracer,
};
use openport2_daemon::{serve_session, DaemonClient};
use openport2_usb::{discover_all, open_transport, run_doctor, TransportMode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelftestMode {
    Auto,
    Offline,
    Hardware,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelftestCase {
    pub name: String,
    pub category: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelftestReport {
    pub mode: SelftestMode,
    pub passed: usize,
    pub failed: usize,
    pub all_passed: bool,
    pub total_duration_ms: u64,
    pub cases: Vec<SelftestCase>,
}

fn run_case<F>(name: &str, category: &str, f: F) -> SelftestCase
where
    F: FnOnce() -> std::result::Result<String, String>,
{
    let start = Instant::now();
    match f() {
        Ok(detail) => SelftestCase {
            name: name.into(),
            category: category.into(),
            passed: true,
            duration_ms: start.elapsed().as_millis() as u64,
            detail,
        },
        Err(detail) => SelftestCase {
            name: name.into(),
            category: category.into(),
            passed: false,
            duration_ms: start.elapsed().as_millis() as u64,
            detail,
        },
    }
}

pub fn run_selftest(
    mode: SelftestMode,
    device_hint: Option<&str>,
    ecu_probe: Option<&str>,
    trace_path: Option<&Path>,
    registry: &AddonRegistry,
) -> SelftestReport {
    let start = Instant::now();
    let mut cases = Vec::new();

    let run_offline = matches!(mode, SelftestMode::Auto | SelftestMode::Offline);
    let run_hw = match mode {
        SelftestMode::Hardware => true,
        SelftestMode::Offline => false,
        SelftestMode::Auto => !discover_all().is_empty(),
    };

    if run_offline {
        let offline_trace = if run_hw { None } else { trace_path };
        cases.extend(offline_suite(registry, offline_trace));
    }

    if run_hw {
        cases.extend(hardware_suite(device_hint, ecu_probe, trace_path, registry));
    } else if mode == SelftestMode::Auto {
        cases.push(SelftestCase {
            name: "hardware_autodetect".into(),
            category: "hardware".into(),
            passed: true,
            duration_ms: 0,
            detail: "No physical OpenPort 2.0 plugged in — skipped live hardware suite (pass `--hardware` when cable is connected)".into(),
        });
    }

    let passed = cases.iter().filter(|c| c.passed).count();
    let failed = cases.len() - passed;

    SelftestReport {
        mode,
        passed,
        failed,
        all_passed: failed == 0,
        total_duration_ms: start.elapsed().as_millis() as u64,
        cases,
    }
}

fn offline_suite(registry: &AddonRegistry, trace_path: Option<&Path>) -> Vec<SelftestCase> {
    let mut out = Vec::new();

    out.push(run_case("wire_identify_and_vbatt", "offline", || {
        let mock = MockTransport::new(MockEcuProfile::GenericUds);
        let tracer = match trace_path {
            Some(p) => Some(WireTracer::open(p).map_err(|e| e.to_string())?),
            None => None,
        };
        let mut dev = OpenPort2::open_with_tracer(Box::new(mock), SafetyPolicy::default(), tracer)
            .map_err(|e| e.to_string())?;
        let fw = dev.firmware_version().to_string();
        let mv = dev.read_vbatt_mv().map_err(|e| e.to_string())?;
        if mv != 12_650 {
            return Err(format!("unexpected mock VBatt {mv} mV"));
        }
        Ok(format!("fw={fw}, vbatt={mv} mV"))
    }));

    out.push(run_case("safety_guardrails", "offline", || {
        // 1. atx bootloader hard-ban
        if WireEncoder::raw_checked("atx").is_ok() {
            return Err("atx command was not blocked!".into());
        }
        // 2. Vprog blocked without opt-in
        let mock = MockTransport::new(MockEcuProfile::GenericUds);
        let mut dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default())
            .map_err(|e| e.to_string())?;
        if dev
            .set_programming_voltage(ObdPin::Pin13, VoltageSpec::Millivolts(18_000))
            .is_ok()
        {
            return Err("Vprog was not blocked without allow_vprog!".into());
        }
        // 3. Low VBatt aborts flash
        let low = MockTransport::new(MockEcuProfile::GenericUds).with_vbatt_mv(11_200);
        let mut dev_low = OpenPort2::open(Box::new(low), SafetyPolicy::default())
            .map_err(|e| e.to_string())?;
        let img = vec![0x55u8; 128];
        let hash = sha256_hex(&img);
        if flash_rom_uds(
            &mut dev_low,
            500_000,
            0x7E0,
            0x7E8,
            false,
            0,
            &img,
            false,
            Some(&hash),
            1,
            Some(&MockXorSeedKey),
            true,
            |_| {},
        )
        .is_ok()
        {
            return Err("low VBatt flash was not aborted!".into());
        }
        Ok("atx blocked, vprog opt-in enforced, low-VBatt flash aborted".into())
    }));

    out.push(run_case("can_sniff_and_obd2", "offline", || {
        let mock = MockTransport::new(MockEcuProfile::GenericUds);
        let mut dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default())
            .map_err(|e| e.to_string())?;
        let ch = dev
            .open_channel(ProtocolId::Can, 0, 500_000)
            .map_err(|e| e.to_string())?;
        dev.add_pass_all_filter(ch).map_err(|e| e.to_string())?;
        let frame = dev
            .recv(ch, Duration::from_millis(200), false)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no ambient CAN frame received".to_string())?;
        dev.close_channel(ch).map_err(|e| e.to_string())?;

        let info = obd2::read_vehicle_info(&mut dev, 500_000).map_err(|e| e.to_string())?;
        let dtcs = obd2::read_stored_dtcs(&mut dev, 500_000).map_err(|e| e.to_string())?;
        let rpm = obd2::read_pid(&mut dev, 500_000, 0x0C).map_err(|e| e.to_string())?;
        Ok(format!(
            "can_rx={}B, vin={}, dtcs={}, rpm={:.0}",
            frame.data.len(),
            info.vin.unwrap_or_default(),
            dtcs.len(),
            rpm.value
        ))
    }));

    out.push(run_case("addon_subaru_ssm2_and_can", "offline", || {
        let mock = MockTransport::new(MockEcuProfile::Subaru);
        let mut dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default())
            .map_err(|e| e.to_string())?;
        let init = registry
            .execute(&mut dev, "subaru", "ssm-init", &json!({}))
            .map_err(|e| e.to_string())?;
        let live = registry
            .execute(&mut dev, "subaru", "ssm-live", &json!({}))
            .map_err(|e| e.to_string())?;
        let can = registry
            .execute(&mut dev, "subaru", "can-identify", &json!({}))
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "ssm_id={}, rpm={}, cal={}",
            init["ssm_id"].as_str().unwrap_or("?"),
            live["engine_rpm"],
            can["calibration_id"].as_str().unwrap_or("?")
        ))
    }));

    out.push(run_case("addon_ford_scan_and_identify", "offline", || {
        let mock = MockTransport::new(MockEcuProfile::Ford);
        let mut dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default())
            .map_err(|e| e.to_string())?;
        let id = registry
            .execute(&mut dev, "ford", "identify", &json!({"module": "PCM"}))
            .map_err(|e| e.to_string())?;
        let scan = registry
            .execute(&mut dev, "ford", "scan", &json!({}))
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "pcm_strategy={}, modules_found={}",
            id["strategy_id"].as_str().unwrap_or("?"),
            scan["modules_found"]
        ))
    }));

    out.push(run_case("uds_rom_read_and_verified_flash", "offline", || {
        let mock = MockTransport::new(MockEcuProfile::GenericUds);
        let mut dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default())
            .map_err(|e| e.to_string())?;
        let dump = {
            let mut uds =
                UdsClient::connect(&mut dev, 500_000, 0x7E0, 0x7E8, false).map_err(|e| e.to_string())?;
            read_rom_uds(&mut uds, 0, 512, 128, |_| {}).map_err(|e| e.to_string())?
        };
        let report = flash_rom_uds(
            &mut dev,
            500_000,
            0x7E0,
            0x7E8,
            false,
            0,
            &dump.bytes,
            false,
            Some(&dump.sha256),
            1,
            Some(&MockXorSeedKey),
            true,
            |_| {},
        )
        .map_err(|e| e.to_string())?;
        if !report.verified {
            return Err("readback SHA-256 verification failed".into());
        }
        Ok(format!(
            "{}B flashed ({} blocks) and SHA-256 verified",
            report.size_bytes, report.blocks_transferred
        ))
    }));

    out.push(run_case("ipc_session_daemon_roundtrip", "offline", || {
        let sess = format!("selftest-{}", std::process::id());
        let flag = Arc::new(AtomicBool::new(false));
        let flag_srv = Arc::clone(&flag);
        let sess_srv = sess.clone();
        let handle = std::thread::spawn(move || {
            let mock = MockTransport::new(MockEcuProfile::GenericUds);
            let dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default()).unwrap();
            let reg = AddonRegistry::new();
            let _ = serve_session(&sess_srv, dev, reg, flag_srv);
        });
        std::thread::sleep(Duration::from_millis(80));
        let vb = DaemonClient::call(&sess, "device.vbatt", json!({})).map_err(|e| e.to_string())?;
        let _ = DaemonClient::call(&sess, "session.shutdown", json!({}));
        let _ = handle.join();
        Ok(format!("IPC session ok, vbatt_mv={}", vb["vbatt_mv"]))
    }));

    out
}

fn hardware_suite(
    device_hint: Option<&str>,
    ecu_probe: Option<&str>,
    trace_path: Option<&Path>,
    registry: &AddonRegistry,
) -> Vec<SelftestCase> {
    let mut out = Vec::new();

    out.push(run_case("os_driver_doctor", "hardware", || {
        let rep = run_doctor();
        if rep.overall_status == "error" {
            let errs: Vec<String> = rep
                .checks
                .iter()
                .filter(|c| c.status == "error")
                .map(|c| c.detail.clone())
                .collect();
            return Err(errs.join("; "));
        }
        Ok(format!(
            "{}/{} status={} ({} endpoint(s))",
            rep.os,
            rep.arch,
            rep.overall_status,
            rep.devices.len()
        ))
    }));

    let mut opened_dev: Option<OpenPort2> = None;
    out.push(run_case("cable_open_and_identify", "hardware", || {
        let transport =
            open_transport(TransportMode::Auto, device_hint).map_err(|e| e.to_string())?;
        let tracer = match trace_path {
            Some(p) => Some(WireTracer::open(p).map_err(|e| e.to_string())?),
            None => None,
        };
        let dev = OpenPort2::open_with_tracer(transport, SafetyPolicy::default(), tracer)
            .map_err(|e| e.to_string())?;
        let summary = format!(
            "transport={} ({}), fw={}",
            dev.transport_name(),
            dev.transport_kind(),
            dev.firmware_version()
        );
        opened_dev = Some(dev);
        Ok(summary)
    }));

    if let Some(mut dev) = opened_dev {
        out.push(run_case("cable_read_vbatt", "hardware", || {
            let mv = dev.read_vbatt_mv().map_err(|e| e.to_string())?;
            Ok(format!("VBatt = {:.2} V ({mv} mV)", mv as f64 / 1000.0))
        }));

        out.push(run_case("cable_channel_lifecycle", "hardware", || {
            let ch = dev
                .open_channel(ProtocolId::Can, 0, 500_000)
                .map_err(|e| e.to_string())?;
            dev.add_pass_all_filter(ch).map_err(|e| e.to_string())?;
            dev.close_channel(ch).map_err(|e| e.to_string())?;
            Ok("CAN 500kbps channel open -> pass-all filter -> close OK".into())
        }));

        if let Some(ecu) = ecu_probe {
            out.push(run_case(&format!("ecu_probe_{ecu}"), "hardware", || {
                match ecu.to_ascii_lowercase().as_str() {
                    "obd" | "generic" => {
                        let info =
                            obd2::read_vehicle_info(&mut dev, 500_000).map_err(|e| e.to_string())?;
                        Ok(format!(
                            "VIN={:?}, CALID={:?}",
                            info.vin, info.cal_id
                        ))
                    }
                    "subaru" => {
                        let res = registry
                            .execute(&mut dev, "subaru", "can-identify", &json!({}))
                            .or_else(|_| registry.execute(&mut dev, "subaru", "ssm-init", &json!({})))
                            .map_err(|e| e.to_string())?;
                        Ok(res.to_string())
                    }
                    "ford" => {
                        let res = registry
                            .execute(&mut dev, "ford", "identify", &json!({"module": "PCM"}))
                            .map_err(|e| e.to_string())?;
                        Ok(res.to_string())
                    }
                    other => Err(format!("unknown --ecu target `{other}` (use generic|subaru|ford)")),
                }
            }));
        }
    }

    out
}
