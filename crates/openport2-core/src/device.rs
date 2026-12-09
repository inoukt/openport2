use crate::parser::{WireEvent, WireParser};
use crate::safety::{validate_set_config, validate_vprog, SafetyPolicy};
use crate::transport::{TraceDirection, Transport, WireTracer};
use crate::types::{
    ChannelInfo, ConfigParam, DeviceStatus, FilterType, ObdPin, OpenPortError, ProtocolId, Result,
    RxFrame, VoltageSpec, MAX_CONCURRENT_CHANNELS,
};
use crate::wire::{SeqCounter, WireEncoder};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use tracing::{debug, warn};

const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_millis(1500);

/// High-level, stateful handle to a Tactrix OpenPort 2.0 device.
///
/// Enforces hardware channel limits (max 3 distinct protocols), safety policies
/// (`atx` ban, Vprog opt-in & automatic release on `Drop`), sequence-matched
/// ASCII replies, and length-framed binary RX queues per protocol.
pub struct OpenPort2 {
    transport: Box<dyn Transport>,
    parser: WireParser,
    seq: SeqCounter,
    policy: SafetyPolicy,
    tracer: Option<WireTracer>,
    firmware_version: String,
    channels: HashMap<u32, ChannelInfo>,
    next_channel_id: u32,
    rx_queues: HashMap<ProtocolId, VecDeque<RxFrame>>,
    active_vprog: HashMap<ObdPin, VoltageSpec>,
}

impl OpenPort2 {
    /// Wrap a transport, perform firmware identification (`ati`), and reset open channels (`ata`).
    pub fn open(transport: Box<dyn Transport>, policy: SafetyPolicy) -> Result<Self> {
        Self::open_with_tracer(transport, policy, None)
    }

    pub fn open_with_tracer(
        transport: Box<dyn Transport>,
        policy: SafetyPolicy,
        tracer: Option<WireTracer>,
    ) -> Result<Self> {
        let mut dev = Self {
            transport,
            parser: WireParser::new(),
            seq: SeqCounter::default(),
            policy,
            tracer,
            firmware_version: String::new(),
            channels: HashMap::new(),
            next_channel_id: 1,
            rx_queues: HashMap::new(),
            active_vprog: HashMap::new(),
        };
        dev.firmware_version = dev.identify()?;
        // Clean slate: close any stale channels left open by an interrupted process.
        let _ = dev.close_all_channels();
        Ok(dev)
    }

    pub fn policy(&self) -> &SafetyPolicy {
        &self.policy
    }

    pub fn policy_mut(&mut self) -> &mut SafetyPolicy {
        &mut self.policy
    }

    pub fn firmware_version(&self) -> &str {
        &self.firmware_version
    }

    pub fn transport_name(&self) -> &str {
        self.transport.name()
    }

    pub fn transport_kind(&self) -> &str {
        self.transport.kind()
    }

    /// Return a complete status snapshot including firmware, VBatt, channels, and Vprog pins.
    pub fn status(&mut self) -> Result<DeviceStatus> {
        let vbatt_mv = self.read_vbatt_mv().ok();
        let active_channels = self.channels.values().cloned().collect();
        let active_vprog_pins = self
            .active_vprog
            .iter()
            .map(|(&p, &v)| (p, v))
            .collect();
        Ok(DeviceStatus {
            transport_name: self.transport.name().to_string(),
            transport_kind: self.transport.kind().to_string(),
            firmware_version: self.firmware_version.clone(),
            vbatt_mv,
            active_channels,
            active_vprog_pins,
        })
    }

    /// Query firmware identification (`ati`).
    pub fn identify(&mut self) -> Result<String> {
        self.write_wire(&WireEncoder::identify())?;
        let deadline = Instant::now() + DEFAULT_CMD_TIMEOUT;
        loop {
            match self.next_event_until(deadline)? {
                WireEvent::Identify { version, .. } => return Ok(version),
                WireEvent::Frame(frame) => self.push_rx_frame(frame),
                WireEvent::Error { code, seq } => {
                    return Err(OpenPortError::from_j2534_code(code, seq))
                }
                _ => {}
            }
        }
    }

    /// Close all active channels on the cable (`ata <seq>`).
    pub fn close_all_channels(&mut self) -> Result<()> {
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::close_all(seq))?;
        self.wait_ok(seq, DEFAULT_CMD_TIMEOUT)?;
        self.channels.clear();
        self.rx_queues.clear();
        Ok(())
    }

    /// Soft-reset the OpenPort 2.0 (`atz <seq>`).
    pub fn reset(&mut self) -> Result<()> {
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::reset(seq))?;
        self.wait_ok(seq, DEFAULT_CMD_TIMEOUT)?;
        self.channels.clear();
        self.rx_queues.clear();
        self.active_vprog.clear();
        Ok(())
    }

    /// Open a protocol channel (`ato<proto> <flags> <baud> <chan> <seq>`).
    ///
    /// Enforces OpenPort 2.0 hardware limits: max 3 concurrent channels, each a distinct protocol.
    pub fn open_channel(&mut self, protocol: ProtocolId, flags: u32, baud: u32) -> Result<u32> {
        if !protocol.is_supported_on_openport2() {
            return Err(OpenPortError::UnsupportedProtocol(protocol));
        }
        if self.channels.len() >= MAX_CONCURRENT_CHANNELS {
            return Err(OpenPortError::ChannelLimitExceeded);
        }
        if self.channels.values().any(|c| c.protocol == protocol) {
            return Err(OpenPortError::InvalidArgument(format!(
                "protocol {protocol:?} is already open on another channel"
            )));
        }

        let channel_id = self.next_channel_id;
        self.next_channel_id = self.next_channel_id.wrapping_add(1).max(1);

        let seq = self.seq.next_seq();
        let cmd = WireEncoder::open_channel(protocol, flags, baud, channel_id, seq);
        self.write_wire(&cmd)?;
        self.wait_ok(seq, DEFAULT_CMD_TIMEOUT)?;

        self.channels.insert(
            channel_id,
            ChannelInfo {
                channel_id,
                protocol,
                flags,
                baud,
                filters: Vec::new(),
            },
        );
        self.rx_queues.entry(protocol).or_default();
        Ok(channel_id)
    }

    /// Close an open channel (`atc<proto> <seq>`).
    pub fn close_channel(&mut self, channel_id: u32) -> Result<()> {
        let info = self
            .channels
            .get(&channel_id)
            .cloned()
            .ok_or(OpenPortError::InvalidChannel(channel_id))?;
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::close_channel(info.protocol, seq))?;
        self.wait_ok(seq, DEFAULT_CMD_TIMEOUT)?;
        self.channels.remove(&channel_id);
        self.rx_queues.remove(&info.protocol);
        Ok(())
    }

    /// Install a PASS, BLOCK, or FLOW_CONTROL filter on an open channel.
    ///
    /// OpenPort 2.0 firmware requires at least one filter before delivering RX frames.
    pub fn add_filter(
        &mut self,
        channel_id: u32,
        filter_type: FilterType,
        mask: &[u8],
        pattern: &[u8],
        flow_control: Option<&[u8]>,
    ) -> Result<u32> {
        let proto = self.channel_protocol(channel_id)?;
        let seq = self.seq.next_seq();
        let cmd = WireEncoder::add_filter(proto, filter_type, mask, pattern, flow_control, seq);
        self.write_wire(&cmd)?;

        let deadline = Instant::now() + DEFAULT_CMD_TIMEOUT;
        loop {
            match self.next_event_until(deadline)? {
                WireEvent::FilterInstalled {
                    filter_id,
                    seq: rseq,
                    ..
                } if rseq.is_none() || rseq == Some(seq) => {
                    if let Some(ch) = self.channels.get_mut(&channel_id) {
                        ch.filters.push(filter_id);
                    }
                    return Ok(filter_id);
                }
                WireEvent::Ok { seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    // Some firmware variants reply `aro` for simple filters; synthesize an ID.
                    let fid = self
                        .channels
                        .get(&channel_id)
                        .map(|c| (c.filters.len() as u32) + 1)
                        .unwrap_or(1);
                    if let Some(ch) = self.channels.get_mut(&channel_id) {
                        ch.filters.push(fid);
                    }
                    return Ok(fid);
                }
                WireEvent::Error { code, seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    return Err(OpenPortError::from_j2534_code(code, rseq))
                }
                WireEvent::Frame(frame) => self.push_rx_frame(frame),
                _ => {}
            }
        }
    }

    /// Convenience helper: install a pass-all filter (`mask = 0`, `pattern = 0`).
    pub fn add_pass_all_filter(&mut self, channel_id: u32) -> Result<u32> {
        let proto = self.channel_protocol(channel_id)?;
        let zero = if proto.is_can_family() {
            [0u8; 4].as_slice()
        } else {
            [0u8; 1].as_slice()
        };
        self.add_filter(channel_id, FilterType::Pass, zero, zero, None)
    }

    /// Convenience helper: install a 4-byte ISO 15765 flow-control filter for `(tx_id, rx_id)`.
    pub fn add_isotp_flow_control_filter(
        &mut self,
        channel_id: u32,
        tx_id: u32,
        rx_id: u32,
        extended_29bit: bool,
    ) -> Result<u32> {
        let mask = if extended_29bit {
            0x1FFF_FFFFu32.to_be_bytes()
        } else {
            0x0000_07FFu32.to_be_bytes()
        };
        let pattern = rx_id.to_be_bytes();
        let fc = tx_id.to_be_bytes();
        self.add_filter(
            channel_id,
            FilterType::FlowControl,
            &mask,
            &pattern,
            Some(&fc),
        )
    }

    /// Remove an installed filter (`atd<proto> <filter_id> <seq>`).
    pub fn remove_filter(&mut self, channel_id: u32, filter_id: u32) -> Result<()> {
        let proto = self.channel_protocol(channel_id)?;
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::remove_filter(proto, filter_id, seq))?;
        self.wait_ok(seq, DEFAULT_CMD_TIMEOUT)?;
        if let Some(ch) = self.channels.get_mut(&channel_id) {
            ch.filters.retain(|&id| id != filter_id);
        }
        Ok(())
    }

    /// Transmit a frame or ISO-TP PDU on `channel_id`.
    pub fn send(
        &mut self,
        channel_id: u32,
        tx_flags: u32,
        timeout_ms: u32,
        payload: &[u8],
    ) -> Result<()> {
        let proto = self.channel_protocol(channel_id)?;
        // Enforce nonzero transmit timeout by default (0ms causes ERR_TIMEOUT on OP2 firmware unless explicitly desired).
        let effective_timeout = if timeout_ms == 0 { 1000 } else { timeout_ms };
        let seq = self.seq.next_seq();
        let cmd = WireEncoder::transmit(proto, tx_flags, effective_timeout, payload, seq);
        self.write_wire(&cmd)?;
        let wait = Duration::from_millis(u64::from(effective_timeout).saturating_add(500));
        self.wait_ok(seq, wait)
    }

    /// Read the next received frame on `channel_id`, optionally filtering out TX indication frames.
    pub fn recv(
        &mut self,
        channel_id: u32,
        timeout: Duration,
        include_tx_indications: bool,
    ) -> Result<Option<RxFrame>> {
        let proto = self.channel_protocol(channel_id)?;
        if let Some(frame) = self.pop_rx_frame(proto, include_tx_indications) {
            return Ok(Some(frame));
        }

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !self.pump_once(remaining.min(Duration::from_millis(50)))? {
                continue;
            }
            if let Some(frame) = self.pop_rx_frame(proto, include_tx_indications) {
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }

    /// Drain all currently buffered frames for `channel_id`.
    pub fn drain_rx(&mut self, channel_id: u32, include_tx_indications: bool) -> Result<Vec<RxFrame>> {
        let proto = self.channel_protocol(channel_id)?;
        let _ = self.pump_once(Duration::from_millis(5));
        let mut out = Vec::new();
        while let Some(frame) = self.pop_rx_frame(proto, include_tx_indications) {
            out.push(frame);
        }
        Ok(out)
    }

    /// Read a J2534 channel configuration parameter (`atg<proto> <param> <seq>`).
    pub fn get_config(&mut self, channel_id: u32, param: ConfigParam) -> Result<u32> {
        let proto = self.channel_protocol(channel_id)?;
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::get_config(proto, param, seq))?;
        let deadline = Instant::now() + DEFAULT_CMD_TIMEOUT;
        loop {
            match self.next_event_until(deadline)? {
                WireEvent::GetConfig {
                    value,
                    seq: rseq,
                    ..
                } if rseq.is_none() || rseq == Some(seq) => return Ok(value),
                WireEvent::Error { code, seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    return Err(OpenPortError::from_j2534_code(code, rseq))
                }
                WireEvent::Frame(frame) => self.push_rx_frame(frame),
                _ => {}
            }
        }
    }

    /// Write a J2534 channel configuration parameter (`ats<proto> <param> <value> <seq>`).
    pub fn set_config(&mut self, channel_id: u32, param: ConfigParam, value: u32) -> Result<()> {
        validate_set_config(param, &self.policy)?;
        let proto = self.channel_protocol(channel_id)?;
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::set_config(proto, param, value, seq))?;
        self.wait_ok(seq, DEFAULT_CMD_TIMEOUT)
    }

    /// Perform K-Line fast initialization with configurable low/high pulse timings (ms).
    ///
    /// Standard ISO 14230 uses `t_low_ms = 25`, `t_high_ms = 25`; custom ECUs like
    /// Honda PGM-FI use `70` / `130`.
    pub fn kline_fast_init(
        &mut self,
        channel_id: u32,
        t_low_ms: u32,
        t_high_ms: u32,
        wakeup_msg: &[u8],
    ) -> Result<Vec<u8>> {
        let proto = self.channel_protocol(channel_id)?;
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::fast_init(
            proto,
            t_low_ms,
            t_high_ms,
            wakeup_msg,
            seq,
        ))?;
        let deadline = Instant::now() + Duration::from_millis(u64::from(t_low_ms + t_high_ms) + 2000);
        loop {
            match self.next_event_until(deadline)? {
                WireEvent::FastInit { data, seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    return Ok(data)
                }
                WireEvent::Ok { seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    return Ok(Vec::new())
                }
                WireEvent::Error { code, seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    return Err(OpenPortError::from_j2534_code(code, rseq))
                }
                WireEvent::Frame(frame) => self.push_rx_frame(frame),
                _ => {}
            }
        }
    }

    /// Read an analog voltage pin in millivolts (`atr <pin> <seq>`).
    pub fn read_analog_mv(&mut self, pin: ObdPin) -> Result<u32> {
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::read_analog(pin, seq))?;
        let deadline = Instant::now() + DEFAULT_CMD_TIMEOUT;
        loop {
            match self.next_event_until(deadline)? {
                WireEvent::AnalogRead {
                    millivolts,
                    seq: rseq,
                    ..
                } if rseq.is_none() || rseq == Some(seq) => return Ok(millivolts),
                WireEvent::Error { code, seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    return Err(OpenPortError::from_j2534_code(code, rseq))
                }
                WireEvent::Frame(frame) => self.push_rx_frame(frame),
                _ => {}
            }
        }
    }

    /// Read vehicle battery voltage from OBD Pin 16 in millivolts.
    pub fn read_vbatt_mv(&mut self) -> Result<u32> {
        self.read_analog_mv(ObdPin::Pin16Vbatt)
    }

    /// Apply or release programming voltage / GND on an OBD/AUX pin (`atp <pin> <mV> <seq>`).
    ///
    /// Enforces `SafetyPolicy::allow_vprog` and tracks active pins so `Drop` releases them automatically.
    pub fn set_programming_voltage(&mut self, pin: ObdPin, voltage: VoltageSpec) -> Result<()> {
        validate_vprog(pin, voltage, &self.policy)?;
        let seq = self.seq.next_seq();
        self.write_wire(&WireEncoder::set_programming_voltage(pin, voltage, seq))?;
        self.wait_ok(seq, DEFAULT_CMD_TIMEOUT)?;
        if voltage == VoltageSpec::Off {
            self.active_vprog.remove(&pin);
        } else {
            self.active_vprog.insert(pin, voltage);
        }
        Ok(())
    }

    /// Immediately release all active programming voltage / grounded pins.
    pub fn release_all_vprog(&mut self) {
        let pins: Vec<ObdPin> = self.active_vprog.keys().copied().collect();
        for pin in pins {
            if let Err(e) = self.set_programming_voltage(pin, VoltageSpec::Off) {
                warn!("failed to release programming voltage on {pin:?}: {e}");
            }
        }
    }

    /// Send a raw checked AT command (blocks `atx`) and return the first non-frame wire event.
    pub fn send_raw_command(&mut self, cmd: &str, timeout: Duration) -> Result<WireEvent> {
        let encoded = WireEncoder::raw_checked(cmd)?;
        self.write_wire(&encoded)?;
        let deadline = Instant::now() + timeout;
        loop {
            match self.next_event_until(deadline)? {
                WireEvent::Frame(frame) => self.push_rx_frame(frame),
                other => return Ok(other),
            }
        }
    }

    fn channel_protocol(&self, channel_id: u32) -> Result<ProtocolId> {
        self.channels
            .get(&channel_id)
            .map(|c| c.protocol)
            .ok_or(OpenPortError::InvalidChannel(channel_id))
    }

    fn write_wire(&mut self, data: &[u8]) -> Result<()> {
        if let Some(ref tracer) = self.tracer {
            tracer.record(TraceDirection::Tx, data);
        }
        debug!(len = data.len(), "wire TX");
        self.transport.write_all(data)?;
        self.transport.flush()
    }

    fn wait_ok(&mut self, seq: u16, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.next_event_until(deadline)? {
                WireEvent::Ok { seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    return Ok(())
                }
                WireEvent::Error { code, seq: rseq } if rseq.is_none() || rseq == Some(seq) => {
                    return Err(OpenPortError::from_j2534_code(code, rseq))
                }
                WireEvent::Frame(frame) => self.push_rx_frame(frame),
                other => {
                    debug!("ignoring interleaved event while waiting for seq {seq}: {other:?}");
                }
            }
        }
    }

    fn next_event_until(&mut self, deadline: Instant) -> Result<WireEvent> {
        let mut read_buf = [0u8; 512];
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(OpenPortError::Timeout(DEFAULT_CMD_TIMEOUT.as_millis() as u64));
            }
            let remaining = deadline.saturating_duration_since(now);
            let n = self
                .transport
                .read(&mut read_buf, remaining.min(Duration::from_millis(50)))?;
            if n == 0 {
                continue;
            }
            if let Some(ref tracer) = self.tracer {
                tracer.record(TraceDirection::Rx, &read_buf[..n]);
            }
            let events = self.parser.push(&read_buf[..n]);
            let mut first_non_frame = None;
            for ev in events {
                match ev {
                    WireEvent::Frame(frame) => self.push_rx_frame(frame),
                    other if first_non_frame.is_none() => first_non_frame = Some(other),
                    other => {
                        debug!("extra non-frame event in batch: {other:?}");
                    }
                }
            }
            if let Some(ev) = first_non_frame {
                return Ok(ev);
            }
        }
    }

    fn pump_once(&mut self, timeout: Duration) -> Result<bool> {
        let mut read_buf = [0u8; 512];
        let n = self.transport.read(&mut read_buf, timeout)?;
        if n == 0 {
            return Ok(false);
        }
        if let Some(ref tracer) = self.tracer {
            tracer.record(TraceDirection::Rx, &read_buf[..n]);
        }
        for ev in self.parser.push(&read_buf[..n]) {
            if let WireEvent::Frame(frame) = ev {
                self.push_rx_frame(frame);
            }
        }
        Ok(true)
    }

    fn push_rx_frame(&mut self, frame: RxFrame) {
        self.rx_queues
            .entry(frame.protocol)
            .or_default()
            .push_back(frame);
    }

    fn pop_rx_frame(&mut self, proto: ProtocolId, include_tx: bool) -> Option<RxFrame> {
        let q = self.rx_queues.get_mut(&proto)?;
        while let Some(frame) = q.pop_front() {
            if include_tx || !frame.rx_status.is_tx_indication() {
                return Some(frame);
            }
        }
        None
    }
}

impl Drop for OpenPort2 {
    fn drop(&mut self) {
        // Safety first: always release programming voltage pins before closing channels.
        self.release_all_vprog();
        let _ = self.close_all_channels();
    }
}
