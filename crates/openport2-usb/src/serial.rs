use openport2_core::{OpenPortError, Result, Transport};
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};
use std::io::{ErrorKind, Read, Write};
use std::time::Duration;

/// CDC-ACM serial transport talking directly to the OpenPort 2.0 byte stream.
///
/// - **Windows 10/11**: Uses Microsoft's inbox signed `usbser.sys` (zero driver install,
///   Secure Boot & Core Isolation / HVCI compatible — never blocked with Code 39).
/// - **Linux**: Uses inbox `cdc_acm` (`/dev/ttyACM*`).
/// - **macOS**: Uses inbox `AppleUSBCDC` (`/dev/cu.usbmodem*`).
pub struct CdcSerialTransport {
    port_name: String,
    port: Box<dyn SerialPort>,
}

impl CdcSerialTransport {
    pub fn open(port_name: &str) -> Result<Self> {
        let mut port = serialport::new(port_name, 115_200)
            .data_bits(DataBits::Eight)
            .parity(Parity::None)
            .stop_bits(StopBits::One)
            .flow_control(FlowControl::None)
            .timeout(Duration::from_millis(25))
            .open()
            .map_err(|e| OpenPortError::Io(format!("open serial port `{port_name}`: {e}")))?;

        // Assert DTR/RTS so CDC-ACM firmware enables host bulk TX/RX immediately.
        let _ = port.write_data_terminal_ready(true);
        let _ = port.write_request_to_send(true);
        let _ = port.clear(serialport::ClearBuffer::All);

        Ok(Self {
            port_name: port_name.to_string(),
            port,
        })
    }
}

impl Transport for CdcSerialTransport {
    fn name(&self) -> &str {
        &self.port_name
    }

    fn kind(&self) -> &str {
        "serial"
    }

    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.port
            .write_all(data)
            .map_err(|e| OpenPortError::Io(format!("serial write `{}`: {e}", self.port_name)))
    }

    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize> {
        let effective = timeout.max(Duration::from_millis(1));
        let _ = self.port.set_timeout(effective);
        match self.port.read(buf) {
            Ok(n) => Ok(n),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                ) =>
            {
                Ok(0)
            }
            Err(e) => Err(OpenPortError::Io(format!(
                "serial read `{}`: {e}",
                self.port_name
            ))),
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.port
            .flush()
            .map_err(|e| OpenPortError::Io(format!("serial flush `{}`: {e}", self.port_name)))
    }
}
