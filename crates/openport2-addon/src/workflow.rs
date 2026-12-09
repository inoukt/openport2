use crate::uds::{SeedKeyProvider, UdsClient};
use openport2_core::{validate_flash_voltage, OpenPort2, OpenPortError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Progress event emitted during chunked ECU ROM read or flash operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferProgress {
    pub phase: String,
    pub bytes_done: usize,
    pub total_bytes: usize,
    pub percent: f64,
}

/// Result of a verified ECU ROM dump.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RomReadResult {
    pub address: u32,
    pub length: usize,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

/// Plan / result returned by the guarded ECU flasher workflow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlashReport {
    pub dry_run: bool,
    pub executed: bool,
    pub address: u32,
    pub size_bytes: usize,
    pub image_sha256: String,
    pub vbatt_mv: u32,
    pub blocks_transferred: usize,
    pub verified: bool,
    pub warnings: Vec<String>,
}

/// Compute lowercase hex SHA-256 of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Chunked ECU ROM reader over UDS `0x23` (`ReadMemoryByAddress`).
pub fn read_rom_uds<F>(
    uds: &mut UdsClient<'_>,
    start_addr: u32,
    total_len: usize,
    chunk_size: u16,
    mut on_progress: F,
) -> Result<RomReadResult>
where
    F: FnMut(TransferProgress),
{
    let step = (chunk_size as usize).max(16);
    let mut out = Vec::with_capacity(total_len);
    let mut offset = 0usize;

    while offset < total_len {
        let len = (total_len - offset).min(step) as u16;
        let addr = start_addr
            .checked_add(offset as u32)
            .ok_or_else(|| OpenPortError::InvalidArgument("ROM address overflow".into()))?;
        let chunk = uds.read_memory(addr, len)?;
        out.extend_from_slice(&chunk);
        offset += chunk.len().max(1);
        on_progress(TransferProgress {
            phase: "reading".into(),
            bytes_done: out.len().min(total_len),
            total_bytes: total_len,
            percent: (out.len().min(total_len) as f64 * 100.0) / (total_len.max(1) as f64),
        });
    }

    let sha256 = sha256_hex(&out);
    Ok(RomReadResult {
        address: start_addr,
        length: out.len(),
        sha256,
        bytes: out,
    })
}

/// Guarded UDS ECU flash workflow (`0x10 0x02` -> `0x27` -> `0x34` -> `0x36` -> `0x37` -> readback verify).
///
/// Safety invariants:
/// - Always checks VBatt against `SafetyPolicy::min_flash_vbatt_mv` (default 12.2V).
/// - Defaults to `dry_run = true`, returning a verified preflight plan without modifying the ECU.
/// - When `dry_run = false`, requires `confirm_sha256` to match the exact image hash.
#[allow(clippy::too_many_arguments)]
pub fn flash_rom_uds<F>(
    dev: &mut OpenPort2,
    baud: u32,
    tx_id: u32,
    rx_id: u32,
    extended_29bit: bool,
    address: u32,
    image: &[u8],
    dry_run: bool,
    confirm_sha256: Option<&str>,
    security_level: u8,
    seed_key: Option<&dyn SeedKeyProvider>,
    verify_readback: bool,
    mut on_progress: F,
) -> Result<FlashReport>
where
    F: FnMut(TransferProgress),
{
    if image.is_empty() {
        return Err(OpenPortError::InvalidArgument(
            "cannot flash an empty image".into(),
        ));
    }
    let image_sha256 = sha256_hex(image);
    let vbatt_mv = dev.read_vbatt_mv()?;
    validate_flash_voltage(vbatt_mv, dev.policy())?;

    let mut warnings = Vec::new();
    if dry_run {
        warnings.push(
            "Dry-run mode active: preflight checks passed, NO bytes were written to the ECU. Re-run with `--execute --confirm-sha256 <hash>` to flash."
                .into(),
        );
        return Ok(FlashReport {
            dry_run: true,
            executed: false,
            address,
            size_bytes: image.len(),
            image_sha256,
            vbatt_mv,
            blocks_transferred: 0,
            verified: false,
            warnings,
        });
    }

    match confirm_sha256 {
        Some(expected) if expected.eq_ignore_ascii_case(&image_sha256) => {}
        Some(expected) => {
            return Err(OpenPortError::SafetyViolation(format!(
                "flash confirmation SHA-256 mismatch: expected {expected}, image is {image_sha256}"
            )));
        }
        None => {
            return Err(OpenPortError::SafetyViolation(format!(
                "executing flash requires `--confirm-sha256 {image_sha256}`"
            )));
        }
    }

    let mut uds = UdsClient::connect(dev, baud, tx_id, rx_id, extended_29bit)?;
    // Enter Programming Session (0x02)
    uds.diagnostic_session_control(0x02)?;

    if let Some(provider) = seed_key {
        uds.security_unlock(security_level, provider)?;
    } else {
        warnings.push("No SeedKeyProvider configured; attempting RequestDownload without 0x27 unlock".into());
    }

    let max_block = uds.request_download(address, image.len() as u32, 0x00)?;
    let max_payload = max_block.saturating_sub(2).clamp(16, 4094);

    let mut seq_counter: u8 = 1;
    let mut written = 0usize;
    let mut blocks = 0usize;
    for chunk in image.chunks(max_payload) {
        uds.transfer_data(seq_counter, chunk)?;
        seq_counter = seq_counter.wrapping_add(1);
        written += chunk.len();
        blocks += 1;
        on_progress(TransferProgress {
            phase: "flashing".into(),
            bytes_done: written,
            total_bytes: image.len(),
            percent: (written as f64 * 100.0) / (image.len() as f64),
        });
    }

    uds.request_transfer_exit(&[])?;

    let verified = if verify_readback {
        let rb = read_rom_uds(&mut uds, address, image.len(), 128, |p| {
            on_progress(TransferProgress {
                phase: "verifying".into(),
                ..p
            });
        })?;
        rb.sha256 == image_sha256
    } else {
        false
    };

    Ok(FlashReport {
        dry_run: false,
        executed: true,
        address,
        size_bytes: image.len(),
        image_sha256,
        vbatt_mv,
        blocks_transferred: blocks,
        verified,
        warnings,
    })
}

/// Channel descriptor for Tactrix OpenPort 2.0 standalone microSD `logcfg.txt`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdLogParam {
    pub name: String,
    pub address_hex: String,
    pub bytes: u8,
    pub scaling_expr: Option<String>,
}

/// Generate a valid OpenPort 2.0 standalone microSD `logcfg.txt` configuration file.
pub fn generate_sd_logcfg(
    protocol_type: &str,
    baud: u32,
    tx_id_hex: Option<&str>,
    rx_id_hex: Option<&str>,
    params: &[SdLogParam],
) -> String {
    let mut out = String::new();
    out.push_str("; Generated by openport2 CLI — drop onto FAT32 microSD root as logcfg.txt\n");
    out.push_str(&format!("type={protocol_type}\n"));
    out.push_str(&format!("baud={baud}\n"));
    if let Some(tx) = tx_id_hex {
        out.push_str(&format!("calid={tx}\n"));
    }
    if let Some(rx) = rx_id_hex {
        out.push_str(&format!("; rx_id={rx}\n"));
    }
    out.push('\n');
    for p in params {
        out.push_str(&format!("paramname={}\n", p.name));
        out.push_str(&format!("paramid={}\n", p.address_hex));
        out.push_str(&format!("databits={}\n", u16::from(p.bytes) * 8));
        if let Some(ref expr) = p.scaling_expr {
            out.push_str(&format!("scalingrpn={expr}\n"));
        }
        out.push('\n');
    }
    out.push_str("; Start logging automatically when engine RPM > 0\n");
    out.push_str("conditionrpn=rpm,0,>\n");
    out.push_str("action=start\n");
    out
}
