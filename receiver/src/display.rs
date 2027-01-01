//! KMS output: one connector, three dumb buffers, page flips.

use crate::gud::{Format, Rect};
use anyhow::{Context, Result};
use drm::buffer::{Buffer, DrmFourcc};
use drm::control::{connector, crtc, dumbbuffer::DumbBuffer, framebuffer, Device as _, Event, Mode, PageFlipFlags};
use drm::Device as _;
use std::fs::{File, OpenOptions};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const BUFFERS: usize = 3;

pub struct Card {
    file: File,
    path: String,
}

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}
impl drm::Device for Card {}
impl drm::control::Device for Card {}

pub struct Output {
    pub modes: Vec<Mode>,
    pub edid: Vec<u8>,
}

impl Card {
    /// For queries only. The first opener becomes DRM master; that is given up at once, because the USB and
    /// the network receiver both run and whichever has a picture takes the monitor.
    pub fn open(path: &str) -> Result<Arc<Self>> {
        let card = Self::open_raw(path)?;
        let _ = card.release_master_lock();
        Ok(card)
    }

    fn open_raw(path: &str) -> Result<Arc<Self>> {
        let file = OpenOptions::new().read(true).write(true).open(path).with_context(|| format!("open {path}"))?;
        Ok(Arc::new(Card { file, path: path.into() }))
    }

    /// The connected connector, if any. `probe` re-reads EDID, which takes tens of milliseconds.
    pub fn connected(&self, probe: bool) -> Result<Option<connector::Info>> {
        for &h in self.resource_handles()?.connectors() {
            let c = self.get_connector(h, probe)?;
            if c.state() == connector::State::Connected && !c.modes().is_empty() {
                return Ok(Some(c));
            }
        }
        Ok(None)
    }

    pub fn output(&self, probe: bool) -> Result<Option<Output>> {
        let Some(c) = self.connected(probe)? else { return Ok(None) };
        let mut edid = Vec::new();
        for (&id, &value) in self.get_properties(c.handle())?.as_props_and_values().0.iter()
            .zip(self.get_properties(c.handle())?.as_props_and_values().1)
        {
            if self.get_property(id)?.name().to_bytes() == b"EDID" && value != 0 {
                edid = self.get_property_blob(value)?;
            }
        }
        Ok(Some(Output { modes: c.modes().to_vec(), edid }))
    }
}

struct Scanout {
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
    map: *mut u8,
    len: usize,
}

pub struct Screen {
    card: Arc<Card>,
    crtc: crtc::Handle,
    scanouts: Vec<Scanout>,
    front: usize,
    pending: Option<usize>,
    pitch: usize,
    bytes: usize,
}

// The raw mappings are only touched through &mut self.
unsafe impl Send for Screen {}

impl Screen {
    pub fn new(card: Arc<Card>, mode: Mode, format: Format) -> Result<Self> {
        // Without root only a fresh descriptor is sure to become master, and only while nobody else is.
        let card = Card::open_raw(&card.path)?;
        let conn = card.connected(false)?.context("no HDMI monitor connected")?;
        let res = card.resource_handles()?;
        let enc = card.get_encoder(*conn.encoders().first().context("connector has no encoder")?)?;
        let crtc = *res.filter_crtcs(enc.possible_crtcs()).first().context("no usable CRTC")?;
        let (w, h) = mode.size();
        let (fourcc, depth, bpp) = match format {
            Format::Rgb565 => (DrmFourcc::Rgb565, 16, 16),
            Format::Xrgb8888 => (DrmFourcc::Xrgb8888, 24, 32),
        };
        let mut s = Screen {
            card, crtc, scanouts: Vec::new(), front: 0, pending: None, pitch: 0, bytes: format.bytes(),
        };
        for _ in 0..BUFFERS {
            let mut buffer = s.card.create_dumb_buffer((w as u32, h as u32), fourcc, bpp)?;
            let fb = s.card.add_framebuffer(&buffer, depth, bpp)?;
            let (map, len) = {
                let mut m = s.card.map_dumb_buffer(&mut buffer)?;
                m.fill(0);
                let r = (m.as_mut_ptr(), m.len());
                std::mem::forget(m); // unmapped in Drop
                r
            };
            s.pitch = buffer.pitch() as usize;
            s.scanouts.push(Scanout { buffer, fb, map, len });
        }
        s.card
            .set_crtc(crtc, Some(s.scanouts[0].fb), (0, 0), &[conn.handle()], Some(mode))
            .context("set mode")?;
        Ok(s)
    }

    /// The pointer of this screen, on the hardware cursor plane.
    pub fn pointer(&self) -> Pointer {
        Pointer { card: self.card.clone(), crtc: self.crtc, images: Vec::new(), size: (0, 0), next: 0 }
    }

    /// Index of a buffer that is neither on screen nor queued.
    pub fn free(&self) -> usize {
        (0..BUFFERS).find(|&i| i != self.front && Some(i) != self.pending).unwrap()
    }

    pub fn paint(&mut self, i: usize, shadow: &[u8], shadow_pitch: usize, rects: &[Rect]) {
        let s = &self.scanouts[i];
        let dst = unsafe { std::slice::from_raw_parts_mut(s.map, s.len) };
        for r in rects {
            let (off, n) = (r.x * self.bytes, r.w * self.bytes);
            if n == shadow_pitch && self.pitch == shadow_pitch {
                let (a, b) = (r.y * n, (r.y + r.h) * n);
                dst[a..b].copy_from_slice(&shadow[a..b]);
                continue;
            }
            for y in r.y..r.y + r.h {
                let (d, s) = (y * self.pitch + off, y * shadow_pitch + off);
                dst[d..d + n].copy_from_slice(&shadow[s..s + n]);
            }
        }
    }

    /// Buffer `i` for direct writing, and its pitch.
    pub fn target(&mut self, i: usize) -> (*mut u8, usize) {
        (self.scanouts[i].map, self.pitch)
    }

    pub fn wait_flip(&mut self) -> Result<()> {
        while let Some(next) = self.pending {
            for e in self.card.receive_events()? {
                if let Event::PageFlip(_) = e {
                    self.front = next;
                    self.pending = None;
                }
            }
        }
        Ok(())
    }

    /// Queues buffer `i` for the next vblank, after any earlier flip has landed.
    pub fn flip(&mut self, i: usize) -> Result<()> {
        self.wait_flip()?;
        // Busy while the pointer thread's update is still being applied.
        let start = Instant::now();
        while let Err(e) = self.card.page_flip(self.crtc, self.scanouts[i].fb, PageFlipFlags::EVENT, None) {
            if e.raw_os_error() != Some(libc::EBUSY) || start.elapsed() > Duration::from_millis(200) {
                return Err(e).context("page flip");
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        self.pending = Some(i);
        Ok(())
    }
}

/// Usable from another thread than the screen; must be dropped before it.
pub struct Pointer {
    card: Arc<Card>,
    crtc: crtc::Handle,
    images: Vec<DumbBuffer>,
    size: (u32, u32),
    next: usize,
}

#[repr(C)]
struct DrmModeCursor {
    flags: u32,
    crtc: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    handle: u32,
}

impl Pointer {
    const BO: u32 = 1;
    const MOVE: u32 = 2;

    /// The drm crate can only change image and position in two steps, which may land in different refreshes.
    fn update(&self, flags: u32, x: i32, y: i32, handle: u32) -> Result<()> {
        let (width, height) = if handle == 0 { (0, 0) } else { self.size };
        let mut c = DrmModeCursor { flags, crtc: self.crtc.into(), x, y, width, height, handle };
        const DRM_IOCTL_MODE_CURSOR: u32 = 0xc01c_64a3;
        let r = unsafe { libc::ioctl(self.card.as_fd().as_raw_fd(), DRM_IOCTL_MODE_CURSOR as _, &mut c) };
        if r < 0 { Err(std::io::Error::last_os_error()).context("cursor plane") } else { Ok(()) }
    }

    /// `pixels` is premultiplied ARGB8888, `w` by `h`.
    pub fn image(&mut self, x: i32, y: i32, w: usize, h: usize, pixels: &[u8]) -> Result<()> {
        // At least the usual plane size: updates of the same size do not wait for a refresh.
        let size = (w.max(64) as u32, h.max(64) as u32);
        if self.size != size {
            self.free();
            for _ in 0..2 {
                self.images.push(self.card.create_dumb_buffer(size, DrmFourcc::Argb8888, 32)?);
            }
            self.size = size;
        }
        // Not the one on screen.
        self.next ^= 1;
        let image = &mut self.images[self.next];
        let (pitch, handle) = (image.pitch() as usize, image.handle().into());
        {
            let mut map = self.card.map_dumb_buffer(image)?;
            map.fill(0);
            for (line, src) in map.chunks_exact_mut(pitch).zip(pixels.chunks_exact(w * 4)) {
                line[..w * 4].copy_from_slice(src);
            }
        }
        self.update(Self::BO | Self::MOVE, x, y, handle)
    }

    /// Shows the last image there, also after `hide`.
    pub fn show(&self, x: i32, y: i32, hidden: bool) -> Result<()> {
        match self.images.get(self.next) {
            Some(i) if hidden => self.update(Self::BO | Self::MOVE, x, y, i.handle().into()),
            _ => self.update(Self::MOVE, x, y, 0),
        }
    }

    pub fn hide(&self) -> Result<()> {
        self.update(Self::BO, 0, 0, 0)
    }

    fn free(&mut self) {
        for i in self.images.drain(..) {
            let _ = self.card.destroy_dumb_buffer(i);
        }
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        let _ = self.hide();
        self.free();
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.wait_flip();
        // Turns HDMI off, so the monitor can sleep.
        let _ = self.card.set_crtc(self.crtc, None, (0, 0), &[], None);
        for s in self.scanouts.drain(..) {
            unsafe { libc::munmap(s.map.cast(), s.len) };
            let _ = self.card.destroy_framebuffer(s.fb);
            let _ = self.card.destroy_dumb_buffer(s.buffer);
        }
        let _ = self.card.release_master_lock();
    }
}
