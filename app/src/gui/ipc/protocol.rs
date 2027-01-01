//! The envelope messages between the browser and a renderer process, carried
//! as [`super::transport::Channel`] messages (the channel's kind byte says
//! which direction's enum the payload is: [`KIND_TO_RENDERER`] or
//! [`KIND_TO_BROWSER`]). Every message is encoded with the wire codec, so
//! decoding bounds every length and never panics.
//!
//! A frame commit refers to a browser-issued image slot. Linux shares a
//! mapped buffer with the renderer. macOS sends bounded pixel chunks before
//! the commit and keeps all image storage in the browser.

use rabbithole_engine::net::local_network::Restrictions as NetworkRestrictions;
use rabbithole_engine::net::local_network::AddressSpace;
use rabbithole_engine::net::{Initiator, CookieContext, FetchError, Request, Response, ResponseType, Url};
use rabbithole_engine::script::{
    CacheCall, CacheReply, IdbChange, IdbChangeReply, IdbStoreUpdate, WindowInfo, WindowOpenRequest, WindowPolicy,
    IDB_SCOPE_BYTES_LIMIT, IDB_SCOPE_COUNT_LIMIT,
};

use super::wire::{Decode, Encode, Reader, WireError, Writer};
use crate::gui::content::{ContentSettings, FromContent, ToContent, ViewSize};

mod cache;
pub mod avc;
pub use avc::{AvcPicture, AvcReply, AvcRequest};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub(super) use cache::{cache_call_fits, cache_reply_fits};

/// Maximum snapshot in a stale-state reply. The encoded envelope adds the
/// ToRenderer tag, call ID, RpcReply and Result tags, IdbChangeReply tag,
/// generation, revision and byte vector length. Its size is tested below.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub const IDB_SNAPSHOT_REPLY_LIMIT: usize = super::transport::MAX_PAYLOAD - (4 + 8 + 4 + 4 + 4 + 8 + 8 + 8);

/// Channel kind byte of [`ToRenderer`] messages.
pub const KIND_TO_RENDERER: u8 = 1;
/// Channel kind byte of [`ToBrowser`] messages.
pub const KIND_TO_BROWSER: u8 = 2;

/// Browser to renderer.
#[derive(Debug)]
pub enum ToRenderer {
    /// First message: what the process needs from the browser. No paths: the
    /// renderer reads no profile file (storage and the network go through the
    /// browser).
    Hello {
        /// Newer user copies of filter lists as `(name, text)` (for cosmetic
        /// filtering in the renderer; the bundled lists are the base).
        filter_lists: Vec<(String, String)>,
        private: bool,
        /// The browser can decode H.264 for this renderer (its own platform
        /// probe, run once in the browser process). The isolated renderer
        /// answers `canPlayType` and `isTypeSupported` from it.
        #[cfg(target_os = "android")]
        avc: bool,
        /// Per-second media statistics are on (`debug.rabbithole.mediastats`,
        /// read by the browser: renderers cannot read system properties).
        #[cfg(target_os = "android")]
        media_stats: bool,
        /// WebGL may be drawn by the GPU process
        /// (`debug.rabbithole.webgl_gpu`): [`ToBrowser::GpuOpen`] may be sent.
        #[cfg(target_os = "android")]
        webgl_gpu: bool,
    },
    /// Start a content worker for a tab.
    StartTab {
        tab: u64,
        epoch: u64,
        settings: ContentSettings,
        view: ViewSize,
        system_fonts: bool,
        console_to_stderr: bool,
        /// (browsing context id, initial blank popup) when the tab has a window context.
        window: Option<(u64, bool)>,
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        site: Option<String>,
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        embedding: Option<super::embedding::Embedding>,
    },
    ToTab { tab: u64, epoch: u64, msg: ToContent },
    /// The browser dropped the frame that used this shared buffer.
    Release { tab: u64, epoch: u64, buffer: u32 },
    /// The browser holds no more of the tiles in these slots of tile buffer
    /// `buffer`: the renderer may write into them again.
    ReleaseTiles { tab: u64, epoch: u64, buffer: u32, slots: Vec<u32> },
    /// The browser could not use a tile frame's `Unchanged` entry (it does
    /// not hold that tile): the renderer sends every tile again with the next one.
    ResyncTiles { tab: u64, epoch: u64 },
    /// Answer to a [`ToBrowser::Call`].
    Reply { id: u64, payload: RpcReply },
    /// Head of the response of network stream `id` (or why it failed).
    NetHead { id: u64, result: Result<NetHeadData, FetchError> },
    /// A chunk of the body of stream `id`. At most [`NET_WINDOW`] bytes are
    /// outstanding (sent and not yet acknowledged with `NetAck`).
    NetData { id: u64, chunk: Vec<u8> },
    /// Stream `id` ended: `None` complete, else the error.
    NetEnd { id: u64, error: Option<String> },
    /// Stream `id` follows a redirect to `url`: the renderer answers with
    /// `RedirectCheckReply`.
    RedirectCheck { id: u64, url: Url },
    /// The WebSocket handshake of `id` finished.
    WsOpen { id: u64, result: Result<WsInfo, String> },
    /// Raw frame bytes the server sent on WebSocket `id` (flow control: `NetAck`).
    WsData { id: u64, bytes: Vec<u8> },
    /// WebSocket `id` closed (the server closed it or the connection failed).
    WsClose { id: u64 },
    /// The browser dropped the picture in `buffer` of video stream `stream`:
    /// the renderer may write into it again.
    VideoRelease { tab: u64, epoch: u64, stream: u32, buffer: u32 },
    /// The audio device consumed `frames` frames of the PCM sent for audio
    /// stream `stream`; `latency_s` is the device's own latency (written but
    /// not yet heard) at that moment.
    AudioCredit { stream: u32, frames: u32, latency_s: f32 },
    /// Answer to [`ToBrowser::AllocBuffer`] and [`ToBrowser::FontOpen`] `id`.
    /// A nonzero image slot carries a shared descriptor on Linux and a
    /// descriptor-free credit on macOS. A font grant carries a read-only
    /// descriptor with slot zero. Zero without a descriptor is a refusal.
    Granted { id: u64, buffer: u32 },
    /// The system font catalog, sent once right after `Hello`: the faces of
    /// the browser's scan with the index of the file each lives in. The
    /// renderer scans nothing and learns no path; it asks for a file's
    /// descriptor with [`ToBrowser::FontOpen`].
    FontCatalog { faces: Vec<FontFace> },
    /// Answer of the browser's H.264 decoder (isolated Android renderer).
    Avc(AvcReply),
    /// The performance overlay asks the process for its own memory and CPU
    /// reading (`want_memory` false: CPU time only). The renderer answers
    /// with [`ToBrowser::Stats`] from a helper thread, never a page thread.
    StatsRequest { seq: u32, want_memory: bool },
    /// The browser's cookies changed: the answers to [`RpcCall::CookieScript`]
    /// this process holds are out of date. Sent once after such an answer,
    /// and before anything the renderer could learn the change from.
    CookiesChanged,
}

/// One face of the system font catalog (see [`ToRenderer::FontCatalog`]).
#[derive(Debug, Clone, PartialEq)]
pub struct FontFace {
    /// Index of the font file in the browser's catalog.
    pub file: u32,
    /// Face index inside the file (collections).
    pub index: u32,
    pub family: String,
    pub full_name: String,
    pub weight: u16,
    pub italic: bool,
}

#[cfg(target_os = "macos")]
pub const KIND_PIXEL_CHUNK: u8 = 3;

/// Route, two u32 lengths, the wire byte-vector length, and one chunk.
#[cfg(target_os = "macos")]
pub const MAX_PIXEL_MESSAGE: usize = 8 + 8 + 1 + 4 + 4 + 4 + 4 + 8 + super::pixel_chunks::MAX_CHUNK;

#[cfg(target_os = "macos")]
pub struct PixelChunk<'a> {
    pub route: PixelRoute,
    pub total: u32,
    pub offset: u32,
    pub data: &'a [u8],
}

#[cfg(target_os = "macos")]
impl Encode for PixelChunk<'_> {
    fn encode(&self, w: &mut Writer) {
        self.route.encode(w);
        self.total.encode(w);
        self.offset.encode(w);
        w.byte_vec(self.data);
    }
}

#[cfg(target_os = "macos")]
impl<'a> PixelChunk<'a> {
    pub fn from_payload(payload: &'a [u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(payload);
        let route = PixelRoute::decode(&mut r)?;
        let total = r.u32()?;
        let offset = r.u32()?;
        let n = r.len(1)?;
        if n == 0 || n > super::pixel_chunks::MAX_CHUNK || n != r.remaining() {
            return Err(WireError::Length(n as u64));
        }
        Ok(Self { route, total, offset, data: r.take(n)? })
    }
}

/// A credit is scoped to one tab, epoch and image stream.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy)]
pub struct PixelRoute {
    pub tab: u64,
    pub epoch: u64,
    pub kind: u8,
    pub stream: u32,
    pub buffer: u32,
}

#[cfg(target_os = "macos")]
impl Encode for PixelRoute {
    fn encode(&self, w: &mut Writer) {
        self.tab.encode(w);
        self.epoch.encode(w);
        self.kind.encode(w);
        self.stream.encode(w);
        self.buffer.encode(w);
    }
}

#[cfg(target_os = "macos")]
impl Decode for PixelRoute {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self { tab: r.u64()?, epoch: r.u64()?, kind: r.u8()?, stream: r.u32()?, buffer: r.u32()? })
    }
}

/// Maximum number of frame grants the browser allows for a tab.
pub(super) const MAX_FRAME_GRANTS: usize = 4;

/// `AllocBuffer`/`FreeBuffer` kind: a frame canvas.
pub const BUFFER_FRAME: u8 = 0;
/// `AllocBuffer`/`FreeBuffer` kind: a decoded video picture.
pub const BUFFER_VIDEO: u8 = 1;
/// `AllocBuffer`/`FreeBuffer` kind: a pool of tile slots (`TILE_BYTES` each).
pub const BUFFER_TILES: u8 = 2;

/// Bytes of a stream's body the browser sends before it waits for `NetAck`s.
pub const NET_WINDOW: usize = 8 * 64 * 1024;
/// Largest body or WebSocket chunk the browser sends in one message.
pub const NET_CHUNK: usize = 64 * 1024;

/// The head of a brokered response (`BrokeredResponse` without its body).
#[derive(Debug, Clone)]
pub struct NetHeadData {
    pub url: Url,
    pub status: u16,
    pub reason: Option<String>,
    pub headers: Vec<(String, String)>,
    pub content_length: Option<u64>,
    pub kind: ResponseType,
    pub url_list: Vec<Url>,
    /// See `Response::opaque`.
    pub opaque: bool,
}

/// What a brokered WebSocket negotiated.
#[derive(Debug, Clone)]
pub struct WsInfo {
    pub protocol: String,
    pub extensions: String,
    /// `Some(server_no_context_takeover)` when permessage-deflate was negotiated.
    pub deflate: Option<bool>,
}

/// Renderer to browser.
#[derive(Debug)]
pub enum ToBrowser {
    /// Any `FromContent` except `Download` (which never crosses). `Frame`
    /// only appears here when no shared buffer was free (pixels inline).
    FromTab { tab: u64, epoch: u64, msg: FromContent },
    /// A frame whose pixels are in shared buffer `buffer` (`buffer_len`
    /// bytes). The descriptor is attached the first time a buffer id is used.
    /// `meta` is the frame without pixels (`encode_frame(.., false)`).
    Frame { tab: u64, epoch: u64, buffer: u32, buffer_len: u64, meta: Vec<u8> },
    /// A frame whose base layer is tiles. `meta` is the frame without
    /// canvas pixels (`encode_frame(.., false)`), the video info, then the
    /// tiles (`encode_tiles`): changed ones live in slots of tile buffers
    /// the browser granted this tab (`BUFFER_TILES`), the rest are colours
    /// or `Unchanged`.
    TileFrame { tab: u64, epoch: u64, meta: Vec<u8> },
    /// The pixels of a piece of what lies under a frame of another process
    /// (`UnderPiece::stamp`), sent before the first frame that names it. The
    /// browser keeps those the last frame named.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    UnderPiece { tab: u64, epoch: u64, stamp: u64, pixels: rabbithole_engine::MattePixels },
    /// The tab's document is gone: it has run what it runs on leaving.
    Unloaded { tab: u64, epoch: u64 },
    /// The tab's busy state changed: None idle, else how long ago the
    /// current task started.
    Busy { tab: u64, epoch: u64, since_ms_ago: Option<u64> },
    /// A request for the browser. `id` 0 expects no reply.
    Call { id: u64, tab: u64, epoch: u64, call: RpcCall },
    /// Download this (navigations that turned into downloads, save link as).
    Download { tab: u64, epoch: u64, request: Request },
    /// Run a request through the browser (cookies, cache, blocker, CORS, redirects).
    /// The answer is `NetHead`, `NetData`s and `NetEnd`. `has_redirect_check`:
    /// the browser asks `RedirectCheck` before each redirect hop.
    NetStart { id: u64, req: Request, cancellable: bool, has_redirect_check: bool },
    /// The renderer consumed `bytes` of the body of stream `id`.
    NetAck { id: u64, bytes: u32 },
    /// The renderer dropped or aborted stream `id`.
    NetCancel { id: u64 },
    RedirectCheckReply { id: u64, allow: bool },
    /// Open a WebSocket. The answer is `WsOpen`, then `WsData`/`WsClose` both ways.
    WsConnect { id: u64, url: Url, protocols: Vec<String>, initiator: Initiator },
    WsData { id: u64, bytes: Vec<u8> },
    WsClose { id: u64 },
    /// The sandbox the renderer entered, sent once before it starts any tab:
    /// the names of the layers that took effect. An empty list means the
    /// platform is unsupported or `RH_SANDBOX=0` was set on Linux or macOS.
    Sandbox { layers: Vec<String> },
    /// Lines of a test build's self-check, which the browser keeps only in
    /// tests (see `renderer::self_check`).
    TestReport { lines: Vec<String> },
    /// A decoded picture of video stream `stream` (RGBA, `width * height * 4`
    /// bytes at the start of shared buffer `buffer`, `buffer_len` bytes in
    /// all). The descriptor is attached the first time a buffer id is used for
    /// the stream. `seq` increases with every picture of a stream.
    VideoPicture { tab: u64, epoch: u64, stream: u32, buffer: u32, buffer_len: u64, width: u32, height: u32, seq: u64 },
    /// Interleaved f32 PCM for audio stream `stream` (opened with
    /// `RpcCall::AudioOpen`), in the device's format. At most
    /// [`AUDIO_CHUNK_SAMPLES`] samples per message.
    AudioData { stream: u32, samples: Vec<f32> },
    /// Like `NetStart`, for the top-level navigation of tab `(tab, epoch)`
    /// (never an iframe or a subresource). The browser may answer with a
    /// `NetHead` error carrying `loader::MOVED_MARKER` (it moved the
    /// navigation to another process after a cross-site redirect and told the
    /// UI) or `loader::DOWNLOAD_TAKEN_MARKER` (it took the response over as a
    /// download); both end the load without an error page. `tab` and `epoch`
    /// only select a tab of this process: what to do with the navigation is
    /// decided from what the browser itself sent that tab.
    NetStartNav { id: u64, tab: u64, epoch: u64, req: Request, cancellable: bool, has_redirect_check: bool },
    /// The tab (and epoch) the next `NetStart` or `WsConnect` with this `id`
    /// belongs to; sent just before it. The browser checks the pair against
    /// the tabs of the process and takes the page's top-level site (tracker
    /// exception) and the blocked-request counter from the tab it knows.
    /// A frame can add restrictions to that policy, never grant itself access.
    NetTab { id: u64, tab: u64, epoch: u64, restrictions: NetworkRestrictions },
    /// A document of tab `(tab, epoch)` named a host it is about to ask
    /// (`<link rel=preconnect>`). The browser applies the checks of a
    /// subresource request of that document and connects; no answer.
    Preconnect { tab: u64, epoch: u64, url: Url, initiator: Initiator, restrictions: NetworkRestrictions },
    /// Request image capacity for frames of the tab (stream 0) or for the
    /// specified video stream. The browser enforces per-process budgets.
    AllocBuffer { id: u64, tab: u64, epoch: u64, kind: u8, stream: u32, len: u64 },
    /// The renderer stopped using a buffer it was granted: the browser drops
    /// its mapping (frames still showing it keep it alive).
    FreeBuffer { tab: u64, epoch: u64, kind: u8, stream: u32, buffer: u32 },
    /// Ask for a read-only descriptor of font file `file` of the catalog the
    /// browser sent. Never a path. The answer is `Granted`.
    FontOpen { id: u64, file: u32 },
    /// Ask for a connection to the GPU process, for WebGL (Android, and only
    /// after a `Hello` that allows it; a violation otherwise). `lost`: the last
    /// one broke. The answer is `Granted` with the socket; a refusal means
    /// drawing in software.
    GpuOpen { id: u64, lost: bool },
    /// Work for an H.264 decoder the browser runs for this renderer
    /// (isolated Android renderer; a violation on other platforms).
    Avc(AvcRequest),
    /// Answer to [`ToRenderer::StatsRequest`]: `at_ms` is the renderer's
    /// `CLOCK_MONOTONIC` time of the reading, `cpu_ms` its CPU time (all
    /// threads), `memory_kb` its PSS or, when the kernel gives none, RSS
    /// (`memory_is_rss`), `read_us` what reading the memory took.
    Stats { seq: u32, at_ms: u64, cpu_ms: u64, memory_kb: Option<u64>, memory_is_rss: bool, read_us: u32 },
}

/// Most samples (all channels) of one `AudioData` message.
pub const AUDIO_CHUNK_SAMPLES: usize = 16384 * 8;
/// Seconds of PCM the browser queues per renderer at most (more is a protocol
/// violation: the renderer waits for credits).
pub const AUDIO_QUEUE_SECS: f64 = 1.0;

/// What the browser's audio device looks like to a renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioFormat {
    pub stream: u32,
    pub rate: u32,
    pub channels: u32,
    /// The backend that opened ("pulse", "coreaudio", "null"...).
    pub name: String,
    /// The device's latency right after opening (seconds).
    pub latency_s: f32,
}

/// Operations the renderer asks the browser to run.
#[derive(Debug)]
pub enum RpcCall {
    // `WindowHost`
    WindowOpen(WindowOpenRequest),
    WindowInfo { id: u64 },
    WindowNavigate { source: u64, target: u64, url: Url, replace: bool },
    WindowFocus { source: u64, target: u64 },
    WindowClose { source: u64, target: u64 },
    WindowSetName { source: u64, target: u64, name: String },
    WindowPostMessage { source: u64, target: u64, data: String, target_origin_key: Option<String> },
    WindowDisown { source: u64 },
    WindowDocumentChanged { id: u64, url: Url, origin: String, policy: WindowPolicy },
    // Registry calls of the worker
    Ready { id: u64 },
    Acknowledge { id: u64, ticket: u64 },
    PrepareBlank { id: u64, ticket: u64 },
    AllowJavascript { id: u64, ticket: u64 },
    // `CookieBroker`
    CookieRequestHeader { url: Url, ctx: CookieContext },
    CookieStoreResponse { url: Url, ctx: CookieContext, values: Vec<String> },
    CookieScript { url: Url },
    CookieStoreScript { url: Url, value: String },
    // `NetworkBroker::read_file`
    ReadFile { url: Url },
    // `StorageBroker`
    LocalLoad { origin: String },
    LocalSet { origin: String, key: String, value: Option<String> },
    LocalClear { origin: String },
    Cache { origin: String, call: CacheCall },
    IdbLoad { origin: String },
    IdbSave { origin: String, name: String, snapshot: Vec<u8> },
    IdbDelete { origin: String, name: String },
    IdbChange { origin: String, name: String, revision: u64, change: IdbChange },
    /// Open the browser's audio output for this renderer (replacing any it
    /// had). The answer is `RpcReply::Audio`.
    AudioOpen,
    /// Close audio stream `stream`.
    AudioClose { stream: u32 },
    // `sessionStorage` of the calling tab
    SessionLoad { origin: String },
    SessionSet { origin: String, key: String, value: Option<String> },
    SessionClear { origin: String },
    /// Whether an entry of `cost` units still fits the session limits.
    SessionRoom { origin: String, growth: u64 },
    /// Read only. The browser checks the tab, epoch, origin and policy.
    NetworkPermission { origin: String, space: AddressSpace },
}

/// Answers to calls that expect one.
#[derive(Debug)]
pub enum RpcReply {
    /// Refused, unknown or nothing to say.
    None,
    Bool(bool),
    Id(Option<u64>),
    Info(Option<WindowInfo>),
    Text(Option<String>),
    /// `document.cookie`, and for how many seconds none of it expires.
    Cookies { text: String, lasts: Option<u64> },
    /// A `file:` read.
    File(Result<Response, FetchError>),
    /// `localStorage` entries of an origin.
    Entries(Vec<(String, String)>),
    /// IndexedDB snapshots of an origin: `(name, bytes)`.
    Snapshots(Vec<(String, Vec<u8>)>),
    /// The result of a storage write.
    Done(Result<(), String>),
    IdbChange(Result<IdbChangeReply, (u8, String)>),
    Cache(CacheReply),
    /// The result of `AudioOpen`.
    Audio(Result<AudioFormat, String>),
    NetworkPermission(Option<bool>),
}

// ---------------------------------------------------------------- codecs

impl Encode for ToRenderer {
    fn encode(&self, w: &mut Writer) {
        match self {
            ToRenderer::Hello { filter_lists, private, #[cfg(target_os = "android")] avc, #[cfg(target_os = "android")] media_stats, #[cfg(target_os = "android")] webgl_gpu } => {
                w.tag(0);
                filter_lists.encode(w);
                private.encode(w);
                #[cfg(target_os = "android")]
                avc.encode(w);
                #[cfg(target_os = "android")]
                media_stats.encode(w);
                #[cfg(target_os = "android")]
                webgl_gpu.encode(w);
            }
            ToRenderer::StartTab { tab, epoch, settings, view, system_fonts, console_to_stderr, window,
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] site,
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] embedding,
            } => {
                w.tag(1);
                tab.encode(w);
                epoch.encode(w);
                settings.encode(w);
                view.encode(w);
                system_fonts.encode(w);
                console_to_stderr.encode(w);
                window.encode(w);
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                {
                    site.encode(w);
                    embedding.encode(w);
                }
            }
            ToRenderer::ToTab { tab, epoch, msg } => { w.tag(2); tab.encode(w); epoch.encode(w); msg.encode(w); }
            ToRenderer::Release { tab, epoch, buffer } => { w.tag(3); tab.encode(w); epoch.encode(w); buffer.encode(w); }
            ToRenderer::Reply { id, payload } => { w.tag(4); id.encode(w); payload.encode(w); }
            ToRenderer::NetHead { id, result } => { w.tag(5); id.encode(w); encode_result(result, w); }
            ToRenderer::NetData { id, chunk } => { w.tag(6); id.encode(w); w.byte_vec(chunk); }
            ToRenderer::NetEnd { id, error } => { w.tag(7); id.encode(w); error.encode(w); }
            ToRenderer::RedirectCheck { id, url } => { w.tag(8); id.encode(w); url.encode(w); }
            ToRenderer::WsOpen { id, result } => { w.tag(9); id.encode(w); encode_result(result, w); }
            ToRenderer::WsData { id, bytes } => { w.tag(10); id.encode(w); w.byte_vec(bytes); }
            ToRenderer::WsClose { id } => { w.tag(11); id.encode(w); }
            ToRenderer::VideoRelease { tab, epoch, stream, buffer } => { w.tag(12); tab.encode(w); epoch.encode(w); stream.encode(w); buffer.encode(w); }
            ToRenderer::Granted { id, buffer } => { w.tag(14); id.encode(w); buffer.encode(w); }
            ToRenderer::FontCatalog { faces } => { w.tag(15); faces.encode(w); }
            ToRenderer::Avc(reply) => { w.tag(16); reply.encode(w); }
            ToRenderer::StatsRequest { seq, want_memory } => { w.tag(17); seq.encode(w); want_memory.encode(w); }
            ToRenderer::CookiesChanged => w.tag(20),
            ToRenderer::ReleaseTiles { tab, epoch, buffer, slots } => { w.tag(18); tab.encode(w); epoch.encode(w); buffer.encode(w); slots.encode(w); }
            ToRenderer::ResyncTiles { tab, epoch } => { w.tag(19); tab.encode(w); epoch.encode(w); }
            ToRenderer::AudioCredit { stream, frames, latency_s } => { w.tag(13); stream.encode(w); frames.encode(w); latency_s.encode(w); }
        }
    }
}

impl Decode for ToRenderer {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => ToRenderer::Hello {
                filter_lists: Vec::<(String, String)>::decode(r)?,
                private: bool::decode(r)?,
                #[cfg(target_os = "android")]
                avc: bool::decode(r)?,
                #[cfg(target_os = "android")]
                media_stats: bool::decode(r)?,
                #[cfg(target_os = "android")]
                webgl_gpu: bool::decode(r)?,
            },
            1 => ToRenderer::StartTab {
                tab: u64::decode(r)?,
                epoch: u64::decode(r)?,
                settings: ContentSettings::decode(r)?,
                view: ViewSize::decode(r)?,
                system_fonts: bool::decode(r)?,
                console_to_stderr: bool::decode(r)?,
                window: Option::<(u64, bool)>::decode(r)?,
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                site: Option::<String>::decode(r)?,
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                embedding: Option::<super::embedding::Embedding>::decode(r)?,
            },
            2 => ToRenderer::ToTab { tab: u64::decode(r)?, epoch: u64::decode(r)?, msg: ToContent::decode(r)? },
            3 => ToRenderer::Release { tab: u64::decode(r)?, epoch: u64::decode(r)?, buffer: u32::decode(r)? },
            4 => ToRenderer::Reply { id: u64::decode(r)?, payload: RpcReply::decode(r)? },
            5 => ToRenderer::NetHead { id: u64::decode(r)?, result: decode_result(r)? },
            6 => ToRenderer::NetData { id: u64::decode(r)?, chunk: r.byte_vec()? },
            7 => ToRenderer::NetEnd { id: u64::decode(r)?, error: Option::<String>::decode(r)? },
            8 => ToRenderer::RedirectCheck { id: u64::decode(r)?, url: Url::decode(r)? },
            9 => ToRenderer::WsOpen { id: u64::decode(r)?, result: decode_result(r)? },
            10 => ToRenderer::WsData { id: u64::decode(r)?, bytes: r.byte_vec()? },
            11 => ToRenderer::WsClose { id: u64::decode(r)? },
            12 => ToRenderer::VideoRelease { tab: u64::decode(r)?, epoch: u64::decode(r)?, stream: u32::decode(r)?, buffer: u32::decode(r)? },
            13 => ToRenderer::AudioCredit { stream: u32::decode(r)?, frames: u32::decode(r)?, latency_s: f32::decode(r)? },
            14 => ToRenderer::Granted { id: u64::decode(r)?, buffer: u32::decode(r)? },
            15 => ToRenderer::FontCatalog { faces: Vec::<FontFace>::decode(r)? },
            16 => ToRenderer::Avc(AvcReply::decode(r)?),
            17 => ToRenderer::StatsRequest { seq: u32::decode(r)?, want_memory: bool::decode(r)? },
            20 => ToRenderer::CookiesChanged,
            18 => ToRenderer::ReleaseTiles { tab: u64::decode(r)?, epoch: u64::decode(r)?, buffer: u32::decode(r)?, slots: Vec::<u32>::decode(r)? },
            19 => ToRenderer::ResyncTiles { tab: u64::decode(r)?, epoch: u64::decode(r)? },
            t => return Err(WireError::Tag("ToRenderer", t)),
        })
    }
}

/// Write a shared frame in one pass. Its metadata includes the rasterized
/// layer bands, so reserve the length field and fill it in after encoding.
pub(super) fn write_frame_message(
    w: &mut Writer, tab: u64, epoch: u64, buffer: u32, buffer_len: u64,
    write_meta: impl FnOnce(&mut Writer),
) {
    w.tag(1);
    tab.encode(w);
    epoch.encode(w);
    buffer.encode(w);
    buffer_len.encode(w);
    write_metadata(w, write_meta);
}

/// Tile-frame metadata can also include large layer bands. Write into
/// the outgoing message and report just the metadata size for its limit.
pub(super) fn write_tile_frame_message(
    w: &mut Writer, tab: u64, epoch: u64, write_meta: impl FnOnce(&mut Writer),
) -> usize {
    w.tag(23);
    tab.encode(w);
    epoch.encode(w);
    write_metadata(w, write_meta)
}

fn write_metadata(w: &mut Writer, write_meta: impl FnOnce(&mut Writer)) -> usize {
    let offset = w.buf.len();
    w.len(0);
    let start = w.buf.len();
    write_meta(w);
    let len = w.buf.len() - start;
    w.buf[offset..start].copy_from_slice(&(len as u64).to_le_bytes());
    len
}

impl Encode for ToBrowser {
    fn encode(&self, w: &mut Writer) {
        match self {
            ToBrowser::FromTab { tab, epoch, msg } => { w.tag(0); tab.encode(w); epoch.encode(w); msg.encode(w); }
            ToBrowser::Frame { tab, epoch, buffer, buffer_len, meta } => {
                write_frame_message(w, *tab, *epoch, *buffer, *buffer_len, |w| w.bytes(meta));
            }
            ToBrowser::TileFrame { tab, epoch, meta } => {
                write_tile_frame_message(w, *tab, *epoch, |w| w.bytes(meta));
            }
            ToBrowser::Busy { tab, epoch, since_ms_ago } => { w.tag(2); tab.encode(w); epoch.encode(w); since_ms_ago.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToBrowser::UnderPiece { tab, epoch, stamp, pixels } => { w.tag(26); tab.encode(w); epoch.encode(w); stamp.encode(w); super::codec::encode_under_pixels(pixels, w); }
            ToBrowser::Unloaded { tab, epoch } => { w.tag(24); tab.encode(w); epoch.encode(w); }
            ToBrowser::Call { id, tab, epoch, call } => { w.tag(3); id.encode(w); tab.encode(w); epoch.encode(w); call.encode(w); }
            ToBrowser::Download { tab, epoch, request } => { w.tag(4); tab.encode(w); epoch.encode(w); request.encode(w); }
            ToBrowser::NetStart { id, req, cancellable, has_redirect_check } => {
                w.tag(5);
                id.encode(w);
                req.encode(w);
                // Only a brokered resource load has a lifetime independent
                // of its document. No cancellation callback crosses IPC.
                (req.keepalive || req.beacon).encode(w);
                cancellable.encode(w);
                has_redirect_check.encode(w);
            }
            ToBrowser::NetAck { id, bytes } => { w.tag(6); id.encode(w); bytes.encode(w); }
            ToBrowser::NetCancel { id } => { w.tag(7); id.encode(w); }
            ToBrowser::RedirectCheckReply { id, allow } => { w.tag(8); id.encode(w); allow.encode(w); }
            ToBrowser::WsConnect { id, url, protocols, initiator } => { w.tag(9); id.encode(w); url.encode(w); protocols.encode(w); initiator.encode(w); }
            ToBrowser::WsData { id, bytes } => { w.tag(10); id.encode(w); w.byte_vec(bytes); }
            ToBrowser::WsClose { id } => { w.tag(11); id.encode(w); }
            ToBrowser::Sandbox { layers } => { w.tag(12); layers.encode(w); }
            ToBrowser::TestReport { lines } => { w.tag(13); lines.encode(w); }
            ToBrowser::VideoPicture { tab, epoch, stream, buffer, buffer_len, width, height, seq } => {
                w.tag(14);
                tab.encode(w);
                epoch.encode(w);
                stream.encode(w);
                buffer.encode(w);
                buffer_len.encode(w);
                width.encode(w);
                height.encode(w);
                seq.encode(w);
            }
            ToBrowser::AllocBuffer { id, tab, epoch, kind, stream, len } => {
                w.tag(18);
                id.encode(w);
                tab.encode(w);
                epoch.encode(w);
                kind.encode(w);
                stream.encode(w);
                len.encode(w);
            }
            ToBrowser::FreeBuffer { tab, epoch, kind, stream, buffer } => {
                w.tag(19);
                tab.encode(w);
                epoch.encode(w);
                kind.encode(w);
                stream.encode(w);
                buffer.encode(w);
            }
            ToBrowser::FontOpen { id, file } => { w.tag(20); id.encode(w); file.encode(w); }
            ToBrowser::GpuOpen { id, lost } => { w.tag(70); id.encode(w); lost.encode(w); }
            ToBrowser::Avc(request) => { w.tag(21); request.encode(w); }
            ToBrowser::Stats { seq, at_ms, cpu_ms, memory_kb, memory_is_rss, read_us } => {
                w.tag(22); seq.encode(w); at_ms.encode(w); cpu_ms.encode(w); memory_kb.encode(w); memory_is_rss.encode(w); read_us.encode(w);
            }
            ToBrowser::AudioData { stream, samples } => {
                w.tag(15);
                stream.encode(w);
                w.len(samples.len());
                w.buf.reserve(samples.len() * 4);
                for s in samples { w.bytes(&s.to_le_bytes()); }
            }
            ToBrowser::NetStartNav { id, tab, epoch, req, cancellable, has_redirect_check } => {
                w.tag(16);
                id.encode(w);
                tab.encode(w);
                epoch.encode(w);
                req.encode(w);
                cancellable.encode(w);
                has_redirect_check.encode(w);
            }
            ToBrowser::NetTab { id, tab, epoch, restrictions } => { w.tag(17); id.encode(w); tab.encode(w); epoch.encode(w); restrictions.encode(w); }
            ToBrowser::Preconnect { tab, epoch, url, initiator, restrictions } => { w.tag(25); tab.encode(w); epoch.encode(w); url.encode(w); initiator.encode(w); restrictions.encode(w); }
        }
    }
}

impl Decode for ToBrowser {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Self::decode_message(r, true)
    }
}

impl ToBrowser {
    #[cfg(target_os = "macos")]
    pub fn from_renderer_payload(payload: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(payload);
        let message = Self::decode_message(&mut r, false)?;
        if !r.is_empty() { return Err(WireError::Invalid("trailing bytes")); }
        Ok(message)
    }

    fn decode_message(r: &mut Reader, allow_inline_frame: bool) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => ToBrowser::FromTab { tab: u64::decode(r)?, epoch: u64::decode(r)?, msg: FromContent::decode_message(r, allow_inline_frame)? },
            1 => ToBrowser::Frame { tab: u64::decode(r)?, epoch: u64::decode(r)?, buffer: u32::decode(r)?, buffer_len: u64::decode(r)?, meta: r.byte_vec()? },
            2 => ToBrowser::Busy { tab: u64::decode(r)?, epoch: u64::decode(r)?, since_ms_ago: Option::<u64>::decode(r)? },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            26 => ToBrowser::UnderPiece { tab: u64::decode(r)?, epoch: u64::decode(r)?, stamp: u64::decode(r)?, pixels: super::codec::decode_under_pixels(r)? },
            24 => ToBrowser::Unloaded { tab: u64::decode(r)?, epoch: u64::decode(r)? },
            3 => ToBrowser::Call { id: u64::decode(r)?, tab: u64::decode(r)?, epoch: u64::decode(r)?, call: RpcCall::decode(r)? },
            4 => ToBrowser::Download { tab: u64::decode(r)?, epoch: u64::decode(r)?, request: Request::decode(r)? },
            5 => {
                let id = u64::decode(r)?;
                let mut req = Request::decode(r)?;
                req.keepalive = bool::decode(r)?;
                ToBrowser::NetStart { id, req, cancellable: bool::decode(r)?, has_redirect_check: bool::decode(r)? }
            }
            6 => ToBrowser::NetAck { id: u64::decode(r)?, bytes: u32::decode(r)? },
            7 => ToBrowser::NetCancel { id: u64::decode(r)? },
            8 => ToBrowser::RedirectCheckReply { id: u64::decode(r)?, allow: bool::decode(r)? },
            9 => ToBrowser::WsConnect { id: u64::decode(r)?, url: Url::decode(r)?, protocols: Vec::<String>::decode(r)?, initiator: Initiator::decode(r)? },
            10 => ToBrowser::WsData { id: u64::decode(r)?, bytes: r.byte_vec()? },
            11 => ToBrowser::WsClose { id: u64::decode(r)? },
            12 => ToBrowser::Sandbox { layers: Vec::<String>::decode(r)? },
            13 => ToBrowser::TestReport { lines: Vec::<String>::decode(r)? },
            14 => ToBrowser::VideoPicture {
                tab: u64::decode(r)?,
                epoch: u64::decode(r)?,
                stream: u32::decode(r)?,
                buffer: u32::decode(r)?,
                buffer_len: u64::decode(r)?,
                width: u32::decode(r)?,
                height: u32::decode(r)?,
                seq: u64::decode(r)?,
            },
            15 => {
                let stream = u32::decode(r)?;
                let n = r.len(4)?;
                if n > AUDIO_CHUNK_SAMPLES { return Err(WireError::Length(n as u64)); }
                let raw = r.take(n * 4)?;
                ToBrowser::AudioData { stream, samples: raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect() }
            }
            16 => ToBrowser::NetStartNav { id: u64::decode(r)?, tab: u64::decode(r)?, epoch: u64::decode(r)?, req: Request::decode(r)?, cancellable: bool::decode(r)?, has_redirect_check: bool::decode(r)? },
            17 => ToBrowser::NetTab { id: u64::decode(r)?, tab: u64::decode(r)?, epoch: u64::decode(r)?, restrictions: NetworkRestrictions::decode(r)? },
            18 => ToBrowser::AllocBuffer { id: u64::decode(r)?, tab: u64::decode(r)?, epoch: u64::decode(r)?, kind: u8::decode(r)?, stream: u32::decode(r)?, len: u64::decode(r)? },
            19 => ToBrowser::FreeBuffer { tab: u64::decode(r)?, epoch: u64::decode(r)?, kind: u8::decode(r)?, stream: u32::decode(r)?, buffer: u32::decode(r)? },
            20 => ToBrowser::FontOpen { id: u64::decode(r)?, file: u32::decode(r)? },
            21 => ToBrowser::Avc(AvcRequest::decode(r)?),
            70 => ToBrowser::GpuOpen { id: u64::decode(r)?, lost: bool::decode(r)? },
            23 => ToBrowser::TileFrame { tab: u64::decode(r)?, epoch: u64::decode(r)?, meta: r.byte_vec()? },
            22 => ToBrowser::Stats { seq: u32::decode(r)?, at_ms: u64::decode(r)?, cpu_ms: u64::decode(r)?, memory_kb: Option::<u64>::decode(r)?, memory_is_rss: bool::decode(r)?, read_us: u32::decode(r)? },
            25 => ToBrowser::Preconnect { tab: u64::decode(r)?, epoch: u64::decode(r)?, url: Url::decode(r)?, initiator: Initiator::decode(r)?, restrictions: NetworkRestrictions::decode(r)? },
            t => return Err(WireError::Tag("ToBrowser", t)),
        })
    }
}

impl Encode for FontFace {
    fn encode(&self, w: &mut Writer) {
        self.file.encode(w);
        self.index.encode(w);
        self.family.encode(w);
        self.full_name.encode(w);
        self.weight.encode(w);
        self.italic.encode(w);
    }
}

impl Decode for FontFace {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(FontFace { file: u32::decode(r)?, index: u32::decode(r)?, family: String::decode(r)?, full_name: String::decode(r)?, weight: u16::decode(r)?, italic: bool::decode(r)? })
    }
}

impl Encode for RpcCall {
    fn encode(&self, w: &mut Writer) {
        match self {
            RpcCall::WindowOpen(request) => { w.tag(0); request.encode(w); }
            RpcCall::WindowInfo { id } => { w.tag(1); id.encode(w); }
            RpcCall::WindowNavigate { source, target, url, replace } => { w.tag(2); source.encode(w); target.encode(w); url.encode(w); replace.encode(w); }
            RpcCall::WindowFocus { source, target } => { w.tag(3); source.encode(w); target.encode(w); }
            RpcCall::WindowClose { source, target } => { w.tag(4); source.encode(w); target.encode(w); }
            RpcCall::WindowSetName { source, target, name } => { w.tag(5); source.encode(w); target.encode(w); name.encode(w); }
            RpcCall::WindowPostMessage { source, target, data, target_origin_key } => {
                w.tag(6);
                source.encode(w);
                target.encode(w);
                data.encode(w);
                target_origin_key.encode(w);
            }
            RpcCall::WindowDisown { source } => { w.tag(7); source.encode(w); }
            RpcCall::WindowDocumentChanged { id, url, origin, policy } => { w.tag(8); id.encode(w); url.encode(w); origin.encode(w); policy.encode(w); }
            RpcCall::Ready { id } => { w.tag(9); id.encode(w); }
            RpcCall::Acknowledge { id, ticket } => { w.tag(10); id.encode(w); ticket.encode(w); }
            RpcCall::PrepareBlank { id, ticket } => { w.tag(11); id.encode(w); ticket.encode(w); }
            RpcCall::AllowJavascript { id, ticket } => { w.tag(12); id.encode(w); ticket.encode(w); }
            RpcCall::CookieRequestHeader { url, ctx } => { w.tag(13); url.encode(w); ctx.encode(w); }
            RpcCall::CookieStoreResponse { url, ctx, values } => { w.tag(14); url.encode(w); ctx.encode(w); values.encode(w); }
            RpcCall::CookieScript { url } => { w.tag(15); url.encode(w); }
            RpcCall::CookieStoreScript { url, value } => { w.tag(16); url.encode(w); value.encode(w); }
            RpcCall::ReadFile { url } => { w.tag(17); url.encode(w); }
            RpcCall::LocalLoad { origin } => { w.tag(18); origin.encode(w); }
            RpcCall::LocalSet { origin, key, value } => { w.tag(19); origin.encode(w); key.encode(w); value.encode(w); }
            RpcCall::LocalClear { origin } => { w.tag(20); origin.encode(w); }
            RpcCall::IdbLoad { origin } => { w.tag(21); origin.encode(w); }
            RpcCall::IdbSave { origin, name, snapshot } => { w.tag(22); origin.encode(w); name.encode(w); w.byte_vec(snapshot); }
            RpcCall::IdbDelete { origin, name } => { w.tag(23); origin.encode(w); name.encode(w); }
            RpcCall::IdbChange { origin, name, revision, change } => {
                w.tag(26); origin.encode(w); name.encode(w); revision.encode(w); change.encode(w);
            }
            RpcCall::Cache { origin, call } => { w.tag(27); origin.encode(w); call.encode(w); }
            RpcCall::AudioOpen => w.tag(24),
            RpcCall::AudioClose { stream } => { w.tag(25); stream.encode(w); }
            RpcCall::SessionLoad { origin } => { w.tag(28); origin.encode(w); }
            RpcCall::SessionSet { origin, key, value } => { w.tag(29); origin.encode(w); key.encode(w); value.encode(w); }
            RpcCall::SessionClear { origin } => { w.tag(30); origin.encode(w); }
            RpcCall::SessionRoom { origin, growth } => { w.tag(31); origin.encode(w); growth.encode(w); }
            RpcCall::NetworkPermission { origin, space } => { w.tag(32); origin.encode(w); space.encode(w); }
        }
    }
}

impl Decode for RpcCall {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => RpcCall::WindowOpen(WindowOpenRequest::decode(r)?),
            1 => RpcCall::WindowInfo { id: u64::decode(r)? },
            2 => RpcCall::WindowNavigate { source: u64::decode(r)?, target: u64::decode(r)?, url: Url::decode(r)?, replace: bool::decode(r)? },
            3 => RpcCall::WindowFocus { source: u64::decode(r)?, target: u64::decode(r)? },
            4 => RpcCall::WindowClose { source: u64::decode(r)?, target: u64::decode(r)? },
            5 => RpcCall::WindowSetName { source: u64::decode(r)?, target: u64::decode(r)?, name: String::decode(r)? },
            6 => RpcCall::WindowPostMessage {
                source: u64::decode(r)?,
                target: u64::decode(r)?,
                data: String::decode(r)?,
                target_origin_key: Option::<String>::decode(r)?,
            },
            7 => RpcCall::WindowDisown { source: u64::decode(r)? },
            8 => RpcCall::WindowDocumentChanged { id: u64::decode(r)?, url: Url::decode(r)?, origin: String::decode(r)?, policy: WindowPolicy::decode(r)? },
            9 => RpcCall::Ready { id: u64::decode(r)? },
            10 => RpcCall::Acknowledge { id: u64::decode(r)?, ticket: u64::decode(r)? },
            11 => RpcCall::PrepareBlank { id: u64::decode(r)?, ticket: u64::decode(r)? },
            12 => RpcCall::AllowJavascript { id: u64::decode(r)?, ticket: u64::decode(r)? },
            13 => RpcCall::CookieRequestHeader { url: Url::decode(r)?, ctx: CookieContext::decode(r)? },
            14 => RpcCall::CookieStoreResponse { url: Url::decode(r)?, ctx: CookieContext::decode(r)?, values: Vec::<String>::decode(r)? },
            15 => RpcCall::CookieScript { url: Url::decode(r)? },
            16 => RpcCall::CookieStoreScript { url: Url::decode(r)?, value: String::decode(r)? },
            17 => RpcCall::ReadFile { url: Url::decode(r)? },
            18 => RpcCall::LocalLoad { origin: String::decode(r)? },
            19 => RpcCall::LocalSet { origin: String::decode(r)?, key: String::decode(r)?, value: Option::<String>::decode(r)? },
            20 => RpcCall::LocalClear { origin: String::decode(r)? },
            21 => RpcCall::IdbLoad { origin: String::decode(r)? },
            22 => RpcCall::IdbSave { origin: String::decode(r)?, name: String::decode(r)?, snapshot: r.byte_vec()? },
            23 => RpcCall::IdbDelete { origin: String::decode(r)?, name: String::decode(r)? },
            24 => RpcCall::AudioOpen,
            25 => RpcCall::AudioClose { stream: u32::decode(r)? },
            28 => RpcCall::SessionLoad { origin: String::decode(r)? },
            29 => RpcCall::SessionSet { origin: String::decode(r)?, key: String::decode(r)?, value: Option::<String>::decode(r)? },
            30 => RpcCall::SessionClear { origin: String::decode(r)? },
            31 => RpcCall::SessionRoom { origin: String::decode(r)?, growth: u64::decode(r)? },
            32 => RpcCall::NetworkPermission { origin: cache::origin(r)?, space: AddressSpace::decode(r)? },
            26 => RpcCall::IdbChange { origin: String::decode(r)?, name: String::decode(r)?,
                revision: u64::decode(r)?, change: IdbChange::decode(r)? },
            27 => RpcCall::Cache { origin: cache::origin(r)?, call: CacheCall::decode(r)? },
            t => return Err(WireError::Tag("RpcCall", t)),
        })
    }
}

impl Encode for RpcReply {
    fn encode(&self, w: &mut Writer) {
        match self {
            RpcReply::None => w.tag(0),
            RpcReply::Bool(b) => { w.tag(1); b.encode(w); }
            RpcReply::Id(id) => { w.tag(2); id.encode(w); }
            RpcReply::Info(info) => { w.tag(3); info.encode(w); }
            RpcReply::Text(text) => { w.tag(4); text.encode(w); }
            RpcReply::File(result) => { w.tag(5); encode_result(result, w); }
            RpcReply::Entries(entries) => { w.tag(6); entries.encode(w); }
            RpcReply::Snapshots(snapshots) => {
                w.tag(7);
                w.len(snapshots.len());
                for (name, bytes) in snapshots {
                    name.encode(w);
                    w.byte_vec(bytes);
                }
            }
            RpcReply::Done(result) => { w.tag(8); encode_result(result, w); }
            RpcReply::Audio(result) => { w.tag(9); encode_result(result, w); }
            RpcReply::IdbChange(result) => { w.tag(10); encode_result(result, w); }
            RpcReply::Cache(reply) => { w.tag(11); reply.encode(w); }
            RpcReply::Cookies { text, lasts } => { w.tag(12); text.encode(w); lasts.encode(w); }
            RpcReply::NetworkPermission(answer) => { w.tag(13); answer.encode(w); }
        }
    }
}

impl Decode for RpcReply {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => RpcReply::None,
            1 => RpcReply::Bool(bool::decode(r)?),
            2 => RpcReply::Id(Option::<u64>::decode(r)?),
            3 => RpcReply::Info(Option::<WindowInfo>::decode(r)?),
            4 => RpcReply::Text(Option::<String>::decode(r)?),
            5 => RpcReply::File(decode_result(r)?),
            6 => RpcReply::Entries(Vec::<(String, String)>::decode(r)?),
            7 => {
                // Each entry takes at least the two length prefixes.
                let n = r.len(16)?;
                let mut snapshots = Vec::with_capacity(n.min(64));
                for _ in 0..n {
                    snapshots.push((String::decode(r)?, r.byte_vec()?));
                }
                RpcReply::Snapshots(snapshots)
            }
            8 => RpcReply::Done(decode_result(r)?),
            9 => RpcReply::Audio(decode_result(r)?),
            10 => RpcReply::IdbChange(decode_result(r)?),
            11 => RpcReply::Cache(CacheReply::decode(r)?),
            12 => RpcReply::Cookies { text: String::decode(r)?, lasts: Option::<u64>::decode(r)? },
            13 => RpcReply::NetworkPermission(Option::<bool>::decode(r)?),
            t => return Err(WireError::Tag("RpcReply", t)),
        })
    }
}

impl Encode for IdbStoreUpdate {
    fn encode(&self, w: &mut Writer) {
        match self {
            Self::Replace(value) => { w.tag(0); value.encode(w); }
            Self::Splice { start, end, value } => { w.tag(1); w.u64(*start); w.u64(*end); value.encode(w); }
        }
    }
}

impl Decode for IdbStoreUpdate {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => Self::Replace(String::decode(r)?),
            1 => Self::Splice { start: r.u64()?, end: r.u64()?, value: String::decode(r)? },
            tag => return Err(WireError::Tag("IdbStoreUpdate", tag)),
        })
    }
}

impl Encode for IdbChange {
    fn encode(&self, w: &mut Writer) {
        match self {
            Self::Check => w.tag(0),
            Self::Replace(bytes) => { w.tag(1); w.byte_vec(bytes); }
            Self::Stores(stores) => { w.tag(2); stores.encode(w); }
            Self::Delete => w.tag(3),
            Self::Queue { connection, generation, version, write, scope } => {
                w.tag(4);
                w.u64(*connection);
                w.u64(*generation);
                w.u64(*version);
                write.encode(w);
                scope.encode(w);
            }
            Self::Start { connection, ticket } => { w.tag(5); w.u64(*connection); w.u64(*ticket); }
            Self::Finish { connection, ticket } => { w.tag(6); w.u64(*connection); w.u64(*ticket); }
            Self::Commit { connection, ticket, stores } => {
                w.tag(7);
                w.u64(*connection);
                w.u64(*ticket);
                stores.encode(w);
            }
        }
    }
}

// Check the aggregate name budget before allocating each string. A scope entry
// contains a name length alone at minimum. A store update also requires a tag
// and at least one value length.
fn idb_entries<T>(
    r: &mut Reader,
    min_size: usize,
    mut entry: impl FnMut(String, &mut Reader) -> Result<T, WireError>,
) -> Result<Vec<T>, WireError> {
    let count = r.len(min_size)?;
    if count > IDB_SCOPE_COUNT_LIMIT {
        return Err(WireError::Length(count as u64));
    }
    let mut budget = IDB_SCOPE_BYTES_LIMIT;
    let mut entries = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let n = r.len(1)?;
        budget = budget.checked_sub(n).ok_or(WireError::Length(n as u64))?;
        let name = std::str::from_utf8(r.take(n)?).map_err(|_| WireError::Invalid("utf-8"))?;
        entries.push(entry(name.to_owned(), r)?);
    }
    Ok(entries)
}

fn idb_updates(r: &mut Reader) -> Result<Vec<(String, IdbStoreUpdate)>, WireError> {
    idb_entries(r, 20, |name, r| Ok((name, IdbStoreUpdate::decode(r)?)))
}

impl Decode for IdbChange {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => Self::Check,
            1 => Self::Replace(r.byte_vec()?),
            2 => Self::Stores(idb_updates(r)?),
            3 => Self::Delete,
            4 => Self::Queue {
                connection: r.u64()?,
                generation: r.u64()?,
                version: r.u64()?,
                write: bool::decode(r)?,
                scope: idb_entries(r, 8, |name, _| Ok(name))?,
            },
            5 => Self::Start { connection: r.u64()?, ticket: r.u64()? },
            6 => Self::Finish { connection: r.u64()?, ticket: r.u64()? },
            7 => Self::Commit { connection: r.u64()?, ticket: r.u64()?, stores: idb_updates(r)? },
            tag => return Err(WireError::Tag("IdbChange", tag)),
        })
    }
}

impl Encode for IdbChangeReply {
    fn encode(&self, w: &mut Writer) {
        match self {
            Self::Ticket { ticket, started } => { w.tag(2); w.u64(*ticket); started.encode(w); }
            Self::Applied { generation, revision } => { w.tag(0); w.u64(*generation); w.u64(*revision); }
            Self::Stale { generation, revision, snapshot } => {
                w.tag(1); w.u64(*generation); w.u64(*revision); w.byte_vec(snapshot);
            }
        }
    }
}

impl Decode for IdbChangeReply {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => Self::Applied { generation: r.u64()?, revision: r.u64()? },
            1 => Self::Stale { generation: r.u64()?, revision: r.u64()?, snapshot: r.byte_vec()? },
            2 => Self::Ticket { ticket: r.u64()?, started: bool::decode(r)? },
            tag => return Err(WireError::Tag("IdbChangeReply", tag)),
        })
    }
}

fn encode_result<T: Encode, E: Encode>(result: &Result<T, E>, w: &mut Writer) {
    match result {
        Ok(v) => { w.tag(0); v.encode(w); }
        Err(e) => { w.tag(1); e.encode(w); }
    }
}

fn decode_result<T: Decode, E: Decode>(r: &mut Reader) -> Result<Result<T, E>, WireError> {
    match r.tag()? {
        0 => Ok(Ok(T::decode(r)?)),
        1 => Ok(Err(E::decode(r)?)),
        t => Err(WireError::Tag("Result", t)),
    }
}

impl Encode for () {
    fn encode(&self, _w: &mut Writer) {}
}
impl Decode for () {
    fn decode(_r: &mut Reader) -> Result<Self, WireError> { Ok(()) }
}

impl Encode for NetHeadData {
    fn encode(&self, w: &mut Writer) {
        self.url.encode(w);
        self.status.encode(w);
        self.reason.encode(w);
        self.headers.encode(w);
        self.content_length.encode(w);
        self.kind.encode(w);
        self.url_list.encode(w);
        self.opaque.encode(w);
    }
}
impl Decode for NetHeadData {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(NetHeadData {
            url: Url::decode(r)?,
            status: u16::decode(r)?,
            reason: Option::<String>::decode(r)?,
            headers: Vec::<(String, String)>::decode(r)?,
            content_length: Option::<u64>::decode(r)?,
            kind: ResponseType::decode(r)?,
            url_list: Vec::<Url>::decode(r)?,
            opaque: bool::decode(r)?,
        })
    }
}

impl Encode for AudioFormat {
    fn encode(&self, w: &mut Writer) { self.stream.encode(w); self.rate.encode(w); self.channels.encode(w); self.name.encode(w); self.latency_s.encode(w); }
}
impl Decode for AudioFormat {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(AudioFormat { stream: u32::decode(r)?, rate: u32::decode(r)?, channels: u32::decode(r)?, name: String::decode(r)?, latency_s: f32::decode(r)? })
    }
}

impl Encode for WsInfo {
    fn encode(&self, w: &mut Writer) { self.protocol.encode(w); self.extensions.encode(w); self.deflate.encode(w); }
}
impl Decode for WsInfo {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(WsInfo { protocol: String::decode(r)?, extensions: String::decode(r)?, deflate: Option::<bool>::decode(r)? })
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::{from_bytes, to_bytes};
    use super::*;

    fn url(s: &str) -> Url { Url::parse(s).unwrap() }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn embedded_start_carries_the_site_and_sandbox_but_keeps_parent_policy_local() {
        use super::super::embedding::Embedding;
        let payload = ToRenderer::StartTab {
            tab: 4, epoch: 9, settings: ContentSettings::new(true, true, false),
            view: ViewSize::new(200, 150, 1.0), system_fonts: false, console_to_stderr: false,
            window: None, site: Some("https://child.test".into()),
            embedding: Some(Embedding {
                name: "child".into(), partition: 3, ancestors: vec!["https://parent.test".into()],
                origin_sandboxed: false, sandbox_flags: 0,
                scripts_disabled: true, margins: Default::default(), forms_disabled: false, popups_disabled: true, frame_policy: vec!["frame-src 'self'".into()], delegation: Default::default(),
            }),
        };
        let ToRenderer::StartTab { tab: 4, epoch: 9, window: None, site, embedding: Some(embedding), .. } =
            complete_message(&payload, from_bytes) else { panic!("embedded StartTab") };
        assert_eq!(site.as_deref(), Some("https://child.test"));
        assert_eq!(embedding.partition, 3);
        assert_eq!(embedding.ancestors, ["https://parent.test"]);
        assert!(embedding.scripts_disabled && !embedding.forms_disabled && embedding.popups_disabled);
        assert!(embedding.frame_policy.is_empty());
    }

    #[test]
    fn calls_and_replies_round_trip() {
        let calls = vec![
            RpcCall::WindowOpen(WindowOpenRequest {
                source: 1,
                source_origin: "https://a.example.test".into(),
                source_url: url("https://a.example.test/x"),
                source_base_url: url("https://a.example.test/"),
                url: Some(url("https://b.example.test/")),
                name: "n".into(),
                noopener: true,
                noreferrer: false,
                activated: true,
                policy: Default::default(),
            }),
            RpcCall::WindowInfo { id: 3 },
            RpcCall::WindowNavigate { source: 1, target: 2, url: url("https://a.example.test/"), replace: true },
            RpcCall::WindowPostMessage { source: 1, target: 2, data: "{}".into(), target_origin_key: Some("k".into()) },
            RpcCall::WindowDocumentChanged { id: 1, url: url("about:blank"), origin: "null".into(), policy: WindowPolicy { csp: vec![("img-src 'none'".into(), true)], sandboxed: true, referrer: Some(rabbithole_engine::net::ReferrerPolicy::Origin) } },
            RpcCall::PrepareBlank { id: 1, ticket: 3 },
            RpcCall::CookieRequestHeader { url: url("https://a.example.test/"), ctx: CookieContext::new(&Initiator::Browser, &url("https://a.example.test/"), true, "GET") },
            RpcCall::CookieStoreResponse { url: url("https://a.example.test/"), ctx: CookieContext::default(), values: vec!["a=b".into(), "c=d; Secure".into()] },
            RpcCall::CookieStoreScript { url: url("https://a.example.test/"), value: "x=y".into() },
        ];
        for call in calls {
            let bytes = to_bytes(&call);
            let back: RpcCall = from_bytes(&bytes).unwrap();
            assert_eq!(format!("{call:?}"), format!("{back:?}"));
            for n in 0..bytes.len() {
                assert!(from_bytes::<RpcCall>(&bytes[..n]).is_err());
            }
        }
        for reply in [RpcReply::None, RpcReply::Bool(true), RpcReply::Id(Some(9)), RpcReply::Text(Some("a=b".into())), RpcReply::Text(None), RpcReply::Cookies { text: "a=b".into(), lasts: Some(3) }, RpcReply::Cookies { text: String::new(), lasts: None }] {
            assert_eq!(format!("{:?}", from_bytes::<RpcReply>(&to_bytes(&reply)).unwrap()), format!("{reply:?}"));
        }
    }

    #[test]
    fn indexed_db_store_range_has_bounded_wire_size() {
        let origin = "http://synthetic.example.test".to_owned();
        let name = r#""synthetic""#.to_owned();
        let call_bytes = |call| to_bytes(&ToBrowser::Call { id: 1, tab: 1, epoch: 1, call }).len();
        let conditional = |change| call_bytes(RpcCall::IdbChange {
            origin: origin.clone(), name: name.clone(), revision: 1, change,
        });
        let whole = call_bytes(RpcCall::IdbSave {
            origin: origin.clone(), name: name.clone(), snapshot: vec![0; 275_919],
        });
        let edit = conditional(IdbChange::Commit {
            connection: 1,
            ticket: 2,
            stores: vec![(r#""store0""#.into(), IdbStoreUpdate::Splice {
                start: 1200, end: 2224, value: "p".repeat(1024),
            })],
        });
        let check = conditional(IdbChange::Check);
        let receipt = to_bytes(&ToRenderer::Reply { id: 1, payload: RpcReply::IdbChange(Ok(
            IdbChangeReply::Applied { generation: 1, revision: 2 },
        )) }).len();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        {
            let stale_overhead = to_bytes(&ToRenderer::Reply {
                id: 1,
                payload: RpcReply::IdbChange(Ok(IdbChangeReply::Stale {
                    generation: 1,
                    revision: 2,
                    snapshot: Vec::new(),
                })),
            }).len();
            assert_eq!(
                IDB_SNAPSHOT_REPLY_LIMIT + stale_overhead,
                super::super::transport::MAX_PAYLOAD,
            );
        }
        assert!(edit < 1_200 && check < 128 && receipt < 64);
        eprintln!("idb wire envelope bytes: whole={whole} edit={edit} check={check} receipt={receipt}");
    }

    #[test]
    fn indexed_db_transaction_messages_round_trip() {
        for started in [false, true] {
            same(&RpcReply::IdbChange(Ok(IdbChangeReply::Ticket { ticket: 73, started })));
        }
        for change in [
            IdbChange::Queue {
                connection: 5, generation: 7, version: 3, write: true, scope: vec!["a".into(), "猫".into()],
            },
            IdbChange::Start { connection: 5, ticket: 73 },
            IdbChange::Finish { connection: 5, ticket: 73 },
            IdbChange::Commit {
                connection: 5,
                ticket: 73,
                stores: vec![
                    ("a".into(), IdbStoreUpdate::Replace("x".into())),
                    ("猫".into(), IdbStoreUpdate::Splice { start: 0, end: 1, value: "b".into() }),
                ],
            },
        ] {
            same(&RpcCall::IdbChange { origin: "o".into(), name: "db".into(), revision: 12, change });
        }
    }

    #[test]
    fn indexed_db_scope_limits_apply_to_queue_and_commit() {
        let check = |scope: Vec<String>, allowed: bool| {
            let stores = scope.iter().map(|name| (name.clone(), IdbStoreUpdate::Replace(String::new()))).collect();
            for change in [
                IdbChange::Queue { connection: 1, generation: 2, version: 1, write: true, scope },
                IdbChange::Commit { connection: 1, ticket: 3, stores },
            ] {
                let result = from_bytes::<IdbChange>(&to_bytes(&change));
                if allowed {
                    assert!(result.is_ok());
                } else {
                    assert!(matches!(result, Err(WireError::Length(_))));
                }
            }
        };
        check((0..IDB_SCOPE_COUNT_LIMIT).map(|i| i.to_string()).collect(), true);
        check((0..=IDB_SCOPE_COUNT_LIMIT).map(|i| i.to_string()).collect(), false);
        check(vec!["猫".into(), "a".repeat(IDB_SCOPE_BYTES_LIMIT - 3)], true);
        check(vec!["猫".into(), "a".repeat(IDB_SCOPE_BYTES_LIMIT - 2)], false);
    }

    #[test]
    fn tile_frame_metadata_has_the_original_wire_layout_and_length() {
        let mut w = Writer::new();
        w.u8(17);
        let size = write_tile_frame_message(&mut w, 2, 3, |w| {
            w.u8(7);
            w.u32_vec(&[0x23014567, 0x89abcdef]);
        });
        assert_eq!(size, 17);
        let mut expected = Writer::new();
        expected.u8(17);
        expected.tag(23);
        expected.u64(2);
        expected.u64(3);
        let meta = vec![7, 2, 0, 0, 0, 0, 0, 0, 0, 0x67, 0x45, 0x01, 0x23, 0xef, 0xcd, 0xab, 0x89];
        expected.byte_vec(&meta);
        assert_eq!(w.buf, expected.buf);
        let ToBrowser::TileFrame { tab: 2, epoch: 3, meta: decoded } = from_bytes(&w.buf[1..]).unwrap()
            else { panic!("expected a tile frame") };
        assert_eq!(decoded, meta);
    }

    #[test]
    fn envelopes_round_trip_and_reject_unknown_tags() {
        let hello = ToRenderer::Hello { filter_lists: vec![("easylist".into(), "! Version: 1\n".into())], private: true, #[cfg(target_os = "android")] avc: true, #[cfg(target_os = "android")] media_stats: false, #[cfg(target_os = "android")] webgl_gpu: true };
        assert_eq!(format!("{:?}", from_bytes::<ToRenderer>(&to_bytes(&hello)).unwrap()), format!("{hello:?}"));
        let busy = ToBrowser::Busy { tab: 1, epoch: 2, since_ms_ago: Some(30) };
        assert_eq!(format!("{:?}", from_bytes::<ToBrowser>(&to_bytes(&busy)).unwrap()), format!("{busy:?}"));
        let mut w = Writer::new();
        w.tag(99);
        assert!(from_bytes::<ToBrowser>(&w.buf).is_err());
        assert!(from_bytes::<ToRenderer>(&w.buf).is_err());
        assert!(from_bytes::<RpcCall>(&w.buf).is_err());
    }

    #[test]
    fn unknown_stats_tags_fail_cleanly() {
        // A tag beyond the known ones is a decode error, never a panic.
        assert!(from_bytes::<ToRenderer>(&[200, 0, 0, 0, 0]).is_err());
        assert!(from_bytes::<ToBrowser>(&[200, 0, 0, 0, 0]).is_err());
        // Truncated statistics messages are refused too.
        let bytes = to_bytes(&ToBrowser::Stats { seq: 1, at_ms: 2, cpu_ms: 3, memory_kb: Some(4), memory_is_rss: false, read_us: 5 });
        for n in 0..bytes.len() {
            assert!(from_bytes::<ToBrowser>(&bytes[..n]).is_err());
        }
    }

    fn same<T: Encode + Decode + std::fmt::Debug>(v: &T) {
        assert_eq!(format!("{:?}", complete_message(v, from_bytes)), format!("{v:?}"));
    }

    fn complete_message<T: Encode + std::fmt::Debug>(
        message: &T,
        decode: impl Fn(&[u8]) -> Result<T, WireError>,
    ) -> T {
        let mut bytes = to_bytes(message);
        let decoded = decode(&bytes).unwrap();
        assert_eq!(to_bytes(&decoded), bytes);
        for n in 0..bytes.len() {
            assert!(decode(&bytes[..n]).is_err(), "{message:?} accepted a prefix of {n} bytes");
        }
        bytes.push(0);
        assert_eq!(decode(&bytes).unwrap_err(), WireError::Invalid("trailing bytes"));
        decoded
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn decode_renderer_envelope(bytes: &[u8]) -> Result<ToBrowser, WireError> {
        #[cfg(target_os = "macos")]
        return ToBrowser::from_renderer_payload(bytes);
        #[cfg(any(target_os = "linux", windows))]
        from_bytes(bytes)
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn remote_frame_snapshot_envelope_round_trips() {
        use super::super::embedding::Snapshot;
        use rabbithole_engine::gfx::Rect;
        use rabbithole_engine::net::{Body, Destination};
        use rabbithole_engine::{RemoteAnchor, RemoteFrame};
        use std::sync::Arc;

        let frame_url = url("https://child.test/form");
        let body = Body {
            content_type: "application/x-www-form-urlencoded".into(),
            data: b"item=1".to_vec(),
        };
        let navigation = RemoteFrame {
            name: String::new(),
            id: 11,
            navigation: 17,
            request: Arc::new(Request::post(frame_url.clone(), body).with_dest(Destination::IFrame)),
            placement_only: false,
            anchor: RemoteAnchor::Document,
            rect: Rect::new(-8.0, 20.0, 160.0, 120.0),
            clip: Rect::new(0.0, 20.0, 152.0, 100.0),
            interactive: true,
            warped: false,
            ancestors: vec!["https://parent.test:8443".into()],
            scripts_disabled: false,
            margins: Default::default(), forms_disabled: false,
            origin_sandboxed: false, sandbox_flags: 0, popups_disabled: false, apps_disabled: false, top_disabled: false, top_unasked: false,
            frame_policy: Vec::new(),
            containers: Vec::new(),
            fullscreen: false,
            dark: false,
        };
        let placement = RemoteFrame {
            id: 12,
            name: String::new(),
            request: Arc::new(Request::new("POST", frame_url).with_dest(Destination::IFrame)),
            placement_only: true,
            anchor: RemoteAnchor::Viewport,
            ..navigation.clone()
        };
        let envelope = ToBrowser::FromTab {
            tab: 4, epoch: 9,
            msg: FromContent::RemoteFrames(Snapshot { revision: 23, sender: Default::default(), frames: vec![navigation, placement] }),
        };
        let ToBrowser::FromTab { tab: 4, epoch: 9, msg: FromContent::RemoteFrames(snapshot) } =
            complete_message(&envelope, decode_renderer_envelope)
        else { panic!("expected a snapshot for tab 4, epoch 9") };
        assert_eq!(snapshot.revision, 23);
        let [navigation, placement] = snapshot.frames.as_slice() else { panic!("expected two frames") };
        assert_eq!((navigation.id, navigation.navigation), (11, 17));
        assert_eq!((placement.id, placement.navigation), (12, 17));
        assert!(!navigation.placement_only && placement.placement_only);
        assert_eq!(navigation.anchor, RemoteAnchor::Document);
        assert_eq!(placement.anchor, RemoteAnchor::Viewport);
        assert_eq!(navigation.request.dest, Destination::IFrame);
        assert_eq!(navigation.request.body.as_ref().unwrap().data.as_slice(), b"item=1");
        assert_eq!(placement.request.method, "POST");
        assert!(placement.request.body.is_none());
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn remote_frame_message_envelopes_round_trip() {
        use rabbithole_engine::RemoteMessage;

        let loaded = ToContent::RemoteLoaded { id: 11, navigation: 17, document: 23 };
        same(&ToRenderer::ToTab { tab: 4, epoch: 9, msg: loaded });
        for (id, navigation, target) in [(0, 0, "*"), (11, 17, "https://child.test")] {
            let message = RemoteMessage { id, navigation, data: "frame 🐈".into(), target_origin: target.into(), ..Default::default() };
            let outgoing = ToBrowser::FromTab { tab: 4, epoch: 9, msg: FromContent::RemoteMessage(message.clone()) };
            let decoded = complete_message(&outgoing, decode_renderer_envelope);
            assert_eq!(format!("{decoded:?}"), format!("{outgoing:?}"));

            let msg = ToContent::RemoteMessage { message, origin: "https://parent.test:8443".into() };
            same(&ToRenderer::ToTab { tab: 4, epoch: 9, msg });
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn remote_frame_message_envelope_rejects_inconsistent_metadata() {
        use rabbithole_engine::RemoteMessage;

        let envelope = |id, navigation| ToBrowser::FromTab {
            tab: 4, epoch: 9,
            msg: FromContent::RemoteMessage(RemoteMessage {
                id, navigation, data: "frame".into(), target_origin: "*".into(), ..Default::default()
            }),
        };
        assert_eq!(
            decode_renderer_envelope(&to_bytes(&envelope(0, 17))).unwrap_err(),
            WireError::Invalid("remote message route"),
        );

        let mut bytes = to_bytes(&envelope(11, 17));
        // The last field is targetOrigin, encoded as an eight-byte length and one byte for '*'.
        let end = bytes.len() - 1;
        for (claimed, error) in [
            (0u64, WireError::Invalid("trailing bytes")),
            (2, WireError::Length(2)),
            (u64::MAX, WireError::Length(u64::MAX)),
        ] {
            bytes[end - 8..end].copy_from_slice(&claimed.to_le_bytes());
            assert_eq!(decode_renderer_envelope(&bytes).unwrap_err(), error);
        }
    }

    #[test]
    fn network_storage_and_websocket_messages_round_trip() {
        let head = NetHeadData {
            url: url("https://a.example.test/x"),
            status: 200,
            reason: Some("OK".into()),
            headers: vec![("content-type".into(), "text/plain".into())],
            content_length: Some(5),
            kind: ResponseType::Cors,
            url_list: vec![url("https://a.example.test/"), url("https://a.example.test/x")],
            opaque: true,
        };
        for m in [
            ToRenderer::NetHead { id: 1, result: Ok(head.clone()) },
            ToRenderer::NetHead { id: 2, result: Err(FetchError::Cors("no".into())) },
            ToRenderer::NetHead { id: 2, result: Err(FetchError::Http(404)) },
            ToRenderer::NetHead { id: 2, result: Err(FetchError::Timeout) },
            ToRenderer::NetData { id: 3, chunk: vec![1, 2, 3] },
            ToRenderer::NetEnd { id: 3, error: Some("reset".into()) },
            ToRenderer::NetEnd { id: 3, error: None },
            ToRenderer::RedirectCheck { id: 4, url: url("https://b.example.test/") },
            ToRenderer::WsOpen { id: 5, result: Ok(WsInfo { protocol: "chat".into(), extensions: String::new(), deflate: Some(false) }) },
            ToRenderer::WsOpen { id: 5, result: Err("refused".into()) },
            ToRenderer::WsData { id: 5, bytes: vec![0x81, 0x00] },
            ToRenderer::WsClose { id: 5 },
            ToRenderer::Reply { id: 9, payload: RpcReply::Entries(vec![("k".into(), "v".into())]) },
            ToRenderer::Reply { id: 9, payload: RpcReply::Snapshots(vec![("db".into(), vec![1, 2]), ("db2".into(), Vec::new())]) },
            ToRenderer::Reply { id: 9, payload: RpcReply::Done(Err("full".into())) },
            ToRenderer::Reply { id: 9, payload: RpcReply::Done(Ok(())) },
            ToRenderer::Reply {
                id: 9,
                payload: RpcReply::File(Ok(Response {
                    from: None,
                    url: url("file:///tmp/a.txt"),
                    opaque: true,
                    status: 200,
                    content_type: "text/plain".into(),
                    charset: None,
                    body: b"hi".to_vec(),
                    headers: Vec::new(),
                    status_text: None,
                })),
            },
            ToRenderer::Reply { id: 9, payload: RpcReply::File(Err(FetchError::Io("x".into()))) },
        ] {
            same(&m);
        }
        // What crosses the wire names its client; an unset one arrives as opaque.
        let req = Request::get(url("https://a.example.test/")).with_header("x", "y").from_client(Default::default());
        for m in [
            ToBrowser::NetStart { id: 1, req, cancellable: true, has_redirect_check: true },
            ToBrowser::NetStartNav { id: 2, tab: 3, epoch: 4, req: Request::post(url("https://a.example.test/f"), rabbithole_engine::net::Body { content_type: "text/plain".into(), data: b"x".to_vec() }).from_client(Default::default()), cancellable: false, has_redirect_check: false },
            ToBrowser::NetAck { id: 1, bytes: 65536 },
            ToBrowser::NetCancel { id: 1 },
            ToBrowser::RedirectCheckReply { id: 1, allow: false },
            ToBrowser::WsConnect { id: 2, url: url("wss://a.example.test/s"), protocols: vec!["a".into(), "b".into()], initiator: Initiator::of(&url("https://a.example.test/")) },
            ToBrowser::WsData { id: 2, bytes: vec![9; 10] },
            ToBrowser::WsClose { id: 2 },
            ToBrowser::Sandbox { layers: vec!["seccomp".into(), "landlock".into()] },
            ToBrowser::Sandbox { layers: vec![] },
            ToBrowser::TestReport { lines: vec!["file=denied".into()] },
            ToBrowser::VideoPicture { tab: 1, epoch: 2, stream: 3, buffer: 4, buffer_len: 4096, width: 32, height: 8, seq: 9 },
            ToBrowser::AudioData { stream: 1, samples: vec![0.0, -0.5, 1.0, 0.25] },
            ToBrowser::AudioData { stream: 1, samples: Vec::new() },
            ToBrowser::TileFrame { tab: 1, epoch: 2, meta: vec![1, 2, 3] },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToBrowser::UnderPiece { tab: 1, epoch: 2, stamp: 3, pixels: vec![0xff00_0001, 0x8040_2010].into() },
            ToBrowser::NetTab { id: 7, tab: 3, epoch: 2, restrictions: NetworkRestrictions { deny_local: true, deny_loopback: false } },
            ToBrowser::Preconnect { tab: 3, epoch: 2, url: url("https://b.example.test/"), initiator: Initiator::of(&url("https://a.example.test/")), restrictions: Default::default() },
            ToBrowser::AllocBuffer { id: 1, tab: 2, epoch: 3, kind: BUFFER_VIDEO, stream: 4, len: 4096 },
            ToBrowser::FreeBuffer { tab: 2, epoch: 3, kind: BUFFER_FRAME, stream: 0, buffer: 9 },
            ToBrowser::FontOpen { id: 8, file: 12 },
            ToBrowser::GpuOpen { id: 9, lost: true },
            ToBrowser::Stats { seq: 3, at_ms: 123_456, cpu_ms: 987, memory_kb: Some(54_321), memory_is_rss: false, read_us: 4200 },
            ToBrowser::Stats { seq: 4, at_ms: 1, cpu_ms: 0, memory_kb: None, memory_is_rss: true, read_us: 0 },
        ] {
            same(&m);
        }
        for m in [
            ToRenderer::VideoRelease { tab: 1, epoch: 2, stream: 3, buffer: 4 },
            ToRenderer::AudioCredit { stream: 1, frames: 480, latency_s: 0.02 },
            ToRenderer::Granted { id: 5, buffer: 7 },
            ToRenderer::StatsRequest { seq: 9, want_memory: true },
            ToRenderer::ReleaseTiles { tab: 1, epoch: 2, buffer: 3, slots: vec![0, 5, 191] },
            ToRenderer::ReleaseTiles { tab: 1, epoch: 2, buffer: 3, slots: Vec::new() },
            ToRenderer::ResyncTiles { tab: 4, epoch: 5 },
            ToRenderer::StatsRequest { seq: 10, want_memory: false },
            ToRenderer::CookiesChanged,
            ToRenderer::FontCatalog { faces: vec![FontFace { file: 3, index: 1, family: "Example Sans".into(), full_name: "Example Sans Bold".into(), weight: 700, italic: false }] },
            ToRenderer::FontCatalog { faces: Vec::new() },
            ToRenderer::Reply { id: 3, payload: RpcReply::Audio(Ok(AudioFormat { stream: 1, rate: 48000, channels: 2, name: "null".into(), latency_s: 0.0 })) },
            ToRenderer::Reply { id: 3, payload: RpcReply::Audio(Err("no device".into())) },
        ] {
            same(&m);
        }
        same(&RpcReply::IdbChange(Ok(IdbChangeReply::Applied { generation: 1, revision: 3 })));
        same(&RpcReply::IdbChange(Ok(IdbChangeReply::Stale { generation: 2, revision: 4, snapshot: vec![3, 5] })));
        same(&RpcReply::IdbChange(Err((2, "stale".into()))));
        for decision in [None, Some(false), Some(true)] {
            same(&RpcReply::NetworkPermission(decision));
        }
        same(&RpcCall::AudioOpen);
        same(&RpcCall::AudioClose { stream: 7 });
        for c in [
            RpcCall::ReadFile { url: url("file:///tmp/x") },
            RpcCall::LocalLoad { origin: "https://a.example.test".into() },
            RpcCall::LocalSet { origin: "o".into(), key: "k".into(), value: Some("v".into()) },
            RpcCall::LocalSet { origin: "o".into(), key: "k".into(), value: None },
            RpcCall::SessionLoad { origin: "https://a.example.test".into() },
            RpcCall::SessionSet { origin: "o".into(), key: "k".into(), value: Some("v".into()) },
            RpcCall::SessionSet { origin: "o".into(), key: "k".into(), value: None },
            RpcCall::SessionClear { origin: "o".into() },
            RpcCall::SessionRoom { origin: "o".into(), growth: 40 },
            RpcCall::NetworkPermission { origin: "https://a.test".into(), space: AddressSpace::Loopback },
            RpcCall::LocalClear { origin: "o".into() },
            RpcCall::IdbLoad { origin: "o".into() },
            RpcCall::IdbSave { origin: "o".into(), name: "\"db\"".into(), snapshot: vec![1, 2, 3] },
            RpcCall::IdbChange { origin: "o".into(), name: "db".into(), revision: 12, change: IdbChange::Check },
            RpcCall::IdbChange { origin: "o".into(), name: "db".into(), revision: 12, change: IdbChange::Stores(vec![
                ("a".into(), IdbStoreUpdate::Replace("data".into())),
                ("b".into(), IdbStoreUpdate::Splice { start: 5, end: 9, value: "猫".into() }),
            ]) },
            RpcCall::IdbChange { origin: "o".into(), name: "db".into(), revision: 12, change: IdbChange::Replace(vec![3, 5]) },
            RpcCall::IdbChange { origin: "o".into(), name: "db".into(), revision: 12, change: IdbChange::Delete },
            RpcCall::IdbDelete { origin: "o".into(), name: "n".into() },
        ] {
            same(&c);
        }
    }

    #[test]
    fn hostile_audio_messages_are_bounded() {
        // A huge announced sample count in a tiny message, and one above the cap.
        let mut w = Writer::new();
        w.tag(15);
        w.u32(1);
        w.u64(u64::MAX);
        assert!(from_bytes::<ToBrowser>(&w.buf).is_err());
        let mut w = Writer::new();
        w.tag(15);
        w.u32(1);
        w.len(AUDIO_CHUNK_SAMPLES + 1);
        w.buf.resize(w.buf.len() + (AUDIO_CHUNK_SAMPLES + 1) * 4, 0);
        assert!(from_bytes::<ToBrowser>(&w.buf).is_err(), "above the chunk cap");
    }

    #[test]
    fn hostile_stream_messages_do_not_allocate_or_panic() {
        // A huge announced chunk or snapshot count in a tiny message.
        for tag in [6u32, 10] {
            let mut w = Writer::new();
            w.tag(tag);
            w.u64(1);
            w.u64(u64::MAX);
            assert!(from_bytes::<ToRenderer>(&w.buf).is_err());
        }
        let mut w = Writer::new();
        w.tag(7);
        w.u64(u64::MAX);
        assert!(from_bytes::<RpcReply>(&w.buf).is_err());
        let mut w = Writer::new();
        w.tag(5);
        w.u64(1);
        w.tag(9);
        assert!(from_bytes::<ToRenderer>(&w.buf).is_err(), "unknown Result tag");
    }

    #[test]
    fn window_info_round_trips() {
        let info = WindowInfo {
            url: url("https://a.example.test/"),
            base_url: url("https://a.example.test/"),
            origin: "https://a.example.test".into(),
            origin_key: "https://a.example.test".into(),
            file_origin: false,
            opener: Some(4),
            closed: false,
            name: "w".into(),
            policy: WindowPolicy { csp: vec![("img-src 'none'".into(), false)], ..Default::default() },
        };
        let back: WindowInfo = from_bytes(&to_bytes(&info)).unwrap();
        assert_eq!(format!("{back:?}"), format!("{info:?}"));
    }
}
