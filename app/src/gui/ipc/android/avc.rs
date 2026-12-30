//! H.264 for the isolated Android renderer, decoded in the browser process
//! (see docs/multiprocess.md, "H.264 across processes").
//!
//! The renderer has no platform codec, hardware access or extra permission.
//! It demuxes as before and hands each access unit of a stream to the
//! browser ([`super::protocol::AvcRequest`]); the browser runs `AMediaCodec`
//! on a thread per decoder and answers with compact YUV pictures, which the
//! renderer converts and feeds to its player like a local decoder's frames.
//! The player, A/V sync, seeking, MSE and the video layer path therefore do
//! not change.
//!
//! Browser side ([`AvcBroker`]): everything from the renderer is untrusted.
//! A decoder belongs to the process and the tab it was opened for; a request
//! naming another tab, a second open of the same number or more queued work
//! than a waiting renderer can produce is a protocol violation. Budgets per
//! process (decoders, pixel area) and across the browser (live codecs) are
//! refusals, not violations. Decoders end when the renderer closes them,
//! when their tab leaves the process (closed, navigated elsewhere) and when
//! the process ends or crashes.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};

use super::protocol::avc::{picture_len, MAX_PICTURES, MAX_REPLY_BYTES};
use super::protocol::{AvcPicture, AvcReply, AvcRequest, ToRenderer};
use super::wire::to_bytes;

/// Decoders one renderer process may have open.
pub(crate) const MAX_PROCESS_DECODERS: usize = 4;
/// Platform decoders the browser runs for all renderers together.
pub(crate) const MAX_LIVE_DECODERS: usize = 8;
/// Coded pixels one renderer process may have open (two 2160p streams).
pub(crate) const MAX_PROCESS_AREA: u64 = 2 * 3840 * 2160;
/// Requests queued for one decoder. A renderer waits for every answer, so
/// it never has more than a flush and one access unit in flight.
pub(crate) const MAX_QUEUED: usize = 4;
/// Decoded pictures a decoder holds between answers (the oldest go first).
const MAX_HELD: usize = 16;
/// Bytes of decoded pictures a decoder holds between answers.
const MAX_HELD_BYTES: usize = 48 << 20;

/// A logcat line on Android; nothing in the desktop test build.
macro_rules! note {
    ($($arg:tt)*) => {{
        #[cfg(target_os = "android")]
        log::info!($($arg)*);
        #[cfg(not(target_os = "android"))]
        if false {
            eprintln!($($arg)*);
        }
    }};
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One platform decoder, driven by its broker thread.
pub(crate) trait AvcBackend: Send {
    /// Err: the decoder stopped working.
    fn decode(&mut self, data: &[u8], pts_us: i64) -> Result<Vec<AvcPicture>, ()>;
    fn end_of_stream(&mut self) -> Vec<AvcPicture>;
    fn flush(&mut self);
}

/// The platform's decoder factory.
pub(crate) trait AvcPlatform: Send + Sync {
    /// The coded size an avcC record announces, if it can be read.
    fn size(&self, config: &[u8]) -> Option<(u32, u32)>;
    fn open(&self, config: &[u8]) -> Option<Box<dyn AvcBackend>>;
}

/// Platform decoders alive in the browser (all processes).
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// A reserved slot in [`LIVE`], returned when the decoder thread ends.
struct LiveGuard;

impl LiveGuard {
    fn reserve() -> Option<LiveGuard> {
        let mut n = LIVE.load(Ordering::Acquire);
        while n < MAX_LIVE_DECODERS {
            match LIVE.compare_exchange_weak(n, n + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(LiveGuard),
                Err(now) => n = now,
            }
        }
        None
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

enum Job {
    Decode { seq: u64, pts_us: i64, data: Vec<u8> },
    End { seq: u64 },
    Flush,
}

struct Slot {
    tab: u64,
    epoch: u64,
    area: u64,
    /// Dropping it ends the decoder thread, which frees the codec.
    jobs: SyncSender<Job>,
}

/// The decoders the browser runs for one renderer process.
pub(crate) struct AvcBroker {
    platform: Arc<dyn AvcPlatform>,
    out: Sender<Option<Vec<u8>>>,
    decoders: Mutex<HashMap<u32, Slot>>,
    closed: AtomicBool,
    /// Decoder threads still running (tests).
    running: Arc<AtomicUsize>,
}

impl AvcBroker {
    pub fn new(platform: Arc<dyn AvcPlatform>, out: Sender<Option<Vec<u8>>>) -> AvcBroker {
        AvcBroker { platform, out, decoders: Mutex::new(HashMap::new()), closed: AtomicBool::new(false), running: Arc::new(AtomicUsize::new(0)) }
    }

    fn send(&self, reply: AvcReply) {
        let _ = self.out.send(Some(to_bytes(&ToRenderer::Avc(reply))));
    }

    /// Handle one request. False: a protocol violation (the caller drops
    /// the process). `tab_alive` says whether the process hosts a tab.
    pub fn handle(&self, request: AvcRequest, tab_alive: impl Fn(u64, u64) -> bool) -> bool {
        match request {
            AvcRequest::Open { tab, epoch, decoder, config } => self.open(tab, epoch, decoder, config, tab_alive),
            AvcRequest::Decode { tab, epoch, decoder, seq, pts_us, data } => self.queue(tab, epoch, decoder, Job::Decode { seq, pts_us, data }, Some(seq)),
            AvcRequest::End { tab, epoch, decoder, seq } => self.queue(tab, epoch, decoder, Job::End { seq }, Some(seq)),
            AvcRequest::Flush { tab, epoch, decoder } => self.queue(tab, epoch, decoder, Job::Flush, None),
            AvcRequest::Close { tab, epoch, decoder } => {
                let mut decoders = lock(&self.decoders);
                match decoders.get(&decoder) {
                    Some(slot) if (slot.tab, slot.epoch) != (tab, epoch) => return false,
                    Some(_) => {
                        decoders.remove(&decoder);
                    }
                    // Already closed by the browser (its tab left).
                    None => {}
                }
                true
            }
        }
    }

    fn open(&self, tab: u64, epoch: u64, decoder: u32, config: Vec<u8>, tab_alive: impl Fn(u64, u64) -> bool) -> bool {
        let mut decoders = lock(&self.decoders);
        if decoder == 0 || decoders.contains_key(&decoder) {
            return false;
        }
        let refuse = |why: &str, busy: bool| {
            note!("isolation avc decoder={decoder} tab={tab} refused: {why}");
            self.send(AvcReply::Opened { decoder, ok: false, busy });
            true
        };
        // A tab that just left, or a player without a tab: no decoder.
        if self.closed.load(Ordering::SeqCst) || !tab_alive(tab, epoch) {
            return refuse("no such tab", false);
        }
        let Some(area) = self.platform.size(&config).filter(|&(w, h)| picture_len(w, h).is_some()).map(|(w, h)| u64::from(w) * u64::from(h)) else {
            return refuse("unreadable or oversized configuration", false);
        };
        let used: u64 = decoders.values().map(|s| s.area).sum();
        if decoders.len() >= MAX_PROCESS_DECODERS || used + area > MAX_PROCESS_AREA {
            return refuse("process budget", true);
        }
        let Some(live) = LiveGuard::reserve() else {
            return refuse("browser budget", true);
        };
        let (jobs, rx) = sync_channel(MAX_QUEUED);
        let (platform, out, running) = (self.platform.clone(), self.out.clone(), self.running.clone());
        running.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new().name(format!("rabbithole-avc-{decoder}")).spawn(move || {
            decoder_thread(platform.as_ref(), &out, decoder, &config, rx);
            drop(live);
            running.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            self.running.fetch_sub(1, Ordering::SeqCst);
            return refuse("no thread", true);
        }
        decoders.insert(decoder, Slot { tab, epoch, area, jobs });
        true
    }

    fn queue(&self, tab: u64, epoch: u64, decoder: u32, job: Job, seq: Option<u64>) -> bool {
        let decoders = lock(&self.decoders);
        let failed = |seq: Option<u64>| {
            if let Some(seq) = seq {
                self.send(AvcReply::Pictures { decoder, seq, pictures: Vec::new(), failed: true });
            }
            true
        };
        let Some(slot) = decoders.get(&decoder) else { return failed(seq) };
        if (slot.tab, slot.epoch) != (tab, epoch) {
            return false;
        }
        match slot.jobs.try_send(job) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => false,
            Err(TrySendError::Disconnected(_)) => failed(seq),
        }
    }

    /// The tab left the process: its decoders end.
    pub fn close_tab(&self, tab: u64, epoch: u64) {
        lock(&self.decoders).retain(|_, s| (s.tab, s.epoch) != (tab, epoch));
    }

    /// The process ended: every decoder ends and no new one opens.
    pub fn close_all(&self) {
        self.closed.store(true, Ordering::SeqCst);
        lock(&self.decoders).clear();
    }

    #[cfg(test)]
    fn open_decoders(&self) -> usize {
        lock(&self.decoders).len()
    }
}

/// Run one decoder until its broker drops the job queue.
fn decoder_thread(platform: &dyn AvcPlatform, out: &Sender<Option<Vec<u8>>>, decoder: u32, config: &[u8], rx: Receiver<Job>) {
    let send = |reply: AvcReply| {
        let _ = out.send(Some(to_bytes(&ToRenderer::Avc(reply))));
    };
    let mut backend = platform.open(config);
    send(AvcReply::Opened { decoder, ok: backend.is_some(), busy: false });
    let mut held: VecDeque<AvcPicture> = VecDeque::new();
    while let Ok(job) = rx.recv() {
        let seq = match job {
            Job::Flush => {
                held.clear();
                if let Some(b) = backend.as_mut() {
                    b.flush();
                }
                continue;
            }
            Job::Decode { seq, pts_us, data } => {
                if let Some(b) = backend.as_mut() {
                    match b.decode(&data, pts_us) {
                        Ok(pictures) => held.extend(pictures),
                        Err(()) => {
                            note!("isolation avc decoder={decoder} stopped");
                            backend = None;
                        }
                    }
                }
                seq
            }
            Job::End { seq } => {
                if let Some(b) = backend.as_mut() {
                    held.extend(b.end_of_stream());
                }
                seq
            }
        };
        while held.len() > MAX_HELD || held.iter().map(|p| p.data.len()).sum::<usize>() > MAX_HELD_BYTES {
            held.pop_front();
        }
        let mut pictures = Vec::new();
        let mut bytes = 0;
        while let Some(p) = held.front() {
            if pictures.len() == MAX_PICTURES || bytes + p.data.len() > MAX_REPLY_BYTES {
                break;
            }
            bytes += p.data.len();
            pictures.extend(held.pop_front());
        }
        send(AvcReply::Pictures { decoder, seq, pictures, failed: backend.is_none() });
    }
}

// ------------------------------------------------------- Android platform

#[cfg(target_os = "android")]
mod platform {
    use super::{AvcBackend, AvcPicture, AvcPlatform};
    use rabbithole_engine::script::android_avc::{self, BrowserDecoder, YuvPicture};

    const _: () = assert!(android_avc::MAX_SIDE == super::super::protocol::avc::MAX_SIDE);
    const _: () = assert!(android_avc::MAX_AREA == super::super::protocol::avc::MAX_AREA);
    const _: () = assert!(android_avc::MAX_CONFIG == super::super::protocol::avc::MAX_CONFIG);
    const _: () = assert!(android_avc::MAX_UNIT == super::super::protocol::avc::MAX_UNIT);
    const _: () = assert!(android_avc::MAX_STREAMS == super::MAX_PROCESS_DECODERS);
    const _: () = assert!(android_avc::MAX_PICTURES == super::super::protocol::avc::MAX_PICTURES);

    pub(crate) struct Platform;

    struct Codec(BrowserDecoder);

    fn wire(p: YuvPicture) -> AvcPicture {
        AvcPicture { pts_us: p.pts_us, width: p.width, height: p.height, planar: p.planar, matrix: p.matrix, full_range: p.full_range, data: p.data }
    }

    impl AvcBackend for Codec {
        fn decode(&mut self, data: &[u8], pts_us: i64) -> Result<Vec<AvcPicture>, ()> {
            self.0.decode(data, pts_us).map(|p| p.into_iter().map(wire).collect())
        }
        fn end_of_stream(&mut self) -> Vec<AvcPicture> {
            self.0.end_of_stream().into_iter().map(wire).collect()
        }
        fn flush(&mut self) {
            self.0.flush();
        }
    }

    impl AvcPlatform for Platform {
        fn size(&self, config: &[u8]) -> Option<(u32, u32)> {
            android_avc::config_size(config)
        }
        fn open(&self, config: &[u8]) -> Option<Box<dyn AvcBackend>> {
            let codec = BrowserDecoder::open(config)?;
            log::info!("isolation avc decoder opened size={:?}", codec.size());
            Some(Box::new(Codec(codec)))
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use platform::Platform;

/// Start the browser's H.264 probe early, off the UI thread; renderers
/// learn its result in `Hello`.
#[cfg(target_os = "android")]
pub(crate) fn start_probe() {
    if crate::lab::isolated_browser() {
        let _ = std::thread::Builder::new().name("rabbithole-avc-probe".into()).spawn(|| {
            let available = rabbithole_engine::script::android_avc::probe();
            log::info!("isolation avc probe available={available}");
        });
    }
}

/// The browser's H.264 capability for a new renderer (waits for the probe).
#[cfg(target_os = "android")]
pub(crate) fn capability() -> bool {
    crate::lab::isolated_browser() && rabbithole_engine::script::android_avc::probe()
}

// -------------------------------------------------------------- renderer

#[cfg(target_os = "android")]
pub(crate) use client::{deliver, install};

#[cfg(target_os = "android")]
mod client {
    use super::super::protocol::avc::{MAX_CONFIG, MAX_UNIT};
    use super::super::protocol::{AvcPicture, AvcReply, AvcRequest, ToBrowser};
    use super::lock;
    use rabbithole_engine::script::android_avc::{self, VideoDecoder, VideoFrame, YuvPicture};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    /// How long a renderer waits for the browser to open a decoder.
    const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
    /// How long it waits for the pictures of one access unit.
    const DECODE_TIMEOUT: Duration = Duration::from_secs(5);

    pub(crate) type SendFn = Arc<dyn Fn(&ToBrowser) + Send + Sync>;

    struct Link {
        send: SendFn,
        next: AtomicU32,
        waiting: Mutex<HashMap<u32, SyncSender<AvcReply>>>,
    }

    static LINK: OnceLock<Arc<Link>> = OnceLock::new();

    /// Called once on `Hello` in the isolated renderer: H.264 goes to the
    /// browser, and `available` (the browser's probe) answers `canPlayType`
    /// and `isTypeSupported`.
    pub(crate) fn install(send: SendFn, available: bool) {
        let link = Arc::new(Link { send, next: AtomicU32::new(0), waiting: Mutex::new(HashMap::new()) });
        if LINK.set(link.clone()).is_err() {
            return;
        }
        android_avc::use_remote_decoder(available, Box::new(move |config| RemoteDecoder::open(&link, config).map(|d| Box::new(d) as Box<dyn VideoDecoder>)));
    }

    /// An answer from the browser (reader thread: never blocks).
    pub(crate) fn deliver(reply: AvcReply) {
        let decoder = match &reply {
            AvcReply::Opened { decoder, .. } | AvcReply::Pictures { decoder, .. } => *decoder,
        };
        if let Some(link) = LINK.get() {
            if let Some(tx) = lock(&link.waiting).get(&decoder) {
                let _ = tx.try_send(reply);
            }
        }
    }

    struct RemoteDecoder {
        link: Arc<Link>,
        id: u32,
        tab: u64,
        epoch: u64,
        rx: Receiver<AvcReply>,
        seq: u64,
        failed: bool,
    }

    impl RemoteDecoder {
        fn open(link: &Arc<Link>, config: &[u8]) -> Option<RemoteDecoder> {
            // A player outside a tab's thread has no tab to bind a decoder to.
            let Some((tab, epoch)) = android_avc::thread_owner() else {
                log::info!("isolation avc: a player without a tab");
                return None;
            };
            if config.len() > MAX_CONFIG {
                return None;
            }
            let id = link.next.fetch_add(1, Ordering::Relaxed).wrapping_add(1).max(1);
            let (tx, rx) = sync_channel(4);
            lock(&link.waiting).insert(id, tx);
            // From here on, dropping the decoder closes it in the browser.
            let decoder = RemoteDecoder { link: link.clone(), id, tab, epoch, rx, seq: 0, failed: false };
            (link.send)(&ToBrowser::Avc(AvcRequest::Open { tab, epoch, decoder: id, config: config.to_vec() }));
            let deadline = Instant::now() + OPEN_TIMEOUT;
            loop {
                match decoder.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(AvcReply::Opened { ok: true, .. }) => return Some(decoder),
                    Ok(AvcReply::Opened { ok: false, busy, .. }) => {
                        if busy { android_avc::set_busy(); }
                        return None;
                    }
                    Ok(AvcReply::Pictures { .. }) => continue,
                    Err(_) => return None,
                }
            }
        }

        fn request(&mut self, make: impl FnOnce(u64) -> AvcRequest) -> Vec<VideoFrame> {
            if self.failed {
                return Vec::new();
            }
            self.seq += 1;
            let seq = self.seq;
            (self.link.send)(&ToBrowser::Avc(make(seq)));
            let deadline = Instant::now() + DECODE_TIMEOUT;
            loop {
                match self.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(AvcReply::Pictures { seq: got, pictures, failed, .. }) if got == seq => {
                        self.failed |= failed;
                        return self.frames(pictures);
                    }
                    Ok(_) => continue,
                    Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                        // Stop here: a late answer must not overlap new work.
                        log::info!("isolation avc decoder={} timed out", self.id);
                        self.failed = true;
                        return Vec::new();
                    }
                }
            }
        }

        fn frames(&mut self, pictures: Vec<AvcPicture>) -> Vec<VideoFrame> {
            let mut frames = Vec::with_capacity(pictures.len());
            for p in pictures {
                let picture = YuvPicture { pts_us: p.pts_us, width: p.width, height: p.height, planar: p.planar, matrix: p.matrix, full_range: p.full_range, data: p.data };
                match android_avc::picture_to_frame(&picture) {
                    Some(frame) => frames.push(frame),
                    None => self.failed = true,
                }
            }
            frames
        }
    }

    impl VideoDecoder for RemoteDecoder {
        fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame> {
            if data.len() > MAX_UNIT || !pts.is_finite() {
                self.failed = true;
                return Vec::new();
            }
            let (tab, epoch, decoder) = (self.tab, self.epoch, self.id);
            let pts_us = (pts * 1e6).round() as i64;
            let data = data.to_vec();
            self.request(move |seq| AvcRequest::Decode { tab, epoch, decoder, seq, pts_us, data })
        }

        fn failed(&self) -> bool {
            self.failed
        }

        fn end_of_stream(&mut self) -> Vec<VideoFrame> {
            let (tab, epoch, decoder) = (self.tab, self.epoch, self.id);
            self.request(move |seq| AvcRequest::End { tab, epoch, decoder, seq })
        }

        fn flush(&mut self) {
            if !self.failed {
                (self.link.send)(&ToBrowser::Avc(AvcRequest::Flush { tab: self.tab, epoch: self.epoch, decoder: self.id }));
            }
            // Answers still on their way belong to the old position.
            while self.rx.try_recv().is_ok() {}
        }
    }

    impl Drop for RemoteDecoder {
        fn drop(&mut self) {
            lock(&self.link.waiting).remove(&self.id);
            (self.link.send)(&ToBrowser::Avc(AvcRequest::Close { tab: self.tab, epoch: self.epoch, decoder: self.id }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::ipc::wire::from_bytes;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    /// A decoder that turns every access unit into one 4x2 picture whose
    /// first byte is the unit's first byte, holds the last one back until
    /// the end of the stream, and fails on a unit starting with 0xff.
    struct Fake {
        held: Option<AvcPicture>,
        alive: Arc<AtomicUsize>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.alive.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn picture(first: u8, pts_us: i64) -> AvcPicture {
        let mut data = vec![128; picture_len(4, 2).unwrap()];
        data[0] = first;
        AvcPicture { pts_us, width: 4, height: 2, planar: false, matrix: 0, full_range: false, data }
    }

    impl AvcBackend for Fake {
        fn decode(&mut self, data: &[u8], pts_us: i64) -> Result<Vec<AvcPicture>, ()> {
            if data.first() == Some(&0xff) {
                return Err(());
            }
            Ok(self.held.replace(picture(data.first().copied().unwrap_or(0), pts_us)).into_iter().collect())
        }
        fn end_of_stream(&mut self) -> Vec<AvcPicture> {
            self.held.take().into_iter().collect()
        }
        fn flush(&mut self) {
            self.held = None;
        }
    }

    struct FakePlatform {
        alive: Arc<AtomicUsize>,
        gate: Mutex<Option<Receiver<()>>>,
    }

    impl AvcPlatform for FakePlatform {
        fn size(&self, config: &[u8]) -> Option<(u32, u32)> {
            // The test configuration is the coded size as two u16.
            (config.len() == 4).then(|| (u16::from_le_bytes([config[0], config[1]]) as u32, u16::from_le_bytes([config[2], config[3]]) as u32))
        }
        fn open(&self, _config: &[u8]) -> Option<Box<dyn AvcBackend>> {
            if let Some(gate) = lock(&self.gate).as_ref() {
                let _ = gate.recv_timeout(Duration::from_secs(5));
            }
            self.alive.fetch_add(1, Ordering::SeqCst);
            Some(Box::new(Fake { held: None, alive: self.alive.clone() }))
        }
    }

    fn size(w: u16, h: u16) -> Vec<u8> {
        let mut c = w.to_le_bytes().to_vec();
        c.extend(h.to_le_bytes());
        c
    }

    struct Rig {
        broker: AvcBroker,
        rx: Receiver<Option<Vec<u8>>>,
        alive: Arc<AtomicUsize>,
    }

    /// Tests share the browser-wide decoder count: run them one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    impl Rig {
        fn new() -> Rig {
            let (tx, rx) = channel();
            let alive = Arc::new(AtomicUsize::new(0));
            let platform = Arc::new(FakePlatform { alive: alive.clone(), gate: Mutex::new(None) });
            Rig { broker: AvcBroker::new(platform, tx), rx, alive }
        }

        fn reply(&self) -> AvcReply {
            let bytes = self.rx.recv_timeout(Duration::from_secs(5)).expect("an answer").expect("a message");
            match from_bytes::<ToRenderer>(&bytes).expect("a valid message") {
                ToRenderer::Avc(reply) => reply,
                other => panic!("unexpected {other:?}"),
            }
        }

        fn open(&self, tab: u64, decoder: u32, config: Vec<u8>) -> bool {
            assert!(self.broker.handle(AvcRequest::Open { tab, epoch: 1, decoder, config }, |t, _| t != 99));
            match self.reply() {
                AvcReply::Opened { decoder: d, ok, .. } => {
                    assert_eq!(d, decoder);
                    ok
                }
                other => panic!("unexpected {other:?}"),
            }
        }

        fn decode(&self, tab: u64, decoder: u32, seq: u64, first: u8) -> (Vec<AvcPicture>, bool) {
            assert!(self.broker.handle(AvcRequest::Decode { tab, epoch: 1, decoder, seq, pts_us: seq as i64 * 1000, data: vec![first, 1, 2] }, |_, _| true));
            match self.reply() {
                AvcReply::Pictures { decoder: d, seq: s, pictures, failed } => {
                    assert_eq!((d, s), (decoder, seq));
                    (pictures, failed)
                }
                other => panic!("unexpected {other:?}"),
            }
        }

        fn wait_until(&self, what: impl Fn() -> bool) {
            for _ in 0..500 {
                if what() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("timed out");
        }
    }

    #[test]
    fn decoders_answer_in_order_and_end_with_their_owner() {
        let _serial = lock(&SERIAL);
        let rig = Rig::new();
        assert!(rig.open(1, 7, size(640, 360)));
        assert_eq!(rig.decode(1, 7, 1, 10), (Vec::new(), false), "the first picture is held for reordering");
        let (pictures, failed) = rig.decode(1, 7, 2, 20);
        assert!(!failed);
        assert_eq!(pictures, vec![picture(10, 1000)]);
        // End of stream returns what was held.
        assert!(rig.broker.handle(AvcRequest::End { tab: 1, epoch: 1, decoder: 7, seq: 3 }, |_, _| true));
        assert_eq!(rig.reply(), AvcReply::Pictures { decoder: 7, seq: 3, pictures: vec![picture(20, 2000)], failed: false });
        // A flush drops what the decoder held.
        rig.decode(1, 7, 4, 30);
        assert!(rig.broker.handle(AvcRequest::Flush { tab: 1, epoch: 1, decoder: 7 }, |_, _| true));
        assert_eq!(rig.decode(1, 7, 5, 40), (Vec::new(), false));
        // The tab leaves the process: its decoder is freed, and later work
        // for it fails without being a violation.
        rig.broker.close_tab(1, 1);
        rig.wait_until(|| rig.alive.load(Ordering::SeqCst) == 0 && rig.broker.running.load(Ordering::SeqCst) == 0);
        assert_eq!(rig.decode(1, 7, 6, 50), (Vec::new(), true));
        assert!(rig.broker.handle(AvcRequest::Close { tab: 1, epoch: 1, decoder: 7 }, |_, _| true));
        assert_eq!(LIVE.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn foreign_duplicate_and_flooding_requests_are_violations() {
        let _serial = lock(&SERIAL);
        let rig = Rig::new();
        assert!(rig.open(1, 3, size(64, 48)));
        // Another tab of the same process may not use (or close) the decoder.
        assert!(!rig.broker.handle(AvcRequest::Decode { tab: 2, epoch: 1, decoder: 3, seq: 1, pts_us: 0, data: vec![1] }, |_, _| true));
        assert!(!rig.broker.handle(AvcRequest::Decode { tab: 1, epoch: 2, decoder: 3, seq: 1, pts_us: 0, data: vec![1] }, |_, _| true));
        assert!(!rig.broker.handle(AvcRequest::Close { tab: 2, epoch: 1, decoder: 3 }, |_, _| true));
        // The same number twice, or number zero.
        assert!(!rig.broker.handle(AvcRequest::Open { tab: 1, epoch: 1, decoder: 3, config: size(64, 48) }, |_, _| true));
        assert!(!rig.broker.handle(AvcRequest::Open { tab: 1, epoch: 1, decoder: 0, config: size(64, 48) }, |_, _| true));
        // More queued work than a waiting renderer produces.
        let gate_rig = Rig::new();
        let (open_gate, gate) = sync_channel(1);
        let platform = Arc::new(FakePlatform { alive: gate_rig.alive.clone(), gate: Mutex::new(Some(gate)) });
        let (tx, rx) = channel();
        let broker = AvcBroker::new(platform, tx);
        assert!(broker.handle(AvcRequest::Open { tab: 1, epoch: 1, decoder: 1, config: size(64, 48) }, |_, _| true));
        let mut accepted = 0;
        while broker.handle(AvcRequest::Decode { tab: 1, epoch: 1, decoder: 1, seq: accepted + 1, pts_us: 0, data: vec![1] }, |_, _| true) {
            accepted += 1;
            assert!(accepted <= MAX_QUEUED as u64 + 1, "the queue is bounded");
        }
        assert!(accepted >= MAX_QUEUED as u64);
        let _ = open_gate.send(());
        broker.close_all();
        drop(rx);
        rig.broker.close_all();
        rig.wait_until(|| LIVE.load(Ordering::SeqCst) == 0);
    }

    #[test]
    fn budgets_refuse_without_violations() {
        let _serial = lock(&SERIAL);
        let rig = Rig::new();
        // No such tab, an unreadable configuration, a size above the limits.
        assert!(!rig.open(99, 1, size(64, 48)));
        assert!(!rig.open(1, 2, vec![1, 2, 3]));
        assert!(!rig.open(1, 3, size(4097, 16)));
        // Per process: at most MAX_PROCESS_DECODERS, and the pixel area.
        assert!(rig.open(1, 10, size(3840, 2160)));
        assert!(rig.open(1, 11, size(3840, 2160)));
        // (That one can be had later, unlike those above.)
        assert!(rig.broker.handle(AvcRequest::Open { tab: 1, epoch: 1, decoder: 12, config: size(1920, 1080) }, |_, _| true));
        assert_eq!(rig.reply(), AvcReply::Opened { decoder: 12, ok: false, busy: true }, "area budget");
        rig.broker.close_tab(1, 1);
        rig.wait_until(|| LIVE.load(Ordering::SeqCst) == 0);
        for d in 0..MAX_PROCESS_DECODERS as u32 {
            assert!(rig.open(2, 20 + d, size(640, 360)));
        }
        assert!(!rig.open(2, 30, size(640, 360)), "decoder budget");
        // Across processes: at most MAX_LIVE_DECODERS codecs.
        let others: Vec<Rig> = (0..2).map(|_| Rig::new()).collect();
        let mut opened = MAX_PROCESS_DECODERS;
        'outer: for other in &others {
            for d in 0..MAX_PROCESS_DECODERS as u32 {
                if opened == MAX_LIVE_DECODERS {
                    assert!(!other.open(1, 40 + d, size(64, 48)), "browser budget");
                    break 'outer;
                }
                assert!(other.open(1, 40 + d, size(64, 48)));
                opened += 1;
            }
        }
        // A failing decoder reports it once and is freed.
        rig.broker.close_all();
        for other in &others {
            other.broker.close_all();
        }
        rig.wait_until(|| LIVE.load(Ordering::SeqCst) == 0);
        let rig = Rig::new();
        assert!(rig.open(5, 1, size(64, 48)));
        assert_eq!(rig.decode(5, 1, 1, 0xff), (Vec::new(), true));
        rig.wait_until(|| rig.alive.load(Ordering::SeqCst) == 0);
        assert_eq!(rig.decode(5, 1, 2, 1), (Vec::new(), true));
        // After the process ended nothing opens.
        rig.broker.close_all();
        assert!(!rig.open(5, 2, size(64, 48)));
        rig.wait_until(|| LIVE.load(Ordering::SeqCst) == 0);
        assert_eq!(rig.broker.open_decoders(), 0);
    }
}
