use crate::uds::{decode_j2012_dtc, UdsClient};
use openport2_core::{OpenPort2, Result};
use serde::{Deserialize, Serialize};

/// Decoded live OBD-II Mode 01 PID sample.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObdPidSample {
    pub pid: u8,
    pub name: String,
    pub value: f64,
    pub unit: String,
    pub raw_hex: String,
}

/// OBD-II Vehicle Identification bundle (Mode 09).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObdVehicleInfo {
    pub vin: Option<String>,
    pub cal_id: Option<String>,
}

/// Read Mode 09 VIN and Calibration ID over standard CAN ISO-TP (`0x7E0`/`0x7E8`).
pub fn read_vehicle_info(dev: &mut OpenPort2, baud: u32) -> Result<ObdVehicleInfo> {
    let mut uds = UdsClient::connect(dev, baud, 0x7E0, 0x7E8, false)?;
    let vin = uds.request(&[0x09, 0x02]).ok().map(|r| {
        let bytes = if r.len() > 3 { &r[3..] } else { &[] };
        String::from_utf8_lossy(bytes)
            .trim_matches('\0')
            .trim()
            .to_string()
    });
    let cal_id = uds.request(&[0x09, 0x04]).ok().map(|r| {
        let bytes = if r.len() > 3 { &r[3..] } else { &[] };
        String::from_utf8_lossy(bytes)
            .trim_matches('\0')
            .trim()
            .to_string()
    });
    Ok(ObdVehicleInfo { vin, cal_id })
}

/// Read stored OBD-II Mode 03 DTCs.
pub fn read_stored_dtcs(dev: &mut OpenPort2, baud: u32) -> Result<Vec<String>> {
    let mut uds = UdsClient::connect(dev, baud, 0x7E0, 0x7E8, false)?;
    let resp = uds.request(&[0x03])?;
    let mut out = Vec::new();
    // Standard CAN Mode 03 reply: 0x43 <count> <dtc0_hi> <dtc0_lo> ...
    let slice = if resp.len() >= 2 && resp.len() == 2 + (resp[1] as usize) * 2 {
        &resp[2..]
    } else if resp.len() > 1 {
        &resp[1..]
    } else {
        &[]
    };
    for pair in slice.as_chunks::<2>().0 {
        if *pair != [0, 0] {
            out.push(decode_j2012_dtc(pair[0], pair[1]));
        }
    }
    Ok(out)
}

/// Clear OBD-II stored DTCs (Mode 04).
pub fn clear_stored_dtcs(dev: &mut OpenPort2, baud: u32) -> Result<()> {
    let mut uds = UdsClient::connect(dev, baud, 0x7E0, 0x7E8, false)?;
    uds.request(&[0x04])?;
    Ok(())
}

/// Read and decode a single OBD-II Mode 01 PID.
pub fn read_pid(dev: &mut OpenPort2, baud: u32, pid: u8) -> Result<ObdPidSample> {
    let mut uds = UdsClient::connect(dev, baud, 0x7E0, 0x7E8, false)?;
    read_pid_on_client(&mut uds, pid)
}

pub fn read_pid_on_client(uds: &mut UdsClient<'_>, pid: u8) -> Result<ObdPidSample> {
    let resp = uds.request(&[0x01, pid])?;
    let data = if resp.len() > 2 { &resp[2..] } else { &[] };
    let (name, value, unit) = decode_mode01_pid(pid, data);
    Ok(ObdPidSample {
        pid,
        name: name.to_string(),
        value,
        unit: unit.to_string(),
        raw_hex: hex::encode(data),
    })
}

pub fn decode_mode01_pid(pid: u8, d: &[u8]) -> (&'static str, f64, &'static str) {
    let a = d.first().copied().unwrap_or(0) as f64;
    let b = d.get(1).copied().unwrap_or(0) as f64;
    match pid {
        0x04 => ("engine_load", a * 100.0 / 255.0, "%"),
        0x05 => ("coolant_temp", a - 40.0, "C"),
        0x0B => ("intake_map", a, "kPa"),
        0x0C => ("engine_rpm", ((a * 256.0) + b) / 4.0, "rpm"),
        0x0D => ("vehicle_speed", a, "km/h"),
        0x0E => ("timing_advance", (a / 2.0) - 64.0, "deg"),
        0x0F => ("intake_air_temp", a - 40.0, "C"),
        0x10 => ("maf_rate", ((a * 256.0) + b) / 100.0, "g/s"),
        0x11 => ("throttle_pos", a * 100.0 / 255.0, "%"),
        0x42 => ("control_module_voltage", ((a * 256.0) + b) / 1000.0, "V"),
        _ => ("raw_pid", a, "raw"),
    }
}
