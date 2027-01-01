//! Raspberry Pi side of a USB display: speaks GUD over FunctionFS and shows the result on HDMI.

#[allow(dead_code)] // the pointer is for pizero-monitor-net
mod display;
mod ffs;
mod gud;
mod session;

use anyhow::{bail, Context, Result};
use display::Card;
use drm::control::Mode;
use ffs::{BulkOut, Ep0, Event, Setup};
use gud::{Format, SetBuffer};
use session::{Session, Stats};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

/// Set by SIGTERM: report the monitor as unplugged so the host drops the output cleanly, then exit.
static LEAVING: AtomicBool = AtomicBool::new(false);
/// The host polls the connector every 10 seconds.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(12);

const MIN: (u16, u16) = (640, 480);
/// vc4 on this board cannot drive the panel's native 2560x1600.
const MAX: (u16, u16) = (1920, 1200);

struct Options {
    ffs: PathBuf,
    gadget: PathBuf,
    card: String,
    format: Format,
    max_buffer: usize,
    lz4: bool,
    prefer: (u16, u16),
    stats: bool,
}

fn options() -> Result<Options> {
    let mut o = Options {
        ffs: "/run/pizero-monitor/ffs".into(),
        gadget: "/sys/kernel/config/usb_gadget/pizero-monitor".into(),
        card: "/dev/dri/card0".into(),
        format: Format::Xrgb8888,
        max_buffer: 2048 * 1024,
        lz4: true,
        prefer: (1920, 1080),
        stats: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--ffs" => o.ffs = value()?.into(),
            "--gadget" => o.gadget = value()?.into(),
            "--card" => o.card = value()?,
            "--format" => {
                o.format = match value()?.as_str() {
                    "xrgb8888" => Format::Xrgb8888,
                    "rgb565" => Format::Rgb565,
                    f => bail!("unknown format {f}"),
                }
            }
            "--max-buffer-kib" => o.max_buffer = value()?.parse::<usize>()?.clamp(64, 16384) * 1024,
            "--prefer" => {
                let v = value()?;
                let (w, h) = v.split_once('x').context("--prefer WxH")?;
                o.prefer = (w.parse()?, h.parse()?);
            }
            "--no-lz4" => o.lz4 = false,
            "--stats" => o.stats = true,
            _ => bail!("unknown option {a}"),
        }
    }
    Ok(o)
}

struct Device {
    o: Options,
    ep0: Ep0,
    card: Arc<Card>,
    modes: Vec<Mode>,
    edid: Vec<u8>,
    status: u8,
    checked: Option<Mode>,
    active: Option<Mode>,
    session: Option<Session>,
    bulk: Option<BulkOut>,
    stats: Arc<Stats>,
}

impl Device {
    fn refresh_output(&mut self) {
        let out = self.card.output(true).ok().flatten();
        (self.modes, self.edid) = match out {
            Some(o) => (usable_modes(o.modes, self.o.prefer), o.edid),
            None => Default::default(),
        };
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Setup(s) => {
                let r = if s.is_in() { self.get(&s) } else { self.set(&s) };
                if let Err(e) = r {
                    eprintln!("ep0 request {:#04x}: {e:#}", s.request);
                }
            }
            // The Pi powers its own port, so an unplugged cable shows up as a suspended bus.
            Event::Disable | Event::Suspend => self.stop(),
            Event::Resume => self.start(),
            Event::Enable | Event::Other => {}
        }
    }

    fn get(&mut self, s: &Setup) -> Result<()> {
        let status = std::mem::replace(&mut self.status, gud::STATUS_OK);
        let data = match s.request {
            gud::GET_STATUS => vec![status],
            gud::GET_DESCRIPTOR => gud::descriptor(self.o.max_buffer, self.o.lz4, MIN, MAX),
            gud::GET_FORMATS => vec![self.o.format.code()],
            gud::GET_PROPERTIES | gud::GET_CONNECTOR_PROPERTIES => vec![],
            gud::GET_CONNECTORS => gud::connector().to_vec(),
            gud::GET_CONNECTOR_STATUS => {
                let on = matches!(self.card.connected(false), Ok(Some(_)));
                if on == self.modes.is_empty() {
                    self.refresh_output();
                }
                vec![(!self.modes.is_empty() && !LEAVING.load(Relaxed)) as u8]
            }
            gud::GET_CONNECTOR_MODES => {
                self.modes.iter().enumerate().flat_map(|(i, m)| gud::encode_mode(m, i == 0)).collect()
            }
            gud::GET_CONNECTOR_EDID => self.edid.clone(),
            _ => {
                self.status = gud::STATUS_NOT_SUPPORTED;
                self.ep0.stall(s);
                bail!("unsupported");
            }
        };
        Ok(self.ep0.reply(s, &data)?)
    }

    fn set(&mut self, s: &Setup) -> Result<()> {
        let data = self.ep0.receive(s)?;
        let first = data.first().copied().unwrap_or(0);
        self.status = gud::STATUS_OK;
        match s.request {
            gud::SET_BUFFER => {
                let (Some(mode), Some(session)) = (self.active, &self.session) else {
                    self.status = gud::STATUS_INVALID;
                    bail!("buffer without an active mode");
                };
                let (w, h) = mode.size();
                match SetBuffer::parse(&data, w as usize, h as usize, self.o.format, self.o.max_buffer) {
                    Some(b) => session.announce(b),
                    None => {
                        self.status = gud::STATUS_INVALID;
                        bail!("invalid buffer {data:?}");
                    }
                }
            }
            gud::SET_STATE_CHECK => {
                let wanted = data.get(..gud::MODE_SIZE - 4);
                self.checked =
                    self.modes.iter().find(|m| Some(&gud::encode_mode(m, false)[..gud::MODE_SIZE - 4]) == wanted).copied();
                if self.checked.is_none() || data.get(gud::MODE_SIZE) != Some(&self.o.format.code()) {
                    self.checked = None;
                    self.status = gud::STATUS_INVALID;
                    bail!("unsupported mode or format");
                }
            }
            gud::SET_STATE_COMMIT => {
                self.stop();
                self.active = self.checked;
                self.start();
            }
            gud::SET_CONTROLLER_ENABLE if first == 0 => {
                self.stop();
                self.active = None;
                if LEAVING.load(Relaxed) {
                    std::process::exit(0);
                }
            }
            gud::SET_DISPLAY_ENABLE if first == 0 => self.stop(),
            gud::SET_DISPLAY_ENABLE => self.start(),
            gud::SET_CONTROLLER_ENABLE | gud::SET_CONNECTOR_FORCE_DETECT => {}
            _ => {
                self.status = gud::STATUS_NOT_SUPPORTED;
                bail!("unsupported");
            }
        }
        Ok(())
    }

    fn start(&mut self) {
        let (Some(mode), Some(bulk)) = (self.active, self.bulk.take()) else { return };
        eprintln!("display on: {}x{}@{}", mode.size().0, mode.size().1, mode.vrefresh());
        match Session::start(self.card.clone(), mode, self.o.format, self.o.max_buffer, bulk, self.stats.clone()) {
            Ok(s) => self.session = Some(s),
            Err(e) => {
                // Out of threads or memory: let systemd start over with a clean state.
                eprintln!("cannot start session: {e:#}");
                std::process::exit(1);
            }
        }
    }

    fn stop(&mut self) {
        if let Some(s) = self.session.take() {
            self.bulk = Some(s.stop());
            eprintln!("display off");
        }
    }
}

/// Progressive modes the board can drive, preferred one first.
fn usable_modes(modes: Vec<Mode>, prefer: (u16, u16)) -> Vec<Mode> {
    let mut out: Vec<Mode> = Vec::new();
    for m in modes {
        let (w, h) = m.size();
        let ok = w >= MIN.0 && h >= MIN.1 && w <= MAX.0 && h <= MAX.1;
        let interlaced = m.flags().contains(drm::control::ModeFlags::INTERLACE);
        if ok && !interlaced && !out.iter().any(|o| gud::encode_mode(o, false) == gud::encode_mode(&m, false)) {
            out.push(m);
        }
    }
    if let Some(i) = out.iter().position(|m| m.size() == prefer && m.vrefresh() == 60) {
        let m = out.remove(i);
        out.insert(0, m);
    }
    out
}

fn report(stats: &Stats) {
    let take = |a: &std::sync::atomic::AtomicU64| a.swap(0, Relaxed) as f64;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let (frames, rects) = (take(&stats.frames), take(&stats.rects));
        let (raw, wire) = (take(&stats.raw), take(&stats.wire));
        let (usb, dec) = (take(&stats.usb_us), take(&stats.decode_us));
        let (host_us, host) = (take(&stats.host_us), take(&stats.host_bytes));
        let (paint, total, errors) = (take(&stats.paint_us), take(&stats.frame_us), take(&stats.errors));
        if rects == 0.0 && errors == 0.0 {
            continue;
        }
        let f = frames.max(1.0) * 1000.0;
        eprintln!(
            "fps={frames} rects={rects} raw={:.1}MB wire={:.2}MB ratio={:.1} usb={:.1}MB/s \
             host={:.0}MB/s per-frame: usb={:.1}ms decode={:.1}ms paint={:.1}ms total={:.1}ms errors={errors}",
            raw / 1e6, wire / 1e6, raw / wire.max(1.0), wire / usb.max(1.0), host / host_us.max(1.0),
            usb / f, dec / f, paint / f, total / f,
        );
    }
}

/// Must run before other threads start, so that they inherit the blocked signals.
fn handle_signals() {
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        std::thread::spawn(move || {
            let mut signal = 0;
            libc::sigwait(&set, &mut signal);
            LEAVING.store(true, Relaxed);
            let attached = std::fs::read_dir("/sys/class/udc").is_ok_and(|d| {
                d.flatten().any(|u| std::fs::read_to_string(u.path().join("state")).is_ok_and(|s| s.trim() == "configured"))
            });
            if attached {
                std::thread::sleep(LEAVE_TIMEOUT);
            }
            std::process::exit(0);
        });
    }
}

fn main() -> Result<()> {
    let o = options()?;
    handle_signals();
    let card = Card::open(&o.card)?;
    let ep0 = Ep0::open(&o.ffs)?;
    let bulk = BulkOut::open(&o.ffs)?;
    let stats = Arc::new(Stats::default());
    if o.stats {
        let s = stats.clone();
        std::thread::spawn(move || report(&s));
    }
    let gadget = o.gadget.clone();
    let mut d = Device {
        o, ep0, card, modes: vec![], edid: vec![], status: 0,
        checked: None, active: None, session: None, bulk: Some(bulk), stats,
    };
    d.refresh_output();
    ffs::bind_udc(&gadget)?;
    eprintln!("ready, {} modes, EDID {} bytes", d.modes.len(), d.edid.len());
    loop {
        for e in d.ep0.events().context("read ep0")? {
            d.event(e);
        }
    }
}
