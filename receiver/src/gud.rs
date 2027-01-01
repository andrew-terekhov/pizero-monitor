//! GUD protocol, device side. Constants and layouts follow include/drm/gud.h (MIT).

use drm_mode::Mode;

pub mod drm_mode {
    pub type Mode = drm::control::Mode;
}

pub const GET_STATUS: u8 = 0x00;
pub const GET_DESCRIPTOR: u8 = 0x01;
pub const GET_FORMATS: u8 = 0x40;
pub const GET_PROPERTIES: u8 = 0x41;
pub const GET_CONNECTORS: u8 = 0x50;
pub const GET_CONNECTOR_PROPERTIES: u8 = 0x51;
pub const SET_CONNECTOR_FORCE_DETECT: u8 = 0x53;
pub const GET_CONNECTOR_STATUS: u8 = 0x54;
pub const GET_CONNECTOR_MODES: u8 = 0x55;
pub const GET_CONNECTOR_EDID: u8 = 0x56;
pub const SET_BUFFER: u8 = 0x60;
pub const SET_STATE_CHECK: u8 = 0x61;
pub const SET_STATE_COMMIT: u8 = 0x62;
pub const SET_CONTROLLER_ENABLE: u8 = 0x63;
pub const SET_DISPLAY_ENABLE: u8 = 0x64;

pub const STATUS_OK: u8 = 0;
pub const STATUS_NOT_SUPPORTED: u8 = 2;
pub const STATUS_INVALID: u8 = 4;

const MODE_PREFERRED: u32 = 1 << 10;
/// Sync, interlace, doublescan and clock flags shared with DRM.
const MODE_USER_FLAGS: u32 = 0x33ff;
pub const MODE_SIZE: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Rgb565,
    Xrgb8888,
}

impl Format {
    pub fn code(self) -> u8 {
        match self {
            Format::Rgb565 => 0x40,
            Format::Xrgb8888 => 0x80,
        }
    }
    pub fn bytes(self) -> usize {
        match self {
            Format::Rgb565 => 2,
            Format::Xrgb8888 => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    pub fn overlaps(&self, o: &Rect) -> bool {
        self.x < o.x + o.w && o.x < self.x + self.w && self.y < o.y + o.h && o.y < self.y + self.h
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect {
            x,
            y,
            w: (self.x + self.w).max(o.x + o.w) - x,
            h: (self.y + self.h).max(o.y + o.h) - y,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SetBuffer {
    pub rect: Rect,
    /// Uncompressed size.
    pub length: usize,
    /// Size on the wire.
    pub wire: usize,
    pub compressed: bool,
}

fn u32_at(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

impl SetBuffer {
    /// Parses and validates against the active mode; everything here comes from the host.
    pub fn parse(b: &[u8], width: usize, height: usize, format: Format, max: usize) -> Option<Self> {
        if b.len() != 25 {
            return None;
        }
        let rect = Rect { x: u32_at(b, 0), y: u32_at(b, 4), w: u32_at(b, 8), h: u32_at(b, 12) };
        let length = u32_at(b, 16);
        let compressed = b[20] != 0;
        let wire = if compressed { u32_at(b, 21) } else { length };
        let fits = rect.w > 0
            && rect.h > 0
            && rect.w <= width
            && rect.h <= height
            && rect.x <= width - rect.w
            && rect.y <= height - rect.h;
        (fits
            && b[20] <= 1
            && length == rect.w * rect.h * format.bytes()
            && length <= max
            && wire > 0
            && wire <= length)
            .then_some(SetBuffer { rect, length, wire, compressed })
    }
}

pub fn descriptor(max_buffer: usize, lz4: bool, min: (u16, u16), max: (u16, u16)) -> Vec<u8> {
    let mut b = Vec::with_capacity(30);
    b.extend(0x1d50_614du32.to_le_bytes());
    b.push(1);
    b.extend(0u32.to_le_bytes());
    b.push(lz4 as u8);
    for v in [max_buffer as u32, min.0 as u32, max.0 as u32, min.1 as u32, max.1 as u32] {
        b.extend(v.to_le_bytes());
    }
    b
}

/// One HDMI connector whose status the host polls.
pub fn connector() -> [u8; 5] {
    [7, 1, 0, 0, 0]
}

pub fn encode_mode(m: &Mode, preferred: bool) -> Vec<u8> {
    let (h, v) = (m.size(), (m.hsync(), m.vsync()));
    let mut b = Vec::with_capacity(MODE_SIZE);
    b.extend(m.clock().to_le_bytes());
    for x in [h.0, v.0 .0, v.0 .1, v.0 .2, h.1, v.1 .0, v.1 .1, v.1 .2] {
        b.extend(x.to_le_bytes());
    }
    let flags = m.flags().bits() & MODE_USER_FLAGS | if preferred { MODE_PREFERRED } else { 0 };
    b.extend(flags.to_le_bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(x: u32, y: u32, w: u32, h: u32, len: u32, comp: u8, clen: u32) -> Vec<u8> {
        let mut b: Vec<u8> = [x, y, w, h, len].iter().flat_map(|v| v.to_le_bytes()).collect();
        b.push(comp);
        b.extend(clen.to_le_bytes());
        b
    }

    #[test]
    fn set_buffer_validation() {
        let p = |b: &[u8]| SetBuffer::parse(b, 1920, 1080, Format::Xrgb8888, 1 << 20);
        assert_eq!(p(&req(10, 20, 100, 50, 20000, 1, 300)).unwrap().wire, 300);
        assert_eq!(p(&req(0, 0, 1920, 1, 7680, 0, 0)).unwrap().wire, 7680);
        assert!(p(&req(1900, 0, 100, 1, 400, 0, 0)).is_none());
        assert!(p(&req(u32::MAX, 0, 100, 1, 400, 0, 0)).is_none());
        assert!(p(&req(0, 0, 100, 1, 401, 0, 0)).is_none());
        assert!(p(&req(0, 0, 100, 1, 400, 1, 401)).is_none());
        assert!(p(&req(0, 0, 1920, 1080, 1920 * 1080 * 4, 1, 10)).is_none());
        assert!(p(&[0; 24]).is_none());
    }

    #[test]
    fn overlap() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        assert!(r(0, 0, 10, 10).overlaps(&r(9, 9, 5, 5)));
        assert!(!r(0, 0, 10, 10).overlaps(&r(10, 0, 5, 5)));
        assert_eq!(r(0, 0, 2, 2).union(&r(5, 5, 1, 1)), r(0, 0, 6, 6));
    }

    #[test]
    fn descriptor_size() {
        assert_eq!(descriptor(1, true, (1, 1), (2, 2)).len(), 30);
    }
}
