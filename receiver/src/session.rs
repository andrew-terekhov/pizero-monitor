//! One active display mode: bulk reader -> LZ4 decoders -> shadow framebuffer -> presenter.
//!
//! GUD does not mark the end of a frame. Rectangles that do not overlap can be shown together
//! whatever frame they came from, so a frame ends when either the host goes quiet or a new
//! rectangle overlaps one that has not been shown yet. In the second case the reader waits until
//! the presenter has copied the shadow, so half-updated frames never reach the screen.

use crate::display::{Card, Screen, BUFFERS};
use crate::ffs::BulkOut;
use crate::gud::{Format, Rect, SetBuffer};
use anyhow::Result;
use drm::control::Mode;
use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Condvar, Mutex, RwLock};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};

const DECODERS: usize = 3;
/// How long to wait for the next strip when a rectangle was split by the host.
const STRIP_GAP: Duration = Duration::from_millis(12);

#[derive(Default)]
pub struct Stats {
    pub frames: AtomicU64,
    pub rects: AtomicU64,
    pub raw: AtomicU64,
    pub wire: AtomicU64,
    pub usb_us: AtomicU64,
    pub decode_us: AtomicU64,
    pub paint_us: AtomicU64,
    /// First SET_BUFFER of a frame to its flip request.
    pub frame_us: AtomicU64,
    /// Time the host spent between two strips of one rectangle, and the strips' uncompressed size.
    pub host_us: AtomicU64,
    pub host_bytes: AtomicU64,
    pub errors: AtomicU64,
}

struct State {
    /// Announced by ep0, not yet read from the bulk endpoint.
    queue: VecDeque<SetBuffer>,
    /// Announced and neither dispatched nor failed (includes the one being read).
    unread: usize,
    decoding: usize,
    /// Dispatched rectangles that are not on a scanout buffer yet.
    frame: Vec<Rect>,
    started: Instant,
    hold_until: Instant,
    /// When the last strip arrived, if the host is expected to continue the rectangle.
    strip_end: Option<Instant>,
    force: bool,
    stop: bool,
}

struct Shadow(UnsafeCell<Vec<u8>>);
// Decoders write disjoint rectangles under a read lock; the presenter reads under the write lock.
unsafe impl Sync for Shadow {}
unsafe impl Send for Shadow {}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    shadow: RwLock<Shadow>,
    pitch: usize,
    height: usize,
    max_buffer: usize,
    format: Format,
    stats: Arc<Stats>,
}

pub struct Session {
    shared: Arc<Shared>,
    reader: Option<JoinHandle<BulkOut>>,
    threads: Vec<JoinHandle<()>>,
}

impl Session {
    pub fn start(
        card: Arc<Card>, mode: Mode, format: Format, max_buffer: usize, bulk: BulkOut, stats: Arc<Stats>,
    ) -> Result<Self> {
        let (w, h) = (mode.size().0 as usize, mode.size().1 as usize);
        let pitch = w * format.bytes();
        let now = Instant::now();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(), unread: 0, decoding: 0, frame: Vec::new(),
                started: now, hold_until: now, strip_end: None, force: false, stop: false,
            }),
            wake: Condvar::new(),
            shadow: RwLock::new(Shadow(UnsafeCell::new(vec![0; pitch * h]))),
            pitch, height: h, max_buffer, format, stats,
        });

        let (full_tx, full_rx) = mpsc::sync_channel::<(SetBuffer, Vec<u8>)>(1);
        let (empty_tx, empty_rx) = mpsc::channel::<Vec<u8>>();
        for _ in 0..DECODERS + 1 {
            empty_tx.send(Vec::new())?;
        }
        let full_rx = Arc::new(Mutex::new(full_rx));
        let mut threads = Vec::new();
        for i in 0..DECODERS {
            let (s, rx, tx) = (shared.clone(), full_rx.clone(), empty_tx.clone());
            threads.push(Builder::new().name(format!("decode{i}")).spawn(move || s.decode(&rx, &tx))?);
        }
        let s = shared.clone();
        threads.push(Builder::new().name("present".into()).spawn(move || {
            if let Err(e) = s.present(card, mode) {
                eprintln!("display: {e:#}");
                // Keep draining USB so the host does not time out on every update.
                s.discard();
            }
        })?);
        let s = shared.clone();
        let reader = Builder::new().name("usb".into()).spawn(move || s.read(bulk, full_tx, empty_rx))?;
        Ok(Session { shared, reader: Some(reader), threads })
    }

    /// Called from ep0 when the host announces a buffer.
    pub fn announce(&self, b: SetBuffer) {
        let mut st = self.shared.state.lock().unwrap();
        if st.frame.is_empty() && st.unread == 0 {
            st.started = Instant::now();
        }
        if let Some(t) = st.strip_end.take() {
            self.shared.stats.host_us.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
            self.shared.stats.host_bytes.fetch_add(b.length as u64, Relaxed);
        }
        st.queue.push_back(b);
        st.unread += 1;
        self.shared.wake.notify_all();
    }

    pub fn stop(mut self) -> BulkOut {
        self.shared.state.lock().unwrap().stop = true;
        self.shared.wake.notify_all();
        let bulk = self.reader.take().unwrap().join().unwrap();
        for t in self.threads.drain(..) {
            t.join().unwrap();
        }
        bulk
    }
}

impl Shared {
    fn read(
        &self, mut bulk: BulkOut, full: mpsc::SyncSender<(SetBuffer, Vec<u8>)>, empty: mpsc::Receiver<Vec<u8>>,
    ) -> BulkOut {
        let mut spare = None;
        loop {
            let job = {
                let mut st = self.state.lock().unwrap();
                loop {
                    if st.stop {
                        return bulk;
                    }
                    if let Some(j) = st.queue.pop_front() {
                        break j;
                    }
                    st = self.wake.wait(st).unwrap();
                }
            };
            let mut buf = spare.take().unwrap_or_else(|| empty.recv().unwrap());
            let t = Instant::now();
            let result = bulk.read(&mut buf, job.wire, || {
                let st = self.state.lock().unwrap();
                st.stop || !st.queue.is_empty()
            });
            self.stats.usb_us.fetch_add(t.elapsed().as_micros() as u64, Relaxed);

            // The host fills max_buffer with whole rows, so a full strip usually has a successor.
            let row = job.rect.w * self.format.bytes();
            let split = job.rect.h == self.max_buffer / row && job.rect.y + job.rect.h < self.height;
            let mut st = self.state.lock().unwrap();
            if split && st.queue.is_empty() {
                st.strip_end = Some(Instant::now());
            }
            if let Err(e) = result {
                if !st.stop {
                    eprintln!("usb: {e:#}");
                }
                self.stats.errors.fetch_add(1, Relaxed);
                st.unread -= 1;
                drop(st);
                self.wake.notify_all();
                spare = Some(buf);
                continue;
            }
            if st.frame.iter().any(|r| r.overlaps(&job.rect)) {
                st.force = true;
                self.wake.notify_all();
                while !st.frame.is_empty() && !st.stop {
                    st = self.wake.wait(st).unwrap();
                }
                st.started = t;
            }
            st.frame.push(job.rect);
            st.unread -= 1;
            st.decoding += 1;
            st.hold_until = if split { Instant::now() + STRIP_GAP } else { Instant::now() };
            drop(st);
            if full.send((job, buf)).is_err() {
                return bulk;
            }
        }
    }

    fn decode(&self, rx: &Mutex<mpsc::Receiver<(SetBuffer, Vec<u8>)>>, empty: &mpsc::Sender<Vec<u8>>) {
        let mut scratch = Vec::new();
        loop {
            let Ok((job, buf)) = rx.lock().unwrap().recv() else { return };
            let t = Instant::now();
            let ok = {
                let shadow = self.shadow.read().unwrap();
                self.unpack(&job, &buf[..job.wire], shadow.0.get(), &mut scratch)
            };
            let _ = empty.send(buf);
            if !ok {
                eprintln!("corrupt LZ4 data for {:?}", job.rect);
                self.stats.errors.fetch_add(1, Relaxed);
            }
            self.stats.decode_us.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
            self.stats.rects.fetch_add(1, Relaxed);
            self.stats.raw.fetch_add(job.length as u64, Relaxed);
            self.stats.wire.fetch_add(job.wire as u64, Relaxed);
            self.state.lock().unwrap().decoding -= 1;
            self.wake.notify_all();
        }
    }

    fn unpack(&self, job: &SetBuffer, data: &[u8], shadow: *mut Vec<u8>, scratch: &mut Vec<u8>) -> bool {
        let (r, bytes) = (job.rect, self.format.bytes());
        let row = r.w * bytes;
        let base = unsafe { (*shadow).as_mut_ptr() };
        // SetBuffer::parse checked that the rectangle lies inside the mode.
        let line = |y: usize| unsafe {
            std::slice::from_raw_parts_mut(base.add((r.y + y) * self.pitch + r.x * bytes), row)
        };
        if row == self.pitch {
            let dst = unsafe { std::slice::from_raw_parts_mut(base.add(r.y * self.pitch), job.length) };
            if job.compressed {
                return lz4_flex::block::decompress_into(data, dst).is_ok_and(|n| n == job.length);
            }
            dst.copy_from_slice(data);
            return true;
        }
        let src = if job.compressed {
            if scratch.len() < job.length {
                scratch.resize(job.length, 0);
            }
            let out = &mut scratch[..job.length];
            if !lz4_flex::block::decompress_into(data, out).is_ok_and(|n| n == job.length) {
                return false;
            }
            &*out
        } else {
            data
        };
        for (y, s) in src.chunks_exact(row).enumerate() {
            line(y).copy_from_slice(s);
        }
        true
    }

    fn present(&self, card: Arc<Card>, mode: Mode) -> Result<()> {
        let mut screen = Screen::new(card, mode, self.format)?;
        let mut stale: [Vec<Rect>; BUFFERS] = Default::default();
        loop {
            let (frame, started, shadow) = {
                let mut st = self.state.lock().unwrap();
                loop {
                    if st.stop {
                        return Ok(());
                    }
                    if !st.frame.is_empty() && st.decoding == 0 {
                        let now = Instant::now();
                        if st.force || (st.unread == 0 && now >= st.hold_until) {
                            break;
                        }
                        if st.unread == 0 {
                            let wait = st.hold_until - now;
                            st = self.wake.wait_timeout(st, wait).unwrap().0;
                            continue;
                        }
                    }
                    st = self.wake.wait(st).unwrap();
                }
                st.force = false;
                // No decoder is running and new ones block here until painting is done.
                let shadow = self.shadow.write().unwrap();
                (std::mem::take(&mut st.frame), st.started, shadow)
            };
            self.wake.notify_all();

            let t = Instant::now();
            for list in &mut stale {
                for r in &frame {
                    add(list, *r);
                }
            }
            let i = screen.free();
            screen.paint(i, unsafe { &*shadow.0.get() }, self.pitch, &stale[i]);
            stale[i].clear();
            drop(shadow);
            self.stats.paint_us.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
            screen.flip(i)?;
            self.stats.frame_us.fetch_add(started.elapsed().as_micros() as u64, Relaxed);
            self.stats.frames.fetch_add(1, Relaxed);
        }
    }

    fn discard(&self) {
        let mut st = self.state.lock().unwrap();
        while !st.stop {
            if st.decoding == 0 {
                st.frame.clear();
                self.wake.notify_all();
            }
            st = self.wake.wait_timeout(st, Duration::from_millis(20)).unwrap().0;
        }
    }
}

/// Adds a rectangle to a damage list, keeping the list short and free of duplicates.
fn add(list: &mut Vec<Rect>, r: Rect) {
    if list.iter().any(|o| o.union(&r) == *o) {
        return;
    }
    list.retain(|o| r.union(o) != r);
    list.push(r);
    if list.len() > 32 {
        let all = list.iter().skip(1).fold(list[0], |a, b| a.union(b));
        *list = vec![all];
    }
}
