//! Native side of `HTMLMediaElement`, `MediaSource` and `SourceBuffer`
//! (the element state machine lives in `js/media.js`): media players and
//! MediaSource states from `rabbithole-media`, addressed by numeric ids.

use crate::env::with_env;
use crate::host::*;
use rabbithole_dom::NodeId;
use rabbithole_js::{JsResult, ObjectId, Realm, Value};
use rabbithole_media::audio::MediaReadAccess;
use rabbithole_media::mse::{MseHandle, SourceBufferState};
use rabbithole_media::player::{Player, PlayerSource, Status};
use rabbithole_media::source::{ByteFetcher, FetchStream};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Default)]
pub struct MediaState {
    players: HashMap<u32, Player>,
    sources: HashMap<u32, MseHandle>,
    next: u32,
    /// `js/media.js` callback for element mutations: (element, what).
    hook: Option<Value>,
    /// Mutations to report: (element, "src" | "source" | "inserted" | "removed").
    pending: Vec<(NodeRef, &'static str)>,
    /// Web Audio voices.
    voices: HashMap<u32, rabbithole_media::AudioSink>,
    /// One decision per player for both video pixels and Web Audio.
    access: HashMap<u32, Arc<MediaReadAccess>>,
    /// Players whose resource is not CORS-same-origin: their errors all
    /// read the same.
    opaque_errors: HashMap<u32, Arc<AtomicBool>>,
    /// The player of each video's last picture: its flag as it is now, for
    /// pictures of the same player are also shown without `mediaFrame`.
    picture_flags: HashMap<NodeId, Arc<MediaReadAccess>>,
    /// Last video frame serial painted per player.
    frame_serials: HashMap<u32, u64>,
    /// What the page asked of each player (audibility).
    flags: HashMap<u32, PlayFlags>,
}

/// Whether a player is heard: set by play/pause and volume calls.
struct PlayFlags {
    playing: bool,
    muted: bool,
    volume: f64,
}

fn is_media_tag(t: &str) -> bool {
    t == "audio" || t == "video"
}

/// An attribute changed (from `set_attribute`).
pub(crate) fn note_attribute(n: NodeRef, name: &str) {
    if name != "src" || !hooked() {
        return;
    }
    let what = with_doc(n.doc, |d| match d.element(n.node) {
        Some(e) if is_media_tag(&e.tag) => Some("src"),
        Some(e) if e.tag == "track" => Some("tracksrc"),
        _ => None,
    });
    if let Some(what) = what {
        with_media(|m| m.pending.push((n, what)));
        rabbithole_js::request_post_native();
    }
}

/// Children were inserted / removed (from `record_child_list`).
pub(crate) fn note_child_list(parent: NodeRef, added: &[NodeRef], removed: &[NodeRef]) {
    if !hooked() {
        return;
    }
    let mut found: Vec<(NodeRef, &'static str)> = Vec::new();
    with_doc(parent.doc, |d| {
        let parent_media = d.element(parent.node).is_some_and(|e| is_media_tag(&e.tag));
        for (list, what) in [(added, "inserted"), (removed, "removed")] {
            for a in list {
                if parent_media && what == "inserted" && d.element(a.node).is_some_and(|e| e.tag == "source") {
                    found.push((parent, "source"));
                }
                // <track> children of a media element (text track lists).
                if parent_media && d.element(a.node).is_some_and(|e| e.tag == "track") {
                    found.push((*a, if what == "inserted" { "trackinserted" } else { "trackremoved" }));
                }
                for x in d.descendants(a.node) {
                    if d.element(x).is_some_and(|e| is_media_tag(&e.tag)) {
                        found.push((NodeRef { doc: a.doc, node: x }, what));
                    }
                }
            }
        }
    });
    if !found.is_empty() {
        with_media(|m| m.pending.extend(found));
        rabbithole_js::request_post_native();
    }
}

fn hooked() -> bool {
    with_media(|m| m.hook.is_some())
}

/// Report recorded mutations to `js/media.js`, right after the DOM call
/// that made them (setting `src` runs the load algorithm synchronously).
pub(crate) fn run_pending(realm: &mut Realm) {
    let (hook, pending) = with_media(|m| (m.hook.clone(), std::mem::take(&mut m.pending)));
    let Some(hook) = hook else { return };
    for (n, what) in pending {
        let el = wrap(realm, n);
        call_logged(realm, &hook, Value::Undefined, &[el, Value::str(what)], "media element");
    }
}

pub(crate) fn left_alone(realm: &mut Realm, alone: bool) {
    let Some(hook) = with_media(|m| m.hook.clone()) else { return };
    call_logged(realm, &hook, Value::Undefined, &[Value::Undefined, Value::str(if alone { "alone" } else { "not alone" })], "media element");
}

fn media_set_mutation_hook(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let f = arg(args, 0);
    root_value(realm, &f);
    with_media(|m| m.hook = Some(f));
    Ok(Value::Undefined)
}

/// `mediaSetUi(el, paused, time, duration, muted, volume, bufferedEnd)`:
/// what the element's native controls show.
fn media_set_ui(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Undefined) };
    let paused = realm.to_boolean(&arg(args, 1));
    let time = num(realm, args, 2)?;
    let duration = num(realm, args, 3)?;
    let muted = realm.to_boolean(&arg(args, 4));
    let volume = num(realm, args, 5)?;
    let buffered_end = num(realm, args, 6)?;
    let blocked = realm.to_boolean(&arg(args, 7));
    let starting = realm.to_boolean(&arg(args, 8));
    let ui = rabbithole_dom::MediaUi { paused, time, duration, muted, volume, buffered_end, blocked, starting };
    let changed = with_doc(n.doc, |d| d.media_ui.insert(n.node, ui) != Some(ui));
    if changed && n.doc == 0 {
        mark_dirty();
    }
    Ok(Value::Undefined)
}

impl MediaState {
    /// The video element at `node` now shows the player `id`'s pictures.
    fn note_picture(&mut self, node: NodeId, id: u32) {
        // (Without a flag nothing is known about the player: unreadable.)
        let flag = self.access.get(&id).cloned().unwrap_or_default();
        self.picture_flags.insert(node, flag);
    }

    /// Whether the player whose picture `node` shows may be read; None when
    /// no player gave it a picture.
    fn picture_mark(&self, node: NodeId) -> Option<bool> {
        self.picture_flags.get(&node).map(|flag| flag.readable())
    }
}

/// What the player of the video element's picture says about reading it.
pub(crate) fn video_mark(node: NodeId) -> Option<bool> {
    with_media(|m| m.picture_mark(node))
}

/// `mediaForgetPicture(el)`: the element's load starts over, so its picture
/// goes, and with it what was known about whether that picture may be read.
fn media_forget_picture(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(n) = node_of(realm, &arg(args, 0)) {
        if n.doc == 0 {
            with_env(|env| env.reset_video_picture(n.node));
            with_media(|m| m.picture_flags.remove(&n.node));
        }
    }
    Ok(Value::Undefined)
}

/// `mediaFrame(id, el)`: paint the player's current video picture into
/// the element when it changed. Returns whether it did (2: the video is
/// far off screen and nothing was taken).
fn media_frame(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let Some(n) = node_of(realm, &arg(args, 1)) else { return Ok(Value::Bool(false)) };
    // Far off screen: no picture is taken (the next one is taken when the
    // video comes near); 2 tells the poll loop it need not run fast.
    if n.doc == 0 && !with_env(|env| env.video_near_viewport(n.node)) {
        return Ok(Value::Number(2.0));
    }
    let f = with_media(|m| {
        let last = m.frame_serials.get(&id).copied().unwrap_or(0);
        let p = m.players.get(&id)?;
        let f = p.video_frame(last);
        if let Some((serial, _)) = &f {
            m.frame_serials.insert(id, *serial);
        }
        f.map(|(_, frame)| (p.video_reader(), frame))
    });
    // (Follows the picture: it is set as each one is taken.)
    if f.is_some() && n.doc == 0 {
        with_media(|m| m.note_picture(n.node, id));
    }
    let Some((reader, frame)) = f else { return Ok(Value::Bool(false)) };
    use rabbithole_media::perf::{add, Counter};
    add(Counter::Handoffs, 1);
    if n.doc == 0 && !with_env(|env| env.video_layered(n.node, frame.width, frame.height, &reader)) {
        with_env(|env| {
            env.set_shared_video_image(n.node, frame.width, frame.height, frame.rgba, reader);
            if let Some(timing) = frame.timing {
                env.trace_video_frame(n.node, timing);
            }
        });
    }
    Ok(Value::Bool(true))
}

rabbithole_tls::thread_local! {
    /// The tab this thread runs is in the background (set by the embedder).
    static PAGE_HIDDEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Counters at the previous statistics line: (decoded pictures, time).
    static STATS_LAST: std::cell::Cell<Option<(u64, std::time::Instant, u64)>> = const { std::cell::Cell::new(None) };
}

rabbithole_tls::thread_local! {
    /// Video may start without a tap on this page (the site is on the
    /// autoplay allow list).
    static AUTOPLAY_ALLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The embedder tells the script thread whether the current page may
/// autoplay video. Blocked is the default: a video starts only after the
/// user taps it (or the page, inside the tap's transient activation).
pub fn set_autoplay_allowed(allowed: bool) {
    AUTOPLAY_ALLOWED.with(|a| a.set(allowed));
}

/// `mediaAutoplayAllowed()`: video may start without user activation
/// (`RH_AUTOPLAY=1`, headless runs, or an allowed site).
fn media_autoplay_allowed(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(AUTOPLAY_ALLOWED.with(|a| a.get()) || std::env::var("RH_AUTOPLAY").is_ok_and(|v| v == "1")))
}

rabbithole_tls::thread_local! {
    static STREAM_LIMIT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// For tests: as many videos can have a decoder at once.
pub fn set_video_stream_limit(limit: Option<usize>) {
    STREAM_LIMIT.set(limit);
}

/// `mediaVideoLimit()`: how many videos can have a decoder at once (0: no limit).
fn media_video_limit(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(STREAM_LIMIT.get().or_else(rabbithole_media::video::stream_limit).unwrap_or(0) as f64))
}

/// The embedder tells the script thread whether its tab is visible. Muted
/// autoplay video is not decoded while the tab is hidden.
pub fn set_page_hidden(hidden: bool) {
    PAGE_HIDDEN.with(|h| h.set(hidden));
}

/// Utime + stime ticks of the calling thread (Linux and Android; 0 elsewhere).
fn thread_cpu_ticks() -> u64 {
    let Ok(text) = std::fs::read_to_string("/proc/thread-self/stat") else { return 0 };
    let Some(rest) = text.rsplit_once(')').map(|(_, r)| r) else { return 0 };
    let f: Vec<&str> = rest.split_whitespace().collect();
    let tick = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    tick(11) + tick(12)
}

/// Is the tab in the background (`document.hidden`)?
pub(crate) fn page_hidden() -> bool {
    PAGE_HIDDEN.with(|h| h.get())
}

/// `mediaPageHidden()`: the tab is in the background.
fn media_page_hidden(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(PAGE_HIDDEN.with(|h| h.get())))
}

/// `mediaStatsOn()`: per-second statistics are wanted.
fn media_stats_on(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(rabbithole_media::perf::stats_enabled()))
}

/// `mediaStats(text)`: log the script side's counters with the pictures
/// decoded since the previous line, the live decoders and the thread's CPU.
fn media_stats(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let text = arg_str(realm, args, 0)?;
    use rabbithole_media::perf::{live_decoders, stats_log, total, Counter};
    let now = std::time::Instant::now();
    let decoded = total(Counter::Decoded);
    let ticks = thread_cpu_ticks();
    let (d_dec, secs, d_ticks) = match STATS_LAST.with(|l| l.get()) {
        Some((d, t, c)) => (decoded.saturating_sub(d), now.duration_since(t).as_secs_f64().max(1e-3), ticks.saturating_sub(c)),
        None => (0, 1.0, 0),
    };
    STATS_LAST.with(|l| l.set(Some((decoded, now, ticks))));
    stats_log(&format!("{text} | decoded {:.1}/s decoders {} queued-frames {:.1}MB thread-cpu {:.0}%", d_dec as f64 / secs, live_decoders(), rabbithole_media::perf::queued_frame_bytes() as f64 / 1048576.0, d_ticks as f64 / secs));
    Ok(Value::Undefined)
}

/// `mediaButtonHit(el, x, y)`: the play button of the blocked video `el` is
/// visible at the viewport point (`x`, `y`) (see `Env::video_button_hit`).
fn media_button_hit(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
    let (x, y) = (num(realm, args, 1)? as f32, num(realm, args, 2)? as f32);
    Ok(Value::Bool(n.doc == 0 && with_env(|env| env.video_button_hit(n.node, x, y))))
}

/// `mediaButtonDrawn(el)`: that button is in what was painted last.
fn media_button_drawn(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(n) = node_of(realm, &arg(args, 0)) else { return Ok(Value::Bool(false)) };
    Ok(Value::Bool(n.doc == 0 && with_env(|env| env.video_button_drawn(n.node))))
}

/// `mediaVideoStats(id)` -> [shown, dropped]
fn media_video_stats(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let (shown, dropped) = with_media(|m| m.players.get(&id).map(|p| p.video_stats())).unwrap_or((0, 0));
    Ok(array(realm, vec![Value::Number(shown as f64), Value::Number(dropped as f64)]))
}

/// `mediaTime(id)`: the playback position now.
fn media_time(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    Ok(with_media(|m| m.players.get(&id).map(|p| Value::Number(p.time()))).unwrap_or(Value::Null))
}

fn with_media<R>(f: impl FnOnce(&mut MediaState) -> R) -> R {
    let st = state();
    let mut st = st.borrow_mut();
    f(&mut st.media)
}

/// Range requests through the page's fetcher (cookies, headers, referer).
struct NetFetcher {
    fetcher: rabbithole_net::Fetcher,
    referer: rabbithole_net::Url,
    /// Who the document's requests are for: a `data:` one has a creator.
    client: rabbithole_net::Initiator,
    dest: rabbithole_net::Destination,
    /// The document's origin, and the element's CORS setting.
    origin: String,
    credentials: Option<bool>,
    access: Arc<MediaReadAccess>,
    /// Set when what went wrong must not be told to the document.
    opaque_error: Arc<AtomicBool>,
}

impl ByteFetcher for NetFetcher {
    fn open(&self, url: &str, start: u64) -> Result<FetchStream, String> {
        let u = rabbithole_net::Url::parse_absolute(url).ok_or("invalid URL")?;
        let mut req = rabbithole_net::Request::get(u).with_referer(self.referer.clone()).from_client(self.client.clone()).with_dest(self.dest);
        if req.url.is_http() {
            req = req.with_header("Range", &format!("bytes={start}-")).with_header("Accept", "*/*");
        }
        if let Some(credentials) = self.credentials {
            req.cors_from(credentials);
        }
        let origin = self.origin.clone();
        let is_cross = move |u: &rabbithole_net::Url| !matches!(u.scheme.as_str(), "data" | "blob") && (origin == "null" || u.origin() != origin);
        // A failed request has no URL list: note where its redirects went.
        let redirected_cross = Arc::new(AtomicBool::new(false));
        req.redirect_check = Some(rabbithole_net::fetch::RedirectCheck(Arc::new({
            let (seen, is_cross) = (redirected_cross.clone(), is_cross.clone());
            move |target| {
                if is_cross(target) {
                    seen.store(true, Ordering::Relaxed);
                }
                false
            }
        })));
        // (A refused CORS request is a network error.)
        let (resp, urls, kind) = self.fetcher.request_stream_with_tainting(&req).map_err(|e| {
            if is_cross(&req.url) || redirected_cross.load(Ordering::Relaxed) {
                // (Nothing was delivered: what the player holds stays as
                // readable as it was, and it asks again.)
                self.opaque_error.store(true, Ordering::Relaxed);
            }
            // The page reads this text; the reason goes to the log.
            eprintln!("[media] {}: {e}", req.url);
            "Failed to load media".to_string()
        })?;
        // Check before handing even the first byte to the decoder. A
        // credentialed or anonymous CORS fetch has already been checked on
        // every hop. An opaque answer never grants sample or pixel access.
        let cross_origin = is_cross(&req.url) || redirected_cross.load(Ordering::Relaxed)
            || urls.iter().chain([&resp.url]).any(&is_cross);
        use rabbithole_net::ResponseType;
        let readable = resp.status != 0 && match kind {
            ResponseType::Opaque | ResponseType::OpaqueRedirect => false,
            ResponseType::Cors => self.credentials.is_some() && req.url.is_http() && rabbithole_net::cors_enforced(),
            ResponseType::Basic | ResponseType::Default => !cross_origin,
        };
        self.access.response(readable);
        if !readable {
            self.opaque_error.store(true, Ordering::Relaxed);
        }
        if resp.status >= 400 {
            return Err(format!("HTTP {}", resp.status));
        }
        let (offset, total) = if resp.status == 206 {
            // Content-Range: bytes s-e/total
            let cr = resp.header("content-range").unwrap_or("");
            let spec = cr.trim().trim_start_matches("bytes").trim();
            let (range, total) = spec.split_once('/').unwrap_or((spec, "*"));
            let s = range.split('-').next().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(start);
            (s, total.trim().parse::<u64>().ok())
        } else {
            (0, resp.content_length)
        };
        Ok(FetchStream { total, offset, content_type: resp.content_type.clone(), reader: resp.reader })
    }
}

fn num(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<f64> {
    realm.to_number(arg(args, i))
}

fn id_arg(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<u32> {
    Ok(num(realm, args, i)? as u32)
}

/// `mediaCreate(url, msId, kind)` → player id, or a string error. `kind`
/// is the element's local name (`audio` or `video`).
fn media_create(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let url = arg_str(realm, args, 0)?;
    let video_element = arg_str(realm, args, 2)? != "audio";
    let ms = arg(args, 1);
    let crossorigin = arg(args, 3);
    let credentials = match crossorigin {
        Value::Undefined | Value::Null => None,
        value => Some(realm.to_string(value)?.to_rust_string().eq_ignore_ascii_case("use-credentials")),
    };
    let access = Arc::new(MediaReadAccess::default());
    let opaque_error = Arc::new(AtomicBool::new(false));
    let source = if !matches!(ms, Value::Undefined | Value::Null) {
        let ms = realm.to_number(ms)? as u32;
        match with_media(|m| m.sources.get(&ms).cloned()) {
            Some(h) => PlayerSource::Mse(h),
            None => return Ok(Value::str("MediaSource not found")),
        }
    } else if rabbithole_net::Url::parse_absolute(&url).is_some_and(|u| crate::csp::has_policies() && crate::csp::blocks(realm, "media-src", &u, None, None)) {
        // Content Security Policy (media-src).
        return Ok(Value::str("Refused to load media: Content Security Policy media-src"));
    } else if url.starts_with("blob:") {
        match crate::fetch::blob_url_response(&url) {
            Some(r) => PlayerSource::Bytes { data: r.body, mime: r.content_type },
            None => return Ok(Value::str("blob URL not found")),
        }
    } else {
        // A realm without a fetcher (a removed frame) must not get one that
        // ignores the page's network restrictions; `data:` needs no network.
        let fetcher = match with_env(|env| env.media_fetcher()) {
            Some(fetcher) => fetcher,
            None if url.starts_with("data:") => rabbithole_net::Fetcher::isolated(),
            None => return Ok(Value::str("media cannot be loaded in this document")),
        };
        let referer = crate::window::referrer_source(with_env(|env| env.document_url()));
        let dest = if video_element { rabbithole_net::Destination::Video } else { rabbithole_net::Destination::Audio };
        let (origin, client) = with_env(|env| (env.security_origin(), env.client()));
        PlayerSource::Url { url, fetcher: Arc::new(NetFetcher { fetcher, referer, client, dest, origin, credentials, access: access.clone(), opaque_error: opaque_error.clone() }) as Arc<dyn ByteFetcher> }
    };
    // Blob bytes and MediaSource buffers already belong to this realm.
    if !matches!(&source, PlayerSource::Url { .. }) { access.response(true); }
    let player = Player::for_element(source, video_element);
    let id = with_media(|m| {
        m.next += 1;
        m.players.insert(m.next, player);
        m.access.insert(m.next, access);
        m.opaque_errors.insert(m.next, opaque_error);
        m.next
    });
    Ok(Value::Number(id as f64))
}

fn media_destroy(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let p = with_media(|m| {
        m.frame_serials.remove(&id);
        m.flags.remove(&id);
        m.access.remove(&id);
        m.opaque_errors.remove(&id);
        m.players.remove(&id)
    });
    drop(p);
    Ok(Value::Undefined)
}

fn ranges(realm: &mut Realm, r: &[(f64, f64)]) -> Value {
    let items: Vec<Value> = r.iter().map(|&(s, e)| array(realm, vec![Value::Number(s), Value::Number(e)])).collect();
    array(realm, items)
}

/// `MediaError.message` for every failure of a resource the document may
/// not read.
const OPAQUE_MEDIA_ERROR: &str = "MEDIA_ELEMENT_ERROR: Could not load the media resource";

fn status_object(realm: &mut Realm, st: &Status, opaque_error: bool) -> Value {
    let buffered = ranges(realm, &st.buffered);
    let seekable = ranges(realm, &st.seekable);
    let error = match &st.error {
        Some((code, msg)) => array(realm, vec![Value::Number(*code as f64), Value::str(if opaque_error { OPAQUE_MEDIA_ERROR } else { msg })]),
        None => Value::Null,
    };
    object_from(
        realm,
        vec![
            ("time", Value::Number(st.time)),
            ("duration", Value::Number(st.duration)),
            ("ready", Value::Number(st.ready as f64)),
            ("hasAudio", Value::Bool(st.has_audio)),
            ("hasVideo", Value::Bool(st.has_video)),
            ("width", Value::Number(st.video_width as f64)),
            ("height", Value::Number(st.video_height as f64)),
            ("audioCodec", Value::str(&st.audio_codec)),
            ("videoCodec", Value::str(&st.video_codec)),
            ("buffered", buffered),
            ("seekable", seekable),
            ("seeking", Value::Bool(st.seeking)),
            ("ended", Value::Bool(st.ended)),
            ("idle", Value::Bool(st.idle)),
            ("error", error),
            ("seekSerial", Value::Number(st.seek_serial as f64)),
            ("decoded", Value::Number(st.decoded_frames as f64)),
        ],
    )
}

fn media_status(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let found = with_media(|m| {
        let st = m.players.get(&id)?.status();
        Some((st, m.opaque_errors.get(&id).is_some_and(|flag| flag.load(Ordering::Relaxed))))
    });
    let Some((st, opaque_error)) = found else { return Ok(Value::Null) };
    Ok(status_object(realm, &st, opaque_error))
}

fn with_player(realm: &mut Realm, args: &[Value], f: impl FnOnce(&Player, &[f64])) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let mut nums = Vec::new();
    for i in 1..args.len() {
        nums.push(realm.to_number(args[i].clone())?);
    }
    with_media(|m| {
        if let Some(p) = m.players.get(&id) {
            f(p, &nums);
        }
    });
    Ok(Value::Undefined)
}

fn media_play(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    set_flags(realm, args, |f, _| f.playing = true);
    with_player(realm, args, |p, _| p.play())
}
fn media_pause(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    set_flags(realm, args, |f, _| f.playing = false);
    with_player(realm, args, |p, _| p.pause())
}
fn set_flags(realm: &mut Realm, args: &[Value], f: impl FnOnce(&mut PlayFlags, &[f64])) {
    let Ok(id) = id_arg(realm, args, 0) else { return };
    let nums: Vec<f64> = args.iter().skip(1).map(|a| realm.to_number(a.clone()).unwrap_or(0.0)).collect();
    with_media(|m| f(m.flags.entry(id).or_insert(PlayFlags { playing: false, muted: false, volume: 1.0 }), &nums));
}
fn media_seek(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    with_player(realm, args, |p, n| p.seek(n.first().copied().unwrap_or(0.0)))
}
/// `mediaVolume(id, volume, muted)`
fn media_volume(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    set_flags(realm, args, |f, n| {
        f.volume = n.first().copied().unwrap_or(1.0);
        f.muted = n.get(1).copied().unwrap_or(0.0) != 0.0;
    });
    with_player(realm, args, |p, n| {
        p.set_volume(n.first().copied().unwrap_or(1.0));
        p.set_muted(n.get(1).copied().unwrap_or(0.0) != 0.0);
    })
}
fn media_rate(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    with_player(realm, args, |p, n| p.set_rate(n.first().copied().unwrap_or(1.0)))
}

/// `mediaCanPlayType(type)` → "", "maybe" or "probably".
fn media_can_play_type(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let t = arg_str(realm, args, 0)?;
    Ok(Value::str(can_play_type(&t)))
}

pub(crate) fn can_play_type(t: &str) -> &'static str {
    use rabbithole_media::demux::codec_from_rfc6381;
    let (base, codecs) = rabbithole_media::mse::split_mime(t);
    // Containers we demux and the audio codecs each may hold.
    let audio: &[&str] = match base.as_str() {
        "audio/mpeg" | "audio/mp3" | "audio/mpeg3" | "audio/x-mpeg" => &["mp3"],
        "audio/wav" | "audio/wave" | "audio/x-wav" | "audio/vnd.wave" => &["pcm", "1"],
        "audio/ogg" | "application/ogg" | "video/ogg" => &["vorbis", "opus", "flac"],
        "audio/opus" => &["opus"],
        "audio/flac" | "audio/x-flac" => &["flac"],
        "audio/webm" | "video/webm" | "audio/x-matroska" | "video/x-matroska" => &["vorbis", "opus"],
        "audio/mp4" | "video/mp4" | "audio/x-m4a" | "audio/m4a" | "audio/aac" | "audio/x-aac" | "video/quicktime" => &["aac", "mp3", "alac", "flac", "opus"],
        "audio/aiff" | "audio/x-aiff" => &["pcm"],
        _ => return "",
    };
    if codecs.is_empty() {
        // Types that name their codec (as Chrome answers).
        return match base.as_str() {
            "audio/mpeg" | "audio/mp3" | "audio/flac" | "audio/x-flac" | "audio/aac" | "audio/x-aac" | "audio/opus" => "probably",
            _ => "maybe",
        };
    }
    let video_ok = base.starts_with("video/");
    for c in &codecs {
        let name = codec_from_rfc6381(c);
        let name = if name.is_empty() && c == "1" { "pcm" } else { name };
        let playable_video = video_ok && rabbithole_media::video::can_decode_video(name)
            && rabbithole_media::video::accepts_codec_string(name, c);
        if !(audio.contains(&name) || playable_video) {
            return "";
        }
    }
    "probably"
}

/// `mediaSourceFamily(type)` → "h264", "free" (VP8 / VP9 / AV1, or a WebM
/// type without codecs) or "". Lets `<source>` selection prefer a playable
/// H.264 sibling over a royalty-free codec when H.264 decodes natively.
fn media_source_family(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let t = arg_str(realm, args, 0)?;
    Ok(Value::str(source_family(&t)))
}

pub(crate) fn source_family(t: &str) -> &'static str {
    use rabbithole_media::demux::codec_from_rfc6381;
    let (base, codecs) = rabbithole_media::mse::split_mime(t);
    let names: Vec<&str> = codecs.iter().map(|c| codec_from_rfc6381(c)).collect();
    if names.contains(&"h264") && !rabbithole_media::video::using_software_avc() {
        "h264"
    } else if names.iter().any(|n| matches!(*n, "vp8" | "vp9" | "av1")) || (names.is_empty() && matches!(base.as_str(), "video/webm" | "video/x-matroska")) {
        "free"
    } else {
        ""
    }
}

/// `msIsTypeSupported(type)`.
fn ms_is_type_supported(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let t = arg_str(realm, args, 0)?;
    Ok(Value::Bool(rabbithole_media::mse::is_type_supported(&t)))
}

fn ms_create(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let id = with_media(|m| {
        m.next += 1;
        m.sources.insert(m.next, MseHandle::new());
        m.next
    });
    Ok(Value::Number(id as f64))
}

fn ms_destroy(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    with_media(|m| m.sources.remove(&id));
    Ok(Value::Undefined)
}

fn ms_handle(realm: &mut Realm, args: &[Value]) -> JsResult<Option<MseHandle>> {
    let id = id_arg(realm, args, 0)?;
    Ok(with_media(|m| m.sources.get(&id).cloned()))
}

/// `msAddSourceBuffer(ms, type)` → index or null (unsupported).
fn ms_add_source_buffer(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(h) = ms_handle(realm, args)? else { return Ok(Value::Null) };
    let mime = arg_str(realm, args, 1)?;
    let Some(sb) = SourceBufferState::new(&mime) else { return Ok(Value::Null) };
    let mut m = h.lock();
    m.buffers.push(sb);
    m.version += 1;
    Ok(Value::Number((m.buffers.len() - 1) as f64))
}

fn sb_op<R>(realm: &mut Realm, args: &[Value], f: impl FnOnce(&mut SourceBufferState, &mut rabbithole_media::mse::MseInner) -> R) -> JsResult<Option<R>> {
    let Some(h) = ms_handle(realm, args)? else { return Ok(None) };
    let idx = id_arg(realm, args, 1)? as usize;
    let mut m = h.lock();
    if idx >= m.buffers.len() {
        return Ok(None);
    }
    // Take the buffer out to borrow both.
    let mut sb = std::mem::replace(&mut m.buffers[idx], SourceBufferState::new("audio/webm").expect("webm parser"));
    let r = f(&mut sb, &mut m);
    m.buffers[idx] = sb;
    m.version += 1;
    Ok(Some(r))
}

fn ms_remove_source_buffer(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    sb_op(realm, args, |sb, _| {
        sb.removed = true;
        sb.remove(f64::NEG_INFINITY, f64::INFINITY);
    })?;
    Ok(Value::Undefined)
}

/// `sbAppend(ms, idx, bytes)` → { inits: [{ duration, tracks: [...] }],
/// timestampOffset } or { error } / { quota: true }.
fn sb_append(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (bytes, _) = crate::fetch::body_bytes_from_value(realm, &arg(args, 2))?;
    let r = sb_op(realm, args, |sb, m| {
        let pos = m.position;
        if !sb.evict(bytes.len(), pos) {
            return Err(None);
        }
        sb.append(&bytes).map_err(Some)
    })?;
    match r {
        None => Ok(object_from(realm, vec![("error", Value::str("no such SourceBuffer"))])),
        Some(Err(None)) => Ok(object_from(realm, vec![("quota", Value::Bool(true))])),
        Some(Err(Some(e))) => Ok(object_from(realm, vec![("error", Value::str(&e))])),
        Some(Ok(res)) => {
            let mut inits = Vec::new();
            for (tracks, duration) in &res.inits {
                let mut tv = Vec::new();
                for t in tracks {
                    let kind = match t.kind {
                        rabbithole_media::demux::TrackKind::Audio => "audio",
                        rabbithole_media::demux::TrackKind::Video => "video",
                        _ => "other",
                    };
                    let o = object_from(
                        realm,
                        vec![
                            ("id", Value::Number(t.id as f64)),
                            ("kind", Value::str(kind)),
                            ("codec", Value::str(&t.codec)),
                            ("width", Value::Number(t.width as f64)),
                            ("height", Value::Number(t.height as f64)),
                            ("channels", Value::Number(t.channels as f64)),
                            ("sampleRate", Value::Number(t.sample_rate as f64)),
                            ("encrypted", Value::Bool(t.encrypted)),
                        ],
                    );
                    tv.push(o);
                }
                let tracks = array(realm, tv);
                inits.push(object_from(realm, vec![("tracks", tracks), ("duration", duration.map(Value::Number).unwrap_or(Value::Null))]));
            }
            let inits = array(realm, inits);
            Ok(object_from(realm, vec![("inits", inits), ("timestampOffset", Value::Number(res.timestamp_offset)), ("frames", Value::Number(res.frames as f64))]))
        }
    }
}

fn sb_remove(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let s = num(realm, args, 2)?;
    let e = num(realm, args, 3)?;
    sb_op(realm, args, |sb, _| sb.remove(s, e))?;
    Ok(Value::Undefined)
}

fn sb_abort(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    sb_op(realm, args, |sb, _| sb.reset_parser())?;
    Ok(Value::Undefined)
}

fn sb_buffered(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let r = sb_op(realm, args, |sb, _| sb.buffered())?.unwrap_or_default();
    Ok(ranges(realm, &r))
}

/// `sbSet(ms, idx, what, a, b)`: timestampOffset / mode / appendWindow.
fn sb_set(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let what = arg_str(realm, args, 2)?;
    let a = num(realm, args, 3)?;
    let b = realm.to_number(arg(args, 4)).unwrap_or(f64::NAN);
    sb_op(realm, args, |sb, _| match what.as_str() {
        "timestampOffset" => sb.set_timestamp_offset(a),
        "mode" => sb.set_mode(a != 0.0),
        "appendWindow" => sb.append_window = (a, if b.is_nan() { f64::INFINITY } else { b }),
        _ => {}
    })?;
    Ok(Value::Undefined)
}

fn sb_change_type(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let mime = arg_str(realm, args, 2)?;
    Ok(Value::Bool(sb_op(realm, args, |sb, _| sb.change_type(&mime))?.unwrap_or(false)))
}

fn sb_parsing(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(sb_op(realm, args, |sb, _| sb.parsing_media_segment())?.unwrap_or(false)))
}

/// `msSet(ms, what, value)`: duration / ended.
fn ms_set(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(h) = ms_handle(realm, args)? else { return Ok(Value::Undefined) };
    let what = arg_str(realm, args, 1)?;
    let v = num(realm, args, 2)?;
    let mut m = h.lock();
    match what.as_str() {
        "duration" => m.duration = v,
        "ended" => m.ended = v != 0.0,
        _ => {}
    }
    m.version += 1;
    Ok(Value::Undefined)
}

/// `msInfo(ms)` → { buffered, highest } (buffered ranges and the highest
/// buffered presentation end across SourceBuffers).
fn ms_info(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(h) = ms_handle(realm, args)? else { return Ok(Value::Null) };
    let (b, highest) = {
        let m = h.lock();
        let highest = m.buffers.iter().filter(|b| !b.removed).flat_map(|b| b.buffered().last().map(|r| r.1)).fold(0.0f64, f64::max);
        (m.buffered(), highest)
    };
    let br = ranges(realm, &b);
    Ok(object_from(realm, vec![("buffered", br), ("highest", Value::Number(highest))]))
}

/// `mediaAutoplayEnv()`: `RH_AUTOPLAY=1` allows unmuted autoplay without
/// user activation (headless testing).
fn media_autoplay_env(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(std::env::var("RH_AUTOPLAY").is_ok_and(|v| v == "1")))
}

/// `mediaDebug(msg)`: log when `RH_MEDIA_DEBUG` is set.
fn media_debug(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if std::env::var("RH_MEDIA_DEBUG").is_ok() {
        let s = arg_str(realm, args, 0)?;
        eprintln!("[media] {s}");
    }
    Ok(Value::Undefined)
}

/// `audioStats()` → process-wide output statistics.
fn audio_stats(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let s = rabbithole_media::audio_stats();
    Ok(object_from(
        realm,
        vec![
            ("backend", Value::str(s.backend)),
            ("rate", Value::Number(s.rate as f64)),
            ("deviceError", s.device_error.as_deref().map(Value::str).unwrap_or(Value::Null)),
            ("frames", Value::Number(s.frames as f64)),
            ("nonsilent", Value::Number(s.nonsilent_samples as f64)),
            ("peak", Value::Number(s.peak as f64)),
            ("checksum", Value::str(&format!("{:016x}", s.checksum))),
        ],
    ))
}

// ---------------------------------------------------------------- Web Audio

fn f32s(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

fn wa_element_route(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let running = realm.to_boolean(&arg(args, 1));
    let gain = num(realm, args, 2)? as f32;
    let monitor_rate = num(realm, args, 3)? as u32;
    with_media(|m| {
        if let Some(player) = m.players.get(&id) {
            let access = m.access.get(&id).cloned().unwrap_or_default();
            player.route_element_audio(access, running, gain, monitor_rate);
        }
    });
    Ok(Value::Undefined)
}

fn wa_element_spectrum(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (bytes, _) = crate::fetch::body_bytes_from_value(realm, &arg(args, 0))?;
    let bins = rabbithole_media::audio::element_spectrum(&f32s(&bytes));
    Ok(crate::fetch::make_array_buffer(realm, bins.into_iter().flat_map(f32::to_le_bytes).collect()))
}

fn wa_element_samples(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let count = num(realm, args, 1)? as usize;
    let samples = with_media(|m| m.players.get(&id)?.element_audio_samples(count));
    let Some(samples) = samples else { return Ok(Value::Null) };
    Ok(crate::fetch::make_array_buffer(realm, samples.into_iter().flat_map(f32::to_le_bytes).collect()))
}

fn wa_voice_create(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let id = with_media(|m| {
        m.next += 1;
        let sink = rabbithole_media::AudioSink::new();
        sink.flush(0.0);
        m.voices.insert(m.next, sink);
        m.next
    });
    Ok(Value::Number(id as f64))
}

/// `waVoicePush(id, Float32Array interleaved, channels, rate, pts, eos)`
fn wa_voice_push(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let (bytes, _) = crate::fetch::body_bytes_from_value(realm, &arg(args, 1))?;
    let channels = num(realm, args, 2)? as usize;
    let rate = num(realm, args, 3)? as u32;
    let pts = num(realm, args, 4)?;
    let eos = realm.to_boolean(&arg(args, 5));
    let data = f32s(&bytes);
    with_media(|m| {
        if let Some(v) = m.voices.get(&id) {
            v.push(pts, rate, channels, &data);
            v.set_eos(eos);
        }
    });
    Ok(Value::Undefined)
}

fn wa_voice_set(realm: &mut Realm, args: &[Value], f: impl FnOnce(&rabbithole_media::AudioSink, f64)) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let v = realm.to_number(arg(args, 1)).unwrap_or(0.0);
    with_media(|m| {
        if let Some(s) = m.voices.get(&id) {
            f(s, v);
        }
    });
    Ok(Value::Undefined)
}

fn wa_voice_play(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    wa_voice_set(realm, args, |s, v| s.set_playing(v != 0.0))
}
fn wa_voice_gain(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    wa_voice_set(realm, args, |s, v| s.set_volume(v as f32))
}
fn wa_voice_rate(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    wa_voice_set(realm, args, |s, v| s.set_speed(if v > 0.0 { v } else { 1.0 }))
}
fn wa_voice_destroy(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let v = with_media(|m| m.voices.remove(&id));
    drop(v);
    Ok(Value::Undefined)
}
/// `waVoiceState(id)` → { clock, buffered, drained }
fn wa_voice_state(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = id_arg(realm, args, 0)?;
    let Some((clock, buffered, drained)) = with_media(|m| m.voices.get(&id).map(|s| (s.clock(), s.buffered_secs(), s.drained()))) else { return Ok(Value::Null) };
    Ok(object_from(realm, vec![("clock", Value::Number(clock)), ("buffered", Value::Number(buffered)), ("drained", Value::Bool(drained))]))
}

/// `waDecode(arrayBuffer, rate)` → { rate, channels: [ArrayBuffer of f32] }
/// or an error string.
fn wa_decode(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (bytes, _) = crate::fetch::body_bytes_from_value(realm, &arg(args, 0))?;
    let rate = num(realm, args, 1)? as u32;
    let t = std::time::Instant::now();
    let r = rabbithole_media::oneshot::decode_all(bytes, rate);
    rabbithole_js::exclude_from_watchdog(t.elapsed());
    match r {
        Err(e) => Ok(Value::str(&e)),
        Ok(d) => {
            let mut chans = Vec::new();
            for c in d.channels {
                let mut b = Vec::with_capacity(c.len() * 4);
                for s in c {
                    b.extend_from_slice(&s.to_le_bytes());
                }
                chans.push(crate::fetch::make_array_buffer(realm, b));
            }
            let chans = array(realm, chans);
            Ok(object_from(realm, vec![("rate", Value::Number(d.rate as f64)), ("channels", chans)]))
        }
    }
}

pub(crate) fn install(realm: &mut Realm, o: ObjectId) {
    realm.define_method(o, "waElementRoute", 4, wa_element_route);
    realm.define_method(o, "waElementSamples", 2, wa_element_samples);
    realm.define_method(o, "waElementSpectrum", 1, wa_element_spectrum);
    realm.define_method(o, "waVoiceCreate", 0, wa_voice_create);
    realm.define_method(o, "waVoicePush", 6, wa_voice_push);
    realm.define_method(o, "waVoicePlay", 2, wa_voice_play);
    realm.define_method(o, "waVoiceGain", 2, wa_voice_gain);
    realm.define_method(o, "waVoiceRate", 2, wa_voice_rate);
    realm.define_method(o, "waVoiceDestroy", 1, wa_voice_destroy);
    realm.define_method(o, "waVoiceState", 1, wa_voice_state);
    realm.define_method(o, "waDecode", 2, wa_decode);
    realm.define_method(o, "mediaCreate", 2, media_create);
    realm.define_method(o, "mediaDestroy", 1, media_destroy);
    realm.define_method(o, "mediaStatus", 1, media_status);
    realm.define_method(o, "mediaTime", 1, media_time);
    realm.define_method(o, "mediaFrame", 2, media_frame);
    realm.define_method(o, "mediaForgetPicture", 1, media_forget_picture);
    realm.define_method(o, "mediaVideoStats", 1, media_video_stats);
    realm.define_method(o, "mediaSetUi", 9, media_set_ui);
    realm.define_method(o, "mediaSetMutationHook", 1, media_set_mutation_hook);
    realm.define_method(o, "mediaPlay", 1, media_play);
    realm.define_method(o, "mediaPause", 1, media_pause);
    realm.define_method(o, "mediaSeek", 2, media_seek);
    realm.define_method(o, "mediaVolume", 3, media_volume);
    realm.define_method(o, "mediaRate", 2, media_rate);
    realm.define_method(o, "mediaCanPlayType", 1, media_can_play_type);
    realm.define_method(o, "mediaSourceFamily", 1, media_source_family);
    realm.define_method(o, "mediaAutoplayEnv", 0, media_autoplay_env);
    realm.define_method(o, "mediaDebug", 1, media_debug);
    realm.define_method(o, "mediaPageHidden", 0, media_page_hidden);
    realm.define_method(o, "mediaButtonHit", 3, media_button_hit);
    realm.define_method(o, "mediaVideoLimit", 0, media_video_limit);
    realm.define_method(o, "mediaButtonDrawn", 1, media_button_drawn);
    realm.define_method(o, "mediaAutoplayAllowed", 0, media_autoplay_allowed);
    realm.define_method(o, "mediaStatsOn", 0, media_stats_on);
    realm.define_method(o, "mediaStats", 1, media_stats);
    realm.define_method(o, "audioStats", 0, audio_stats);
    realm.define_method(o, "msIsTypeSupported", 1, ms_is_type_supported);
    realm.define_method(o, "msCreate", 0, ms_create);
    realm.define_method(o, "msDestroy", 1, ms_destroy);
    realm.define_method(o, "msAddSourceBuffer", 2, ms_add_source_buffer);
    realm.define_method(o, "msRemoveSourceBuffer", 2, ms_remove_source_buffer);
    realm.define_method(o, "msSet", 3, ms_set);
    realm.define_method(o, "msInfo", 1, ms_info);
    realm.define_method(o, "sbAppend", 3, sb_append);
    realm.define_method(o, "sbRemove", 4, sb_remove);
    realm.define_method(o, "sbAbort", 2, sb_abort);
    realm.define_method(o, "sbBuffered", 2, sb_buffered);
    realm.define_method(o, "sbSet", 5, sb_set);
    realm.define_method(o, "sbChangeType", 3, sb_change_type);
    realm.define_method(o, "sbParsing", 2, sb_parsing);
}

impl HostState {
    /// Number of live media players.
    #[cfg(test)]
    pub(crate) fn media_player_count(&self) -> usize {
        self.media.players.len()
    }

    /// Throttling applies to a loaded document that is not playing media and
    /// waits for no fetch, XHR or socket.
    pub(crate) fn throttling(&self) -> bool {
        // A hidden tab keeps its timers batched while a request is out (the
        // network is polled separately); an embedded frame waits for it.
        let net_idle = self.hidden || (self.pending_fetches.is_empty() && self.pending_fetch_reads.is_empty()
            && self.pending_script_fetches.is_empty() && !self.modules.waiting());
        self.throttled && self.ready_state == "complete" && !self.media_audible() && net_idle && self.sockets_idle()
    }

    /// Intensive throttling: hidden for long enough (never for an embedded frame that is only far away).
    pub(crate) fn intensive_at(&self, now_ms: f64) -> bool {
        self.hidden && now_ms - self.hidden_since >= crate::INTENSIVE_AFTER_MS
    }

    /// Sound may be coming out: a Web Audio voice, or a playing, unmuted
    /// player with an audio track. Muted and video-only players are not
    /// heard, so they do not keep a document from being throttled.
    pub fn media_audible(&self) -> bool {
        !self.media.voices.is_empty() || self.media.players.iter().any(|(id, p)| {
            self.media.flags.get(id).is_some_and(|f| f.playing && !f.muted && f.volume > 0.0) && p.status().has_audio && p.element_audio_audible()
        })
    }

    /// [`Self::throttling`], except for a short while after a message arrived.
    pub(crate) fn throttling_at(&self, now_ms: f64) -> bool {
        self.throttling() && now_ms >= self.grace_until
    }

    /// Live media players (the event loop polls them).
    pub fn media_active(&self) -> bool {
        !self.media.players.is_empty() || !self.media.voices.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A later response of the same player (a range request redirected to
    /// another origin) can bring pictures that are shown without another
    /// `mediaFrame` (`resync_videos`): the element answers for its player
    /// as it is now.
    #[test]
    fn a_response_after_the_last_picture_makes_the_video_unreadable() {
        let flag = Arc::new(MediaReadAccess::default());
        flag.response(true);
        let node: NodeId = 7;
        let mut m = MediaState::default();
        m.access.insert(1, flag.clone());
        m.note_picture(node, 1);
        assert_eq!(m.picture_mark(node), Some(true));
        flag.response(false);
        assert_eq!(m.picture_mark(node), Some(false));
        // (The player is destroyed; its picture stays on the element.)
        m.access.remove(&1);
        assert_eq!(m.picture_mark(node), Some(false));
    }
}
