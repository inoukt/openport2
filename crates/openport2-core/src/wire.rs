use crate::safety::validate_wire_command;
use crate::types::{ConfigParam, FilterType, ObdPin, ProtocolId, Result, VoltageSpec};

/// Wrapping command sequence number generator (`1..=0xFFFF`) matching `op20pt32.dll`.
#[derive(Debug, Clone)]
pub struct SeqCounter {
    next: u16,
}

impl Default for SeqCounter {
    fn default() -> Self {
        Self { next: 1 }
    }
}

impl SeqCounter {
    pub fn next_seq(&mut self) -> u16 {
        let current = self.next;
        self.next = if current == u16::MAX { 1 } else { current + 1 };
        current
    }
}

/// Encodes Tactrix OpenPort 2.0 direct wire protocol commands.
///
/// Format templates match the verified OpenPort 2.0 firmware (`1.17.4877`) and
/// `op20pt32.dll` wire semantics:
/// - `ato` passes `flags` BEFORE `baud`.
/// - `att` converts J2534 timeout (ms) to microseconds (`timeout_ms * 1000`), using
///   the 3-arg form when timeout is 0.
/// - Every command (except `ati`) carries a sequence number (`1..=0xFFFF`) echoed in replies.
pub struct WireEncoder;

impl WireEncoder {
    /// Identify firmware (`ati` -> `ari main code version : X.Y.Z`).
    pub fn identify() -> Vec<u8> {
        b"ati\r\n".to_vec()
    }

    /// Close all open channels (`ata <seq>`).
    pub fn close_all(seq: u16) -> Vec<u8> {
        format!("ata {seq}\r\n").into_bytes()
    }

    /// Reset device state (`atz <seq>`).
    pub fn reset(seq: u16) -> Vec<u8> {
        format!("atz {seq}\r\n").into_bytes()
    }

    /// Open a protocol channel (`ato<proto> <flags> <baud> <chan> <seq>`).
    ///
    /// Note: `flags` MUST precede `baud` (matches J2534 `PassThruConnect` and firmware).
    pub fn open_channel(
        proto: ProtocolId,
        flags: u32,
        baud: u32,
        chan_hint: u32,
        seq: u16,
    ) -> Vec<u8> {
        format!("ato{} {flags} {baud} {chan_hint} {seq}\r\n", proto.as_u8()).into_bytes()
    }

    /// Close a protocol channel (`atc<proto> <seq>`).
    pub fn close_channel(proto: ProtocolId, seq: u16) -> Vec<u8> {
        format!("atc{} {seq}\r\n", proto.as_u8()).into_bytes()
    }

    /// Transmit a message on `proto`:
    /// - If `timeout_ms > 0`: `att<proto> <len> <tx_flags> <timeout_us> <seq>\r\n<payload>`
    /// - If `timeout_ms == 0`: `att<proto> <len> <tx_flags> <seq>\r\n<payload>`
    pub fn transmit(
        proto: ProtocolId,
        tx_flags: u32,
        timeout_ms: u32,
        payload: &[u8],
        seq: u16,
    ) -> Vec<u8> {
        let header = if timeout_ms == 0 {
            format!("att{} {} {tx_flags} {seq}\r\n", proto.as_u8(), payload.len())
        } else {
            let timeout_us = u64::from(timeout_ms).saturating_mul(1_000);
            format!(
                "att{} {} {tx_flags} {timeout_us} {seq}\r\n",
                proto.as_u8(),
                payload.len()
            )
        };
        let mut out = Vec::with_capacity(header.len() + payload.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// Install a pass, block, or flow-control filter:
    /// - Pass/Block: `atf<proto> <type> <mask_len> <pattern_len> <seq>\r\n<mask><pattern>`
    /// - FlowControl: `atf<proto> 3 <mask_len> <pattern_len> <fc_len> <seq>\r\n<mask><pattern><fc>`
    pub fn add_filter(
        proto: ProtocolId,
        filter_type: FilterType,
        mask: &[u8],
        pattern: &[u8],
        flow_control: Option<&[u8]>,
        seq: u16,
    ) -> Vec<u8> {
        let header = match flow_control {
            Some(fc) => format!(
                "atf{} {} {} {} {} {seq}\r\n",
                proto.as_u8(),
                filter_type.as_u32(),
                mask.len(),
                pattern.len(),
                fc.len()
            ),
            None => format!(
                "atf{} {} {} {} {seq}\r\n",
                proto.as_u8(),
                filter_type.as_u32(),
                mask.len(),
                pattern.len()
            ),
        };
        let extra = flow_control.map_or(0, |f| f.len());
        let mut out = Vec::with_capacity(header.len() + mask.len() + pattern.len() + extra);
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(mask);
        out.extend_from_slice(pattern);
        if let Some(fc) = flow_control {
            out.extend_from_slice(fc);
        }
        out
    }

    /// Stop/remove a previously installed filter (`atd<proto> <filter_id> <seq>`).
    pub fn remove_filter(proto: ProtocolId, filter_id: u32, seq: u16) -> Vec<u8> {
        format!("atd{} {filter_id} {seq}\r\n", proto.as_u8()).into_bytes()
    }

    /// Read a channel configuration parameter (`atg<proto> <param> <seq>`).
    pub fn get_config(proto: ProtocolId, param: ConfigParam, seq: u16) -> Vec<u8> {
        format!("atg{} {} {seq}\r\n", proto.as_u8(), param.as_u32()).into_bytes()
    }

    /// Write a channel configuration parameter (`ats<proto> <param> <value> <seq>`).
    pub fn set_config(proto: ProtocolId, param: ConfigParam, value: u32, seq: u16) -> Vec<u8> {
        format!(
            "ats{} {} {value} {seq}\r\n",
            proto.as_u8(),
            param.as_u32()
        )
        .into_bytes()
    }

    /// Read an analog pin in millivolts (`atr <pin> <seq>`, pin 16 = VBatt, 17 = VAdj).
    pub fn read_analog(pin: ObdPin, seq: u16) -> Vec<u8> {
        format!("atr {} {seq}\r\n", pin.as_u8()).into_bytes()
    }

    /// Set programming voltage (`atp <pin> <mV_or_special> <seq>`).
    pub fn set_programming_voltage(pin: ObdPin, voltage: VoltageSpec, seq: u16) -> Vec<u8> {
        format!("atp {} {} {seq}\r\n", pin.as_u8(), voltage.to_wire_value()).into_bytes()
    }

    /// K-Line fast-init pulse + wakeup message (`aty<proto> <t_low_ms> <t_high_ms> <len> <seq>\r\n<payload>`).
    pub fn fast_init(
        proto: ProtocolId,
        t_low_ms: u32,
        t_high_ms: u32,
        wakeup_msg: &[u8],
        seq: u16,
    ) -> Vec<u8> {
        let header = format!(
            "aty{} {t_low_ms} {t_high_ms} {} {seq}\r\n",
            proto.as_u8(),
            wakeup_msg.len()
        );
        let mut out = Vec::with_capacity(header.len() + wakeup_msg.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(wakeup_msg);
        out
    }

    /// Encode a custom ASCII command after enforcing the `atx` safety ban.
    pub fn raw_checked(cmd: &str) -> Result<Vec<u8>> {
        validate_wire_command(cmd)?;
        let mut s = cmd.trim_end_matches(['\r', '\n']).to_string();
        s.push_str("\r\n");
        Ok(s.into_bytes())
    }
}
