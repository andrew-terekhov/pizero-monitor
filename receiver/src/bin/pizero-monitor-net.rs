//! Network display receiver: LZ4 screen updates over TCP in, DRM/KMS out. For a host that is the USB device and
//! the Pi the USB host, where GUD cannot work. The sender is sender/sender.c; docs/architecture.md has the format.
#[allow(dead_code)]
#[path = "../display.rs"]
mod display;
#[allow(dead_code)]
#[path = "../gud.rs"]
mod gud;

use anyhow::{bail, ensure, Context, Result};
use display::{Card, Pointer, Screen, BUFFERS};
use drm::control::{Mode, ModeFlags};
use gud::{Format, Rect};
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

const HELLO: u32 = 0x3248_4e50; // "PNH2"
const CURSOR: u32 = 0x3143_4e50; // "PNC1"
const FRAME: u32 = 0x3253_4e50; // "PNS2"
const SHORT: usize = 0x8000; // in a strip's width: its pixels have 16 bits
const MAX_STRIPS: usize = 512;
const MAX: (u16, u16) = (1920, 1200);
const DECODERS: usize = 3;

struct Strip {
    rect: Rect,
    bytes: usize, // per pixel
    offset: usize,
    wire: usize,
}

#[derive(Default)]
struct Frame {
    id: u32,
    strips: Vec<Strip>,
    data: Vec<u8>,
}

fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())
}

/// Checks everything the decoders rely on: strips lie inside the screen, do not overlap, are not empty.
fn parse_strips(table: &[u8], w: usize, h: usize) -> Result<(Vec<Strip>, usize)> {
    let mut strips: Vec<Strip> = Vec::with_capacity(table.len() / 12);
    let mut total = 0;
    for c in table.chunks_exact(12) {
        let u = |i: usize| u16::from_le_bytes([c[i], c[i + 1]]) as usize;
        let rect = Rect { x: u(0), y: u(2), w: u(4) & !SHORT, h: u(6) };
        let bytes = if u(4) & SHORT != 0 { 2 } else { 4 };
        let wire = word(c, 2) as usize;
        ensure!(rect.w > 0 && rect.h > 0 && rect.x + rect.w <= w && rect.y + rect.h <= h, "strip outside the screen");
        ensure!(wire > 0 && wire <= rect.w * rect.h * bytes, "bad strip length");
        ensure!(!strips.iter().any(|s| s.rect.overlaps(&rect)), "overlapping strips");
        strips.push(Strip { rect, bytes, offset: total, wire });
        total += wire;
    }
    Ok((strips, total))
}

fn read_frame(s: &mut TcpStream, f: &mut Frame, w: usize, h: usize) -> Result<()> {
    let mut head = [0u8; 16];
    s.read_exact(&mut head)?;
    let count = word(&head, 3) as usize;
    ensure!(word(&head, 0) == FRAME && count <= MAX_STRIPS, "bad frame header");
    let mut table = vec![0u8; count * 12];
    s.read_exact(&mut table)?;
    let (strips, total) = parse_strips(&table, w, h)?;
    (f.id, f.strips) = (word(&head, 1), strips);
    if f.data.len() < total {
        f.data.resize(total, 0);
    }
    Ok(s.read_exact(&mut f.data[..total])?)
}

/// An XRGB8888 picture in memory that several threads write to.
struct Canvas(*mut u8, usize); // start, pitch
// Decoders write disjoint rectangles, checked by parse_strips.
unsafe impl Sync for Canvas {}

impl Canvas {
    fn put(&self, x: usize, y: usize, line: &[u8]) {
        unsafe { std::ptr::copy_nonoverlapping(line.as_ptr(), self.0.add(y * self.1 + x), line.len()) }
    }
}

/// RGB565 to XRGB8888.
fn expand(from: &[u8], to: &mut [u8]) {
    for (i, o) in from.chunks_exact(2).zip(to.chunks_exact_mut(4)) {
        let p = u16::from_le_bytes([i[0], i[1]]) as u32;
        let (r, g, b) = (p >> 11, p >> 5 & 0x3f, p & 0x1f);
        let v = (r << 3 | r >> 2) << 16 | (g << 2 | g >> 4) << 8 | b << 3 | b >> 2;
        o.copy_from_slice(&v.to_le_bytes());
    }
}

/// Writes each strip to the scanout buffer and to the shadow frame while it is still in the cache.
fn decode(f: &Frame, shadow: &Canvas, scanout: &Canvas, next: &AtomicUsize, corrupt: &AtomicBool) {
    let mut scratch = Vec::new();
    let mut wide = [0u8; MAX.0 as usize * 4];
    while let Some(s) = f.strips.get(next.fetch_add(1, Relaxed)) {
        let (r, src) = (s.rect, &f.data[s.offset..s.offset + s.wire]);
        let (row, raw) = (r.w * s.bytes, r.w * r.h * s.bytes);
        // A strip that LZ4 cannot shrink arrives as plain pixels.
        let pixels = if s.wire == raw {
            src
        } else {
            if scratch.len() < raw {
                scratch.resize(raw, 0);
            }
            if !lz4_flex::block::decompress_into(src, &mut scratch[..raw]).is_ok_and(|n| n == raw) {
                corrupt.store(true, Relaxed);
                continue;
            }
            &scratch[..raw]
        };
        for (y, mut line) in pixels.chunks_exact(row).enumerate() {
            if s.bytes == 2 {
                expand(line, &mut wide[..r.w * 4]);
                line = &wide[..r.w * 4];
            }
            scanout.put(r.x * 4, r.y + y, line);
            shadow.put(r.x * 4, r.y + y, line);
        }
    }
}

fn decode_all(f: &Frame, shadow: &Canvas, scanout: &Canvas) -> Result<()> {
    let (next, corrupt) = (AtomicUsize::new(0), AtomicBool::new(false));
    std::thread::scope(|scope| {
        for _ in 1..f.strips.len().min(DECODERS) {
            scope.spawn(|| decode(f, shadow, scanout, &next, &corrupt));
        }
        decode(f, shadow, scanout, &next, &corrupt);
    });
    ensure!(!corrupt.load(Relaxed), "corrupt LZ4 data in frame {}", f.id);
    Ok(())
}

const TILE: (usize, usize) = (64, 16);

/// Tiles in which a scanout buffer is older than the shadow frame.
struct Stale {
    w: usize,
    h: usize,
    cols: usize,
    tiles: Vec<bool>,
}

impl Stale {
    fn new(w: usize, h: usize) -> Self {
        let cols = w.div_ceil(TILE.0);
        Stale { w, h, cols, tiles: vec![false; cols * h.div_ceil(TILE.1)] }
    }

    fn set(&mut self, cols: std::ops::Range<usize>, rows: std::ops::Range<usize>, value: bool) {
        for row in rows {
            for col in cols.clone() {
                self.tiles[row * self.cols + col] = value;
            }
        }
    }

    /// `r` changed in the shadow frame only: every tile it touches is stale.
    fn mark(&mut self, r: &Rect) {
        self.set(r.x / TILE.0..(r.x + r.w).div_ceil(TILE.0), r.y / TILE.1..(r.y + r.h).div_ceil(TILE.1), true);
    }

    /// `r` was written to the buffer: tiles completely inside it are up to date.
    fn unmark(&mut self, r: &Rect) {
        let end = |to: usize, size: usize, tile: usize| if to == size { size.div_ceil(tile) } else { to / tile };
        self.set(
            r.x.div_ceil(TILE.0)..end(r.x + r.w, self.w, TILE.0),
            r.y.div_ceil(TILE.1)..end(r.y + r.h, self.h, TILE.1),
            false,
        );
    }

    /// The stale areas; afterwards nothing is stale.
    fn take(&mut self) -> Vec<Rect> {
        let mut rects = Vec::new();
        for (row, tiles) in self.tiles.chunks_exact_mut(self.cols).enumerate() {
            let mut col = 0;
            while col < tiles.len() {
                let n = tiles[col..].iter().take_while(|&&t| t).count();
                if n > 0 {
                    let (x, y) = (col * TILE.0, row * TILE.1);
                    rects.push(Rect { x, y, w: (n * TILE.0).min(self.w - x), h: TILE.1.min(self.h - y) });
                }
                col += n + 1;
            }
            tiles.fill(false);
        }
        rects
    }
}

const MAX_POINTER: usize = 256;

#[derive(Debug, PartialEq)]
enum PointerMsg {
    Hide,
    Move(i32, i32),
    Image(i32, i32, usize, usize, Vec<u8>),
}

fn read_pointer(s: &mut impl Read) -> Result<PointerMsg> {
    let mut b = [0u8; 10];
    s.read_exact(&mut b)?;
    let u = |i: usize| u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]);
    let (x, y) = (u(1) as i16 as i32, u(2) as i16 as i32);
    Ok(match u(0) {
        0 => PointerMsg::Hide,
        1 => PointerMsg::Move(x, y),
        2 => {
            let (w, h) = (u(3) as usize, u(4) as usize);
            ensure!((1..=MAX_POINTER).contains(&w) && (1..=MAX_POINTER).contains(&h), "bad pointer size");
            let mut pixels = vec![0; w * h * 4];
            s.read_exact(&mut pixels)?;
            PointerMsg::Image(x, y, w, h, pixels)
        }
        k => bail!("unknown pointer message {k}"),
    })
}

/// Follows the pointer on its own connection, independent of the picture.
fn follow_pointer(s: TcpStream, mut p: Pointer, count: &AtomicU32) -> Result<()> {
    let mut s = BufReader::new(s);
    let mut hidden = true;
    loop {
        let msg = read_pointer(&mut s)?;
        // Only the last of several waiting positions matters.
        if matches!(msg, PointerMsg::Move(..)) && s.buffer().len() >= 10 {
            continue;
        }
        let r = match &msg {
            PointerMsg::Hide => p.hide(),
            PointerMsg::Move(x, y) => p.show(*x, *y, hidden),
            PointerMsg::Image(x, y, w, h, pixels) => p.image(*x, *y, *w, *h, pixels),
        };
        if let Err(e) = r {
            eprintln!("pointer: {e:#}");
            continue;
        }
        hidden = msg == PointerMsg::Hide;
        count.fetch_add(1, Relaxed);
    }
}

/// Ends the pointer thread, which must not outlive the screen.
struct PointerThread(TcpStream, Option<JoinHandle<()>>);

impl Drop for PointerThread {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
        let _ = self.1.take().map(JoinHandle::join);
    }
}

/// Notices within seconds that the cable is gone: the peer cannot say goodbye then.
fn watch_link(s: &TcpStream) -> Result<()> {
    s.set_nodelay(true)?;
    let set = |level, name, value: libc::c_int| unsafe {
        libc::setsockopt(s.as_raw_fd(), level, name, (&value as *const libc::c_int).cast(), 4)
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 2);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3);
    set(libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, 4000);
    Ok(())
}

/// The largest progressive 60 Hz mode the board can drive.
fn pick_mode(modes: &[Mode]) -> Option<Mode> {
    modes.iter().copied()
        .filter(|m| m.size().0 <= MAX.0 && m.size().1 <= MAX.1 && !m.flags().contains(ModeFlags::INTERLACE) && m.vrefresh() == 60)
        .max_by_key(|m| m.size().0 as u32 * m.size().1 as u32)
}

fn session(s: &mut TcpStream, card_path: &str, stats: bool) -> Result<()> {
    watch_link(s)?;
    let card = Card::open(card_path)?;
    let output = card.output(true)?.context("no HDMI monitor connected")?;
    let mode = pick_mode(&output.modes).context("no usable display mode")?;
    let (w, h) = (mode.size().0 as usize, mode.size().1 as usize);
    let mut hello = Vec::new();
    for v in [HELLO, w as u32, h as u32] {
        hello.extend(v.to_le_bytes());
    }
    s.write_all(&hello)?;
    let mut pointer = TcpStream::connect_timeout(&s.peer_addr()?, Duration::from_secs(2))?;
    watch_link(&pointer)?;
    pointer.write_all(&CURSOR.to_le_bytes())?;
    eprintln!("connected, {w}x{h}");

    let (full_tx, full_rx) = sync_channel::<Result<Frame>>(1);
    let (empty_tx, empty_rx) = sync_channel::<Frame>(4);
    for _ in 0..3 {
        empty_tx.send(Frame::default())?;
    }
    let mut reader = s.try_clone()?;
    std::thread::spawn(move || {
        while let Ok(mut f) = empty_rx.recv() {
            let r = read_frame(&mut reader, &mut f, w, h).map(|_| f);
            let stop = r.is_err();
            if full_tx.send(r).is_err() || stop {
                return;
            }
        }
    });

    let mut out: Option<(Screen, Vec<u8>)> = None;
    let pitch = w * 4;
    let mut _pointer_thread = None; // declared after the screen: dropped before it
    let pointer_updates = Arc::new(AtomicU32::new(0));
    let mut stale: [Stale; BUFFERS] = std::array::from_fn(|_| Stale::new(w, h));
    let (mut since, mut frames, mut spent) = (Instant::now(), 0u32, [Duration::ZERO; 3]);
    loop {
        let f = full_rx.recv()??;
        if out.is_none() {
            let screen = Screen::new(card.clone(), mode, Format::Xrgb8888)?;
            let (stream, plane, count) = (pointer.try_clone()?, screen.pointer(), pointer_updates.clone());
            let thread = std::thread::spawn(move || {
                let _ = follow_pointer(stream, plane, &count); // ends with the connection
            });
            _pointer_thread = Some(PointerThread(pointer.try_clone()?, Some(thread)));
            out = Some((screen, vec![0; pitch * h]));
        }
        let (screen, shadow) = out.as_mut().unwrap();

        // The third buffer is free even while a flip is waiting for vblank.
        let t0 = Instant::now();
        let i = screen.free();
        let (target, target_pitch) = screen.target(i);
        decode_all(&f, &Canvas(shadow.as_mut_ptr(), pitch), &Canvas(target, target_pitch))?;
        let t1 = Instant::now();
        for (j, tiles) in stale.iter_mut().enumerate() {
            for s in &f.strips {
                if j == i { tiles.unmark(&s.rect) } else { tiles.mark(&s.rect) }
            }
        }
        screen.paint(i, shadow, pitch, &stale[i].take());
        let t2 = Instant::now();
        screen.flip(i)?;
        let t3 = Instant::now();
        // The sender keeps few frames in flight and measures latency with this.
        s.write_all(&f.id.to_le_bytes())?;
        let _ = empty_tx.send(f);

        frames += 1;
        for (sum, d) in spent.iter_mut().zip([t1 - t0, t2 - t1, t3 - t2]) {
            *sum += d;
        }
        if since.elapsed() >= Duration::from_secs(1) {
            if stats {
                let ms = |d: Duration| d.as_secs_f64() * 1e3 / frames as f64;
                eprintln!("pointer={} fps={:.1} per-frame: decode={:.1}ms older={:.1}ms wait={:.1}ms",
                    pointer_updates.swap(0, Relaxed), frames as f64 / since.elapsed().as_secs_f64(), ms(spent[0]), ms(spent[1]), ms(spent[2]));
            }
            (since, frames, spent) = (Instant::now(), 0, [Duration::ZERO; 3]);
        }
    }
}

fn main() -> Result<()> {
    let (mut addr, mut card, mut stats) = ("172.16.42.1:5600".to_string(), "/dev/dri/card0".to_string(), false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--connect" => addr = args.next().context("--connect ADDR:PORT")?,
            "--card" => card = args.next().context("--card PATH")?,
            "--stats" => stats = true,
            _ => bail!("usage: pizero-monitor-net [--connect ADDR:PORT] [--card PATH] [--stats]"),
        }
    }
    let addr: SocketAddr = addr.parse().context("--connect wants a numeric ADDR:PORT")?;
    eprintln!("waiting for {addr}");
    loop {
        if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            let e = session(&mut s, &card, stats).err();
            // Also ends the reader thread, which holds a clone of the socket.
            let _ = s.shutdown(std::net::Shutdown::Both);
            eprintln!("disconnected: {}", e.map_or("done".into(), |e| format!("{e:#}")));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(x: u16, y: u16, w: u16, h: u16, wire: u32) -> Vec<u8> {
        let mut v: Vec<u8> = [x, y, w, h].iter().flat_map(|n| n.to_le_bytes()).collect();
        v.extend(wire.to_le_bytes());
        v
    }

    #[test]
    fn rejects_bad_strips() {
        let ok = |t: Vec<u8>| parse_strips(&t, 100, 50).is_ok();
        assert!(ok(strip(0, 0, 100, 50, 20_000)));
        assert!(ok(strip(0, 0, 100 | 0x8000, 50, 10_000)));
        assert!(!ok(strip(0, 0, 100 | 0x8000, 50, 10_001)));
        assert!(!ok(strip(1, 0, 100, 50, 10)));
        assert!(!ok(strip(0, 50, 1, 1, 1)));
        assert!(!ok(strip(0, 0, 0, 5, 1)));
        assert!(!ok(strip(0, 0, 10, 10, 401)));
        assert!(!ok([strip(0, 0, 10, 10, 5), strip(9, 9, 5, 5, 5)].concat()));
        assert!(ok([strip(0, 0, 10, 10, 5), strip(10, 0, 5, 5, 5)].concat()));
    }

    #[test]
    fn reads_pointer_messages() {
        let m = |kind: u16, x: i16, w: u16, h: u16, extra: usize| {
            let mut v = kind.to_le_bytes().to_vec();
            v.extend([x.to_le_bytes(), 7i16.to_le_bytes(), w.to_le_bytes(), h.to_le_bytes()].concat());
            v.extend(vec![9; extra]);
            read_pointer(&mut &v[..])
        };
        assert_eq!(m(0, 0, 0, 0, 0).unwrap(), PointerMsg::Hide);
        assert_eq!(m(1, -5, 0, 0, 0).unwrap(), PointerMsg::Move(-5, 7));
        assert_eq!(m(2, 1, 2, 3, 24).unwrap(), PointerMsg::Image(1, 7, 2, 3, vec![9; 24]));
        assert!(m(2, 1, 2, 3, 23).is_err());
        assert!(m(2, 1, 0, 3, 0).is_err());
        assert!(m(2, 1, 257, 1, 1028).is_err());
        assert!(m(3, 0, 0, 0, 0).is_err());
    }

    #[test]
    fn decodes_packed_and_plain_strips() {
        let (w, h) = (8usize, 4usize);
        let packed = lz4_flex::block::compress(&[7u8; 8 * 2 * 2]);
        let mut table = strip(0, 0, 8 | 0x8000, 2, packed.len() as u32);
        table.extend(strip(2, 2, 3 | 0x8000, 2, 12));
        let (strips, total) = parse_strips(&table, w, h).unwrap();
        let data = [packed, (1..=12).collect()].concat();
        assert_eq!(total, data.len());
        let f = Frame { id: 1, strips, data };
        // The scanout buffer has a larger pitch.
        let (mut shadow, mut scanout) = (vec![0u8; w * h * 4], vec![0u8; 36 * h]);
        decode_all(&f, &Canvas(shadow.as_mut_ptr(), w * 4), &Canvas(scanout.as_mut_ptr(), 36)).unwrap();
        for y in 0..h {
            assert_eq!(shadow[y * 32..][..32], scanout[y * 36..][..32]);
            assert_eq!(scanout[y * 36 + 32..][..4], [0; 4]);
        }
        let mut wide = [0u8; 4];
        expand(&[7, 7], &mut wide);
        assert!(shadow[..64].chunks_exact(4).all(|p| p == wide));
        expand(&[1, 2], &mut wide);
        assert_eq!(shadow[2 * 32 + 8..][..4], wide);
        assert_eq!(shadow[2 * 32 + 20..][..12], [0; 12]);
    }

    #[test]
    fn expands_colours() {
        let e = |p: u16| {
            let mut o = [0u8; 4];
            expand(&p.to_le_bytes(), &mut o);
            u32::from_le_bytes(o)
        };
        assert_eq!([e(0), e(0xffff), e(0xf800), e(0x07e0), e(0x001f)], [0, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff]);
    }

    /// Three buffers must each equal the shadow frame after every update, whatever the strips' alignment.
    #[test]
    fn buffers_keep_up_with_the_shadow_frame() {
        let (w, h) = (200usize, 70usize);
        let mut seed = 1u32;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize % n
        };
        let mut shadow = vec![0u8; w * h * 4];
        let mut buffers = vec![vec![0u8; w * h * 4]; 3];
        let mut stale: Vec<Stale> = (0..3).map(|_| Stale::new(w, h)).collect();
        for round in 0..3000 {
            let (x, y) = (rnd(w), rnd(h));
            let rect = match round % 3 {
                0 => Rect { x: x / 64 * 64, y: y / 16 * 16, w: 64.min(w - x / 64 * 64), h: 16.min(h - y / 16 * 16) },
                1 => Rect { x: 0, y, w, h: 1 + rnd(h - y) },
                _ => Rect { x, y, w: 1 + rnd(w - x), h: 1 + rnd(h - y) },
            };
            let bytes = 2 + 2 * rnd(2);
            let raw = rect.w * rect.h * bytes;
            let data = vec![rnd(256) as u8; raw];
            let f = Frame { id: 0, strips: vec![Strip { rect, bytes, offset: 0, wire: raw }], data };
            let i = rnd(3);
            decode_all(&f, &Canvas(shadow.as_mut_ptr(), w * 4), &Canvas(buffers[i].as_mut_ptr(), w * 4)).unwrap();
            for (j, s) in stale.iter_mut().enumerate() {
                if j == i { s.unmark(&rect) } else { s.mark(&rect) }
            }
            for r in stale[i].take() {
                for y in r.y..r.y + r.h {
                    let o = (y * w + r.x) * 4;
                    buffers[i][o..o + r.w * 4].copy_from_slice(&shadow[o..o + r.w * 4]);
                }
            }
            assert!(buffers[i] == shadow, "round {round}");
        }
    }

    /// Full frames into a real scanout buffer, not shown. On the Pi: pizero_monitor_net-... --ignored --nocapture
    #[test]
    #[ignore]
    fn measure_full_frames() {
        use drm::{buffer::Buffer, control::Device as _};
        let (w, h) = (1920usize, 1200usize);
        let card = Card::open("/dev/dri/card0").unwrap();
        for bytes in [2usize, 4] {
            // Text-like content: about as compressible as a page of text.
            let mut seed = 7u32;
            let image: Vec<u8> = (0..w * h).flat_map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let ink = (i / w) % 20 < 12 && (i % w) % 9 < 6 && (i / 9 * 7919 + i / w / 20 * 31) % 5 > 1 && seed >> 30 == 0;
                let v = if ink { (seed >> 20) as u8 & 0xf0 } else { 0x1e };
                [v; 4].into_iter().take(bytes)
            }).collect();
            let mut buffer = card.create_dumb_buffer((w as u32, h as u32), drm::buffer::DrmFourcc::Xrgb8888, 32).unwrap();
            let pitch = buffer.pitch() as usize;
            for rows in [34usize, 16, 8] {
                let (mut strips, mut data) = (Vec::new(), Vec::new());
                for y in (0..h).step_by(rows) {
                    let n = rows.min(h - y);
                    let packed = lz4_flex::block::compress(&image[y * w * bytes..(y + n) * w * bytes]);
                    strips.push(Strip { rect: Rect { x: 0, y, w, h: n }, bytes, offset: data.len(), wire: packed.len() });
                    data.extend(packed);
                }
                let wire = data.len();
                let f = Frame { id: 0, strips, data };
                let mut shadow = vec![1u8; w * h * 4];
                let mut spare = vec![1u8; w * h * 4];
                let mut map = card.map_dumb_buffer(&mut buffer).unwrap();
                let (sh, sp) = (Canvas(shadow.as_mut_ptr(), w * 4), Canvas(spare.as_mut_ptr(), w * 4));
                let out = Canvas(map.as_mut_ptr(), pitch);
                let time = |work: &mut dyn FnMut()| {
                    let mut t: Vec<f64> = (0..25).map(|_| { let t = Instant::now(); work(); t.elapsed().as_secs_f64() * 1e3 }).collect();
                    t.sort_by(f64::total_cmp);
                    t[t.len() / 2]
                };
                let direct = time(&mut || decode_all(&f, &sh, &out).unwrap());
                let memory = time(&mut || decode_all(&f, &sh, &sp).unwrap());
                let copy = time(&mut || for y in 0..h {
                    out.put(0, y, unsafe { std::slice::from_raw_parts(sh.0.add(y * w * 4), w * 4) });
                });
                println!("{} bpp, {rows} rows per strip, {:.1} MB packed: direct {direct:.1} ms; memory only {memory:.1}, one-thread copy to scanout {copy:.1}",
                    bytes * 8, wire as f64 / 1e6);
            }
            card.destroy_dumb_buffer(buffer).unwrap();
        }
    }
}
