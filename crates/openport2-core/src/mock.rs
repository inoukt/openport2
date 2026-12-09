use crate::transport::Transport;
use crate::types::{ProtocolId, Result, RxStatus};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Virtual ECU profile preset for offline development, CI tests, and agent dry-runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockEcuProfile {
    /// Generic OBD-II + ISO 14229 UDS ECU on CAN `0x7E0`/`0x7E8`.
    GenericUds,
    /// Subaru WRX/STI simulator (SSM2 K-Line `0x80 0x10 0xF0` + CAN ISO-TP `0x7E0`/`0x7E8`).
    Subaru,
    /// Ford PCM/TCM/BCM UDS simulator (`0x7E0`, `0x7E1`, `0x726`).
    Ford,
}

/// In-process OpenPort 2.0 firmware + virtual ECU simulator implementing [`Transport`].
pub struct MockTransport {
    name: String,
    firmware_version: String,
    vbatt_mv: u32,
    profile: MockEcuProfile,
    rx_buf: VecDeque<u8>,
    tx_acc: Vec<u8>,
    pending_binary: Option<PendingBinary>,
    configs: HashMap<(u8, u32), u32>,
    next_filter_id: u32,
    start: Instant,
    /// Simulated 4 KiB ECU ROM for read/flash tests.
    pub rom: Vec<u8>,
    /// Active UDS session (0x01 default, 0x02 programming, 0x03 extended).
    uds_session: u8,
    /// Whether security access (0x27) has been unlocked.
    uds_unlocked: bool,
    /// Active download offset for UDS 0x34/0x36/0x37.
    download_offset: Option<usize>,
    /// Staged flash buffer committed on RequestTransferExit (0x37).
    staged_flash: Vec<u8>,
    /// Periodic CAN sniff frames injected for passive sniffing tests.
    ambient_can_frames: Vec<(u32, Vec<u8>)>,
    ambient_emitted: bool,
}

#[derive(Debug)]
struct PendingBinary {
    kind: PendingKind,
    proto: u8,
    seq: u16,
    expected_len: usize,
}

#[derive(Debug)]
enum PendingKind {
    Transmit,
    Filter,
    FastInit,
}

impl MockTransport {
    pub fn new(profile: MockEcuProfile) -> Self {
        let mut rom = vec![0u8; 4096];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = ((i * 31 + 0x5A) & 0xFF) as u8;
        }
        let name = match profile {
            MockEcuProfile::GenericUds => "mock:generic-uds".to_string(),
            MockEcuProfile::Subaru => "mock:subaru".to_string(),
            MockEcuProfile::Ford => "mock:ford".to_string(),
        };
        Self {
            name,
            firmware_version: "1.17.4877-mock".to_string(),
            vbatt_mv: 12_650,
            profile,
            rx_buf: VecDeque::new(),
            tx_acc: Vec::new(),
            pending_binary: None,
            configs: HashMap::new(),
            next_filter_id: 1,
            start: Instant::now(),
            rom,
            uds_session: 0x01,
            uds_unlocked: false,
            download_offset: None,
            staged_flash: Vec::new(),
            ambient_can_frames: vec![
                (0x0000_0140, vec![0x0B, 0xB8, 0x20, 0x00, 0x45, 0x00, 0x00, 0x01]),
                (0x0000_0360, vec![0x5A, 0x00, 0x12, 0x34, 0x00, 0x00, 0x00, 0x00]),
            ],
            ambient_emitted: false,
        }
    }

    pub fn with_vbatt_mv(mut self, mv: u32) -> Self {
        self.vbatt_mv = mv;
        self
    }

    fn push_ascii(&mut self, line: &str) {
        self.rx_buf.extend(line.as_bytes());
        if !line.ends_with('\n') {
            self.rx_buf.extend(b"\r\n");
        }
    }

    fn push_binary_frame(&mut self, proto: u8, rx_status: u8, payload: &[u8]) {
        let ts = self.start.elapsed().as_micros() as u32;
        let body_len = 1 + 4 + payload.len();
        if body_len > 255 {
            return;
        }
        self.rx_buf.push_back(b'a');
        self.rx_buf.push_back(b'r');
        self.rx_buf.push_back(b'0' + proto);
        self.rx_buf.push_back(body_len as u8);
        self.rx_buf.push_back(rx_status);
        for b in ts.to_be_bytes() {
            self.rx_buf.push_back(b);
        }
        self.rx_buf.extend(payload);
    }

    fn process_incoming(&mut self) {
        loop {
            if let Some(ref pending) = self.pending_binary {
                if self.tx_acc.len() < pending.expected_len {
                    return;
                }
                let payload: Vec<u8> = self.tx_acc.drain(..pending.expected_len).collect();
                let pending = self.pending_binary.take().unwrap();
                match pending.kind {
                    PendingKind::Filter => {
                        let fid = self.next_filter_id;
                        self.next_filter_id += 1;
                        self.push_ascii(&format!("arf{} {} {}", pending.proto, fid, pending.seq));
                        // If a passive CAN pass-all filter is added, queue sample ambient frames.
                        if pending.proto == ProtocolId::Can.as_u8() && !self.ambient_emitted {
                            self.ambient_emitted = true;
                            let samples = self.ambient_can_frames.clone();
                            for (id, data) in samples {
                                let mut full = Vec::with_capacity(4 + data.len());
                                full.extend_from_slice(&id.to_be_bytes());
                                full.extend_from_slice(&data);
                                self.push_binary_frame(pending.proto, RxStatus::NORMAL, &full);
                            }
                        }
                    }
                    PendingKind::Transmit => {
                        self.push_ascii(&format!("aro {}", pending.seq));
                        self.handle_ecu_transmit(pending.proto, &payload);
                    }
                    PendingKind::FastInit => {
                        // Return KWP2000 positive StartCommunication response (0xC1 0xEF 0x8F)
                        self.push_ascii(&format!("ary c1ef8f {}", pending.seq));
                    }
                }
                continue;
            }

            let Some(nl_pos) = self.tx_acc.iter().position(|&b| b == b'\n') else {
                return;
            };
            let raw: Vec<u8> = self.tx_acc.drain(..=nl_pos).collect();
            let line = String::from_utf8_lossy(&raw)
                .trim_end_matches(['\r', '\n'])
                .to_string();
            self.handle_ascii_command(&line);
        }
    }

    fn handle_ascii_command(&mut self, line: &str) {
        if line == "ati" {
            self.push_ascii(&format!("ari main code version : {}", self.firmware_version));
            return;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.is_empty() {
            return;
        }
        let head = tokens[0];
        let seq: u16 = tokens.last().and_then(|s| s.parse().ok()).unwrap_or(0);

        if head == "ata" || head == "atz" {
            self.uds_session = 0x01;
            self.uds_unlocked = false;
            self.download_offset = None;
            self.push_ascii(&format!("aro {seq}"));
            return;
        }

        if head == "atr" && tokens.len() >= 2 {
            let pin: u8 = tokens[1].parse().unwrap_or(16);
            let mv = if pin == 16 { self.vbatt_mv } else { 0 };
            self.push_ascii(&format!("arr {pin} {mv} {seq}"));
            return;
        }

        if head == "atp" && tokens.len() >= 3 {
            self.push_ascii(&format!("aro {seq}"));
            return;
        }

        if let Some(proto_s) = head.strip_prefix("ato") {
            let proto: u8 = proto_s.parse().unwrap_or(0);
            if let Some(baud) = tokens.get(2).and_then(|s| s.parse::<u32>().ok()) {
                self.configs.insert((proto, 0x01), baud);
            }
            self.push_ascii(&format!("aro {seq}"));
            return;
        }

        if head.starts_with("atc") || head.starts_with("atd") {
            self.push_ascii(&format!("aro {seq}"));
            return;
        }

        if let Some(proto_s) = head.strip_prefix("atg") {
            let proto: u8 = proto_s.parse().unwrap_or(0);
            let param: u32 = tokens.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            let val = self.configs.get(&(proto, param)).copied().unwrap_or(0);
            self.push_ascii(&format!("arg{proto} {param} {val} {seq}"));
            return;
        }

        if let Some(proto_s) = head.strip_prefix("ats") {
            let proto: u8 = proto_s.parse().unwrap_or(0);
            let param: u32 = tokens.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            let val: u32 = tokens.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
            self.configs.insert((proto, param), val);
            self.push_ascii(&format!("aro {seq}"));
            return;
        }

        if let Some(proto_s) = head.strip_prefix("atf") {
            let proto: u8 = proto_s.parse().unwrap_or(0);
            let mask_len: usize = tokens.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
            let pat_len: usize = tokens.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
            let fc_len: usize = if tokens.len() >= 6 {
                tokens.get(4).and_then(|s| s.parse().ok()).unwrap_or(0)
            } else {
                0
            };
            self.pending_binary = Some(PendingBinary {
                kind: PendingKind::Filter,
                proto,
                seq,
                expected_len: mask_len + pat_len + fc_len,
            });
            return;
        }

        if let Some(proto_s) = head.strip_prefix("att") {
            let proto: u8 = proto_s.parse().unwrap_or(0);
            let data_len: usize = tokens.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            self.pending_binary = Some(PendingBinary {
                kind: PendingKind::Transmit,
                proto,
                seq,
                expected_len: data_len,
            });
            return;
        }

        if let Some(proto_s) = head.strip_prefix("aty") {
            let proto: u8 = proto_s.parse().unwrap_or(0);
            let data_len: usize = tokens.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
            self.pending_binary = Some(PendingBinary {
                kind: PendingKind::FastInit,
                proto,
                seq,
                expected_len: data_len,
            });
            return;
        }

        self.push_ascii(&format!("are 1 {seq}"));
    }

    fn handle_ecu_transmit(&mut self, proto: u8, payload: &[u8]) {
        if proto == ProtocolId::Iso9141.as_u8() || proto == ProtocolId::Iso14230.as_u8() {
            self.handle_kline_ssm2(proto, payload);
            return;
        }
        if payload.len() < 5 {
            return;
        }
        let tx_id = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
        let pdu = &payload[4..];
        let rx_id = match tx_id {
            0x7DF | 0x7E0 => 0x7E8,
            0x7E1 => 0x7E9,
            0x726 => 0x72E,
            0x760 => 0x768,
            0x720 => 0x728,
            other => other + 8,
        };

        // For Ford module scan, only PCM (7E0), TCM (7E1), BCM (726) answer.
        if self.profile == MockEcuProfile::Ford
            && !matches!(tx_id, 0x7DF | 0x7E0 | 0x7E1 | 0x726)
        {
            return;
        }

        if let Some(resp_pdu) = self.handle_obd_or_uds(tx_id, pdu) {
            let mut full = Vec::with_capacity(4 + resp_pdu.len());
            full.extend_from_slice(&rx_id.to_be_bytes());
            full.extend_from_slice(&resp_pdu);
            self.push_binary_frame(proto, RxStatus::NORMAL, &full);
        }
    }

    fn handle_kline_ssm2(&mut self, proto: u8, payload: &[u8]) {
        // SSM2 frame: 0x80 <dst> <src> <len> <cmd> <data...> <checksum>
        if payload.len() < 6 || payload[0] != 0x80 {
            return;
        }
        let dst = payload[1];
        let src = payload[2];
        let cmd = payload[4];
        let body = match cmd {
            // 0xBF = ECU Init -> 0xFF + 3-byte SSM ID + 5-byte ROM ID + capability bytes
            0xBF => {
                let mut b = vec![0xFF, 0x2F, 0x12, 0x78, 0x52, 0x22, 0x1A, 0x40, 0x07];
                b.extend_from_slice(&[0xFF; 8]);
                b
            }
            // 0xA8 = Read Address (padding byte + N * 3-byte addresses) -> 0xE8 + N bytes
            0xA8 => {
                let mut b = vec![0xE8];
                let addr_bytes = &payload[6..payload.len() - 1];
                for chunk in addr_bytes.chunks(3) {
                    if chunk.len() == 3 {
                        let addr = ((chunk[0] as usize) << 16)
                            | ((chunk[1] as usize) << 8)
                            | (chunk[2] as usize);
                        let val = match addr {
                            0x000008 => 0x5A, // Coolant temp (~50C)
                            0x00000E => 0x0B, // RPM MSB (~750 RPM)
                            0x00000F => 0xB8, // RPM LSB
                            0x00000D => 0x64, // Manifold pressure
                            0x000015 => 0x10, // Throttle
                            _ => self.rom[addr % self.rom.len()],
                        };
                        b.push(val);
                    }
                }
                b
            }
            // 0xA0 = Read Block: pad, addr(3), len_minus_1 -> 0xE0 + data
            0xA0 if payload.len() >= 10 => {
                let addr = ((payload[6] as usize) << 16)
                    | ((payload[7] as usize) << 8)
                    | (payload[8] as usize);
                let count = (payload[9] as usize) + 1;
                let mut b = Vec::with_capacity(1 + count);
                b.push(0xE0);
                for i in 0..count {
                    b.push(self.rom[(addr + i) % self.rom.len()]);
                }
                b
            }
            _ => return,
        };

        let mut frame = Vec::with_capacity(5 + body.len());
        frame.push(0x80);
        frame.push(src);
        frame.push(dst);
        frame.push(body.len() as u8);
        frame.extend_from_slice(&body);
        let csum: u8 = frame.iter().fold(0u8, |acc, &x| acc.wrapping_add(x));
        frame.push(csum);
        self.push_binary_frame(proto, RxStatus::NORMAL, &frame);
    }

    fn handle_obd_or_uds(&mut self, tx_id: u32, pdu: &[u8]) -> Option<Vec<u8>> {
        let sid = *pdu.first()?;
        match sid {
            // OBD-II Mode 01: Live data
            0x01 if pdu.len() >= 2 => {
                let pid = pdu[1];
                match pid {
                    0x00 => Some(vec![0x41, 0x00, 0xBE, 0x3F, 0xA8, 0x13]),
                    0x05 => Some(vec![0x41, 0x05, 0x80]), // 88 C coolant
                    0x0C => Some(vec![0x41, 0x0C, 0x0C, 0x80]), // 800 RPM
                    0x0D => Some(vec![0x41, 0x0D, 0x00]), // 0 km/h
                    0x11 => Some(vec![0x41, 0x11, 0x24]), // ~14% throttle
                    0x42 => Some(vec![0x41, 0x42, 0x31, 0x6A]), // 12.65V
                    _ => Some(vec![0x7F, 0x01, 0x12]),
                }
            }
            // OBD-II Mode 03: Stored DTCs (P0171, P0300)
            0x03 => Some(vec![0x43, 0x02, 0x01, 0x71, 0x03, 0x00]),
            // OBD-II Mode 04: Clear DTCs
            0x04 => Some(vec![0x44]),
            // OBD-II Mode 09: Vehicle info (0x02 VIN, 0x04 CALID)
            0x09 if pdu.len() >= 2 => match pdu[1] {
                0x02 => {
                    let vin = match self.profile {
                        MockEcuProfile::Subaru => b"JF1VA2Y60M9801234",
                        MockEcuProfile::Ford => b"1FA6P8CF5M5101234",
                        MockEcuProfile::GenericUds => b"1HGCM82633A004352",
                    };
                    let mut out = vec![0x49, 0x02, 0x01];
                    out.extend_from_slice(vin);
                    Some(out)
                }
                0x04 => {
                    let cal = match self.profile {
                        MockEcuProfile::Subaru => b"AE5I910V\0\0\0\0\0\0\0\0",
                        MockEcuProfile::Ford => b"ML3A-14C204-BDA\0",
                        MockEcuProfile::GenericUds => b"MOCK-CAL-0001\0\0\0",
                    };
                    let mut out = vec![0x49, 0x04, 0x01];
                    out.extend_from_slice(cal);
                    Some(out)
                }
                _ => Some(vec![0x7F, 0x09, 0x12]),
            },
            // UDS 0x10: DiagnosticSessionControl
            0x10 if pdu.len() >= 2 => {
                self.uds_session = pdu[1];
                Some(vec![0x50, pdu[1], 0x00, 0x32, 0x01, 0xF4])
            }
            // UDS 0x11: ECUReset
            0x11 if pdu.len() >= 2 => {
                self.uds_session = 0x01;
                self.uds_unlocked = false;
                Some(vec![0x51, pdu[1]])
            }
            // UDS 0x14: ClearDiagnosticInformation
            0x14 => Some(vec![0x54]),
            // UDS 0x19: ReadDTCInformation (sub 0x02 reportDTCByStatusMask)
            0x19 if pdu.len() >= 2 && pdu[1] == 0x02 => {
                Some(vec![0x59, 0x02, 0xFF, 0x01, 0x71, 0x00, 0x2F, 0x04, 0x20, 0x00, 0x24])
            }
            // UDS 0x22: ReadDataByIdentifier
            0x22 if pdu.len() >= 3 => {
                let did = u16::from_be_bytes([pdu[1], pdu[2]]);
                let val: Vec<u8> = match did {
                    0xF190 => match self.profile {
                        MockEcuProfile::Subaru => b"JF1VA2Y60M9801234".to_vec(),
                        MockEcuProfile::Ford => b"1FA6P8CF5M5101234".to_vec(),
                        MockEcuProfile::GenericUds => b"1HGCM82633A004352".to_vec(),
                    },
                    0xF188 => match (self.profile, tx_id) {
                        (MockEcuProfile::Ford, 0x7E1) => b"ML3P-7J104-AA".to_vec(),
                        (MockEcuProfile::Ford, 0x726) => b"MU5T-14C184-BC".to_vec(),
                        (MockEcuProfile::Ford, _) => b"ML3A-14C204-BDA".to_vec(),
                        (MockEcuProfile::Subaru, _) => b"AE5I910V".to_vec(),
                        _ => b"GENERIC-CAL-1.0".to_vec(),
                    },
                    0xF113 => match (self.profile, tx_id) {
                        (MockEcuProfile::Ford, 0x7E1) => b"ML3P-7Z369-AA".to_vec(),
                        (MockEcuProfile::Ford, 0x726) => b"MU5T-14B476-BA".to_vec(),
                        (MockEcuProfile::Ford, _) => b"ML3A-12A650-BA".to_vec(),
                        (MockEcuProfile::Subaru, _) => b"22765AK120".to_vec(),
                        _ => b"MOCK-HW-001".to_vec(),
                    },
                    0xF124 => b"CVN-9A7C4410".to_vec(),
                    0xF187 => b"OP2-MOCK-ECU".to_vec(),
                    _ => return Some(vec![0x7F, 0x22, 0x31]), // requestOutOfRange
                };
                let mut out = vec![0x62, pdu[1], pdu[2]];
                out.extend_from_slice(&val);
                Some(out)
            }
            // UDS 0x23: ReadMemoryByAddress (format 0x14 => 4-byte addr, 1-byte len; or 0x24 => 4-byte addr, 2-byte len)
            0x23 if pdu.len() >= 7 => {
                let fmt = pdu[1];
                let addr_len = (fmt & 0x0F) as usize;
                let size_len = ((fmt >> 4) & 0x0F) as usize;
                if addr_len != 4 || !(1..=2).contains(&size_len) || pdu.len() < 2 + addr_len + size_len {
                    return Some(vec![0x7F, 0x23, 0x13]);
                }
                let addr = u32::from_be_bytes([pdu[2], pdu[3], pdu[4], pdu[5]]) as usize;
                let size = if size_len == 1 {
                    pdu[6] as usize
                } else {
                    u16::from_be_bytes([pdu[6], pdu[7]]) as usize
                };
                if addr + size > self.rom.len() {
                    return Some(vec![0x7F, 0x23, 0x31]);
                }
                let mut out = Vec::with_capacity(1 + size);
                out.push(0x63);
                out.extend_from_slice(&self.rom[addr..addr + size]);
                Some(out)
            }
            // UDS 0x27: SecurityAccess (odd = requestSeed, even = sendKey where key = seed ^ 0xA55A5AA5)
            0x27 if pdu.len() >= 2 => {
                let sub = pdu[1];
                if sub % 2 == 1 {
                    Some(vec![0x67, sub, 0x12, 0x34, 0x56, 0x78])
                } else if pdu.len() >= 6 {
                    let expected = [0x12 ^ 0xA5, 0x34 ^ 0x5A, 0x56 ^ 0x5A, 0x78 ^ 0xA5];
                    if pdu[2..6] == expected {
                        self.uds_unlocked = true;
                        Some(vec![0x67, sub])
                    } else {
                        Some(vec![0x7F, 0x27, 0x35]) // invalidKey
                    }
                } else {
                    Some(vec![0x7F, 0x27, 0x13])
                }
            }
            // UDS 0x31: RoutineControl
            0x31 if pdu.len() >= 4 => Some(vec![0x71, pdu[1], pdu[2], pdu[3], 0x00]),
            // UDS 0x34: RequestDownload
            0x34 if pdu.len() >= 10 => {
                if !self.uds_unlocked {
                    return Some(vec![0x7F, 0x34, 0x33]); // securityAccessDenied
                }
                let addr = u32::from_be_bytes([pdu[3], pdu[4], pdu[5], pdu[6]]) as usize;
                self.download_offset = Some(addr);
                self.staged_flash.clear();
                // Max block length = 0x0102 (258 bytes => 256 payload + 2 header)
                Some(vec![0x74, 0x20, 0x01, 0x02])
            }
            // UDS 0x36: TransferData
            0x36 if pdu.len() >= 2 => {
                if self.download_offset.is_none() {
                    return Some(vec![0x7F, 0x36, 0x24]); // requestSequenceError
                }
                self.staged_flash.extend_from_slice(&pdu[2..]);
                Some(vec![0x76, pdu[1]])
            }
            // UDS 0x37: RequestTransferExit
            0x37 => {
                if let Some(off) = self.download_offset.take() {
                    let end = (off + self.staged_flash.len()).min(self.rom.len());
                    let count = end.saturating_sub(off);
                    self.rom[off..off + count].copy_from_slice(&self.staged_flash[..count]);
                    self.staged_flash.clear();
                    Some(vec![0x77])
                } else {
                    Some(vec![0x7F, 0x37, 0x24])
                }
            }
            // UDS 0x3E: TesterPresent
            0x3E if pdu.len() >= 2 => {
                if (pdu[1] & 0x80) != 0 {
                    None // suppressPositiveResponse
                } else {
                    Some(vec![0x7E, 0x00])
                }
            }
            _ => Some(vec![0x7F, sid, 0x11]), // serviceNotSupported
        }
    }
}

impl Transport for MockTransport {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> &str {
        "mock"
    }

    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.tx_acc.extend_from_slice(data);
        self.process_incoming();
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> Result<usize> {
        let mut count = 0;
        while count < buf.len() {
            if let Some(b) = self.rx_buf.pop_front() {
                buf[count] = b;
                count += 1;
            } else {
                break;
            }
        }
        Ok(count)
    }
}
