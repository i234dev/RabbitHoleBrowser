//! The playback pipeline behind one media element: a worker thread
//! demuxes and decodes (direct files through Symphonia's format readers
//! over a downloading [`RangedSource`], or coded frames buffered by Media
//! Source Extensions) and feeds an [`AudioSink`]. The media clock is the
//! audio clock when there is audio, a wall clock otherwise. The element
//! reads a [`Status`] snapshot and sends commands.

use crate::audio::AudioSink;
use crate::decode::{Decoder, Pcm};
use crate::demux::mp4::{VideoSampleTimes, VideoTrack};
use crate::demux::TrackInfo;
use crate::mse::MseHandle;
use crate::source::{ByteFetcher, RangedSource};
use crate::video::VideoFrame;
#[cfg(test)]
use crate::video::av1_is_key;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Time, TimeBase};

/// Where the media data comes from.
pub enum PlayerSource {
    /// A URL fetched with range requests.
    Url { url: String, fetcher: Arc<dyn ByteFetcher> },
    /// Bytes already in memory (blob: / data: URLs).
    Bytes { data: Vec<u8>, mime: String },
    /// A MediaSource.
    Mse(MseHandle),
}

/// `MediaError` codes.
pub const ERR_ABORTED: u16 = 1;
pub const ERR_NETWORK: u16 = 2;
pub const ERR_DECODE: u16 = 3;
pub const ERR_SRC_NOT_SUPPORTED: u16 = 4;

/// What the element sees of the pipeline.
#[derive(Clone, Debug)]
pub struct Status {
    /// Current playback position (seconds).
    pub time: f64,
    /// NaN until known; +inf for unbounded streams.
    pub duration: f64,
    /// HTMLMediaElement readyState the data supports (0..=4).
    pub ready: u8,
    pub has_audio: bool,
    pub has_video: bool,
    pub video_width: u32,
    pub video_height: u32,
    pub audio_codec: String,
    pub video_codec: String,
    pub buffered: Vec<(f64, f64)>,
    pub seekable: Vec<(f64, f64)>,
    /// A seek is in progress.
    pub seeking: bool,
    /// Playback reached the end.
    pub ended: bool,
    /// The resource is fully downloaded (or nothing more is being fetched).
    pub idle: bool,
    pub error: Option<(u16, String)>,
    /// Bumped whenever a seek completes.
    pub seek_serial: u64,
    /// Total audio frames decoded and queued.
    pub decoded_frames: u64,
}

impl Default for Status {
    fn default() -> Self {
        Status {
            time: 0.0,
            duration: f64::NAN,
            ready: 0,
            has_audio: false,
            has_video: false,
            video_width: 0,
            video_height: 0,
            audio_codec: String::new(),
            video_codec: String::new(),
            buffered: Vec::new(),
            seekable: Vec::new(),
            seeking: false,
            ended: false,
            idle: false,
            error: None,
            seek_serial: 0,
            decoded_frames: 0,
        }
    }
}

/// Only direct files need to wait for the first decodable picture. A URL
/// may still be fetching headers, or the decoder processing a long preroll.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FileVideo {
    Independent, // MSE or no video decoder
    Waiting,
    Ready,
}

struct Control {
    file_video: FileVideo,
    playing: bool,
    rate: f64,
    seek: Option<f64>,
    /// Wall clock (no audio): media time at `wall_at`.
    wall_time: f64,
    wall_at: Instant,
    /// The audio sink drives the clock.
    audio_clock: bool,
    /// The reader waits for room in the decoder's queue, and the decoder for
    /// a packet: each tells the other when it moved one.
    reader_waits: bool,
    decoder_waits: bool,
}

/// How long a paused player goes on looking at short intervals: the sound
/// still in the device moves the clock a little after a pause.
const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 40 } else { 250 });

struct Shared {
    status: Mutex<Status>,
    ctl: Mutex<Control>,
    cv: Condvar,
    sink: AudioSink,
    stop: AtomicBool,
    source: Mutex<Option<RangedSource>>,
    /// Bumped by every seek (the video thread flushes on change).
    seek_gen: AtomicU64,
    /// The picture to show now.
    video: Mutex<VideoOut>,
    /// How often its threads went to sleep.
    #[cfg(test)]
    sleeps: AtomicU64,
}

#[derive(Default)]
struct VideoOut {
    frame: Option<VideoFrame>,
    serial: u64,
    /// The picture in `frame` was not read by anyone yet.
    unread: bool,
    /// Media time of the previously shown picture (for the content rate).
    last_pts: Option<f64>,
    shown: u64,
    dropped: u64,
    generation: u64,
    wake: Option<Weak<dyn Fn() + Send + Sync>>,
}

/// A compositor may read the picture due on the media clock without keeping
/// a closed player or its decoder alive.
#[derive(Clone, Debug)]
pub struct VideoReader(Weak<Shared>);

impl VideoReader {
    /// A reader of no player (it never has a picture), for tests of
    /// embedders that only place videos.
    #[doc(hidden)]
    pub fn detached() -> VideoReader {
        VideoReader(Weak::new())
    }

    /// A reader of a player of its own (it never has a picture), for tests
    /// of embedders that follow a player swap.
    #[doc(hidden)]
    pub fn distinct_for_tests() -> VideoReader {
        Player::new(PlayerSource::Bytes { data: Vec::new(), mime: String::new() }).video_reader()
    }

    /// Do both readers look at the same player?
    pub fn same_player(&self, other: &VideoReader) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }

    pub fn listen(&self, wake: &Arc<dyn Fn() + Send + Sync>) {
        if let Some(shared) = self.0.upgrade() {
            shared.video.lock().unwrap_or_else(|e| e.into_inner()).wake = Some(Arc::downgrade(wake));
        }
    }

    pub fn current(&self) -> Option<(u64, VideoFrame)> {
        let shared = self.0.upgrade()?;
        let mut v = shared.video.lock().unwrap_or_else(|e| e.into_inner());
        if shared.stop.load(Ordering::Acquire) || v.generation != shared.seek_gen.load(Ordering::Acquire) {
            return None;
        }
        v.unread = false;
        Some((v.serial, v.frame.clone()?))
    }
}

/// A coded video frame on its way to the decoder thread.
struct VPacket {
    pts: f64,
    dts: f64,
    key: bool,
    data: Arc<[u8]>,
    gen: u64,
    /// MSE: configuration generation, and the track's current codec and
    /// configuration when it is not the one the decoder was built with.
    config: u32,
    new_cfg: Option<(String, Vec<u8>)>,
}

enum VideoInput {
    Packet(VPacket),
    End(u64),
}

impl VideoInput {
    fn generation(&self) -> u64 {
        match self { Self::Packet(p) => p.gen, Self::End(gen) => *gen }
    }
}

impl Shared {
    fn new() -> Self {
        Self {
            status: Mutex::new(Status::default()),
            ctl: Mutex::new(Control { file_video: FileVideo::Independent, playing: false, rate: 1.0, seek: None, wall_time: 0.0, wall_at: Instant::now(), audio_clock: false, reader_waits: false, decoder_waits: false }),
            cv: Condvar::new(),
            sink: AudioSink::new(),
            stop: AtomicBool::new(false),
            source: Mutex::new(None),
            seek_gen: AtomicU64::new(0),
            video: Mutex::new(VideoOut::default()),
            #[cfg(test)]
            sleeps: AtomicU64::new(0),
        }
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn ctl(&self) -> MutexGuard<'_, Control> {
        self.ctl.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn wake(&self) {
        self.cv.notify_all();
        if let Some(s) = self.source.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            s.interrupt();
        }
    }
    /// Sleep until woken or `ms` passed.
    fn nap(&self, ms: u64) {
        let g = self.ctl();
        let _ = self.cv.wait_timeout(g, Duration::from_millis(ms));
    }
    /// [`Shared::nap`] for a thread that found nothing to do. After
    /// [`SETTLE`] of them in a paused player (`quiet` adds them up) nothing
    /// changes by itself: sleep until woken, and return true. `same` tells,
    /// with the control locked, whether what else the thread looked at is
    /// still as it was. Whoever changes any of it wakes the player afterwards,
    /// having held that lock after the change.
    fn rest(&self, ms: u64, quiet: &mut Duration, same: impl Fn(&Control) -> bool) -> bool {
        #[cfg(test)]
        self.sleeps.fetch_add(1, Ordering::SeqCst);
        let c = self.ctl();
        if !self.at_rest(&c) || !same(&c) {
            *quiet = Duration::ZERO;
        } else if *quiet >= SETTLE {
            *quiet = Duration::ZERO;
            drop(self.cv.wait(c));
            return true;
        } else {
            *quiet += Duration::from_millis(ms);
        }
        let _ = self.cv.wait_timeout(c, Duration::from_millis(ms));
        false
    }
    /// Paused, with no seek to do or to finish.
    fn at_rest(&self, c: &Control) -> bool {
        !c.playing && c.seek.is_none() && !self.stop.load(Ordering::SeqCst) && !self.status().seeking
    }
    /// Wake the player's threads after a change made without the control lock.
    fn wake_after_change(&self) {
        drop(self.ctl());
        self.cv.notify_all();
    }
    fn fail(&self, code: u16, msg: String) {
        let mut st = self.status();
        if st.error.is_none() {
            st.error = Some((code, msg));
        }
        drop(st);
        // A terminal decoder error must also stop the demuxer and any
        // queued audio. Wake a blocked read without holding the status lock.
        self.stop_playback();
    }

    fn stop_playback(&self) {
        // Serialize terminal shutdown with play and clock startup so a
        // decoder finishing a pending picture cannot restart the sink.
        let mut c = self.ctl();
        c.playing = false;
        self.stop.store(true, Ordering::SeqCst);
        self.sink.set_playing(false);
        drop(c);
        self.wake();
    }

    /// Seeking a direct video completes once both the reader and the
    /// decoder have reached this generation, whichever finishes last.
    fn finish_file_seek(&self, c: &Control) {
        if c.file_video != FileVideo::Waiting && self.status().seeking {
            finish_seek(self);
        }
    }

    fn start_file_clock(&self, gen: u64) {
        self.start_file_clock_locked(&mut self.ctl(), gen);
    }

    fn allow_leading_audio(&self, gen: u64) {
        let mut c = self.ctl();
        // A paused seek still needs a picture. Starting a paused sink
        // would neither make room for audio nor complete that seek.
        if c.playing && self.sink.buffered_secs() > AHEAD {
            self.start_file_clock_locked(&mut c, gen);
        }
    }

    fn start_file_clock_locked(&self, c: &mut Control, gen: u64) {
        if c.file_video != FileVideo::Waiting || self.seek_gen.load(Ordering::SeqCst) != gen || self.stop.load(Ordering::SeqCst) {
            return;
        }
        c.file_video = FileVideo::Ready;
        if c.seek.is_none() && (!c.audio_clock || self.sink.buffered_secs() > 0.0 || self.sink.drained()) {
            self.finish_file_seek(c);
        }
        c.wall_at = Instant::now();
        self.sink.set_playing(c.playing);
        self.cv.notify_all();
    }

    /// The media clock.
    fn time(&self) -> f64 {
        let c = self.ctl();
        if c.file_video == FileVideo::Waiting {
            c.wall_time
        } else if c.audio_clock {
            self.sink.clock()
        } else if c.playing {
            c.wall_time + c.wall_at.elapsed().as_secs_f64() * c.rate
        } else {
            c.wall_time
        }
    }
}

/// One media element's pipeline. Dropping it stops the worker.
pub struct Player {
    shared: Arc<Shared>,
    /// No picture is handed out before this (for tests: a slow decoder).
    picture_after: Option<std::time::Instant>,
}

rabbithole_tls::thread_local! {
    static PICTURE_DELAY: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// Test hook: players made on this thread from now on hand out no picture for
/// `delay`, as if decoding the first one took that long.
#[doc(hidden)]
pub fn delay_pictures(delay: std::time::Duration) {
    PICTURE_DELAY.with(|d| d.set(delay));
}

impl Player {
    pub fn new(source: PlayerSource) -> Player {
        Self::for_element(source, false)
    }

    /// An audio element can play just the soundtrack. A video element
    /// with an unsupported picture track should try its next source.
    pub fn for_element(source: PlayerSource, video_element: bool) -> Player {
        let shared = Arc::new(Shared::new());
        if !matches!(&source, PlayerSource::Mse(_)) {
            shared.ctl().file_video = FileVideo::Waiting;
        }
        let s2 = shared.clone();
        // The tab a browser-side decoder is bound to (isolated Android renderer).
        #[cfg(target_os = "android")]
        let owner = crate::android_avc::thread_owner();
        let spawned = std::thread::Builder::new().name("rh-media".into()).spawn(move || {
            #[cfg(target_os = "android")]
            crate::android_avc::inherit(owner);
            match source {
                PlayerSource::Url { url, fetcher } => match RangedSource::open(fetcher, &url) {
                    Ok(src) => run_file(&s2, src, &url, video_element),
                    Err(e) => s2.fail(ERR_NETWORK, e),
                },
                PlayerSource::Bytes { data, mime } => run_file(&s2, RangedSource::from_bytes(data, &mime), "", video_element),
                PlayerSource::Mse(h) => run_mse(&s2, h),
            }
            if let Some(src) = s2.source.lock().unwrap_or_else(|e| e.into_inner()).take() {
                src.close();
            }
        });
        if let Err(e) = spawned {
            shared.fail(ERR_DECODE, e.to_string());
        }
        let delay = PICTURE_DELAY.with(|d| d.get());
        Player { shared, picture_after: (!delay.is_zero()).then(|| std::time::Instant::now() + delay) }
    }

    /// Current status (with the clock read now).
    pub fn status(&self) -> Status {
        let time = self.shared.time();
        let mut st = self.shared.status().clone();
        st.time = if st.duration.is_finite() { time.min(st.duration).max(0.0) } else { time.max(0.0) };
        if st.seeking {
            let c = self.shared.ctl();
            st.time = c.seek.unwrap_or(st.time);
            if c.file_video != FileVideo::Independent {
                st.ready = st.ready.min(1);
            }
        }
        st
    }

    /// The playback position now (cheaper than [`status`](Self::status)).
    pub fn time(&self) -> f64 {
        let (seeking, d) = {
            let st = self.shared.status();
            (st.seeking, st.duration)
        };
        // The worker may have consumed the target without finishing the seek.
        // Release the control lock before reading the clock, which takes it too.
        let target = if seeking { self.shared.ctl().seek } else { None };
        let t = target.unwrap_or_else(|| self.shared.time());
        let t = t.max(0.0);
        if d.is_finite() {
            t.min(d)
        } else {
            t
        }
    }

    pub fn play(&self) {
        let mut c = self.shared.ctl();
        if self.shared.stop.load(Ordering::SeqCst) {
            return;
        }
        if !c.playing {
            c.playing = true;
            c.wall_at = Instant::now();
        }
        self.shared.sink.set_playing(c.file_video != FileVideo::Waiting);
        drop(c);
        self.shared.status().ended = false;
        self.shared.cv.notify_all();
    }

    pub fn pause(&self) {
        let now = self.shared.time();
        let mut c = self.shared.ctl();
        if c.playing {
            c.playing = false;
            c.wall_time = now;
            c.wall_at = Instant::now();
        }
        self.shared.sink.set_playing(false);
    }

    /// Seek to `t` seconds; [`Status::seeking`] stays true until data at
    /// the new position is ready.
    pub fn seek(&self, t: f64) {
        let t = t.max(0.0);
        {
            let mut c = self.shared.ctl();
            c.seek = Some(t);
            if c.file_video != FileVideo::Independent {
                c.file_video = FileVideo::Waiting;
                self.shared.sink.set_playing(false);
            }
            c.wall_time = t;
            c.wall_at = Instant::now();
            // The target and its generation must become visible together.
            self.shared.sink.flush(t);
            self.shared.seek_gen.fetch_add(1, Ordering::SeqCst);
            let mut st = self.shared.status();
            st.seeking = true;
            st.ended = false;
        }
        self.shared.wake();
    }

    /// Bind this player's one mixer input to its element's Web Audio graph.
    pub fn route_element_audio(&self, access: Arc<crate::audio::MediaReadAccess>, running: bool, gain: f32, monitor_rate: u32) {
        self.shared.sink.element_route(access, running, gain, monitor_rate);
    }

    pub fn element_audio_samples(&self, count: usize) -> Option<Vec<f32>> {
        self.shared.sink.element_samples(count)
    }

    pub fn element_audio_audible(&self) -> bool {
        self.shared.sink.element_audible()
    }

    pub fn set_volume(&self, v: f64) {
        self.shared.sink.set_volume(v as f32);
    }

    pub fn set_muted(&self, m: bool) {
        self.shared.sink.set_muted(m);
    }

    pub fn set_rate(&self, r: f64) {
        let now = self.shared.time();
        let mut c = self.shared.ctl();
        c.wall_time = now;
        c.wall_at = Instant::now();
        c.rate = r;
        drop(c);
        self.shared.sink.set_speed(r);
    }

    pub fn video_reader(&self) -> VideoReader {
        VideoReader(Arc::downgrade(&self.shared))
    }

    /// The current video picture when it changed since `serial`:
    /// (new serial, frame).
    pub fn video_frame(&self, serial: u64) -> Option<(u64, VideoFrame)> {
        let mut v = self.shared.video.lock().unwrap_or_else(|e| e.into_inner());
        if self.picture_after.is_some_and(|at| std::time::Instant::now() < at) {
            return None;
        }
        if self.shared.stop.load(Ordering::Acquire) || v.serial == serial || v.generation != self.shared.seek_gen.load(Ordering::Acquire) {
            return None;
        }
        v.unread = false;
        v.frame.clone().map(|f| (v.serial, f))
    }

    /// (frames shown, frames dropped) by the video renderer.
    pub fn video_stats(&self) -> (u64, u64) {
        let v = self.shared.video.lock().unwrap_or_else(|e| e.into_inner());
        (v.shown, v.dropped)
    }

    /// Audio frames the mixer consumed from this player.
    pub fn frames_played(&self) -> u64 {
        self.shared.sink.frames_mixed()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop_playback();
    }
}

/// How much decoded audio to keep queued.
const AHEAD: f64 = 1.5;

fn secs(t: Time) -> f64 {
    t.as_secs_f64()
}

/// Codec parameters for an MSE track.
fn mse_audio_params(t: &TrackInfo) -> Option<AudioCodecParameters> {
    use symphonia::core::audio::Channels;
    use symphonia::core::codecs::audio::well_known::*;
    let codec = match t.codec.as_str() {
        "opus" => CODEC_ID_OPUS,
        "aac" => CODEC_ID_AAC,
        "mp3" => CODEC_ID_MP3,
        _ => return None,
    };
    let mut p = AudioCodecParameters::new();
    p.for_codec(codec);
    if t.sample_rate > 0 {
        p.with_sample_rate(t.sample_rate);
    }
    if t.channels > 0 {
        let ch = match t.channels {
            1 => Channels::Positioned(symphonia::core::audio::Position::FRONT_CENTER),
            2 => Channels::Positioned(symphonia::core::audio::Position::FRONT_LEFT | symphonia::core::audio::Position::FRONT_RIGHT),
            n => Channels::Discrete(n as u16),
        };
        p.with_channels(ch);
    }
    if !t.codec_private.is_empty() {
        p.with_extra_data(t.codec_private.clone().into_boxed_slice());
    }
    Some(p)
}

/// Queue decoded audio, trimming what precedes `from`.
fn push_pcm(shared: &Shared, pts: f64, mut pcm: Pcm, from: f64) -> bool {
    if pcm.frames() == 0 || pcm.rate == 0 {
        return false;
    }
    let mut pts = pts;
    if pts < from {
        let skip = ((from - pts) * pcm.rate as f64).round() as usize;
        if skip >= pcm.frames() {
            return false;
        }
        pcm.skip_frames(skip);
        pts += skip as f64 / pcm.rate as f64;
    }
    shared.sink.push(pts, pcm.rate, pcm.channels, &pcm.samples);
    shared.status().decoded_frames += pcm.frames() as u64;
    true
}

fn push_file_pcm(shared: &Shared, gen: u64, pts: f64, pcm: Pcm, from: f64, pushed: &mut bool) {
    // Decode without the control lock, but serialize enqueue with seek's
    // flush. A late packet could otherwise move an empty sink back to its
    // old timeline and complete the wrong seek.
    let control = shared.ctl();
    if shared.seek_gen.load(Ordering::SeqCst) != gen {
        return;
    }
    if push_pcm(shared, pts, pcm, from) && !*pushed {
        *pushed = true;
        shared.finish_file_seek(&control);
    }
}

// ------------------------------------------------------------ direct files

fn file_video_times(tb: Option<TimeBase>, times: Option<&VideoSampleTimes>, raw: i64) -> (f64, f64) {
    let seconds = |ticks: i64| tb.and_then(|tb| tb.calc_time(ticks.into())).map(secs).unwrap_or(0.0);
    if let Some((pts, dts)) = times.and_then(|c| c.timestamps(raw)) {
        (seconds(pts), seconds(dts))
    } else {
        let pts = seconds(raw);
        (pts, pts)
    }
}

fn file_seek_target(time: Time, audio_id: Option<u32>, video_id: Option<u32>, tb: Option<TimeBase>, times: Option<&VideoSampleTimes>) -> SeekTo {
    if let (Some(track_id), Some(tb), Some(times)) = (video_id, tb, times) {
        if let Some(raw) = tb.calc_timestamp(time).and_then(|t| times.sync_at_or_before(t.get())) {
            return SeekTo::Timestamp { ts: raw.into(), track_id };
        }
    }
    SeekTo::Time { time, track_id: audio_id }
}

/// Where to start reading a fragmented file for a picture at `t`: a key frame
/// at or before it. There is no table of them, and a seek by time can land
/// between two. Looks in growing steps back. True: another seek cut it short,
/// and the reader has to be made again; None: it cannot be.
#[allow(clippy::too_many_arguments)]
fn fragment_key(shared: &Shared, gen: u64, mut format: Box<dyn FormatReader>, hint: &Hint, codec: &str, t: f64, audio: Option<u32>, video: u32, tb: TimeBase) -> Option<(Box<dyn FormatReader>, Option<SeekTo>, bool)> {
    let other_seek = || shared.seek_gen.load(Ordering::SeqCst) != gen;
    let mut back = 0.0;
    loop {
        let from = f64::max(t - back, 0.0);
        let time = Time::try_from_secs_f64(from).unwrap_or(Time::ZERO);
        let mut key = None;
        let mut found = format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: audio }).is_ok();
        if !found {
            // (Beyond the end, for one.)
            if other_seek() {
                return Some((format, None, true));
            }
            format = reopen(shared, format, hint)?;
        }
        while found {
            if shared.stop.load(Ordering::SeqCst) {
                return None;
            }
            match format.next_packet() {
                Ok(Some(p)) if p.track_id == video => {
                    if tb.calc_time(p.pts).map_or(0.0, secs) > t + 0.001 {
                        break;
                    }
                    if crate::video::is_key(codec, &p.data) {
                        key = Some(SeekTo::Timestamp { ts: p.pts, track_id: video });
                    }
                }
                Ok(Some(_)) => {}
                _ if other_seek() => return Some((format, None, true)),
                _ => {
                    format = reopen(shared, format, hint)?;
                    found = false;
                }
            }
        }
        if key.is_some() || from == 0.0 || other_seek() {
            return Some((format, key, false));
        }
        back = if back == 0.0 { 2.0 } else { back * 2.0 };
    }
}

/// With widely spaced pictures the next video packet can be beyond the
/// decoded audio high-water mark. While paused, read ahead for that
/// picture without losing audio or expanding the PCM queue. Stop before
/// the next read once either limit is reached (plus at most one packet).
#[derive(Default)]
struct PausedAudio {
    packets: VecDeque<Packet>,
    bytes: usize,
}

impl PausedAudio {
    fn can_buffer(&self) -> bool {
        self.bytes < 1024 * 1024 && self.packets.len() < 1024
    }

    fn push(&mut self, packet: Packet) {
        self.bytes += packet.data.len();
        self.packets.push_back(packet);
    }

    fn pop(&mut self) -> Option<Packet> {
        let packet = self.packets.pop_front()?;
        self.bytes -= packet.data.len();
        Some(packet)
    }
}

fn run_file(shared: &Arc<Shared>, src: RangedSource, url: &str, video_element: bool) {
    *shared.source.lock().unwrap_or_else(|e| e.into_inner()) = Some(src.clone());
    let mut hint = Hint::new();
    let ct = src.content_type();
    if !ct.is_empty() {
        hint.mime_type(&ct);
    }
    if let Some(ext) = url.split(['?', '#']).next().and_then(|p| p.rsplit('/').next()).and_then(|f| f.rsplit_once('.')).map(|(_, e)| e.to_ascii_lowercase()) {
        hint.with_extension(&ext);
    }
    let mss = MediaSourceStream::new(Box::new(src.reader()), MediaSourceStreamOptions::default());
    let mut format: Box<dyn FormatReader> = match symphonia::default::get_probe().probe(&hint, mss, FormatOptions::default(), MetadataOptions::default()) {
        Ok(f) => f,
        Err(e) => {
            let code = if src.error().is_some() { ERR_NETWORK } else { ERR_SRC_NOT_SUPPORTED };
            shared.fail(code, format!("unsupported media: {e}"));
            return;
        }
    };
    let tracks = format.tracks().to_vec();
    let audio = tracks.iter().find(|t| t.codec_params.as_ref().and_then(|p| p.audio()).is_some_and(|a| Decoder::new(a).is_ok()));
    let video = tracks.iter().find(|t| matches!(t.codec_params, Some(CodecParameters::Video(_))));
    let video_id = video.map(|t| t.id);
    let video_tb = video.and_then(|t| t.time_base);
    let mp4 = if format.format_info().format == symphonia::core::formats::well_known::FORMAT_ID_ISOMP4 {
        video_id.and_then(|id| VideoTrack::read(&src, id)).unwrap_or_default()
    } else {
        VideoTrack::default()
    };
    let sample_times = mp4.times;
    let (vcodec, vconfig, video_size) = match video.and_then(|t| t.codec_params.as_ref()) {
        Some(CodecParameters::Video(v)) => {
            let (codec, size) = match (v.codec, mp4.av1_size) {
                (symphonia::core::codecs::video::CODEC_ID_NULL_VIDEO, Some(size)) => ("av1".to_string(), size),
                _ => (video_codec_name(v.codec), (v.width.unwrap_or(0) as u32, v.height.unwrap_or(0) as u32)),
            };
            let config = v.extra_data.first().map(|e| &e.data[..]).unwrap_or_default();
            if video_element && !crate::video::accepts_init(&codec, config) {
                shared.fail(ERR_SRC_NOT_SUPPORTED, "unsupported video configuration".into());
                return;
            }
            (codec, config.to_vec(), size)
        }
        _ => (String::new(), Vec::new(), (0, 0)),
    };
    let vtx = if crate::video::can_decode_video(&vcodec) {
        match spawn_video(shared, None, vcodec.clone(), vconfig) {
            Err(true) if video_element => {
                shared.fail(ERR_SRC_NOT_SUPPORTED, crate::video::NONE_FREE.into());
                return;
            }
            tx => tx.ok(),
        }
    } else { None };
    if video_element && video.is_some() && vtx.is_none() {
        shared.fail(ERR_SRC_NOT_SUPPORTED, format!("unsupported video track ({vcodec})"));
        return;
    }
    let mut decoder = audio.and_then(|t| t.codec_params.as_ref()?.audio()).and_then(|a| Decoder::new(a).ok());
    let audio_id = audio.map(|t| t.id);
    let time_base = audio.and_then(|t| t.time_base);
    // Duration.
    let mut duration = f64::NAN;
    for t in audio.iter().chain(video.iter()) {
        if let (Some(tb), Some(d)) = (t.time_base, t.duration) {
            if let Some(time) = tb.calc_duration(d) {
                duration = secs(time);
                break;
            }
        }
        if let (Some(n), Some(rate)) = (t.num_frames, t.codec_params.as_ref().and_then(|p| p.audio()).and_then(|a| a.sample_rate)) {
            duration = n as f64 / rate as f64;
            break;
        }
    }
    if duration.is_nan() {
        // The container's own duration (e.g. Matroska Segment Info).
        let mi = format.media_info();
        if let (Some(tb), Some(d)) = (mi.time_base, mi.duration) {
            if let Some(time) = tb.calc_duration(d) {
                duration = secs(time);
            }
        }
    }
    // A fragmented MP4 can declare a zero duration in its empty init
    // segment. Measure the end at EOF, using audio when it owns the clock.
    if duration == 0.0 {
        duration = f64::NAN;
    }
    let infer_video_duration = decoder.is_none() && vtx.is_some() && duration.is_nan();
    let mut video_end = 0.0f64;
    // Like browsers without a codec: a resource whose tracks cannot be
    // decoded at all (e.g. an H.264-only MP4 where H.264 is unavailable)
    // fails with MEDIA_ERR_SRC_NOT_SUPPORTED, so the element tries its
    // next <source> and pages fall back instead of waiting on a picture
    // that never comes.
    if decoder.is_none() && vtx.is_none() {
        let codec = tracks.iter().filter_map(|t| t.codec_params.as_ref()?.audio()).map(crate::decode::codec_name).next().unwrap_or("none");
        let vcodec = if vcodec.is_empty() { "none" } else { vcodec.as_str() };
        shared.fail(ERR_SRC_NOT_SUPPORTED, format!("no supported audio or video track (audio codec: {codec}, video codec: {vcodec})"));
        return;
    }
    {
        let mut st = shared.status();
        st.duration = duration;
        st.has_audio = decoder.is_some();
        st.has_video = video.is_some();
        (st.video_width, st.video_height) = video_size;
        st.video_codec = vcodec.clone();
        if let Some(a) = audio.and_then(|t| t.codec_params.as_ref()?.audio()) {
            st.audio_codec = crate::decode::codec_name(a).to_string();
        }
        st.ready = 1;
        if duration.is_finite() {
            st.seekable = vec![(0.0, duration)];
        }
    }
    {
        let mut c = shared.ctl();
        c.audio_clock = decoder.is_some();
        if vtx.is_none() {
            c.file_video = FileVideo::Independent;
            shared.sink.set_playing(c.playing);
        }
    }
    let mut eof = false;
    let mut held = PausedAudio::default();
    let mut audio_end_sent = false;
    let mut video_end_sent = false;
    let mut trim_from = 0.0f64;
    let mut pushed_since_seek = false;
    let mut failures = 0;
    // The reader hit the end or was interrupted: it needs rebuilding before a seek.
    let mut dirty = false;
    // End of the last audio packet read.
    let mut last_pos = 0.0f64;
    let mut quiet = Duration::ZERO;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        // A seek during a blocking demux read must not tag the old packet
        // or end marker with the new generation.
        let (seek, gen) = {
            let mut c = shared.ctl();
            (c.seek.take(), shared.seek_gen.load(Ordering::SeqCst))
        };
        if let Some(t) = seek {
            src.clear_interrupt();
            if dirty {
                dirty = false;
                let Some(f) = reopen(shared, format, &hint) else { return };
                format = f;
            }
            let to = Time::try_from_secs_f64(t).unwrap_or(Time::ZERO);
            let webm_position = if vtx.is_some() && format.format_info().format == symphonia::core::formats::well_known::FORMAT_ID_MKV {
                crate::demux::webm::video_target(&src, video, format.media_info().time_base, to)
            } else {
                None
            };
            let mut position = webm_position.unwrap_or_else(|| file_seek_target(to, audio_id, video_id, video_tb, sample_times.as_ref()));
            if let (Some(_), Some(id), Some(tb), None) = (&vtx, video_id, video_tb, &sample_times) {
                if t > 0.0 && format.format_info().format == symphonia::core::formats::well_known::FORMAT_ID_ISOMP4 {
                    let Some((f, key, cut_short)) = fragment_key(shared, gen, format, &hint, &vcodec, t, audio_id, id, tb) else { return };
                    format = f;
                    dirty = cut_short;
                    position = key.unwrap_or(position);
                }
            }
            match format.seek(SeekMode::Accurate, position) {
                Ok(_) => {}
                Err(e) => {
                    if t > 0.0 {
                        // Unseekable: restart from the beginning.
                        let _ = format.seek(SeekMode::Coarse, SeekTo::Time { time: Time::ZERO, track_id: audio_id });
                    }
                    let _ = e;
                }
            }
            if let Some(d) = decoder.as_mut() {
                d.reset(t == 0.0);
            }
            trim_from = t;
            eof = false;
            held = PausedAudio::default();
            audio_end_sent = false;
            video_end_sent = false;
            pushed_since_seek = false;
            if decoder.is_none() {
                finish_file_input(shared, gen, false);
            }
        }
        // Drain the video decoder at EOF even if the remaining audio
        // packets have to wait for playback to resume.
        if eof && held.packets.is_empty() && !audio_end_sent {
            finish_file_input(shared, gen, true);
            audio_end_sent = true;
        }
        if eof && !video_end_sent {
            if duration.is_nan() {
                duration = if decoder.is_some() { shared.sink.queued_end().max(last_pos) } else { video_end };
                let mut st = shared.status();
                st.duration = duration;
                if duration > 0.0 {
                    st.seekable = vec![(0.0, duration)];
                }
            }
            if let Some(tx) = &vtx {
                send_video(shared, tx, VideoInput::End(gen));
            }
            video_end_sent = true;
        }
        // (Read before the status is made: the decoder can finish a seek.)
        let settled = shared.ctl().file_video != FileVideo::Waiting && src.complete();
        update_file_status(shared, &src, duration, eof);
        if decoder.is_none() && (vtx.is_none() || eof) {
            // Video only (picture not decoded): the wall clock runs.
            if shared.ctl().playing && duration.is_finite() && shared.time() >= duration {
                end_playback(shared, duration);
            }
            shared.rest(50, &mut quiet, |_| settled);
            continue;
        }
        if eof && held.packets.is_empty() {
            if shared.sink.drained() && shared.ctl().playing {
                end_playback(shared, duration);
            }
            shared.rest(30, &mut quiet, |_| settled);
            continue;
        }
        let full = pushed_since_seek && shared.sink.buffered_secs() > AHEAD;
        if full {
            let read_for_video = !eof && held.can_buffer() && {
                let c = shared.ctl();
                !c.playing && c.file_video == FileVideo::Waiting
            };
            if !read_for_video {
                shared.rest(20, &mut quiet, |_| settled);
                continue;
            }
        }
        let packet = if full { None } else { held.pop() };
        match packet.map_or_else(|| format.next_packet(), |p| Ok(Some(p))) {
            Ok(Some(p)) => {
                failures = 0;
                if Some(p.track_id) == video_id {
                    if let Some(tx) = &vtx {
                        if !crate::video::packet_fits(&vcodec, p.data.len()) {
                            shared.fail(ERR_DECODE, "video sample exceeds the decoder limit".into());
                            return;
                        }
                        let (pts, dts) = file_video_times(video_tb, sample_times.as_ref(), p.pts.get());
                        if infer_video_duration {
                            let span = video_tb.and_then(|tb| tb.calc_duration(p.dur)).map(secs).unwrap_or(0.0);
                            // B pictures can be read after a later presentation time.
                            video_end = video_end.max(pts + span);
                        }
                        let key = crate::video::is_key(&vcodec, &p.data);
                        send_video(shared, tx, VideoInput::Packet(VPacket { pts, dts, key, data: p.data.to_vec().into(), gen, config: 0, new_cfg: None }));
                    }
                    continue;
                }
                if Some(p.track_id) != audio_id {
                    continue;
                }
                let pts = time_base.and_then(|tb| tb.calc_time(p.pts)).map(secs).unwrap_or(0.0);
                let dur = time_base.and_then(|tb| tb.calc_duration(p.dur)).map(secs).unwrap_or(0.0);
                last_pos = pts + dur;
                if pts + dur < trim_from - 0.5 {
                    continue;
                }
                let Some(dec) = decoder.as_mut() else { continue };
                if full {
                    held.push(p);
                    continue;
                }
                match dec.decode_at(&p.data, pts) {
                    Ok((pts, pcm)) => {
                        push_file_pcm(shared, gen, pts, pcm, trim_from, &mut pushed_since_seek);
                    }
                    Err(_) => {
                        failures += 1;
                        if failures > 50 {
                            shared.fail(ERR_DECODE, "too many decode errors".into());
                            return;
                        }
                    }
                }
            }
            Ok(None) => {
                eof = true;
                dirty = true;
            }
            Err(symphonia::core::errors::Error::ResetRequired) => {
                if let Some(a) = audio.and_then(|t| t.codec_params.as_ref()?.audio()) {
                    decoder = Decoder::new(a).ok();
                }
            }
            Err(symphonia::core::errors::Error::IoError(e)) => {
                if shared.stop.load(Ordering::SeqCst) {
                    return;
                }
                if e.to_string() == "interrupted" {
                    src.clear_interrupt();
                    dirty = true;
                    if shared.ctl().seek.is_none() {
                        // A stale interrupt, not a seek: the MP4 reader lost its
                        // place, so start a new one and return to where we were.
                        dirty = false;
                        let Some(f) = reopen(shared, format, &hint) else { return };
                        format = f;
                        let to = Time::try_from_secs_f64(last_pos).unwrap_or(Time::ZERO);
                        let _ = format.seek(SeekMode::Accurate, SeekTo::Time { time: to, track_id: audio_id });
                    }
                    continue;
                }
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    eof = true;
                    dirty = true;
                    continue;
                }
                if let Some(err) = src.error() {
                    shared.fail(ERR_NETWORK, err);
                    return;
                }
                eof = true;
            }
            Err(e) => {
                failures += 1;
                if failures > 20 || shared.status().decoded_frames == 0 {
                    shared.fail(ERR_DECODE, e.to_string());
                    return;
                }
            }
        }
    }
}

/// A new format reader over the same source, from the start: Symphonia's MP4
/// reader loses its place in `mdat` once the track ran out or a read was
/// interrupted, and fails the next read with "no atom pending read".
fn reopen(shared: &Shared, format: Box<dyn FormatReader>, hint: &Hint) -> Option<Box<dyn FormatReader>> {
    let mut mss = format.into_inner();
    let _ = std::io::Seek::seek(&mut mss, std::io::SeekFrom::Start(0));
    match symphonia::default::get_probe().probe(hint, mss, FormatOptions::default(), MetadataOptions::default()) {
        Ok(f) => Some(f),
        Err(e) => {
            shared.fail(ERR_SRC_NOT_SUPPORTED, format!("unsupported media: {e}"));
            None
        }
    }
}

// A seek can interrupt both a blocking read and a demuxer seek. A stale
// completion must not mark the new audio queue as drained or end its seek.
fn finish_file_input(shared: &Shared, gen: u64, eof: bool) {
    let control = shared.ctl();
    if shared.seek_gen.load(Ordering::SeqCst) != gen {
        return;
    }
    if eof {
        shared.sink.set_eos(true);
    }
    shared.finish_file_seek(&control);
}

fn finish_seek(shared: &Shared) {
    let mut st = shared.status();
    st.seeking = false;
    st.seek_serial += 1;
}

fn end_playback(shared: &Shared, duration: f64) {
    let end = if duration.is_finite() { duration } else { shared.time() };
    let mut c = shared.ctl();
    if c.seek.is_some() || c.file_video == FileVideo::Waiting {
        return;
    }
    c.playing = false;
    c.wall_time = end;
    c.wall_at = Instant::now();
    shared.sink.set_playing(false);
    shared.status().ended = true;
}

fn update_file_status(shared: &Shared, src: &RangedSource, duration: f64, eof: bool) {
    let buffered_audio = shared.sink.buffered_secs();
    let complete = src.complete();
    let total = src.total();
    let has_audio = shared.status().has_audio;
    let mut st = shared.status();
    st.idle = complete;
    if let Some(e) = src.error() {
        if st.error.is_none() && st.decoded_frames == 0 {
            st.error = Some((ERR_NETWORK, e));
        }
    }
    // Byte ranges → time ranges (proportional estimate).
    if let (Some(total), true) = (total, duration.is_finite()) {
        if total > 0 {
            let r: Vec<(f64, f64)> = src.buffered_bytes().iter().map(|&(s, e)| (s as f64 / total as f64 * duration, e as f64 / total as f64 * duration)).collect();
            st.buffered = crate::mse::merge(r, 0.0);
        }
    }
    // A paused video can leave the file reader blocked on a full packet
    // channel. Preserve the readiness the decoder will expose when it
    // completes the seek, even if the reader cannot update it again.
    st.ready = if st.seeking && !st.has_video {
        1
    } else if !has_audio {
        4
    } else if eof || complete && buffered_audio > 0.2 || buffered_audio >= 1.0 {
        4
    } else if buffered_audio > 0.25 {
        3
    } else if st.decoded_frames > 0 {
        2
    } else {
        1
    };
}

// ------------------------------------------------------------------ MSE

fn run_mse(shared: &Arc<Shared>, mse: MseHandle) {
    let mut video_started = false;
    let mut decoder: Option<(u64, String, Decoder)> = None;
    // Next media time to decode from.
    let mut cursor = 0.0f64;
    let mut pushed_since_seek = false;
    let mut ended_reported = false;
    let mut last_wall = Instant::now();
    let mut quiet = Duration::ZERO;
    let waker: Arc<dyn Fn() + Send + Sync> = {
        let shared = Arc::downgrade(shared);
        Arc::new(move || {
            if let Some(shared) = shared.upgrade() {
                shared.wake_after_change();
            }
        })
    };
    mse.listen(&waker);
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let seen = mse.changes();
        let seek = shared.ctl().seek.take();
        if let Some(t) = seek {
            cursor = t;
            pushed_since_seek = false;
            ended_reported = false;
            if let Some((_, _, d)) = decoder.as_mut() {
                d.reset(t == 0.0);
            }
        }
        let now = shared.time();
        // Status from the MediaSource.
        let (ready, has_audio, next_frame, ended_stream, duration) = {
            let m = mse.lock_at(now);
            let buffered = m.buffered();
            let duration = m.duration;
            let ended = m.ended;
            let all_init = m.all_init();
            let audio = m.audio_track();
            let video = m.video_track();
            let mut st = shared.status();
            st.duration = duration;
            st.buffered = buffered.clone();
            st.seekable = if duration.is_finite() { vec![(0.0, duration)] } else if let (Some(f), Some(l)) = (buffered.first(), buffered.last()) { vec![(f.0, l.1)] } else { Vec::new() };
            st.idle = ended;
            if let Some((i, j)) = audio {
                let t = &m.buffers[i].tracks[j].info;
                st.has_audio = true;
                st.audio_codec = t.codec.clone();
            }
            if let Some((i, j)) = video {
                let t = &m.buffers[i].tracks[j].info;
                st.has_video = true;
                st.video_codec = t.codec.clone();
                st.video_width = t.width;
                st.video_height = t.height;
            }
            let pos = if st.seeking { cursor } else { now };
            // A small gap before the first buffered range (a B-frame
            // composition offset of a frame or two) does not stall playback:
            // the position counts as being at the range start.
            let pos = match buffered.first() {
                Some(f) if pos < f.0 && f.0 - pos <= 0.2 => f.0,
                _ => pos,
            };
            let in_range = |a: f64, b: f64| buffered.iter().any(|r| r.0 <= a + 1e-3 && r.1 >= b - 1e-3);
            let end_ok = |x: f64| ended && duration.is_finite() && x >= duration;
            let ready = if !all_init {
                0
            } else if !in_range(pos, pos) && !(ended && buffered.last().is_some_and(|r| pos >= r.1 - 0.05)) {
                1
            } else if in_range(pos, pos + 2.0) || end_ok(pos + 2.0) || ended {
                4
            } else if in_range(pos, pos + 0.15) {
                3
            } else {
                2
            };
            st.ready = if st.seeking && ready < 2 { 1 } else { ready };
            drop(st);
            // The next audio frame at the cursor.
            let next = audio.map(|(i, j)| {
                let tb = &m.buffers[i].tracks[j];
                let idx = tb.frames.partition_point(|f| f.pts + f.dur.max(1e-4) <= cursor + 1e-6);
                (tb.info.clone(), tb.frames.get(idx).cloned())
            });
            (ready, audio.is_some(), next, ended, duration)
        };
        shared.ctl().audio_clock = has_audio && decoder.is_some();
        if !video_started {
            let decodable = {
                let m = mse.lock();
                m.video_track().map(|(i, j)| &m.buffers[i].tracks[j].info).map(|t| (t.codec.clone(), t.codec_private.clone()))
            };
            if let Some((codec, config)) = decodable {
                let started = if crate::video::can_decode_video(&codec) { spawn_video(shared, Some(mse.clone()), codec, config) } else { Err(false) };
                if let Err(none_free) = started {
                    let why = if none_free { crate::video::NONE_FREE } else { "unsupported video configuration" };
                    shared.fail(ERR_SRC_NOT_SUPPORTED, why.into());
                    return;
                }
                video_started = true;
            }
        }
        if !has_audio {
            // Video only: a wall clock that stops when data runs out.
            let dt = last_wall.elapsed().as_secs_f64();
            last_wall = Instant::now();
            let mut c = shared.ctl();
            if c.playing && ready >= 3 {
                c.wall_time = shared_clamp(c.wall_time + dt * c.rate, duration);
            }
            c.wall_at = Instant::now();
            let playing = c.playing;
            let t = c.wall_time;
            drop(c);
            if shared.status().seeking && ready >= 2 {
                finish_seek(shared);
            }
            if playing && ended_stream && duration.is_finite() && t >= duration - 1e-3 && !ended_reported {
                ended_reported = true;
                end_playback(shared, duration);
            }
            if shared.rest(15, &mut quiet, |_| mse.changes() == seen) {
                // (That time did not play.)
                last_wall = Instant::now();
            }
            continue;
        }
        last_wall = Instant::now();
        let Some((info, frame)) = next_frame else {
            shared.rest(20, &mut quiet, |_| mse.changes() == seen);
            continue;
        };
        // (Re)create the decoder for this track's configuration.
        let key = (info.id, info.codec.clone());
        if decoder.as_ref().is_none_or(|(id, c, _)| (*id, c.clone()) != key) {
            match mse_audio_params(&info).map(|p| Decoder::new(&p)) {
                Some(Ok(d)) => decoder = Some((info.id, info.codec.clone(), d)),
                _ => {
                    shared.fail(ERR_SRC_NOT_SUPPORTED, format!("unsupported audio codec {}", info.codec));
                    shared.nap(200);
                    continue;
                }
            }
            shared.ctl().audio_clock = true;
        }
        if pushed_since_seek && shared.sink.buffered_secs() > AHEAD {
            shared.rest(20, &mut quiet, |_| mse.changes() == seen);
            continue;
        }
        match frame {
            Some(f) if f.pts <= cursor + 0.1 => {
                let Some((_, _, dec)) = decoder.as_mut() else { continue };
                cursor = f.pts + f.dur.max(1e-4);
                if let Ok((pts, pcm)) = dec.decode_at(&f.data, f.pts) {
                    let from = if pushed_since_seek { 0.0 } else { shared.ctl().wall_time };
                    if push_pcm(shared, pts, pcm, from) && !pushed_since_seek {
                        pushed_since_seek = true;
                    }
                }
                if pushed_since_seek && shared.status().seeking && shared.sink.buffered_secs() > 0.1 {
                    finish_seek(shared);
                }
            }
            _ => {
                // No data at the cursor yet (or the stream ended).
                if ended_stream {
                    shared.sink.set_eos(true);
                    if shared.status().seeking {
                        finish_seek(shared);
                    }
                    if shared.sink.drained() && shared.ctl().playing && !ended_reported {
                        ended_reported = true;
                        end_playback(shared, duration);
                    }
                } else {
                    shared.sink.set_eos(false);
                }
                shared.rest(20, &mut quiet, |_| mse.changes() == seen);
            }
        }
    }
}

// ------------------------------------------------------------------ video

/// Queue a video packet for the decoder thread (blocks while its queue
/// is full, giving up on stop / seek).
fn send_video(shared: &Shared, tx: &std::sync::mpsc::SyncSender<VideoInput>, mut pkt: VideoInput) {
    // The queue is looked at with the control locked, which the decoder takes
    // after it made room: it cannot do that unseen before this sleeps.
    let mut c = shared.ctl();
    loop {
        match tx.try_send(pkt) {
            Ok(()) => {
                if c.decoder_waits {
                    shared.cv.notify_all();
                }
                return;
            }
            Err(std::sync::mpsc::TrySendError::Full(p)) => {
                if shared.stop.load(Ordering::SeqCst) || c.seek.is_some() || p.generation() != shared.seek_gen.load(Ordering::SeqCst) {
                    return;
                }
                pkt = p;
                c.reader_waits = true;
                c = shared.cv.wait(c).unwrap_or_else(|e| e.into_inner());
                c.reader_waits = false;
            }
            Err(_) => return,
        }
    }
}

/// The next packet for the decoder, or a time-out after about 10 ms, which a
/// paused player at rest extends until it is woken.
fn next_video(shared: &Shared, rx: &std::sync::mpsc::Receiver<VideoInput>, gen: u64, quiet: &mut Duration) -> Result<VideoInput, std::sync::mpsc::RecvTimeoutError> {
    use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
    let mut c = shared.ctl();
    let mut slept = false;
    loop {
        match rx.try_recv() {
            Ok(p) => {
                *quiet = Duration::ZERO;
                if c.reader_waits {
                    shared.cv.notify_all();
                }
                return Ok(p);
            }
            Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
            Err(TryRecvError::Empty) if slept => return Err(RecvTimeoutError::Timeout),
            Err(TryRecvError::Empty) => {}
        }
        slept = true;
        #[cfg(test)]
        shared.sleeps.fetch_add(1, Ordering::SeqCst);
        c.decoder_waits = true;
        let still = shared.at_rest(&c) && shared.seek_gen.load(Ordering::SeqCst) == gen;
        c = if still && *quiet >= SETTLE {
            *quiet = Duration::ZERO;
            shared.cv.wait(c).unwrap_or_else(|e| e.into_inner())
        } else {
            let step = Duration::from_millis(10);
            *quiet = if still { *quiet + step } else { Duration::ZERO };
            shared.cv.wait_timeout(c, step).unwrap_or_else(|e| e.into_inner()).0
        };
        c.decoder_waits = false;
    }
}

/// How long the decoder of a playing video can sleep with a full queue: until
/// the first picture in it is due, but not long, as the clock can be changed.
fn until_due(shared: &Shared, queue: &VecDeque<VideoFrame>) -> u64 {
    let rate = shared.ctl().rate;
    let left = queue.front().map_or(0.0, |f| (f.pts - DUE_SLACK - shared.time()) / rate * 1000.0);
    if left.is_nan() { 4 } else { left.ceil().clamp(1.0, 40.0) as u64 }
}

/// Short codec name of a Symphonia video codec id.
fn video_codec_name(c: symphonia::core::codecs::video::VideoCodecId) -> String {
    use symphonia::core::codecs::video::well_known::*;
    match c {
        c if c == CODEC_ID_AV1 => "av1".to_string(),
        c if c == CODEC_ID_VP9 => "vp9".to_string(),
        c if c == CODEC_ID_VP8 => "vp8".to_string(),
        c if c == CODEC_ID_H264 => "h264".to_string(),
        c if c == CODEC_ID_HEVC => "hevc".to_string(),
        c => format!("{c:?}"),
    }
}

/// Build on the decoder's own thread (COM and other platform decoders).
/// Wait for a positive reply before publishing metadata for a direct file.
/// Otherwise the element can commit to an unusable source and stall.
/// Err: no decoder (true: only because all are in use).
fn spawn_video(shared: &Arc<Shared>, mse: Option<MseHandle>, codec: String, config: Vec<u8>) -> Result<std::sync::mpsc::SyncSender<VideoInput>, bool> {
    let capacity = if codec == "h264" && crate::video::using_software_avc() { 8 } else { 120 };
    let (tx, rx) = std::sync::mpsc::sync_channel::<VideoInput>(capacity);
    let (ready, started) = std::sync::mpsc::sync_channel(0);
    let s2 = shared.clone();
    #[cfg(target_os = "android")]
    let owner = crate::android_avc::thread_owner();
    std::thread::Builder::new().name("rh-video".into()).spawn(move || {
        #[cfg(target_os = "android")]
        crate::android_avc::inherit(owner);
        let Some(dec) = crate::video::new_decoder(&codec, &config) else {
            let _ = ready.send(Err(crate::video::none_free()));
            return;
        };
        // (A reader that waits for room sees that the queue is gone.)
        struct Gone(Arc<Shared>);
        impl Drop for Gone {
            fn drop(&mut self) {
                self.0.wake_after_change();
            }
        }
        let _gone = Gone(s2.clone());
        let _live = crate::perf::DecoderGuard::new();
        if ready.send(Ok(())).is_ok() {
            run_video(&s2, rx, mse, dec, (codec, config));
        }
    }).map_err(|_| false)?;
    started.recv_timeout(Duration::from_secs(10)).unwrap_or(Err(false))?;
    Ok(tx)
}

mod file_av1;

/// A picture is shown this many seconds before its time at most.
const DUE_SLACK: f64 = 0.005;

fn present_due(
    shared: &Shared,
    queue: &mut VecDeque<VideoFrame>,
    gen: u64,
    skip_before: f64,
    direct: bool,
    drained: bool,
    presented: &mut bool,
) {
    // Present the latest frame that is due.
    let t = shared.time();
    let mut due: Option<VideoFrame> = None;
    // Paused with nothing on screen for this position (the first picture,
    // or a seek): show the first picture even when its presentation time
    // is a composition offset ahead of the clock, as a progressive file
    // does, instead of leaving the element blank until it plays.
    // A direct seek starts at an earlier key frame. Keep the latest
    // preroll picture hidden until another picture or EOF tells us
    // whether it covers the target. A paused seek must not round up.
    let preroll = direct && queue.front().is_some_and(|f| f.pts < skip_before);
    let waiting = preroll && queue.len() == 1 && !drained;
    // A picture with a future timestamp also releases the clock. It
    // cannot become due if the player waits for its presentation.
    if direct && !*presented && !waiting && (!queue.is_empty() || drained) {
        shared.start_file_clock(gen);
    }
    let playing = shared.ctl().playing;
    let slack = if preroll || (direct && *presented && !playing) {
        0.0
    } else if !*presented && !playing {
        0.25
    } else {
        DUE_SLACK
    };
    while !waiting && queue.front().is_some_and(|f| f.pts <= t + slack) {
        if due.as_ref().is_some_and(|f| f.pts >= skip_before || !direct) {
            shared.video.lock().unwrap_or_else(|e| e.into_inner()).dropped += 1;
            crate::perf::add(crate::perf::Counter::LateDrops, 1);
        }
        due = queue.pop_front();
    }
    if let Some(f) = due {
        let mut v = shared.video.lock().unwrap_or_else(|e| e.into_inner());
        if v.unread && v.frame.is_some() {
            crate::perf::add(crate::perf::Counter::Overwritten, 1);
        }
        if let Some(prev) = v.last_pts.filter(|p| f.pts > *p && f.pts - *p < 1.0) {
            crate::perf::add(crate::perf::Counter::PtsGaps, 1);
            crate::perf::add(crate::perf::Counter::PtsGapUs, ((f.pts - prev) * 1e6) as u64);
        }
        v.last_pts = Some(f.pts);
        v.unread = true;
        v.frame = Some(f);
        v.serial += 1;
        v.shown += 1;
        crate::perf::add(crate::perf::Counter::Shown, 1);
        v.generation = gen;
        *presented = true;
        let wake = v.wake.as_ref().and_then(Weak::upgrade);
        drop(v);
        if let Some(wake) = wake { wake(); }
    }
}

fn run_video(shared: &Shared, rx: std::sync::mpsc::Receiver<VideoInput>, mse: Option<MseHandle>, mut dec: Box<dyn crate::video::VideoDecoder>, mut built: (String, Vec<u8>)) {
    let mut decode_work = Duration::ZERO;
    let mut frame_bytes = crate::perf::FrameBytes::default();
    let mut queue: VecDeque<VideoFrame> = VecDeque::new();
    let mut gen = u64::MAX;
    let mut need_key = true;
    // The decoder's configuration, and the MSE generation it is known to match.
    let mut cur_config = u32::MAX;
    let mut skip_before = 0.0f64;
    // MSE: decode-order position in the track buffer.
    let mut next_dts: Option<f64> = None;
    let mut drained = false;
    // A picture was presented since the last flush.
    let mut presented = false;
    let mut after_seek = None;
    let direct_av1 = mse.is_none() && built.0 == "av1";
    let worker = std::cell::LazyCell::new(file_av1::Worker::new);
    let mut peak = Duration::ZERO;
    let mut prefill = false;
    let mut quiet = Duration::ZERO;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let g = shared.seek_gen.load(Ordering::SeqCst);
        if g != gen {
            gen = g;
            dec.flush();
            decode_work = Duration::ZERO;
            crate::perf::add(crate::perf::Counter::Flushed, queue.len() as u64);
            queue.clear();
            need_key = true;
            // A seek leaves its target in the wall clock.
            skip_before = if gen == 0 { 0.0 } else { shared.ctl().wall_time - 0.001 };
            next_dts = None;
            drained = false;
            presented = false;
            // An AV1 temporal unit may contain several invisible reference
            // frames. Buffer the first two pictures before starting the clock.
            prefill = direct_av1;
        }
        let playing = shared.ctl().playing;
        if prefill && (drained || queue.len() >= 2 || (!playing && !queue.is_empty())) {
            prefill = false;
        }
        if !prefill {
            present_due(shared, &mut queue, gen, skip_before, mse.is_none(), drained, &mut presented);
        }
        // Once paused, avoid decoding more pictures if one is waiting.
        // Keep any previously queued pictures for a gapless resume.
        frame_bytes.set(queue.iter().map(|f| f.rgba.len()).sum());
        let hold = if presented && !playing {
            1
        } else if direct_av1 && playing && queue.len() >= 2 && worker.is_some() {
            file_av1::lookahead(&queue, peak)
        } else {
            4
        };
        if queue.len() >= hold {
            // (What `present_due` does in a paused player it did already.)
            let ms = if playing && presented { until_due(shared, &queue) } else { 4 };
            shared.rest(ms, &mut quiet, |_| shared.seek_gen.load(Ordering::SeqCst) == gen);
            continue;
        }
        // Next coded frame.
        let mut seen = 0;
        let input = match &mse {
            None if after_seek.is_some() => after_seek.take(),
            None => match next_video(shared, &rx, gen, &mut quiet) {
                Ok(p) => Some(p),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // The file reader stops at AHEAD seconds of queued audio.
                    // If the decoder has consumed all available packets and
                    // needs more, let a leading audio track make progress.
                    if !queue.is_empty() {
                        prefill = false;
                    }
                    if !presented {
                        shared.allow_leading_audio(gen);
                    }
                    None
                }
                Err(_) => return,
            },
            Some(h) => {
                seen = h.changes();
                let m = h.lock();
                m.video_track().and_then(|(i, j)| {
                    let tb = &m.buffers[i].tracks[j];
                    let idx = match next_dts {
                        Some(d) => tb.frames.partition_point(|f| f.dts <= d + 1e-6),
                        None => {
                            // Start at the last key frame at or before the position.
                            let pos = skip_before.max(0.0) + 0.001;
                            let upto = tb.frames.partition_point(|f| f.dts <= pos);
                            (0..upto).rev().find(|&k| tb.frames[k].key).unwrap_or(upto)
                        }
                    };
                    tb.frames.get(idx).map(|f| {
                        let new_cfg = (f.config != cur_config).then(|| tb.config_of(f.config));
                        VideoInput::Packet(VPacket { pts: f.pts, dts: f.dts, key: f.key, data: f.data.clone(), gen, config: f.config, new_cfg })
                    })
                        .or_else(|| (m.ended && !drained).then_some(VideoInput::End(gen)))
                })
            }
        };
        let Some(input) = input else {
            if let Some(h) = &mse {
                shared.rest(10, &mut quiet, |_| shared.seek_gen.load(Ordering::SeqCst) == gen && h.changes() == seen);
            }
            continue;
        };
        if input.generation() != shared.seek_gen.load(Ordering::SeqCst) {
            continue;
        }
        if input.generation() != gen {
            // A seek can wake recv_timeout with the first packet of the
            // new generation. Flush before decoding it, but keep its key
            // frame. Older generations must still be discarded.
            after_seek = Some(input);
            continue;
        }
        let start = crate::video_stats::clock();
        let mut frames = match input {
            VideoInput::Packet(pkt) => {
                if mse.is_some() { next_dts = Some(pkt.dts); }
                if let Some(cfg) = pkt.new_cfg {
                    cur_config = pkt.config;
                    if cfg != built {
                        // A later init segment changed the configuration: drain
                        // the old decoder, build a new one, wait for a key frame.
                        for f in dec.end_of_stream() {
                            crate::perf::add(crate::perf::Counter::Decoded, 1);
                            if f.pts < skip_before {
                                crate::perf::add(crate::perf::Counter::SkippedBeforeSeek, 1);
                            } else {
                                let at = queue.partition_point(|q| q.pts <= f.pts);
                                queue.insert(at, f);
                            }
                        }
                        if dec.failed() {
                            shared.fail(ERR_DECODE, "failed to drain the previous video configuration".into());
                            return;
                        }
                        // (First give the old one back: there may be few.)
                        drop(dec);
                        let Some(d) = crate::video::new_decoder(&cfg.0, &cfg.1) else {
                            shared.fail(ERR_DECODE, "unsupported video configuration change".into());
                            return;
                        };
                        dec = d;
                        built = cfg;
                        need_key = true;
                    }
                }
                if need_key && !pkt.key { continue; }
                need_key = false;
                drained = false;
                // Keep paused, preroll and preload work on this thread. A
                // helper only pays off when a picture could become due.
                let offload = if direct_av1 && playing && !prefill && !queue.is_empty() { worker.as_ref() } else { None };
                let began = direct_av1.then(Instant::now);
                let decoded = if let Some(worker) = offload {
                    let Some((decoder, frames)) = worker.decode(dec, pkt.data, pkt.pts, || {
                        if queue.is_empty() || shared.stop.load(Ordering::SeqCst) || shared.seek_gen.load(Ordering::SeqCst) != gen {
                            return;
                        }
                        let n = queue.len();
                        present_due(shared, &mut queue, gen, skip_before, true, false, &mut presented);
                        if n != queue.len() {
                            frame_bytes.set(queue.iter().map(|f| f.rgba.len()).sum());
                        }
                    }) else {
                        shared.fail(ERR_DECODE, "AV1 decoder stopped".into());
                        return;
                    };
                    dec = decoder;
                    frames
                } else {
                    dec.decode(&pkt.data, pkt.pts)
                };
                if let Some(start) = began {
                    peak = peak.max(start.elapsed());
                }
                decoded
            }
            VideoInput::End(_) => {
                if drained { continue; }
                drained = true;
                dec.end_of_stream()
            }
        };
        if dec.failed() {
            shared.fail(ERR_DECODE, "video decoder rejected the stream".into());
            return;
        }
        if let Some(start) = start {
            decode_work += start.elapsed();
            // Charge buffered packets to the next output batch. Share decoder
            // work across its pictures, timing each conversion individually.
            for f in &frames {
                if let Some(timing) = &f.timing {
                    decode_work = decode_work.saturating_sub(timing.conversion());
                }
            }
            if !frames.is_empty() {
                let cost = decode_work / frames.len() as u32;
                for f in &mut frames {
                    if let Some(timing) = &mut f.timing {
                        timing.decoded(start, &built.0, f.pts, cost);
                    }
                }
                decode_work = Duration::ZERO;
            }
        }
        crate::perf::add(crate::perf::Counter::Decoded, frames.len() as u64);
        for f in frames {
            if f.pts < skip_before {
                // Pictures before a seek target are skipped, but the latest
                // of them is the one on screen at the target: keep it, so a
                // seek while paused shows the picture at the new position.
                crate::perf::add(crate::perf::Counter::SkippedBeforeSeek, 1);
                if skip_before > 0.0 && (!presented || mse.is_some()) {
                    match queue.front() {
                        Some(q) if q.pts < skip_before && q.pts >= f.pts => continue,
                        Some(q) if q.pts < skip_before => {
                            queue.pop_front();
                        }
                        _ => {}
                    }
                    queue.push_front(f);
                }
                continue;
            }
            let at = queue.partition_point(|q| q.pts <= f.pts);
            queue.insert(at, f);
        }
    }
}

fn shared_clamp(t: f64, duration: f64) -> f64 {
    if duration.is_finite() {
        t.min(duration)
    } else {
        t
    }
}

/// Codecs this build decodes (for `canPlayType` / `isTypeSupported`).
pub fn can_decode_audio(codec: &str) -> bool {
    matches!(codec, "opus" | "aac" | "mp3" | "vorbis" | "flac" | "pcm" | "alac")
}

#[cfg(test)]
mod tests;
