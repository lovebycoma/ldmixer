//! USB transport to an Audient iD interface.
//!
//! The firmware accepts its class control requests addressed to *any* of its
//! interfaces. lD Mixer claims the spare DFU interface, which no kernel
//! driver binds, so `snd-usb-audio` keeps the audio interfaces and playback
//! continues while the mixer is connected. Nothing here detaches a kernel
//! driver or resets the device.
//!
//! The [`ControlIo`] trait abstracts the three raw requests so the rest of
//! the program can run against the real device or the in-memory
//! [`crate::mock::MockDevice`].

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use rusb::{Context, DeviceHandle, UsbContext};

use crate::protocol::{self, entity, Profile, REQ_CUR, REQ_MEM, RT_GET, RT_SET};

const WRITE_TIMEOUT: Duration = Duration::from_millis(250);
const READ_TIMEOUT: Duration = Duration::from_millis(150);

/// USB interface classes the firmware exposes as spare control targets.
const CLASS_APPLICATION: u8 = 0xfe; // DFU
const CLASS_VENDOR: u8 = 0xff;

/// Identity of a connected device.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub profile: &'static Profile,
    pub serial: Option<String>,
    pub firmware: u16,
    pub interface: u8,
    pub mock: bool,
}

/// Raw control requests plus typed helpers built on them.
pub trait ControlIo: Send {
    fn info(&self) -> &DeviceInfo;
    /// SET_CUR on `ent`, `selector`, `channel`.
    fn set(&self, ent: u8, selector: u8, channel: u8, data: &[u8]) -> Result<()>;
    /// GET_CUR on `ent`, `selector`, `channel`; returns exactly `len` bytes.
    fn get(&self, ent: u8, selector: u8, channel: u8, len: usize) -> Result<Vec<u8>>;
    /// GET_MEM block read (meters).
    fn get_mem(&self, ent: u8, offset: u16, len: usize) -> Result<Vec<u8>>;

    fn profile(&self) -> &'static Profile {
        self.info().profile
    }

    fn get_u8(&self, ent: u8, selector: u8, channel: u8) -> Result<u8> {
        Ok(self.get(ent, selector, channel, 1)?[0])
    }

    fn get_i16(&self, ent: u8, selector: u8, channel: u8) -> Result<i16> {
        let b = self.get(ent, selector, channel, 2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn get_i32(&self, ent: u8, selector: u8, channel: u8) -> Result<i32> {
        let b = self.get(ent, selector, channel, 4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn set_u8(&self, ent: u8, selector: u8, channel: u8, v: u8) -> Result<()> {
        self.set(ent, selector, channel, &[v])
    }

    fn set_i16(&self, ent: u8, selector: u8, channel: u8, v: i16) -> Result<()> {
        self.set(ent, selector, channel, &v.to_le_bytes())
    }

    fn set_i32(&self, ent: u8, selector: u8, channel: u8, v: i32) -> Result<()> {
        self.set(ent, selector, channel, &v.to_le_bytes())
    }

    fn set_mixer_cell(&self, cell: usize, raw: i16) -> Result<()> {
        self.set_i16(entity::MIXER, protocol::MIXER_CELL_SELECTOR, cell as u8, raw)
    }

    fn get_mixer_cell(&self, cell: usize) -> Result<i16> {
        self.get_i16(entity::MIXER, protocol::MIXER_CELL_SELECTOR, cell as u8)
    }

    fn set_route(&self, out: u8, code: u8) -> Result<()> {
        if out >= self.profile().routing_outputs {
            bail!("routing output {out} out of range");
        }
        self.set_u8(entity::ROUTING, protocol::ROUTING_SELECTOR, out, code)
    }

    fn get_route(&self, out: u8) -> Result<u8> {
        self.get_u8(entity::ROUTING, protocol::ROUTING_SELECTOR, out)
    }

    fn set_phase(&self, input: u8, on: bool) -> Result<()> {
        self.set_u8(entity::INPUT, protocol::PHASE_SELECTOR, input + 1, on as u8)
    }

    /// Input meters, one level per mixer node in dBFS (`None` = silence).
    ///
    /// Measured on an iD24: each node is a little-endian uint16 holding the
    /// linear peak amplitude, 65535 = full scale (see `protocol::meter_to_db`).
    fn read_input_meters(&self, nodes: usize) -> Result<Vec<Option<f32>>> {
        let buf = self.get_mem(entity::MIXER, 0, nodes * 2)?;
        if buf.len() < nodes * 2 {
            bail!("short meter block ({} bytes)", buf.len());
        }
        Ok((0..nodes)
            .map(|i| {
                protocol::meter_to_db(u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]))
            })
            .collect())
    }

    fn sample_rate(&self) -> Result<i32> {
        self.get_i32(entity::SAMPLE_RATE, 0x01, 0)
    }

    /// Optical port format; `output` false = input port. 0 = ADAT, 1 = S/PDIF.
    fn optical_mode(&self, output: bool) -> Result<i32> {
        if output {
            self.get_i32(entity::OPTICAL_OUT, 0x01, 0)
        } else {
            self.get_i32(entity::OPTICAL_IN, 0x00, 0)
        }
    }

    fn set_optical_mode(&self, output: bool, mode: i32) -> Result<()> {
        if output {
            self.set_i32(entity::OPTICAL_OUT, 0x01, 0, mode)
        } else {
            self.set_i32(entity::OPTICAL_IN, 0x00, 0, mode)
        }
    }
}

/// A device found on the bus, before it is opened.
#[derive(Clone, Debug)]
pub struct Found {
    pub product_id: u16,
    pub bus: u8,
    pub address: u8,
    pub model: Option<&'static str>,
    pub supported: bool,
}

/// List every Audient device on the bus.
pub fn scan() -> Result<Vec<Found>> {
    let ctx = Context::new()?;
    let mut out = Vec::new();
    for dev in ctx.devices()?.iter() {
        let Ok(desc) = dev.device_descriptor() else { continue };
        if desc.vendor_id() != protocol::VENDOR_ID {
            continue;
        }
        let pid = desc.product_id();
        out.push(Found {
            product_id: pid,
            bus: dev.bus_number(),
            address: dev.address(),
            model: protocol::model_name(pid),
            supported: protocol::profile_for(pid).is_some(),
        });
    }
    Ok(out)
}

/// Errors that mean the device went away (unplugged or suspended).
pub fn is_gone(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<rusb::Error>(),
        Some(rusb::Error::NoDevice) | Some(rusb::Error::NotFound) | Some(rusb::Error::Io)
    )
}

/// The control interface is claimed by someone else.
#[derive(Debug)]
pub struct DeviceBusy {
    pub model: &'static str,
    /// Other processes of this user that have the device node open (the
    /// likely claimants). Other users' processes cannot be seen.
    pub holders: Vec<Holder>,
}

impl std::fmt::Display for DeviceBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<String> = self.holders.iter().map(|h| format!("{} (pid {})", h.describe(), h.pid)).collect();
        if names.is_empty() {
            write!(f, "the {} is in use by another program", self.model)
        } else {
            write!(f, "the {} is in use by another program: {}", self.model, names.join(", "))
        }
    }
}

impl std::error::Error for DeviceBusy {}

/// A process that has a USB device node open.
#[derive(Clone, Debug)]
pub struct Holder {
    pub pid: i32,
    /// Its command line, program first.
    pub cmdline: Vec<String>,
    /// Its `XDG_RUNTIME_DIR` when it started (where an lD Mixer daemon
    /// put its socket).
    pub runtime_dir: Option<std::ffi::OsString>,
}

impl Holder {
    /// True for an `ldmixer daemon` process.
    pub fn is_ldmixer_daemon(&self) -> bool {
        let prog = self.cmdline.first().map(|p| p.rsplit('/').next().unwrap_or(p));
        prog == Some("ldmixer") && self.cmdline.iter().skip(1).any(|a| a == "daemon")
    }

    fn describe(&self) -> String {
        if self.is_ldmixer_daemon() {
            return "another lD Mixer service".into();
        }
        match self.cmdline.first() {
            Some(p) => p.rsplit('/').next().unwrap_or(p).to_string(),
            None => "unknown".into(),
        }
    }
}

/// Processes (other than this one) with `/dev/bus/usb/<bus>/<addr>` open.
/// Reads `/proc` only; processes of other users are not readable and are
/// left out.
pub fn usb_holders(bus: u8, addr: u8) -> Vec<Holder> {
    let node = std::path::PathBuf::from(format!("/dev/bus/usb/{bus:03}/{addr:03}"));
    let me = std::process::id() as i32;
    let Ok(procs) = std::fs::read_dir("/proc") else { return Vec::new() };
    let mut out = Vec::new();
    for entry in procs.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        if pid == me {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else { continue };
        let open = fds.flatten().any(|fd| std::fs::read_link(fd.path()).is_ok_and(|t| t == node));
        if !open {
            continue;
        }
        let split = |bytes: Vec<u8>| -> Vec<Vec<u8>> {
            bytes.split(|&b| b == 0).filter(|s| !s.is_empty()).map(<[u8]>::to_vec).collect()
        };
        let cmdline = std::fs::read(entry.path().join("cmdline"))
            .map(|b| split(b).into_iter().map(|a| String::from_utf8_lossy(&a).into_owned()).collect())
            .unwrap_or_default();
        let runtime_dir = std::fs::read(entry.path().join("environ")).ok().and_then(|b| {
            use std::os::unix::ffi::OsStringExt;
            split(b)
                .into_iter()
                .find_map(|kv| kv.strip_prefix(b"XDG_RUNTIME_DIR=").map(|v| std::ffi::OsString::from_vec(v.to_vec())))
        });
        out.push(Holder { pid, cmdline, runtime_dir });
    }
    out
}

/// An opened USB device with its control interface claimed.
pub struct UsbDevice {
    handle: DeviceHandle<Context>,
    info: DeviceInfo,
}

impl UsbDevice {
    /// Open the first supported Audient device.
    pub fn open() -> Result<UsbDevice> {
        let ctx = Context::new()?;
        let mut unsupported = None;
        for dev in ctx.devices()?.iter() {
            let Ok(desc) = dev.device_descriptor() else { continue };
            if desc.vendor_id() != protocol::VENDOR_ID {
                continue;
            }
            let Some(profile) = protocol::profile_for(desc.product_id()) else {
                unsupported = protocol::model_name(desc.product_id());
                continue;
            };
            let iface = find_control_interface(&dev)
                .ok_or_else(|| anyhow!("{} exposes no spare control interface", profile.name))?;
            let handle = dev.open().map_err(|e| match e {
                rusb::Error::Access => anyhow!(
                    "permission denied opening the {} (USB {:03}/{:03}); install the udev rule (see README)",
                    profile.name,
                    dev.bus_number(),
                    dev.address()
                ),
                e => anyhow::Error::from(e).context("opening USB device"),
            })?;
            // Only claim an interface that no kernel driver owns; never detach.
            if handle.kernel_driver_active(iface).unwrap_or(false) {
                bail!(
                    "interface {iface} of the {} is owned by a kernel driver; refusing to detach it",
                    profile.name
                );
            }
            handle.claim_interface(iface).map_err(|e| match e {
                rusb::Error::Busy => anyhow::Error::new(DeviceBusy {
                    model: profile.name,
                    holders: usb_holders(dev.bus_number(), dev.address()),
                }),
                e => anyhow::Error::from(e).context(format!("claiming interface {iface}")),
            })?;
            let serial = handle.read_serial_number_string_ascii(&desc).ok();
            let v = desc.device_version();
            let firmware =
                ((v.major() as u16) << 8) | ((v.minor() as u16) << 4) | v.sub_minor() as u16;
            let info = DeviceInfo { profile, serial, firmware, interface: iface, mock: false };
            return Ok(UsbDevice { handle, info });
        }
        match unsupported {
            Some(name) => bail!("found an Audient {name}, which lD Mixer does not support yet"),
            None => bail!("no Audient iD interface found"),
        }
    }

    fn windex(&self, ent: u8) -> u16 {
        ((ent as u16) << 8) | self.info.interface as u16
    }
}

impl ControlIo for UsbDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn set(&self, ent: u8, selector: u8, channel: u8, data: &[u8]) -> Result<()> {
        let wvalue = ((selector as u16) << 8) | channel as u16;
        let n = self
            .handle
            .write_control(RT_SET, REQ_CUR, wvalue, self.windex(ent), data, WRITE_TIMEOUT)?;
        if n != data.len() {
            bail!("short write ({n} of {})", data.len());
        }
        Ok(())
    }

    fn get(&self, ent: u8, selector: u8, channel: u8, len: usize) -> Result<Vec<u8>> {
        let wvalue = ((selector as u16) << 8) | channel as u16;
        let mut buf = vec![0u8; len];
        let n = self
            .handle
            .read_control(RT_GET, REQ_CUR, wvalue, self.windex(ent), &mut buf, READ_TIMEOUT)?;
        if n != len {
            bail!("short read ({n} of {len})");
        }
        Ok(buf)
    }

    fn get_mem(&self, ent: u8, offset: u16, len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; len];
        let n = self
            .handle
            .read_control(RT_GET, REQ_MEM, offset, self.windex(ent), &mut buf, READ_TIMEOUT)?;
        buf.truncate(n);
        Ok(buf)
    }
}

impl Drop for UsbDevice {
    fn drop(&mut self) {
        let _ = self.handle.release_interface(self.info.interface);
    }
}

fn find_control_interface(dev: &rusb::Device<Context>) -> Option<u8> {
    let config = dev.active_config_descriptor().ok()?;
    for iface in config.interfaces() {
        for alt in iface.descriptors() {
            if alt.class_code() == CLASS_APPLICATION || alt.class_code() == CLASS_VENDOR {
                return Some(alt.interface_number());
            }
        }
    }
    None
}

/// Open the real device, or the mock when `mock` is set.
pub fn open(mock: bool) -> Result<Box<dyn ControlIo>> {
    if mock {
        Ok(Box::new(crate::mock::MockDevice::new()))
    } else {
        Ok(Box::new(UsbDevice::open()?))
    }
}
