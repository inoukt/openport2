use crate::types::Result;
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Abstraction over the byte-stream transport to a Tactrix OpenPort 2.0 interface
/// (Windows 11 `usbser.sys` CDC-ACM serial, `winusb.sys` via `nusb`, Linux `cdc_acm`/`usbfs`,
/// macOS `AppleUSBCDC`/`IOKit`, or `MockTransport`).
pub trait Transport: Send {
    /// Human-readable device descriptor (e.g. `COM4`, `/dev/ttyACM0`, `usb:0403:cc4d`, `mock:ecu`).
    fn name(&self) -> &str;

    /// Transport category (`serial`, `usb_bulk`, `mock`).
    fn kind(&self) -> &str;

    /// Write all bytes to the device.
    fn write_all(&mut self, data: &[u8]) -> Result<()>;

    /// Read up to `buf.len()` bytes with a bounded timeout.
    /// Returning `Ok(0)` indicates timeout / no data currently available.
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize>;

    /// Flush any pending transmit data.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Direction of a wire-level trace record.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TraceDirection {
    Tx,
    Rx,
}

/// Single JSONL wire trace entry for debugging, bug reports, or replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireTraceRecord {
    pub ts_ms: u64,
    pub dir: TraceDirection,
    pub len: usize,
    pub hex: String,
    pub ascii_preview: String,
}

/// Thread-safe JSONL wire tracer attached optionally to an `OpenPort2` instance.
#[derive(Clone)]
pub struct WireTracer {
    file: Arc<Mutex<std::fs::File>>,
}

impl WireTracer {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_ref())
            .map_err(|e| crate::types::OpenPortError::Io(format!("open trace file: {e}")))?;
        Ok(Self {
            file: Arc::new(Mutex::new(file)),
        })
    }

    pub fn record(&self, dir: TraceDirection, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let ascii_preview: String = bytes
            .iter()
            .map(|&b| {
                if (0x20..=0x7E).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        let entry = WireTraceRecord {
            ts_ms,
            dir,
            len: bytes.len(),
            hex: hex::encode(bytes),
            ascii_preview,
        };
        if let Ok(line) = serde_json::to_string(&entry) {
            if let Ok(mut f) = self.file.lock() {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}
