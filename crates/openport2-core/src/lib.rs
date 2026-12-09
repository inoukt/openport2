//! Core protocol-agnostic Tactrix OpenPort 2.0 direct wire engine.
//!
//! Designed for zero-dependency portability across Windows 11 (`usbser.sys` / `winusb.sys`),
//! Linux, macOS, and offline mock testing.

pub mod device;
pub mod mock;
pub mod parser;
pub mod safety;
pub mod transport;
pub mod types;
pub mod wire;

pub use device::OpenPort2;
pub use mock::{MockEcuProfile, MockTransport};
pub use parser::{WireEvent, WireParser};
pub use safety::{
    validate_flash_voltage, validate_set_config, validate_vprog, validate_wire_command,
    SafetyPolicy, DEFAULT_MIN_FLASH_VBATT_MV, VPROG_MAX_MV, VPROG_MIN_MV,
};
pub use transport::{TraceDirection, Transport, WireTraceRecord, WireTracer};
pub use types::{
    ChannelInfo, ConfigParam, ConnectFlags, DeviceStatus, FilterType, ObdPin, OpenPortError,
    ProtocolId, Result, RxFrame, RxStatus, TxFlags, VoltageSpec, MAX_CONCURRENT_CHANNELS,
    OPENPORT2_PID_BOOTLOADER, OPENPORT2_PID_NO_SD, OPENPORT2_PID_WITH_SD, TACTRIX_VID,
};
pub use wire::{SeqCounter, WireEncoder};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn wire_encoder_matches_verified_tactrix_format() {
        assert_eq!(WireEncoder::identify(), b"ati\r\n");
        assert_eq!(WireEncoder::close_all(1), b"ata 1\r\n");
        // Flags MUST precede baud rate
        assert_eq!(
            WireEncoder::open_channel(ProtocolId::Can, 0x100, 500_000, 1, 7),
            b"ato5 256 500000 1 7\r\n"
        );
        // Transmit timeout is ms * 1000 us
        let tx = WireEncoder::transmit(ProtocolId::Iso15765, 0x40, 250, &[0x00, 0x00, 0x07, 0xE0, 0x3E, 0x00], 9);
        assert!(tx.starts_with(b"att6 6 64 250000 9\r\n"));
        assert_eq!(&tx[tx.len() - 6..], &[0x00, 0x00, 0x07, 0xE0, 0x3E, 0x00]);
        // Zero timeout uses 3-arg form
        let tx0 = WireEncoder::transmit(ProtocolId::Can, 0, 0, &[1, 2], 10);
        assert_eq!(tx0, b"att5 2 0 10\r\n\x01\x02");
        // Analog read & Vprog
        assert_eq!(WireEncoder::read_analog(ObdPin::Pin16Vbatt, 42), b"atr 16 42\r\n");
        assert_eq!(
            WireEncoder::set_programming_voltage(ObdPin::Pin13, VoltageSpec::Millivolts(18_000), 43),
            b"atp 13 18000 43\r\n"
        );
    }

    #[test]
    fn sequence_counter_wraps_from_ffff_to_1() {
        let mut s = SeqCounter::default();
        for expected in 1..=10 {
            assert_eq!(s.next_seq(), expected);
        }
        // Exhaust to wrap
        for _ in 11..=u16::MAX {
            s.next_seq();
        }
        assert_eq!(s.next_seq(), 1);
    }

    #[test]
    fn atx_bootloader_command_is_permanently_blocked() {
        assert!(WireEncoder::raw_checked("atx").is_err());
        assert!(WireEncoder::raw_checked("  ATX 1234").is_err());
        assert!(WireEncoder::raw_checked("ati").is_ok());
    }

    #[test]
    fn parser_demuxes_fragmented_interleaved_binary_with_ar_in_payload() {
        let mut parser = WireParser::new();
        // Build stream containing: ASCII reply + binary CAN frame whose payload contains "ar" & "\r\n" + ASCII ok
        let mut stream = Vec::new();
        stream.extend_from_slice(b"ari main code version : 1.17.4877\r\n");
        // Binary CAN frame: proto '5', len = 1 + 4 + 8 = 13
        let payload = [0x00, 0x00, 0x07, 0xE8, b'a', b'r', b'\r', b'\n'];
        stream.extend_from_slice(&[b'a', b'r', b'5', 13, 0x00, 0x00, 0x01, 0x02, 0x03]);
        stream.extend_from_slice(&payload);
        stream.extend_from_slice(b"aro 42\r\n");

        // Feed one single byte at a time to stress streaming chunk boundaries
        let mut events = Vec::new();
        for &b in &stream {
            events.extend(parser.push(&[b]));
        }

        assert_eq!(events.len(), 3);
        assert!(matches!(
            &events[0],
            WireEvent::Identify { version, .. } if version == "1.17.4877"
        ));
        match &events[1] {
            WireEvent::Frame(f) => {
                assert_eq!(f.protocol, ProtocolId::Can);
                assert_eq!(f.timestamp_us, 0x0001_0203);
                assert_eq!(f.data, payload);
            }
            other => panic!("expected binary frame, got {other:?}"),
        }
        assert_eq!(events[2], WireEvent::Ok { seq: Some(42) });
    }

    #[test]
    fn mock_device_enforces_safety_and_channel_limits() {
        let mock = MockTransport::new(MockEcuProfile::GenericUds);
        let mut dev = OpenPort2::open(Box::new(mock), SafetyPolicy::default()).unwrap();
        assert_eq!(dev.firmware_version(), "1.17.4877-mock");
        assert_eq!(dev.read_vbatt_mv().unwrap(), 12_650);

        // Vprog blocked by default
        assert!(dev
            .set_programming_voltage(ObdPin::Pin13, VoltageSpec::Millivolts(18_000))
            .is_err());

        // Max 3 distinct channels
        let c1 = dev.open_channel(ProtocolId::Can, 0, 500_000).unwrap();
        let c2 = dev.open_channel(ProtocolId::Iso15765, 0, 500_000).unwrap();
        let c3 = dev.open_channel(ProtocolId::Iso9141, 0, 4800).unwrap();
        assert!(dev.open_channel(ProtocolId::Iso14230, 0, 10_400).is_err());

        // Send OBD VIN over ISO15765
        dev.add_isotp_flow_control_filter(c2, 0x7E0, 0x7E8, false).unwrap();
        dev.send(c2, TxFlags::ISO15765_FRAME_PAD, 500, &[0x00, 0x00, 0x07, 0xE0, 0x09, 0x02])
            .unwrap();
        let rx = dev.recv(c2, Duration::from_millis(500), false).unwrap().unwrap();
        let (id, pdu) = rx.split_can_id().unwrap();
        assert_eq!(id, 0x7E8);
        assert_eq!(&pdu[..3], &[0x49, 0x02, 0x01]);
        assert_eq!(&pdu[3..], b"1HGCM82633A004352");

        dev.close_channel(c1).unwrap();
        dev.close_channel(c2).unwrap();
        dev.close_channel(c3).unwrap();
    }
}
