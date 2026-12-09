use crate::types::{ProtocolId, RxFrame, RxStatus};
use serde::{Deserialize, Serialize};

/// Events emitted by the streaming OpenPort 2.0 wire parser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireEvent {
    /// `aro [<seq>]` — command succeeded.
    Ok { seq: Option<u16> },
    /// `are <err_code> [<seq>]` — command failed with J2534 error code.
    Error { code: u32, seq: Option<u16> },
    /// `ari ...` — firmware identification string.
    Identify { version: String, raw: String },
    /// `arr <pin> <mv> [<seq>]` — analog voltage reading in millivolts.
    AnalogRead {
        pin: u8,
        millivolts: u32,
        seq: Option<u16>,
    },
    /// `arg<proto> <param> <value> [<seq>]` — GET_CONFIG response.
    GetConfig {
        protocol: ProtocolId,
        param: u32,
        value: u32,
        seq: Option<u16>,
    },
    /// `arf<proto> <filter_id> [<seq>]` — filter installed.
    FilterInstalled {
        protocol: ProtocolId,
        filter_id: u32,
        seq: Option<u16>,
    },
    /// `ary ...` — fast-init response.
    FastInit {
        data: Vec<u8>,
        seq: Option<u16>,
    },
    /// Binary received CAN/ISO frame: `'a' 'r' <proto-digit> <len> <rx_status> <ts_be:4> <payload...>`.
    Frame(RxFrame),
    /// Unrecognized ASCII reply line (logged for diagnostics, does not break alignment).
    UnknownAscii(String),
}

/// Streaming byte-oriented parser that demultiplexes interleaved ASCII replies and
/// length-prefixed binary RX frames from OpenPort 2.0.
///
/// Framing guarantee:
/// - Records start with `'a' 'r'` (0x61, 0x72).
/// - If byte 2 is `'1'..='6'`, byte 3 is `len` and exactly `len` bytes follow
///   (consisting of `rx_status: u8`, `timestamp_us: u32 BE`, and `payload`).
///   Because binary records are consumed strictly by length, payload bytes containing
///   `0x61 0x72` (`"ar"`) or `\r\n` never corrupt framing once aligned.
/// - If byte 2 is an ASCII letter, the record extends to `\n` (trimming optional `\r`).
#[derive(Debug, Default)]
pub struct WireParser {
    buf: Vec<u8>,
}

impl WireParser {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
        }
    }

    /// Push newly received bytes from USB/serial and drain all complete events.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<WireEvent> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(ev) = self.try_parse_one() {
            events.push(ev);
        }
        events
    }

    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    fn try_parse_one(&mut self) -> Option<WireEvent> {
        // Resynchronize to the next `'a' 'r'` marker, discarding any leading whitespace/garbage.
        loop {
            if self.buf.len() < 2 {
                // Keep a single trailing 'a' in case 'r' arrives in the next USB chunk.
                if self.buf.len() == 1 && self.buf[0] != b'a' {
                    self.buf.clear();
                }
                return None;
            }
            if self.buf[0] == b'a' && self.buf[1] == b'r' {
                break;
            }
            // Drop up to next 'a'
            if let Some(pos) = self.buf[1..].iter().position(|&b| b == b'a') {
                self.buf.drain(..pos + 1);
            } else {
                self.buf.clear();
                return None;
            }
        }

        if self.buf.len() < 3 {
            return None;
        }

        let tag = self.buf[2];
        if (b'1'..=b'6').contains(&tag) {
            self.parse_binary_frame(tag)
        } else if tag.is_ascii_alphabetic() {
            self.parse_ascii_reply()
        } else {
            // Invalid byte after "ar"; advance past 'a' and resync.
            self.buf.drain(..1);
            self.try_parse_one()
        }
    }

    fn parse_binary_frame(&mut self, proto_digit: u8) -> Option<WireEvent> {
        // Need at least: 'a' 'r' <proto> <len>
        if self.buf.len() < 4 {
            return None;
        }
        let body_len = usize::from(self.buf[3]);
        let total_len = 4 + body_len;
        if self.buf.len() < total_len {
            return None;
        }

        let record: Vec<u8> = self.buf.drain(..total_len).collect();
        let proto = ProtocolId::from_ascii_digit(proto_digit)?;

        // Body is `<rx_status:1> <timestamp_us:4 BE> <payload...>`
        if body_len < 5 {
            // Short control/status binary record (e.g. tx-done without timestamp/payload).
            let rx_status = RxStatus(if body_len >= 1 { record[4] } else { 0 });
            let payload = if body_len > 1 {
                record[5..].to_vec()
            } else {
                Vec::new()
            };
            return Some(WireEvent::Frame(RxFrame {
                protocol: proto,
                rx_status,
                timestamp_us: 0,
                data: payload,
            }));
        }

        let rx_status = RxStatus(record[4]);
        let timestamp_us = u32::from_be_bytes([record[5], record[6], record[7], record[8]]);
        let data = record[9..].to_vec();

        Some(WireEvent::Frame(RxFrame {
            protocol: proto,
            rx_status,
            timestamp_us,
            data,
        }))
    }

    fn parse_ascii_reply(&mut self) -> Option<WireEvent> {
        let nl_pos = self.buf.iter().position(|&b| b == b'\n')?;
        let raw_line: Vec<u8> = self.buf.drain(..=nl_pos).collect();
        let line = String::from_utf8_lossy(&raw_line)
            .trim_end_matches(['\r', '\n'])
            .to_string();

        Some(Self::decode_ascii_line(&line))
    }

    fn decode_ascii_line(line: &str) -> WireEvent {
        // `ari main code version : 1.17.4877`
        if let Some(rest) = line.strip_prefix("ari") {
            let trimmed = rest.trim();
            let version = trimmed
                .split(':')
                .nth(1)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| trimmed.to_string());
            return WireEvent::Identify {
                version,
                raw: line.to_string(),
            };
        }

        // `aro [<seq>]`
        if let Some(rest) = line.strip_prefix("aro") {
            let seq = rest
                .split_whitespace()
                .last()
                .and_then(|s| s.parse::<u16>().ok());
            return WireEvent::Ok { seq };
        }

        // `are <err_code> [<seq>]`
        if let Some(rest) = line.strip_prefix("are") {
            let mut parts = rest.split_whitespace();
            let code = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0x07);
            let seq = parts.next().and_then(|s| s.parse::<u16>().ok());
            return WireEvent::Error { code, seq };
        }

        // `arr <pin> <mv> [<seq>]`
        if let Some(rest) = line.strip_prefix("arr") {
            let mut parts = rest.split_whitespace();
            if let (Some(pin), Some(mv)) = (
                parts.next().and_then(|s| s.parse::<u8>().ok()),
                parts.next().and_then(|s| s.parse::<u32>().ok()),
            ) {
                let seq = parts.next().and_then(|s| s.parse::<u16>().ok());
                return WireEvent::AnalogRead {
                    pin,
                    millivolts: mv,
                    seq,
                };
            }
        }

        // `arg<proto> <param> <value> [<seq>]`
        if let Some(rest) = line.strip_prefix("arg") {
            if let Some(first) = rest.as_bytes().first().copied() {
                if let Some(protocol) = ProtocolId::from_ascii_digit(first) {
                    let mut parts = rest[1..].split_whitespace();
                    if let (Some(param), Some(value)) = (
                        parts.next().and_then(|s| s.parse::<u32>().ok()),
                        parts.next().and_then(|s| s.parse::<u32>().ok()),
                    ) {
                        let seq = parts.next().and_then(|s| s.parse::<u16>().ok());
                        return WireEvent::GetConfig {
                            protocol,
                            param,
                            value,
                            seq,
                        };
                    }
                }
            }
        }

        // `arf<proto> <filter_id> [<seq>]`
        if let Some(rest) = line.strip_prefix("arf") {
            if let Some(first) = rest.as_bytes().first().copied() {
                if let Some(protocol) = ProtocolId::from_ascii_digit(first) {
                    let mut parts = rest[1..].split_whitespace();
                    if let Some(filter_id) = parts.next().and_then(|s| s.parse::<u32>().ok()) {
                        let seq = parts.next().and_then(|s| s.parse::<u16>().ok());
                        return WireEvent::FilterInstalled {
                            protocol,
                            filter_id,
                            seq,
                        };
                    }
                }
            }
        }

        // `ary [<hex_or_len>] [<seq>]`
        if let Some(rest) = line.strip_prefix("ary") {
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            let seq = tokens.last().and_then(|s| s.parse::<u16>().ok());
            let data = if tokens.len() >= 2 {
                hex::decode(tokens[0]).unwrap_or_default()
            } else {
                Vec::new()
            };
            return WireEvent::FastInit { data, seq };
        }

        WireEvent::UnknownAscii(line.to_string())
    }
}
