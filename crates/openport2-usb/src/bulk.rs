use crate::discovery::is_openport2_vid_pid;
use nusb::transfer::{Buffer, Bulk, In, Out, TransferError};
use nusb::{Endpoint, Interface, MaybeFuture};
use openport2_core::{OpenPortError, Result, Transport, OPENPORT2_PID_BOOTLOADER};
use std::collections::VecDeque;
use std::time::Duration;

/// Tactrix OpenPort 2.0 CDC-Data USB interface index (Interface 0 = CDC Control,
/// Interface 1 = CDC Data bulk IN/OUT; Interface 2 on `0403:CC4C` = microSD Mass Storage).
const CDC_DATA_INTERFACE: u8 = 1;
const BULK_OUT_EP: u8 = 0x02;
const BULK_IN_EP: u8 = 0x82;
const IN_RING_DEPTH: usize = 6;
const IN_TRANSFER_LEN: usize = 256; // multiple of 64-byte full-speed max packet size

/// Pure-Rust direct USB bulk transport built on `nusb`.
///
/// - **Windows 10/11**: Talks directly to Microsoft's inbox signed `winusb.sys` — zero
///   custom `.sys` kernel driver, zero `libusb-1.0.dll`, Secure Boot & HVCI safe.
/// - **Linux**: Talks via `usbfs` and detaches `cdc_acm` on Interface 1 ONLY (leaving
///   Interface 2 microSD card storage mounted).
/// - **macOS**: Talks via `IOKit`.
pub struct NusbBulkTransport {
    label: String,
    _interface: Interface,
    ep_out: Endpoint<Bulk, Out>,
    ep_in: Endpoint<Bulk, In>,
    pending_rx: VecDeque<u8>,
    max_in_packet: usize,
}

impl NusbBulkTransport {
    /// Open the first matching OpenPort 2.0 device (or match an optional serial/filter string).
    pub fn open(filter: Option<&str>) -> Result<Self> {
        let devices = nusb::list_devices()
            .wait()
            .map_err(|e| OpenPortError::Io(format!("enumerate USB devices: {e}")))?;

        let selected = devices
            .into_iter()
            .find(|d| {
                if !is_openport2_vid_pid(d.vendor_id(), d.product_id()) {
                    return false;
                }
                if d.product_id() == OPENPORT2_PID_BOOTLOADER {
                    return false;
                }
                match filter {
                    None | Some("") => true,
                    Some(f) => {
                        let id_str = format!("usb:{:04x}:{:04x}", d.vendor_id(), d.product_id());
                        if f.eq_ignore_ascii_case(&id_str) {
                            return true;
                        }
                        if let Some(sn) = d.serial_number() {
                            if f.contains(sn) {
                                return true;
                            }
                        }
                        false
                    }
                }
            })
            .ok_or_else(|| {
                OpenPortError::DeviceNotFound(
                    "no Tactrix OpenPort 2.0 found on USB (run `openport2 doctor` to check Windows 11 driver status)".into(),
                )
            })?;

        let vid = selected.vendor_id();
        let pid = selected.product_id();
        let label = match selected.serial_number() {
            Some(sn) if !sn.is_empty() => format!("usb:{vid:04x}:{pid:04x}:{sn}"),
            _ => format!("usb:{vid:04x}:{pid:04x}"),
        };

        let device = selected.open().wait().map_err(|e| {
            OpenPortError::Io(format!(
                "failed to open USB device {label}: {e} (on Windows 11 ensure cable uses WinUSB or CDC serial; on Linux install udev rule via `openport2 doctor`)"
            ))
        })?;

        // Claim ONLY CDC Data interface 1 (never Interface 2 mass storage on CC4C).
        let interface = device
            .detach_and_claim_interface(CDC_DATA_INTERFACE)
            .wait()
            .or_else(|_| device.claim_interface(CDC_DATA_INTERFACE).wait())
            .map_err(|e| {
                OpenPortError::Io(format!(
                    "failed to claim OpenPort 2.0 interface {CDC_DATA_INTERFACE} on {label}: {e}"
                ))
            })?;

        let ep_out = interface
            .endpoint::<Bulk, Out>(BULK_OUT_EP)
            .map_err(|e| OpenPortError::Io(format!("open bulk OUT 0x{BULK_OUT_EP:02x}: {e}")))?;
        let mut ep_in = interface
            .endpoint::<Bulk, In>(BULK_IN_EP)
            .map_err(|e| OpenPortError::Io(format!("open bulk IN 0x{BULK_IN_EP:02x}: {e}")))?;

        let max_in_packet = ep_in.max_packet_size().max(64);
        let req_len = (IN_TRANSFER_LEN / max_in_packet).max(1) * max_in_packet;

        // Pre-submit a ring of pending IN transfers (mirroring openport.sys behavior)
        // so zero short packets are ever missed between poll calls.
        for _ in 0..IN_RING_DEPTH {
            let buf = Buffer::new(req_len);
            ep_in.submit(buf);
        }

        Ok(Self {
            label,
            _interface: interface,
            ep_out,
            ep_in,
            pending_rx: VecDeque::with_capacity(4096),
            max_in_packet,
        })
    }

    fn req_in_len(&self) -> usize {
        (IN_TRANSFER_LEN / self.max_in_packet).max(1) * self.max_in_packet
    }
}

impl Transport for NusbBulkTransport {
    fn name(&self) -> &str {
        &self.label
    }

    fn kind(&self) -> &str {
        "usb_bulk"
    }

    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        // Bound individual USB writes to 4096 bytes for clone/firmware stability.
        for chunk in data.chunks(4096) {
            let buf = Buffer::from(chunk.to_vec());
            let completion = self.ep_out.transfer_blocking(buf, Duration::from_secs(2));
            completion.status.map_err(|e| {
                OpenPortError::Io(format!("USB bulk write failed on {}: {e}", self.label))
            })?;
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize> {
        if !self.pending_rx.is_empty() {
            return Ok(self.drain_pending(buf));
        }

        // Ensure ring stays populated
        while self.ep_in.pending() < IN_RING_DEPTH {
            self.ep_in.submit(Buffer::new(self.req_in_len()));
        }

        let Some(completion) = self.ep_in.wait_next_complete(timeout) else {
            return Ok(0);
        };

        let status = completion.status;
        let received = completion.buffer;
        // Immediately recycle transfer slot into the ring
        self.ep_in.submit(Buffer::new(self.req_in_len()));

        match status {
            Ok(()) => {
                self.pending_rx.extend(received.iter().copied());
                Ok(self.drain_pending(buf))
            }
            Err(TransferError::Cancelled) => Ok(0),
            Err(e) => Err(OpenPortError::Io(format!(
                "USB bulk read failed on {}: {e}",
                self.label
            ))),
        }
    }
}

impl NusbBulkTransport {
    fn drain_pending(&mut self, dst: &mut [u8]) -> usize {
        let mut n = 0;
        while n < dst.len() {
            if let Some(b) = self.pending_rx.pop_front() {
                dst[n] = b;
                n += 1;
            } else {
                break;
            }
        }
        n
    }
}
