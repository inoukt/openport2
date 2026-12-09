use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Tactrix OpenPort 2.0 USB Vendor ID (FTDI allocated VID used by Tactrix).
pub const TACTRIX_VID: u16 = 0x0403;
/// OpenPort 2.0 PID without microSD card inserted.
pub const OPENPORT2_PID_NO_SD: u16 = 0xCC4D;
/// OpenPort 2.0 PID with microSD card inserted (composite: IF0/1 CDC + IF2 Mass Storage).
pub const OPENPORT2_PID_WITH_SD: u16 = 0xCC4C;
/// OpenPort 2.0 internal bootloader PID (DO NOT flash accidentally).
pub const OPENPORT2_PID_BOOTLOADER: u16 = 0xCC4B;

/// Maximum concurrent active channels supported by OpenPort 2.0 firmware.
pub const MAX_CONCURRENT_CHANNELS: usize = 3;

/// J2534-1 protocol identifiers understood by OpenPort 2.0 firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolId {
    J1850Vpw = 1,
    J1850Pwm = 2,
    Iso9141 = 3,
    Iso14230 = 4,
    Can = 5,
    Iso15765 = 6,
}

impl ProtocolId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::J1850Vpw),
            2 => Some(Self::J1850Pwm),
            3 => Some(Self::Iso9141),
            4 => Some(Self::Iso14230),
            5 => Some(Self::Can),
            6 => Some(Self::Iso15765),
            _ => None,
        }
    }

    pub fn from_ascii_digit(b: u8) -> Option<Self> {
        if b.is_ascii_digit() {
            Self::from_u8(b - b'0')
        } else {
            None
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn is_supported_on_openport2(self) -> bool {
        matches!(
            self,
            Self::Iso9141 | Self::Iso14230 | Self::Can | Self::Iso15765
        )
    }

    pub fn is_can_family(self) -> bool {
        matches!(self, Self::Can | Self::Iso15765)
    }
}

/// J2534 ConnectFlags bitmask.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectFlags(pub u32);

impl ConnectFlags {
    pub const NONE: Self = Self(0);
    pub const CAN_29BIT_ID: u32 = 0x0000_0100;
    pub const ISO9141_NO_CHECKSUM: u32 = 0x0000_0200;
    pub const CAN_ID_BOTH: u32 = 0x0000_0800;
    pub const ISO9141_K_LINE_ONLY: u32 = 0x0000_1000;
}

/// J2534 TxFlags bitmask.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxFlags(pub u32);

impl TxFlags {
    pub const NONE: Self = Self(0);
    pub const ISO15765_FRAME_PAD: u32 = 0x0000_0040;
    pub const ISO15765_ADDR_TYPE: u32 = 0x0000_0080;
    pub const CAN_29BIT_ID: u32 = 0x0000_0100;
    pub const WAIT_P3_MIN_ONLY: u32 = 0x0000_0200;
}

/// Decoded RxStatus byte from OpenPort 2.0 binary RX records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RxStatus(pub u8);

impl RxStatus {
    pub const NORMAL: u8 = 0x00;
    pub const TX_DONE: u8 = 0x10;
    pub const TX_LOOPBACK: u8 = 0x20;
    pub const RX_END: u8 = 0x40;
    pub const RX_END_ALT: u8 = 0x44;
    pub const LOOPBACK_END: u8 = 0x60;
    pub const RX_START: u8 = 0x80;
    pub const TX_LOOPBACK_START: u8 = 0xA0;

    pub fn is_tx_indication(self) -> bool {
        (self.0 & 0x30) != 0
    }

    pub fn is_start_of_message(self) -> bool {
        (self.0 & 0x80) != 0
    }
}

/// J2534 Filter type identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterType {
    Pass = 1,
    Block = 2,
    FlowControl = 3,
}

impl FilterType {
    pub fn as_u32(self) -> u32 {
        self as u32
    }
}

/// J2534 GET_CONFIG / SET_CONFIG parameter IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConfigParam {
    DataRate = 0x01,
    Loopback = 0x03,
    NodeAddress = 0x04,
    NetworkLine = 0x05,
    P1Min = 0x06,
    P1Max = 0x07,
    P2Min = 0x08,
    P2Max = 0x09,
    P3Min = 0x0A,
    P3Max = 0x0B,
    P4Min = 0x0C,
    P4Max = 0x0D,
    W1 = 0x0E,
    W2 = 0x0F,
    W3 = 0x10,
    W4 = 0x11,
    W5 = 0x12,
    TIdle = 0x13,
    TInil = 0x14,
    TWup = 0x15,
    Parity = 0x16,
    BitSamplePoint = 0x17,
    SyncJumpWidth = 0x18,
    W0 = 0x19,
    TFiveMs = 0x1A,
    Iso15765Bs = 0x1E,
    Iso15765Stmin = 0x1F,
    DataBits = 0x20,
    FiveBaudMod = 0x21,
    BsTx = 0x22,
    StminTx = 0x23,
    TLoadMax = 0x24,
    Iso15765WftMax = 0x25,
}

impl ConfigParam {
    pub fn as_u32(self) -> u32 {
        self as u32
    }
}

/// OBD-II / AUX pins addressable by OpenPort 2.0 analog read & programming voltage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObdPin {
    Pin1 = 1,
    Pin3 = 3,
    Pin6 = 6,
    Pin9 = 9,
    Pin11 = 11,
    Pin12 = 12,
    Pin13 = 13,
    Pin14 = 14,
    Pin15 = 15,
    /// Pin 16 = Vehicle Battery Voltage (read-only analog input).
    Pin16Vbatt = 16,
    /// Internal VADJ sense / AUX 2.5mm jack.
    Aux = 17,
}

impl ObdPin {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_pin_number(pin: u8) -> Option<Self> {
        match pin {
            1 => Some(Self::Pin1),
            3 => Some(Self::Pin3),
            6 => Some(Self::Pin6),
            9 => Some(Self::Pin9),
            11 => Some(Self::Pin11),
            12 => Some(Self::Pin12),
            13 => Some(Self::Pin13),
            14 => Some(Self::Pin14),
            15 => Some(Self::Pin15),
            16 => Some(Self::Pin16Vbatt),
            17 => Some(Self::Aux),
            _ => None,
        }
    }

    /// Pins that OpenPort 2.0 hardware can apply Vprog or GND to.
    pub fn supports_vprog(self) -> bool {
        matches!(
            self,
            Self::Pin1
                | Self::Pin3
                | Self::Pin9
                | Self::Pin11
                | Self::Pin12
                | Self::Pin13
                | Self::Aux
        )
    }
}

/// Programming voltage target for `atp <pin> <mV>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoltageSpec {
    /// Disconnect / float pin (J2534 `VOLTAGE_OFF = 0xFFFFFFFF`).
    Off,
    /// Short pin to ground (J2534 `SHORT_TO_GROUND = 0xFFFFFFFE`).
    ShortToGround,
    /// Apply regulated voltage in millivolts (5000..=25000 mV).
    Millivolts(u32),
}

impl VoltageSpec {
    pub const J2534_OFF: u32 = 0xFFFF_FFFF;
    pub const J2534_SHORT_TO_GROUND: u32 = 0xFFFF_FFFE;

    pub fn to_wire_value(self) -> u32 {
        match self {
            Self::Off => Self::J2534_OFF,
            Self::ShortToGround => Self::J2534_SHORT_TO_GROUND,
            Self::Millivolts(mv) => mv,
        }
    }
}

/// Received bus frame decoded from OpenPort 2.0 binary stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RxFrame {
    pub protocol: ProtocolId,
    pub rx_status: RxStatus,
    /// Firmware microsecond timestamp (32-bit big-endian).
    pub timestamp_us: u32,
    /// Raw payload bytes (for CAN/ISO15765, first 4 bytes are big-endian arbitration ID).
    pub data: Vec<u8>,
}

impl RxFrame {
    /// For CAN / ISO15765 frames, returns `(arbitration_id, payload_slice)`.
    pub fn split_can_id(&self) -> Option<(u32, &[u8])> {
        if self.data.len() < 4 {
            return None;
        }
        let id = u32::from_be_bytes([self.data[0], self.data[1], self.data[2], self.data[3]]);
        Some((id, &self.data[4..]))
    }

    pub fn hex_data(&self) -> String {
        hex::encode(&self.data)
    }
}

/// Active channel metadata tracked by `OpenPort2`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub channel_id: u32,
    pub protocol: ProtocolId,
    pub flags: u32,
    pub baud: u32,
    pub filters: Vec<u32>,
}

/// High-level summary of a connected OpenPort 2.0 device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub transport_name: String,
    pub transport_kind: String,
    pub firmware_version: String,
    pub vbatt_mv: Option<u32>,
    pub active_channels: Vec<ChannelInfo>,
    pub active_vprog_pins: Vec<(ObdPin, VoltageSpec)>,
}

/// Structured J2534 / OpenPort 2.0 error codes.
#[derive(Debug, Error)]
pub enum OpenPortError {
    #[error("transport I/O error: {0}")]
    Io(String),

    #[error("device not found: {0}")]
    DeviceNotFound(String),

    #[error("operation timed out after {0} ms")]
    Timeout(u64),

    #[error("device returned firmware error code {code} ({meaning}) for seq {seq:?}")]
    FirmwareError {
        code: u32,
        meaning: &'static str,
        seq: Option<u16>,
    },

    #[error("protocol framing error: {0}")]
    Protocol(String),

    #[error("channel limit exceeded (max {MAX_CONCURRENT_CHANNELS} concurrent channels)")]
    ChannelLimitExceeded,

    #[error("protocol {0:?} is not supported on OpenPort 2.0 hardware")]
    UnsupportedProtocol(ProtocolId),

    #[error("channel {0} not found or closed")]
    InvalidChannel(u32),

    #[error("channel state error: {0}")]
    ChannelState(String),

    #[error("safety guardrail blocked operation: {0}")]
    SafetyViolation(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}

impl OpenPortError {
    pub fn from_j2534_code(code: u32, seq: Option<u16>) -> Self {
        let meaning = match code {
            0x01 => "ERR_NOT_SUPPORTED",
            0x02 => "ERR_INVALID_CHANNEL_ID",
            0x03 => "ERR_INVALID_PROTOCOL_ID",
            0x04 => "ERR_NULL_PARAMETER",
            0x05 => "ERR_INVALID_IOCTL_VALUE",
            0x06 => "ERR_INVALID_FLAGS",
            0x07 => "ERR_FAILED",
            0x08 => "ERR_DEVICE_NOT_CONNECTED",
            0x09 => "ERR_TIMEOUT",
            0x0A => "ERR_INVALID_MSG",
            0x0B => "ERR_INVALID_TIME_INTERVAL",
            0x0C => "ERR_EXCEEDED_LIMIT",
            0x0D => "ERR_INVALID_MSG_ID",
            0x0E => "ERR_DEVICE_IN_USE",
            0x0F => "ERR_INVALID_IOCTL_ID",
            0x10 => "ERR_BUFFER_EMPTY",
            0x11 => "ERR_BUFFER_FULL",
            0x12 => "ERR_BUFFER_OVERFLOW",
            0x13 => "ERR_PIN_INVALID",
            0x14 => "ERR_CHANNEL_IN_USE",
            0x15 => "ERR_MSG_PROTOCOL_ID",
            0x16 => "ERR_INVALID_FILTER_ID",
            0x17 => "ERR_NO_FLOW_CONTROL",
            0x18 => "ERR_NOT_UNIQUE",
            0x19 => "ERR_INVALID_BAUDRATE",
            0x1A => "ERR_INVALID_DEVICE_ID",
            _ => "ERR_UNKNOWN",
        };
        Self::FirmwareError { code, meaning, seq }
    }

    /// Deterministic process exit code for CLI & AI agents.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::InvalidArgument(_) => 2,
            Self::DeviceNotFound(_) | Self::Io(_) => 3,
            Self::Timeout(_) | Self::FirmwareError { .. } | Self::Protocol(_) => 4,
            Self::SafetyViolation(_) => 5,
            Self::ChannelLimitExceeded
            | Self::UnsupportedProtocol(_)
            | Self::InvalidChannel(_)
            | Self::ChannelState(_) => 6,
        }
    }
}

pub type Result<T> = std::result::Result<T, OpenPortError>;
