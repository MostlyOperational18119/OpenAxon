//! USB HID protocol spoken by the Axon programming adapter.
//!
//! Every exchange is a 64-byte output report with report ID 4:
//!
//! ```text
//! request:  [0x04, cmd, addr_hi, addr_lo, len (<= 59), data...]
//! response: [id, ack (!= 0), err (== 0 for reads), ?, ?, data...]
//! ```

use std::thread::sleep;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use hidapi::{HidApi, HidDevice};

use crate::config::{CONFIG_LEN, ConfigBlock, Identity};

pub const VID: u16 = 0x0471;
pub const PID: u16 = 0x13AA;

const REPORT_ID: u8 = 0x04;
const REPORT_LEN: usize = 64;
const MAX_CHUNK: usize = 59;
const READ_TIMEOUT_MS: i32 = 1000;

pub mod cmd {
    pub const ADAPTER_MODE_WRITE: u8 = 0x90;
    pub const ADAPTER_MODE_READ: u8 = 0x91;
    pub const IDENTIFY: u8 = 0x8A;
    pub const READ_CONFIG: u8 = 0xCD;
    pub const WRITE_CONFIG: u8 = 0xCB;
    pub const FACTORY_RESET: u8 = 0x5A;
    pub const BOOT_ENTER: u8 = 0x80;
    pub const BOOT_KEY: u8 = 0x81;
    pub const BOOT_DATA: u8 = 0x82;
    pub const BOOT_EXIT: u8 = 0x83;
}

pub type Report = [u8; REPORT_LEN];

/// A USB-level failure (adapter unplugged or unresponsive), as opposed to the
/// adapter answering with an error status (e.g. no servo attached).
#[derive(Debug)]
pub struct DeviceError(pub String);

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DeviceError {}

/// True if `e` means the adapter itself is gone.
pub fn is_device_error(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DeviceError>().is_some()
}

/// Raw report transport (a trait so the protocol can be tested without hardware).
pub trait Transport {
    fn write(&mut self, report: &Report) -> Result<()>;
    fn read(&mut self) -> Result<Report>;
    /// Discard any input reports already queued.
    fn drain(&mut self) {}
}

pub struct HidTransport {
    dev: HidDevice,
}

impl Transport for HidTransport {
    fn write(&mut self, report: &Report) -> Result<()> {
        self.dev.write(report).map_err(|e| DeviceError(format!("HID write failed: {e}")))?;
        Ok(())
    }

    fn read(&mut self) -> Result<Report> {
        let mut buf = [0u8; REPORT_LEN + 1];
        let n = self
            .dev
            .read_timeout(&mut buf, READ_TIMEOUT_MS)
            .map_err(|e| DeviceError(format!("HID read failed: {e}")))?;
        if n == 0 {
            return Err(DeviceError("timed out waiting for the adapter to respond".into()).into());
        }
        let mut r = [0u8; REPORT_LEN];
        let n = n.min(REPORT_LEN);
        r[..n].copy_from_slice(&buf[..n]);
        Ok(r)
    }

    fn drain(&mut self) {
        let mut buf = [0u8; REPORT_LEN + 1];
        while matches!(self.dev.read_timeout(&mut buf, 0), Ok(n) if n > 0) {}
    }
}

/// Information about a connected adapter.
#[derive(Clone, Debug)]
pub struct AdapterInfo {
    pub product: String,
    pub manufacturer: String,
    pub serial: String,
}

pub struct Programmer<T: Transport = HidTransport> {
    t: T,
    pub trace: bool,
    pub info: Option<AdapterInfo>,
}

impl Programmer<HidTransport> {
    /// Open the first connected adapter and run the original's start-up handshake.
    pub fn open(trace: bool) -> Result<Self> {
        let api = HidApi::new().context("could not initialise HID")?;
        let devinfo = api
            .device_list()
            .find(|d| d.vendor_id() == VID && d.product_id() == PID)
            .ok_or_else(|| anyhow!(
                "no Axon programming adapter found (USB {VID:04x}:{PID:04x}). \
                 Is it plugged in?{}",
                if cfg!(target_os = "linux") {
                    " On Linux, make sure the udev rule from udev/ is installed."
                } else {
                    ""
                }
            ))?;
        let info = AdapterInfo {
            product: devinfo.product_string().unwrap_or_default().to_string(),
            manufacturer: devinfo.manufacturer_string().unwrap_or_default().to_string(),
            serial: devinfo.serial_number().unwrap_or_default().to_string(),
        };
        let dev = devinfo.open_device(&api).context("could not open the adapter")?;
        let mut p = Programmer { t: HidTransport { dev }, trace, info: Some(info) };
        p.init_adapter()?;
        Ok(p)
    }
}

impl<T: Transport> Programmer<T> {
    pub fn with_transport(t: T) -> Self {
        Programmer { t, trace: false, info: None }
    }

    fn send(&mut self, r: &Report) -> Result<()> {
        if self.trace {
            eprintln!("-> {}", crate::config::hex(&r[..16]));
        }
        self.t.write(r)
    }

    fn recv(&mut self) -> Result<Report> {
        let r = self.t.read()?;
        if self.trace {
            eprintln!("<- {}", crate::config::hex(&r[..16]));
        }
        Ok(r)
    }

    fn header(cmd: u8, addr: u16, len: u8) -> Report {
        let mut r = [0u8; REPORT_LEN];
        r[0] = REPORT_ID;
        r[1] = cmd;
        r[2..4].copy_from_slice(&addr.to_be_bytes());
        r[4] = len;
        r
    }

    /// Chunked memory-style read (identify, config, adapter mode, reset).
    pub fn read_mem(&mut self, cmd: u8, addr: u16, len: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let mut addr = addr;
        while out.len() < len {
            let n = (len - out.len()).min(MAX_CHUNK);
            sleep(Duration::from_millis(25));
            self.t.drain();
            self.send(&Self::header(cmd, addr, n as u8))?;
            let r = self.recv()?;
            if r[1] == 0 || r[2] != 0 {
                bail!("adapter rejected command 0x{cmd:02X} (status {:02X} {:02X})", r[1], r[2]);
            }
            out.extend_from_slice(&r[5..5 + n]);
            addr += n as u16;
        }
        Ok(out)
    }

    /// Chunked memory-style write.
    pub fn write_mem(&mut self, cmd: u8, addr: u16, data: &[u8]) -> Result<()> {
        let mut addr = addr;
        for chunk in data.chunks(MAX_CHUNK) {
            sleep(Duration::from_millis(25));
            self.t.drain();
            let mut r = Self::header(cmd, addr, chunk.len() as u8);
            r[5..5 + chunk.len()].copy_from_slice(chunk);
            self.send(&r)?;
            let resp = self.recv()?;
            if resp[1] == 0 {
                bail!("adapter rejected write command 0x{cmd:02X}");
            }
            addr += chunk.len() as u16;
        }
        Ok(())
    }

    /// Make sure the adapter is in normal (mode 1) operation.
    pub fn init_adapter(&mut self) -> Result<()> {
        let buf = self.read_mem(cmd::ADAPTER_MODE_READ, 0, 32)?;
        if buf[0] == 1 {
            return Ok(());
        }
        self.write_mem(cmd::ADAPTER_MODE_WRITE, 0x0100, &buf)?;
        let buf = self.read_mem(cmd::ADAPTER_MODE_READ, 0, 32)?;
        if buf[0] != 1 {
            bail!("adapter did not enter normal mode");
        }
        Ok(())
    }

    /// Identify the attached servo. Fails if no servo is plugged in.
    pub fn identify(&mut self) -> Result<Identity> {
        let b = self
            .read_mem(cmd::IDENTIFY, 0, 4)
            .context("no servo detected — check that it is plugged into the adapter")?;
        Ok(Identity { raw: [b[0], b[1], b[2], b[3]] })
    }

    pub fn read_config(&mut self) -> Result<ConfigBlock> {
        let b = self.read_mem(cmd::READ_CONFIG, 0, CONFIG_LEN).context("could not read parameters")?;
        ConfigBlock::from_slice(&b)
    }

    pub fn write_config(&mut self, c: &ConfigBlock) -> Result<()> {
        self.write_mem(cmd::WRITE_CONFIG, 0, &c.0).context("could not write parameters")
    }

    /// Restore factory defaults ("Default" button).
    pub fn factory_reset(&mut self) -> Result<()> {
        let b = self.read_mem(cmd::FACTORY_RESET, 0, 1)?;
        if b[0] != 0xAA {
            bail!("servo refused factory reset (returned 0x{:02X})", b[0]);
        }
        Ok(())
    }

    // ------------------------------------------------------ bootloader I/O

    /// Raw adapter mode switch used around firmware updates: `[4, 0x90, mode]`.
    pub fn set_adapter_mode_raw(&mut self, mode: u8) -> Result<()> {
        let mut r = [0u8; REPORT_LEN];
        r[0] = REPORT_ID;
        r[1] = cmd::ADAPTER_MODE_WRITE;
        r[2] = mode;
        self.send(&r)?;
        self.recv()?;
        Ok(())
    }

    /// Bootloader packet: `[4, cmd, len, payload...]`. No response is read.
    pub fn boot_send(&mut self, cmd: u8, payload: &[u8]) -> Result<()> {
        let mut r = [0u8; REPORT_LEN];
        r[0] = REPORT_ID;
        r[1] = cmd;
        r[2] = payload.len() as u8;
        r[3..3 + payload.len()].copy_from_slice(payload);
        self.t.drain();
        self.send(&r)
    }

    pub fn boot_recv(&mut self, n: usize) -> Result<Vec<u8>> {
        let r = self.recv()?;
        if r[1] == 0 || r[2] != 0 {
            bail!("bootloader error (status {:02X} {:02X})", r[1], r[2]);
        }
        Ok(r[5..5 + n].to_vec())
    }
}

#[cfg(test)]
pub mod mock {
    use super::*;
    use std::collections::VecDeque;

    /// Records writes and replays canned responses.
    #[derive(Default)]
    pub struct Mock {
        pub written: Vec<Report>,
        pub responses: VecDeque<Report>,
    }

    impl Transport for Mock {
        fn write(&mut self, r: &Report) -> Result<()> {
            self.written.push(*r);
            Ok(())
        }
        fn read(&mut self) -> Result<Report> {
            self.responses.pop_front().ok_or_else(|| anyhow!("no response"))
        }
    }

    pub fn ok(data: &[u8]) -> Report {
        let mut r = [0u8; REPORT_LEN];
        r[0] = 4;
        r[1] = 1;
        r[5..5 + data.len()].copy_from_slice(data);
        r
    }

    #[test]
    fn chunked_read() {
        let mut m = Mock::default();
        m.responses.push_back(ok(&[1; 59]));
        m.responses.push_back(ok(&[2; 36]));
        let mut p = Programmer::with_transport(m);
        let c = p.read_config().unwrap();
        assert_eq!(c.0[58], 1);
        assert_eq!(c.0[59], 2);
        let w = &p.t.written;
        assert_eq!(&w[0][..5], &[4, 0xCD, 0, 0, 59]);
        assert_eq!(&w[1][..5], &[4, 0xCD, 0, 59, 36]);
    }
}
