//! FunctionFS: descriptors, ep0 events and queued (AIO) bulk reads.

use anyhow::{bail, ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::Duration;

/// FunctionFS allocates each request contiguously, so requests stay small and several are queued.
const REQUEST: usize = 64 * 1024;
const DEPTH: usize = 8;
const PACKET: usize = 512;
const FIFO_FLUSH: libc::c_ulong = 0x6702; // _IO('g', 2)

#[derive(Debug, Clone, Copy)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub length: u16,
}

impl Setup {
    pub fn is_in(&self) -> bool {
        self.request_type & 0x80 != 0
    }
}

#[derive(Debug)]
pub enum Event {
    Enable,
    Disable,
    Suspend,
    Resume,
    Setup(Setup),
    Other,
}

pub struct Ep0(File);

impl Ep0 {
    pub fn open(dir: &Path) -> Result<Self> {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("ep0"))
            .with_context(|| format!("open {}/ep0", dir.display()))?;
        f.write_all(&descriptors()).context("write descriptors")?;
        f.write_all(&strings()).context("write strings")?;
        Ok(Self(f))
    }

    pub fn events(&mut self) -> io::Result<Vec<Event>> {
        let mut buf = [0u8; 12 * 4];
        let n = loop {
            match self.0.read(&mut buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => break r?,
            }
        };
        Ok(buf[..n]
            .chunks_exact(12)
            .map(|e| match e[8] {
                1 | 3 => Event::Disable,
                2 => Event::Enable,
                4 => Event::Setup(Setup {
                    request_type: e[0],
                    request: e[1],
                    length: u16::from_le_bytes([e[6], e[7]]),
                }),
                5 => Event::Suspend,
                6 => Event::Resume,
                _ => Event::Other,
            })
            .collect())
    }

    /// Answers an IN request, truncated to what the host asked for.
    pub fn reply(&mut self, setup: &Setup, data: &[u8]) -> io::Result<()> {
        let n = data.len().min(setup.length as usize);
        self.0.write(&data[..n]).map(drop)
    }

    /// Reads (and thereby acknowledges) the data stage of an OUT request.
    pub fn receive(&mut self, setup: &Setup) -> io::Result<Vec<u8>> {
        let mut buf = vec![0; setup.length as usize];
        let n = self.0.read(&mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Doing I/O in the wrong direction is how FunctionFS stalls ep0.
    pub fn stall(&mut self, setup: &Setup) {
        let _ = if setup.is_in() { self.0.read(&mut []) } else { self.0.write(&[]) };
    }
}

fn descriptors() -> Vec<u8> {
    let mut body = Vec::new();
    for packet in [64u16, PACKET as u16] {
        body.extend([9, 4, 0, 0, 1, 0xff, 0, 0, 1]);
        body.extend([7, 5, 0x01, 2]);
        body.extend(packet.to_le_bytes());
        body.push(0);
    }
    let mut out = Vec::new();
    // Magic v2, total length, flags (full + high speed), descriptor count per speed.
    for v in [3u32, 20 + body.len() as u32, 1 | 2, 2, 2] {
        out.extend(v.to_le_bytes());
    }
    out.extend(body);
    out
}

fn strings() -> Vec<u8> {
    let mut out = Vec::new();
    let text = b"GUD USB Display\0";
    for v in [2u32, 16 + 2 + text.len() as u32, 1, 1] {
        out.extend(v.to_le_bytes());
    }
    out.extend(0x0409u16.to_le_bytes());
    out.extend(text);
    out
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Iocb {
    data: u64,
    key: u32,
    rw_flags: u32,
    opcode: u16,
    reqprio: i16,
    fildes: u32,
    buf: u64,
    nbytes: u64,
    offset: i64,
    reserved2: u64,
    flags: u32,
    resfd: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct IoEvent {
    data: u64,
    obj: u64,
    res: i64,
    res2: i64,
}

pub struct BulkOut {
    ep: File,
    ctx: libc::c_ulong,
}

impl BulkOut {
    pub fn open(dir: &Path) -> Result<Self> {
        let ep = OpenOptions::new().read(true).open(dir.join("ep1")).context("open ep1")?;
        let mut ctx: libc::c_ulong = 0;
        let r = unsafe { libc::syscall(libc::SYS_io_setup, DEPTH, &mut ctx) };
        ensure!(r == 0, "io_setup: {}", io::Error::last_os_error());
        Ok(Self { ep, ctx })
    }

    /// Reads exactly `len` bytes. `abandoned` is polled while the bus is quiet; returning true
    /// cancels the transfer (the host gave up on it).
    pub fn read(&mut self, buf: &mut Vec<u8>, len: usize, abandoned: impl Fn() -> bool) -> Result<()> {
        // The kernel rounds the last request up to a whole packet.
        buf.resize(len.next_multiple_of(PACKET), 0);
        let mut iocbs = [Iocb::default(); DEPTH];
        let (mut submitted, mut done, mut inflight) = (0, 0, 0usize);
        let mut busy = [false; DEPTH];
        let mut failure: Option<String> = None;

        while done < len || inflight > 0 {
            while failure.is_none() && submitted < len {
                let Some(slot) = busy.iter().position(|b| !b) else { break };
                let n = REQUEST.min(len - submitted);
                iocbs[slot] = Iocb {
                    data: slot as u64,
                    fildes: self.ep.as_raw_fd() as u32,
                    buf: buf[submitted..].as_mut_ptr() as u64,
                    nbytes: n as u64,
                    ..Default::default()
                };
                let mut p: *mut Iocb = &mut iocbs[slot];
                let r = unsafe { libc::syscall(libc::SYS_io_submit, self.ctx, 1usize, &mut p) };
                if r != 1 {
                    failure = Some(format!("io_submit: {}", io::Error::last_os_error()));
                    break;
                }
                busy[slot] = true;
                inflight += 1;
                submitted += n;
            }
            if inflight == 0 {
                break;
            }
            let mut events = [IoEvent::default(); DEPTH];
            let mut timeout = libc::timespec { tv_sec: 0, tv_nsec: 100_000_000 };
            let n = unsafe {
                libc::syscall(
                    libc::SYS_io_getevents, self.ctx, 1usize, DEPTH, events.as_mut_ptr(), &mut timeout,
                )
            };
            for e in &events[..n.max(0) as usize] {
                let slot = e.data as usize;
                busy[slot] = false;
                inflight -= 1;
                if e.res == iocbs[slot].nbytes as i64 {
                    done += e.res as usize;
                } else if failure.is_none() {
                    failure = Some(format!("bulk read returned {} of {}", e.res, iocbs[slot].nbytes));
                }
            }
            if n == 0 && failure.is_none() && abandoned() {
                failure = Some("transfer abandoned by host".into());
            }
            // The kernel still owns the buffer until every request has completed.
            if failure.is_some() {
                for slot in (0..DEPTH).filter(|&s| busy[s]) {
                    let mut ev = IoEvent::default();
                    unsafe { libc::syscall(libc::SYS_io_cancel, self.ctx, &mut iocbs[slot], &mut ev) };
                }
            }
        }
        if let Some(e) = failure {
            unsafe { libc::ioctl(self.ep.as_raw_fd(), FIFO_FLUSH as _) };
            bail!(e);
        }
        Ok(())
    }
}

/// Binds the prepared gadget to the first USB device controller, waiting for one to appear.
pub fn bind_udc(gadget: &Path) -> Result<()> {
    let attr = gadget.join("UDC");
    loop {
        if let Some(udc) = std::fs::read_dir("/sys/class/udc")?.next() {
            let name = udc?.file_name();
            return std::fs::write(&attr, name.as_encoded_bytes())
                .with_context(|| format!("bind {}", attr.display()));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
