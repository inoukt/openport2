use openport2_core::{OpenPort2, OpenPortError, ProtocolId, Result, TxFlags};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Standard ISO 14229-1 UDS Negative Response Code (NRC) human-readable decoder.
pub fn decode_nrc(nrc: u8) -> &'static str {
    match nrc {
        0x10 => "generalReject",
        0x11 => "serviceNotSupported",
        0x12 => "subFunctionNotSupported",
        0x13 => "incorrectMessageLengthOrInvalidFormat",
        0x14 => "responseTooLong",
        0x21 => "busyRepeatRequest",
        0x22 => "conditionsNotCorrect",
        0x24 => "requestSequenceError",
        0x25 => "noResponseFromSubnetComponent",
        0x26 => "failurePreventsExecutionOfRequestedAction",
        0x31 => "requestOutOfRange",
        0x33 => "securityAccessDenied",
        0x35 => "invalidKey",
        0x36 => "exceedNumberOfAttempts",
        0x37 => "requiredTimeDelayNotExpired",
        0x70 => "uploadDownloadNotAccepted",
        0x71 => "transferDataSuspended",
        0x72 => "generalProgrammingFailure",
        0x73 => "wrongBlockSequenceCounter",
        0x78 => "requestCorrectlyReceivedResponsePending",
        0x7E => "subFunctionNotSupportedInActiveSession",
        0x7F => "serviceNotSupportedInActiveSession",
        _ => "unknownNRC",
    }
}

/// Pluggable OEM/vehicle seed-to-key algorithm for UDS SecurityAccess (`0x27`).
pub trait SeedKeyProvider: Send + Sync {
    fn name(&self) -> &str;
    fn compute_key(&self, level: u8, seed: &[u8]) -> Result<Vec<u8>>;
}

/// Built-in XOR seed-key provider matching the `MockTransport` virtual ECU (`seed ^ 0xA55A5AA5`).
pub struct MockXorSeedKey;

impl SeedKeyProvider for MockXorSeedKey {
    fn name(&self) -> &str {
        "mock-xor-a55a5aa5"
    }

    fn compute_key(&self, _level: u8, seed: &[u8]) -> Result<Vec<u8>> {
        if seed.len() != 4 {
            return Err(OpenPortError::InvalidArgument(format!(
                "expected 4-byte seed, got {} bytes",
                seed.len()
            )));
        }
        Ok(vec![
            seed[0] ^ 0xA5,
            seed[1] ^ 0x5A,
            seed[2] ^ 0x5A,
            seed[3] ^ 0xA5,
        ])
    }
}

/// Decoded UDS DTC entry from `0x19 0x02` (reportDTCByStatusMask).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UdsDtc {
    pub code: String,
    pub raw_hex: String,
    pub status_mask: u8,
}

/// ISO 15765-2 / ISO 14229-1 UDS client layered cleanly over an [`OpenPort2`] ISO15765 channel.
pub struct UdsClient<'a> {
    dev: &'a mut OpenPort2,
    channel_id: u32,
    owns_channel: bool,
    tx_id: u32,
    rx_id: u32,
    extended_29bit: bool,
    timeout: Duration,
}

impl<'a> UdsClient<'a> {
    /// Open a dedicated ISO 15765 channel with hardware flow-control filter for `(tx_id, rx_id)`.
    pub fn connect(
        dev: &'a mut OpenPort2,
        baud: u32,
        tx_id: u32,
        rx_id: u32,
        extended_29bit: bool,
    ) -> Result<Self> {
        let flags = if extended_29bit {
            openport2_core::ConnectFlags::CAN_29BIT_ID
        } else {
            0
        };
        let channel_id = dev.open_channel(ProtocolId::Iso15765, flags, baud)?;
        dev.add_isotp_flow_control_filter(channel_id, tx_id, rx_id, extended_29bit)?;
        Ok(Self {
            dev,
            channel_id,
            owns_channel: true,
            tx_id,
            rx_id,
            extended_29bit,
            timeout: Duration::from_millis(2000),
        })
    }

    /// Reuse an already-open ISO 15765 channel without closing it on drop.
    pub fn on_channel(
        dev: &'a mut OpenPort2,
        channel_id: u32,
        tx_id: u32,
        rx_id: u32,
        extended_29bit: bool,
    ) -> Self {
        Self {
            dev,
            channel_id,
            owns_channel: false,
            tx_id,
            rx_id,
            extended_29bit,
            timeout: Duration::from_millis(2000),
        }
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    pub fn channel_id(&self) -> u32 {
        self.channel_id
    }

    pub fn device(&mut self) -> &mut OpenPort2 {
        self.dev
    }

    /// Send a raw UDS request PDU and wait for the matching response, automatically
    /// handling NRC `0x78` (`requestCorrectlyReceivedResponsePending`).
    pub fn request(&mut self, pdu: &[u8]) -> Result<Vec<u8>> {
        if pdu.is_empty() {
            return Err(OpenPortError::InvalidArgument("empty UDS PDU".into()));
        }
        let sid = pdu[0];
        let mut wire_msg = Vec::with_capacity(4 + pdu.len());
        wire_msg.extend_from_slice(&self.tx_id.to_be_bytes());
        wire_msg.extend_from_slice(pdu);

        let mut tx_flags = TxFlags::ISO15765_FRAME_PAD;
        if self.extended_29bit {
            tx_flags |= TxFlags::CAN_29BIT_ID;
        }
        self.dev
            .send(self.channel_id, tx_flags, self.timeout.as_millis() as u32, &wire_msg)?;

        let mut deadline = Instant::now() + self.timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(OpenPortError::Timeout(self.timeout.as_millis() as u64));
            }
            let remaining = deadline.saturating_duration_since(now);
            let Some(frame) = self.dev.recv(self.channel_id, remaining, false)? else {
                return Err(OpenPortError::Timeout(self.timeout.as_millis() as u64));
            };
            let Some((id, resp)) = frame.split_can_id() else {
                continue;
            };
            if id != self.rx_id || resp.is_empty() {
                continue;
            }
            if resp[0] == 0x7F && resp.len() >= 3 && resp[1] == sid {
                let nrc = resp[2];
                if nrc == 0x78 {
                    // ECU requested more time (P2* extended timeout)
                    deadline = Instant::now() + Duration::from_secs(5);
                    continue;
                }
                return Err(OpenPortError::Protocol(format!(
                    "UDS negative response to SID 0x{sid:02X}: NRC 0x{nrc:02X} ({})",
                    decode_nrc(nrc)
                )));
            }
            if resp[0] == sid.wrapping_add(0x40) {
                return Ok(resp.to_vec());
            }
        }
    }

    /// `0x10` DiagnosticSessionControl (`0x01` default, `0x02` programming, `0x03` extended).
    pub fn diagnostic_session_control(&mut self, session: u8) -> Result<Vec<u8>> {
        self.request(&[0x10, session])
    }

    /// `0x11` ECUReset (`0x01` hardReset, `0x02` keyOffOnReset, `0x03` softReset).
    pub fn ecu_reset(&mut self, reset_type: u8) -> Result<Vec<u8>> {
        self.request(&[0x11, reset_type])
    }

    /// `0x14` ClearDiagnosticInformation (default `0xFFFFFF` = all groups).
    pub fn clear_dtcs(&mut self, group: u32) -> Result<()> {
        let bytes = group.to_be_bytes();
        self.request(&[0x14, bytes[1], bytes[2], bytes[3]])?;
        Ok(())
    }

    /// `0x19 0x02` ReadDTCInformation (reportDTCByStatusMask).
    pub fn read_dtcs(&mut self, status_mask: u8) -> Result<Vec<UdsDtc>> {
        let resp = self.request(&[0x19, 0x02, status_mask])?;
        let mut dtcs = Vec::new();
        if resp.len() > 3 {
            for chunk in resp[3..].as_chunks::<4>().0 {
                let code = decode_j2012_dtc(chunk[0], chunk[1]);
                dtcs.push(UdsDtc {
                    code,
                    raw_hex: hex::encode(&chunk[..3]),
                    status_mask: chunk[3],
                });
            }
        }
        Ok(dtcs)
    }

    /// `0x22` ReadDataByIdentifier.
    pub fn read_did(&mut self, did: u16) -> Result<Vec<u8>> {
        let b = did.to_be_bytes();
        let resp = self.request(&[0x22, b[0], b[1]])?;
        if resp.len() < 3 {
            return Err(OpenPortError::Protocol("short 0x62 ReadDID response".into()));
        }
        Ok(resp[3..].to_vec())
    }

    /// `0x23` ReadMemoryByAddress (4-byte address, 2-byte length).
    pub fn read_memory(&mut self, address: u32, length: u16) -> Result<Vec<u8>> {
        let mut req = Vec::with_capacity(8);
        req.push(0x23);
        req.push(0x24); // size_len=2, addr_len=4
        req.extend_from_slice(&address.to_be_bytes());
        req.extend_from_slice(&length.to_be_bytes());
        let resp = self.request(&req)?;
        Ok(resp[1..].to_vec())
    }

    /// `0x27` RequestSeed (odd sub-function).
    pub fn security_request_seed(&mut self, level: u8) -> Result<Vec<u8>> {
        let resp = self.request(&[0x27, level])?;
        Ok(resp[2..].to_vec())
    }

    /// `0x27` SendKey (even sub-function = `level + 1`).
    pub fn security_send_key(&mut self, level: u8, key: &[u8]) -> Result<()> {
        let mut req = Vec::with_capacity(2 + key.len());
        req.push(0x27);
        req.push(level.wrapping_add(1));
        req.extend_from_slice(key);
        self.request(&req)?;
        Ok(())
    }

    /// Perform full `0x27` seed/key unlock using a [`SeedKeyProvider`].
    pub fn security_unlock(&mut self, level: u8, provider: &dyn SeedKeyProvider) -> Result<bool> {
        let seed = self.security_request_seed(level)?;
        if seed.iter().all(|&b| b == 0) {
            return Ok(true); // Already unlocked
        }
        let key = provider.compute_key(level, &seed)?;
        self.security_send_key(level, &key)?;
        Ok(true)
    }

    /// `0x31` RoutineControl (`sub`: `0x01` start, `0x02` stop, `0x03` requestResults).
    pub fn routine_control(&mut self, sub: u8, routine_id: u16, data: &[u8]) -> Result<Vec<u8>> {
        let id = routine_id.to_be_bytes();
        let mut req = Vec::with_capacity(4 + data.len());
        req.extend_from_slice(&[0x31, sub, id[0], id[1]]);
        req.extend_from_slice(data);
        let resp = self.request(&req)?;
        Ok(resp[4..].to_vec())
    }

    /// `0x34` RequestDownload (4-byte address, 4-byte size) -> returns max block length.
    pub fn request_download(&mut self, address: u32, size: u32, data_format: u8) -> Result<usize> {
        let mut req = Vec::with_capacity(11);
        req.push(0x34);
        req.push(data_format);
        req.push(0x44); // 4-byte size, 4-byte address
        req.extend_from_slice(&address.to_be_bytes());
        req.extend_from_slice(&size.to_be_bytes());
        let resp = self.request(&req)?;
        if resp.len() < 3 {
            return Err(OpenPortError::Protocol("short 0x74 RequestDownload response".into()));
        }
        let len_bytes = ((resp[1] >> 4) & 0x0F) as usize;
        if len_bytes == 0 || resp.len() < 2 + len_bytes {
            return Ok(256);
        }
        let mut max_len = 0usize;
        for &b in &resp[2..2 + len_bytes] {
            max_len = (max_len << 8) | (b as usize);
        }
        Ok(max_len.max(16))
    }

    /// `0x36` TransferData.
    pub fn transfer_data(&mut self, block_seq: u8, payload: &[u8]) -> Result<Vec<u8>> {
        let mut req = Vec::with_capacity(2 + payload.len());
        req.push(0x36);
        req.push(block_seq);
        req.extend_from_slice(payload);
        self.request(&req)
    }

    /// `0x37` RequestTransferExit.
    pub fn request_transfer_exit(&mut self, params: &[u8]) -> Result<Vec<u8>> {
        let mut req = Vec::with_capacity(1 + params.len());
        req.push(0x37);
        req.extend_from_slice(params);
        self.request(&req)
    }

    /// `0x3E` TesterPresent.
    pub fn tester_present(&mut self, suppress_response: bool) -> Result<()> {
        if suppress_response {
            let mut wire_msg = Vec::with_capacity(6);
            wire_msg.extend_from_slice(&self.tx_id.to_be_bytes());
            wire_msg.extend_from_slice(&[0x3E, 0x80]);
            let mut tx_flags = TxFlags::ISO15765_FRAME_PAD;
            if self.extended_29bit {
                tx_flags |= TxFlags::CAN_29BIT_ID;
            }
            self.dev.send(self.channel_id, tx_flags, 500, &wire_msg)
        } else {
            self.request(&[0x3E, 0x00])?;
            Ok(())
        }
    }
}

impl Drop for UdsClient<'_> {
    fn drop(&mut self) {
        if self.owns_channel {
            let _ = self.dev.close_channel(self.channel_id);
        }
    }
}

/// Decode a standard 2-byte SAE J2012 DTC (e.g. `0x01 0x71` -> `P0171`).
pub fn decode_j2012_dtc(b0: u8, b1: u8) -> String {
    let prefix = match (b0 >> 6) & 0x03 {
        0 => 'P',
        1 => 'C',
        2 => 'B',
        _ => 'U',
    };
    let d1 = (b0 >> 4) & 0x03;
    let d2 = b0 & 0x0F;
    let d3 = (b1 >> 4) & 0x0F;
    let d4 = b1 & 0x0F;
    format!("{prefix}{d1:X}{d2:X}{d3:X}{d4:X}")
}
