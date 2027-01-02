//! The realm: heap, intrinsics, global object, job queue and the embedding API.

use crate::bytecode::FunctionCode;
use crate::value::V;
use crate::heap::*;
use crate::value::*;
use crate::vm::Frame;
use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

type ScriptCacheEntry = (Rc<str>, bool, std::sync::Arc<str>, Rc<FunctionCode>);
rabbithole_tls::thread_local! {
    static SCRIPT_CODE: RefCell<(VecDeque<ScriptCacheEntry>, usize)> = RefCell::new((VecDeque::new(), 0));
}

/// Empty this thread's caches of compiled scripts and recycled property
/// vectors (memory trim; they refill on use).
rabbithole_tls::thread_local! {
    /// Scripts run as a fresh copy of cached code (see `compile_script_cached`).
    static SCRIPT_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn trim_thread_caches() {
    let cache = SCRIPT_CODE.with(|c| std::mem::take(&mut *c.borrow_mut()));
    drop(cache);
    crate::srcshare::trim();
    crate::shape::clear_value_pool();
}

pub const SYM_ITERATOR: SymbolId = SymbolId(0);
pub const SYM_ASYNC_ITERATOR: SymbolId = SymbolId(1);
pub const SYM_HAS_INSTANCE: SymbolId = SymbolId(2);
pub const SYM_TO_PRIMITIVE: SymbolId = SymbolId(3);
pub const SYM_TO_STRING_TAG: SymbolId = SymbolId(4);
pub const SYM_SPECIES: SymbolId = SymbolId(5);
pub const SYM_IS_CONCAT_SPREADABLE: SymbolId = SymbolId(6);
pub const SYM_UNSCOPABLES: SymbolId = SymbolId(7);
pub const SYM_MATCH: SymbolId = SymbolId(8);
pub const SYM_MATCH_ALL: SymbolId = SymbolId(9);
pub const SYM_REPLACE: SymbolId = SymbolId(10);
pub const SYM_SEARCH: SymbolId = SymbolId(11);
pub const SYM_SPLIT: SymbolId = SymbolId(12);
pub const SYM_DISPOSE: SymbolId = SymbolId(13);
pub const SYM_ASYNC_DISPOSE: SymbolId = SymbolId(14);

pub const WELL_KNOWN_SYMBOLS: [(&str, SymbolId); 15] = [
    ("iterator", SYM_ITERATOR),
    ("asyncIterator", SYM_ASYNC_ITERATOR),
    ("hasInstance", SYM_HAS_INSTANCE),
    ("toPrimitive", SYM_TO_PRIMITIVE),
    ("toStringTag", SYM_TO_STRING_TAG),
    ("species", SYM_SPECIES),
    ("isConcatSpreadable", SYM_IS_CONCAT_SPREADABLE),
    ("unscopables", SYM_UNSCOPABLES),
    ("match", SYM_MATCH),
    ("matchAll", SYM_MATCH_ALL),
    ("replace", SYM_REPLACE),
    ("search", SYM_SEARCH),
    ("split", SYM_SPLIT),
    ("dispose", SYM_DISPOSE),
    ("asyncDispose", SYM_ASYNC_DISPOSE),
];

#[derive(Debug, Clone)]
pub struct SymbolInfo {
    pub description: Option<JsStr>,
    pub is_private: bool,
    pub registered: bool,
}

/// Commonly used intrinsic objects. Less common prototypes live in `others`.
pub struct Intrinsics {
    pub object_proto: ObjectId,
    pub function_proto: ObjectId,
    pub array_proto: ObjectId,
    pub string_proto: ObjectId,
    pub number_proto: ObjectId,
    pub boolean_proto: ObjectId,
    pub symbol_proto: ObjectId,
    pub bigint_proto: ObjectId,
    pub error_proto: ObjectId,
    pub iterator_proto: ObjectId,
    pub array_iterator_proto: ObjectId,
    pub generator_proto: ObjectId,
    pub async_generator_proto: ObjectId,
    pub promise_proto: ObjectId,
    pub promise_ctor: ObjectId,
    pub object_ctor: ObjectId,
    pub array_ctor: ObjectId,
    pub function_ctor: ObjectId,
    pub eval_fn: ObjectId,
    pub others: HashMap<&'static str, ObjectId, FxBuild>,
}

impl Intrinsics {
    pub fn get(&self, name: &str) -> Option<ObjectId> {
        match name {
            "ObjectPrototype" => Some(self.object_proto),
            "FunctionPrototype" => Some(self.function_proto),
            "ArrayPrototype" => Some(self.array_proto),
            "StringPrototype" => Some(self.string_proto),
            "NumberPrototype" => Some(self.number_proto),
            "BooleanPrototype" => Some(self.boolean_proto),
            "SymbolPrototype" => Some(self.symbol_proto),
            "BigIntPrototype" => Some(self.bigint_proto),
            "ErrorPrototype" => Some(self.error_proto),
            "IteratorPrototype" => Some(self.iterator_proto),
            "ArrayIteratorPrototype" => Some(self.array_iterator_proto),
            "GeneratorPrototype" => Some(self.generator_proto),
            "AsyncGeneratorPrototype" => Some(self.async_generator_proto),
            "PromisePrototype" => Some(self.promise_proto),
            "Promise" => Some(self.promise_ctor),
            "Object" => Some(self.object_ctor),
            "Array" => Some(self.array_ctor),
            "Function" => Some(self.function_ctor),
            _ => self.others.get(name).copied(),
        }
    }
}

pub enum Job {
    /// `muted`: the argument is the reason of a muted rejection.
    Reaction { reaction: PromiseReaction, argument: Value, muted: bool },
    ResolveThenable { promise: ObjectId, thenable: Value, then: Value, ctx: Value },
    Callback { func: Value, this: Value, args: Vec<Value>, ctx: Value },
}

#[derive(Default)]
pub struct RootTable {
    next: u64,
    pub values: HashMap<u64, Value>,
}

/// Keeps a value alive across garbage collections until dropped.
pub struct Root {
    id: u64,
    table: Rc<RefCell<RootTable>>,
    value: Value,
}

impl Root {
    pub fn value(&self) -> Value {
        self.value.clone()
    }
    pub fn object(&self) -> Option<ObjectId> {
        self.value.as_object()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        self.table.borrow_mut().values.remove(&self.id);
    }
}

impl std::fmt::Debug for Root {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Root({:?})", self.value)
    }
}

pub type ConsoleSink = Box<dyn FnMut(&str, String)>;

/// HostEnsureCanCompileStrings: called with the compilation type
/// (`"eval"` or `"Function"`) and the source before code is compiled from
/// strings (`eval`, the Function constructors); an error refuses it.
pub type CompileStringsHook = fn(&mut Realm, &str, &str) -> crate::interop::JsResult<()>;

/// Smallest growth of the thread's memory that triggers a collection (see
/// [`Realm::maybe_gc`]).
pub const GC_MIN_BYTES: isize = 4 << 20;

/// Counted as in use besides what is. Part of what a collection costs does
/// not depend on the heap (shapes with no object left are made again, and the
/// caches that knew them learn the new ones), so a page with little in use
/// must not be collected that much more often than one with some more.
const GC_HEAD_BYTES: isize = 3 << 20;

/// The next collection starts after the thread's allocations grew by
/// `(in_use + GC_HEAD_BYTES) / GC_GROWTH_DIVISOR` (2 by default; small devices use a larger
/// divisor to collect sooner).
static GC_GROWTH_DIVISOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(2);

/// Most bytes [`Realm::gc_headroom`] may reach (0: never any).
static GC_HEADROOM_MAX: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(64 << 20);
/// Its first step.
const GC_HEADROOM_STEP: isize = 8 << 20;

pub fn set_gc_headroom_max(bytes: isize) {
    GC_HEADROOM_MAX.store(bytes.max(0), std::sync::atomic::Ordering::Relaxed);
}

/// The headroom after a cycle that took `work` from scripts, `since` the end
/// of the one before: twice as much while collections take more than a
/// twentieth of the time, half when they take less than a hundredth.
fn next_headroom(headroom: isize, work: std::time::Duration, since: std::time::Duration, max: isize) -> isize {
    if work * 20 > since {
        (headroom * 2).max(GC_HEADROOM_STEP).min(max)
    } else if work * 100 < since {
        if headroom <= GC_HEADROOM_STEP { 0 } else { headroom / 2 }
    } else {
        headroom
    }
}

pub fn set_gc_growth_divisor(divisor: usize) {
    GC_GROWTH_DIVISOR.store(divisor.max(1), std::sync::atomic::Ordering::Relaxed);
}

/// Most objects allocated between two cycles (see [`Realm::gc_cycle_done`]),
/// unless the heap left by the last cycle is larger than twice this. The
/// object table never shrinks below its highest live slot and a forced
/// finish only comes after four times this many allocations, so on devices
/// with little memory the default (no cap) let one busy page grow the table
/// to millions of slots of 96 bytes.
static GC_MAX_OBJECTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

pub fn set_gc_max_objects(objects: usize) {
    GC_MAX_OBJECTS.store(objects.max(1), std::sync::atomic::Ordering::Relaxed);
}

/// The trigger for the next cycle: `base`, limited by [`GC_MAX_OBJECTS`]
/// (which never goes below half the objects the last cycle left alive, so a
/// large live heap is not collected again and again).
fn capped_gc_threshold(base: usize, live: usize) -> usize {
    cap_threshold(base, live, GC_MAX_OBJECTS.load(std::sync::atomic::Ordering::Relaxed))
}

fn cap_threshold(base: usize, live: usize, cap: usize) -> usize {
    base.min(cap.max(live / 2))
}

/// Receiver of one line per finished collection cycle (diagnostics; the
/// Android app installs one when `debug.rabbithole.gctrace` is 1).
static GC_LOG: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

pub fn set_gc_log(hook: fn(&str)) {
    let _ = GC_LOG.set(hook);
}
/// Host memory of dropped frames that alone makes a collection due (at
/// least; more when the heap's own budget is larger): a page closing a
/// frame now and then collects on its usual schedule.
const GC_EXTERNAL_MIN_BYTES: isize = 96 << 20;

/// Objects allocated between two cycles, in percent of the objects alive
/// after the last one (see [`GcPacing::growth`]). Marking costs in
/// proportion to the live objects and sweeping to the dead ones, so letting
/// twice the live count be allocated halves the marking per allocation;
/// memory stays bounded by the separate trigger on bytes.
const GC_GROWTH: usize = 200;

/// During a collection cycle, a slice runs once the program allocated this
/// many objects or bytes since the previous one.
const GC_SLICE_OBJECTS: usize = 2048;
/// A cycle that leaves at least this many live objects starts a compaction pass...
const PACED_COMPACT_MIN_LIVE: usize = 100_000;
/// ...when its number is a multiple of this.
const PACED_COMPACT_EVERY: u32 = 2;
/// ...once the heap stopped growing, or after this many cycles that each left a much bigger one.
const PACED_COMPACT_GROWING: u32 = 6;

/// Whether the compaction pass also follows paced cycles (`RH_NO_PACED_COMPACT` turns it off).
fn paced_compaction_enabled() -> bool {
    rabbithole_tls::thread_local!(static ON: bool = std::env::var_os("RH_NO_PACED_COMPACT").is_none());
    ON.with(|o| *o)
}
const GC_SLICE_BYTES: isize = 512 << 10;
/// Idle time shorter than this is left alone.
/// A cycle that frees at least this many objects, leaving at most an eighth of the table alive, is followed by one more.
const GC_FOLLOWUP_MIN_FREED: usize = 50_000;
const GC_IDLE_MIN: std::time::Duration = std::time::Duration::from_micros(300);
/// How long idle time has to bring the cycle that is owed before it runs between tasks.
const GC_EXACT_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// `RH_GC_STRESS=1`: a whole collection at every safe point.
#[cfg(test)]
rabbithole_tls::thread_local! {
    /// Tests: how many collections each `test_collect_here` call site really made on this thread.
    pub(crate) static HOOK_COLLECTS: std::cell::Cell<[usize; 16]> = const { std::cell::Cell::new([0; 16]) };
}

pub(crate) const GC_STRESS_FULL: u8 = 1;
/// `RH_GC_STRESS=inc`: a few units of incremental work at every safe point.
pub(crate) const GC_STRESS_INCREMENTAL: u8 = 2;

/// Pacing of the incremental collector.
pub(crate) struct GcPacing {
    /// `RH_GC_INCREMENTAL=0` collects all at once.
    pub incremental: bool,
    /// `RH_NO_GC`: never collect automatically.
    pub no_gc: bool,
    /// Length of a slice inside running script (`RH_GC_SLICE_US`).
    pub slice: std::time::Duration,
    /// `RH_GC_STRESS` mode (0, [`GC_STRESS_FULL`], [`GC_STRESS_INCREMENTAL`]).
    pub stress: u8,
    /// The native stack adds to the roots of a cycle that starts while
    /// something runs; `RH_GC_SCAN=0` leaves it out in
    /// builds with the feature `gc-detector` (tests).
    pub scan: bool,
    /// Where the stack cannot be read: what a script may allocate while a cycle
    /// waits for it to end.
    pub blocked_bytes: isize,
    /// Roots the stack added to the last cycle.
    pub stack_roots: usize,
    /// Since when a cycle with exact roots is owed: the last one had roots
    /// from the stack (see [`Realm::gc_after_task`]).
    pub exact_owed: Option<std::time::Instant>,
    /// It does not wait for idle time.
    pub exact_soon: bool,
    /// The cycle owed has started and goes on between tasks.
    pub exact_running: bool,
    /// How many objects may be allocated between cycles, in percent of the
    /// objects the last cycle left alive (at least 50 000), `RH_GC_GROWTH`.
    pub growth: usize,
    pub stress_n: u32,
    /// When the running cycle started, and the allocation counters then.
    pub cycle_start: std::time::Instant,
    /// Time its slices took from scripts (idle ones aside), and when the
    /// cycle before it ended.
    pub busy_work: std::time::Duration,
    pub last_done: std::time::Instant,
    pub cycle_alloc: usize,
    pub cycle_bytes: isize,
    /// Allocation counters at the end of the last slice.
    pub last_alloc: usize,
    pub last_bytes: isize,
    /// Slices of the running cycle, the longest and their total.
    pub slices: u32,
    pub max_slice: std::time::Duration,
    pub work: std::time::Duration,
}

impl GcPacing {
    fn from_env() -> GcPacing {
        let var = |k: &str| std::env::var(k).ok();
        GcPacing {
            incremental: var("RH_GC_INCREMENTAL").map(|v| v != "0").unwrap_or(true),
            no_gc: var("RH_NO_GC").is_some(),
            slice: std::time::Duration::from_micros(var("RH_GC_SLICE_US").and_then(|v| v.parse().ok()).unwrap_or(1000)),
            stress: match var("RH_GC_STRESS").as_deref() {
                None => 0,
                Some("inc" | "incremental" | "2") => GC_STRESS_INCREMENTAL,
                Some(_) => GC_STRESS_FULL,
            },
            growth: var("RH_GC_GROWTH").and_then(|v| v.parse().ok()).filter(|&g| g > 0).unwrap_or(GC_GROWTH),
            stress_n: 0,
            #[cfg(feature = "gc-detector")]
            scan: var("RH_GC_SCAN").is_none_or(|v| v != "0"),
            #[cfg(not(feature = "gc-detector"))]
            scan: true,
            blocked_bytes: 512 << 20,
            stack_roots: 0,
            exact_owed: None,
            exact_soon: false,
            exact_running: false,
            cycle_start: std::time::Instant::now(),
            busy_work: std::time::Duration::ZERO,
            last_done: std::time::Instant::now(),
            cycle_alloc: 0,
            cycle_bytes: 0,
            last_alloc: 0,
            last_bytes: 0,
            slices: 0,
            max_slice: std::time::Duration::ZERO,
            work: std::time::Duration::ZERO,
        }
    }
}

/// See [`Realm::foreign_native`].
pub type ForeignNativeHook = fn(&mut Realm, &mut dyn FnMut(&mut Realm) -> crate::interop::JsResult<Value>) -> crate::interop::JsResult<Value>;

/// Realms alive in the process (diagnostics: leaked documents show up here).
pub static LIVE_REALMS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct LiveRealm;

impl LiveRealm {
    fn new() -> LiveRealm {
        LIVE_REALMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        LiveRealm
    }
}

impl Drop for LiveRealm {
    fn drop(&mut self) {
        LIVE_REALMS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// (With the `jit` feature the same is done by its `Drop for Realm`.)
#[cfg(not(feature = "jit"))]
impl Drop for Realm {
    fn drop(&mut self) {
        crate::heap::park(&mut self.heap);
    }
}

#[derive(Default, Clone, Copy)]
struct GcStarted {
    total: u64,
    by_objects: u64,
    by_bytes: u64,
    by_bytes_only: u64,
    by_external: u64,
    other: u64,
}

/// What keeps a template-cache key's address from being reused.
pub enum TemplatePin {
    Source(std::sync::Weak<str>, std::rc::Weak<str>),
    Code(std::rc::Weak<FunctionCode>),
}

/// A tagged-template site (see [`Realm::template_cache`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TemplateKey {
    /// Address of the source text and of the file name of the load, or of
    /// the code when it has no span.
    pub source: usize,
    pub file: usize,
    /// Start of the function's span in the source, or `u32::MAX`.
    pub start: u32,
    pub site: u32,
    pub realm: u16,
    /// Syntactic kind of the function (arrow, async, generator, constructor,
    /// field initializer): synthesized functions can share a span.
    pub kind: u8,
}

impl TemplatePin {
    pub fn alive(&self) -> bool {
        match self {
            TemplatePin::Source(a, b) => a.strong_count() > 0 && b.strong_count() > 0,
            TemplatePin::Code(w) => w.strong_count() > 0,
        }
    }
}

pub struct Realm {
    live: LiveRealm,
    pub heap: Heap,
    pub intrinsics: Intrinsics,
    pub symbols: Vec<SymbolInfo>,
    symbol_registry: HashMap<JsStr, SymbolId>,
    pub global: ObjectId,
    pub global_lex: crate::ic::GlobalLex,
    pub jobs: VecDeque<Job>,
    /// Values of jobs currently running (popped from `jobs`), kept alive.
    pub job_roots: Vec<Vec<Value>>,
    /// Host-defined data that follows asynchronous continuations: promise
    /// reactions, microtasks and thenable jobs run with the value that was
    /// current when they were created (HostMakeJobCallback), the host sets it
    /// around a task (scheduler.yield() inheritance).
    pub async_ctx: Value,
    pub frames: Vec<Frame>,
    roots: Rc<RefCell<RootTable>>,
    pub console_sink: Option<ConsoleSink>,
    /// See [`CompileStringsHook`]; `None`: always allowed.
    pub compile_strings_hook: Option<CompileStringsHook>,
    /// Tagged-template objects by site: (address of the source text or, for
    /// code without a known span, of the code; start of the function's span;
    /// site index; realm). A site belongs to the function it is written in,
    /// not to one compilation of it: code flushed or freed with its closures
    /// (and its parents, whose compiled code holds the nested functions) compiles
    /// again, from the same source. The pin keeps the address from being
    /// reused and tells when the source is gone (the entry is then dropped).
    /// Each load of a script (a fresh copy of cached code has its own file
    /// name allocation, which nested functions inherit) has its own sites.
    pub template_cache: HashMap<TemplateKey, (ObjectId, u16, TemplatePin)>,
    /// Depth of native calls currently on the Rust stack.
    pub native_depth: usize,
    /// Natives on the Rust stack that are not `gc_safe`: no collection
    /// while there are any (see [`NativeFunction::gc_safe`]).
    pub gc_block: usize,
    /// Receivers, arguments and [`Realm::native_root`] slots of the
    /// `gc_safe` natives running.
    pub native_roots: Vec<Value>,
    /// Realms that native code comes back to, by number (see
    /// [`Realm::leave_for_now`]).
    pub(crate) left_realms: Vec<u16>,
    /// Cached closure shapes (see `make_closure`).
    /// Prototype epoch at which `Array.prototype` and `Object.prototype`
    /// were last seen without indexed properties (0: not known).
    pub(crate) array_protos_index_free: u32,
    /// How arrays iterate (see `Realm::array_iteration`).
    pub(crate) array_iteration: crate::interop::ArrayIteration,
    /// The function the last `await` was continued through, for the next one
    /// (see `Realm::run_reaction`); reachable from here only.
    pub(crate) await_native: Option<ObjectId>,
    /// The allocation of the last frame resumed, for the next one that
    /// suspends (see `Realm::park_frame`).
    pub(crate) parked_box: Option<Box<std::mem::MaybeUninit<crate::vm::Frame>>>,
    pub(crate) closure_shapes: Option<crate::vm::ClosureShapes>,
    /// `new.target` for the innermost native constructor call.
    pub new_target_stack: Vec<Value>,
    pub gc_threshold: usize,
    /// [`crate::alloc::thread_bytes_in_use`] after the last collection, and
    /// how much it may grow before the next one.
    gc_bytes_base: isize,
    /// Collections started, by what made them due (diagnostics).
    gc_started: GcStarted,
    /// Growth allowed on top of the usual before a script is interrupted by
    /// a new cycle, while cycles would come too close to each other. Idle
    /// collections do not wait for it, so a page at rest keeps no more.
    gc_headroom: isize,
    /// Whether this realm may have any; not in a worker, which comes to rest
    /// without anybody to tell it so, and would keep a table of that size.
    pub gc_headroom_enabled: bool,
    /// Memory outside this thread's accounted allocations that the next
    /// collection may release (see [`Realm::note_external_bytes`]).
    gc_external_bytes: isize,
    /// [`Realm::gc_external_bytes`] alone exceed the budget.
    pub(crate) gc_external_due: bool,
    /// [`Realm::request_collection`] was called and no cycle has started
    /// since: one that runs may have marked already what is wanted back.
    gc_requested: bool,
    /// An idle-time cycle was requested ([`Realm::request_idle_gc`]); read
    /// only by `gc_idle`.
    gc_idle_requested: bool,
    /// Collect once more after a big cycle that freed most of a large table (see
    /// [`Realm::gc_followup_pending`]); only for realms that ask (`gc_followup_enabled`).
    pub gc_followup_enabled: bool,
    gc_followup: bool,
    /// A cycle finished since the object table was last trimmed
    /// ([`Heap::trim_slots`], done in idle time).
    gc_trim_pending: bool,
    /// The compaction pass that follows a requested idle cycle, while it
    /// has work left (see [`crate::heap::Compactor`]); and the result of the
    /// last finished pass.
    compactor: Option<Box<crate::heap::Compactor>>,
    /// `Heap::allocated_total` when the paced compaction last ran a slice.
    compact_alloc: usize,
    /// `Heap::allocated_total` when the last compaction pass ended (0: none did yet).
    compacted_at: usize,
    compaction_passes: u32,
    /// Objects alive after the last cycle, and the cycles in a row that left many more than the one before.
    live_before: usize,
    growing_cycles: u32,
    last_compaction: Option<crate::heap::CompactStats>,
    pub gc_bytes_budget: isize,
    /// Incremental collector pacing (see [`Realm::maybe_gc`]).
    pub(crate) gcx: GcPacing,
    /// When set, running JavaScript past this instant is interrupted by the
    /// watchdog: with a catchable `Error("Script execution timed out")` the
    /// first time when a grace period is pending (see
    /// [`Realm::set_watchdog_grace`]), otherwise (and after the grace period
    /// has run out) with an uncatchable `RangeError` with the same message.
    pub deadline: Option<std::time::Instant>,
    /// (wall clock, thread CPU time) when the deadline was set (see
    /// [`Realm::watch_now`]).
    watch_origin: Option<WatchOrigin>,
    wait_limit: std::time::Duration,
    /// Watchdog budget of one task (see [`Realm::begin_task`]); `None`
    /// leaves the deadline to explicit [`Realm::set_deadline`] calls.
    pub task_budget: Option<std::time::Duration>,
    /// A hard timeout is unwinding: `catch`/`finally` handlers are skipped.
    /// Not set by the catchable first expiry of a task (see
    /// [`Realm::check_watchdog`]).
    pub(crate) terminating: bool,
    /// Grace period given to a task after its budget expires once (see
    /// [`Realm::set_watchdog_grace`]); `None` makes the first expiry hard.
    pub(crate) watchdog_grace: Option<std::time::Duration>,
    /// Grace still to be granted to the running task: set by
    /// [`Realm::begin_task_with`] (clamped to the task's budget), consumed
    /// by the first expiry, cleared by [`Realm::set_deadline`].
    pub(crate) grace_pending: Option<std::time::Duration>,
    /// The running task already hit its budget (soft or hard); reset with
    /// the deadline.
    pub(crate) expired_this_task: bool,
    pub gc_enabled: bool,
    /// Rejected promises with no handler yet (HostPromiseRejectionTracker "reject").
    pub unhandled_rejections: Vec<ObjectId>,
    /// The scripts whose errors the page may not see (see [`crate::muted`]).
    pub(crate) muted: crate::muted::Muted,
    /// Promises that got a handler after being reported unhandled ("handle").
    pub rejections_handled_late: Vec<ObjectId>,
    /// Maximum JS frames (Chrome allows roughly 10-13k simple frames).
    pub max_frames: usize,
    /// Backstop on nested native calls; the real bound is the native
    /// stack itself (see [`crate::stack`]).
    pub max_native_depth: usize,
    /// Most heap objects a realm may hold (garbage included while native
    /// code is on the stack and no collection can run); past it running
    /// script is stopped with an uncatchable "Out of memory" RangeError
    /// instead of the process aborting on a failed allocation.
    pub heap_limit: usize,
    /// AgentCanSuspend(): `Atomics.wait` may block this agent's thread
    /// (false for a page's main thread).
    pub can_block: bool,
    /// Pending `Atomics.waitAsync` promises of this realm.
    pub(crate) atomics_async_waiters: u32,
    /// Call-site index set by `Op::EvalSite` for the following `CallEval`.
    pub(crate) eval_site: u32,
    /// A generator is being resumed by `return()` (see `Op::ResumeIsReturn`).
    pub(crate) resume_mode: u8,
    /// Outcome of the last `Op::YieldStarStep` / `YieldStarCheck`: (kind, mode).
    pub(crate) ystar: (u8, u8),
    /// The value the next `Exit::Yield` carries is already an iterator
    /// result object (`yield*` in a sync generator).
    pub(crate) yield_raw: bool,
    /// Host hook for `import()` / modules (unused by the core).
    pub host_data: Option<Box<dyn Any>>,
    /// The private key of [`Realm::slot`].
    slot_key: Option<SymbolId>,
    /// Extra GC roots maintained by the host (e.g. DOM node wrappers).
    pub extra_roots: Vec<Value>,
    pub ops_executed: u64,
    /// The native function object currently executing (for captures).
    pub current_callee: Option<ObjectId>,
    /// Arrays currently being joined (cycle guard for `Array.prototype.join`).
    /// No roots: `join` and `toLocaleString` must not become `gc_safe` (see
    /// [`NativeFunction::gc_safe`]) before these are.
    pub join_stack: Vec<ObjectId>,
    /// ECMAScript module records and the host module hooks.
    pub modules: crate::modules::ModuleRegistry,
    /// Countdown to the next GC / watchdog safe point in the VM loop.
    pub(crate) tick: u32,
    /// Countdown to the next collection check at calls from Rust into
    /// JavaScript (kept apart from `tick`, whose safe points it must not
    /// consume).
    pub(crate) entry_ticks: u32,
    /// How the innermost run loop ended (see `Realm::run_inner`).
    pub(crate) loop_end: Option<crate::interop::JsResult<crate::vm::Exit>>,
    /// Baseline compiler state.
    #[cfg(feature = "jit")]
    pub(crate) jit: crate::jit::State,
    /// Value slots of all active frames (see `vm::Frame`).
    pub vstack: Vec<Value>,
    /// Reusable buffer for call arguments taken off the operand stack.
    pub(crate) arg_buf: Vec<Value>,
    /// Megamorphic property cache: inline-cache records by (receiver
    /// shape, key), consulted when an instruction's own cache misses.
    pub(crate) mega: Vec<crate::ic::MegaEntry>,
    /// `RegExp.prototype` as built; see `builtins::regexp::pristine`.
    pub(crate) regexp_pristine: Option<Box<crate::builtins::regexp::Pristine>>,
    /// Input and capture ranges of the last successful built-in RegExp
    /// match (legacy `RegExp.$1`, `lastMatch`, ...).
    pub(crate) regexp_last: Option<(JsStr, Vec<Option<(usize, usize)>>)>,
    /// Run after a native function returns when the host asked for it
    /// with [`request_post_native`] (custom element reactions of DOM
    /// methods: `[CEReactions]`).
    pub post_native: Option<fn(&mut Realm)>,
    /// The same, before it, for what is asked for often ([`request_follow_native`]):
    /// objects of the host that show what the function changed.
    pub follow_native: Option<fn(&mut Realm)>,
    /// Host cleanup that runs after a complete microtask checkpoint.
    pub after_job_checkpoint: Option<fn(&mut Realm)>,
    /// Run after the running realm changed (see [`Realm::switch_realm`]):
    /// hosts that keep per-realm state (several browsing contexts sharing
    /// one agent) switch it here. Never called with a single realm.
    pub on_realm_switch: Option<fn(&mut Realm)>,
    /// Wraps the call of a native function of another realm than its
    /// caller's (run with the native's realm running): hosts that keep
    /// per-realm environments set up the native's around the call.
    pub foreign_native: Option<ForeignNativeHook>,
    /// Called when a weak realm (see [`Realm::set_realm_weak`]) was
    /// collected: its index may be reused by the next realm.
    pub on_realm_collected: Option<fn(&mut Realm, u16)>,
    /// Called when a sweep ended with the dead objects that were marked with
    /// [`Realm::set_host_keyed`]. Returns whether the host forgot them all;
    /// until then no new object gets their numbers.
    pub on_keyed_collected: Option<fn(&mut Realm, &[ObjectId]) -> bool>,
    /// Weak realms, by index, with the host roots that live with them.
    pub(crate) weak_realms: Vec<Option<Vec<ObjectId>>>,
    /// Indices of collected realms, reused by [`Realm::create_realm`].
    pub(crate) free_realms: Vec<u16>,
    /// The running realm (ECMAScript Realm Record) among those sharing
    /// this agent and heap: its intrinsics, global object and global
    /// lexical bindings are the fields above; the others wait in
    /// `realms` (see [`Realm::create_realm`]).
    pub current_realm: u16,
    /// Unlike a realm index this identity is not recycled on collection.
    pub(crate) realm_serial: u32,
    pub(crate) last_realm_serial: u32,
    /// The realm that entered the innermost run loop (see `Realm::run`).
    pub(crate) entry_realm: u16,
    /// Realm records by index; the running one's slot is empty. Empty
    /// while there is only the first realm.
    pub(crate) realms: Vec<Option<Box<crate::realms::RealmRecord>>>,
    /// Actual deadline aborts, retained across task/deadline resets. Unlike
    /// `terminating`, this does not also describe memory-limit failures.
    pub(crate) watchdog_aborts: u64,
    /// Tasks that exceeded their budget (caught or not), retained across
    /// task/deadline resets.
    pub(crate) watchdog_expiries: u64,
}

/// Opaque saved state for a bounded, idle host entry. Abort accounting is
/// deliberately monotonic and is not rolled back on restoration.
pub struct WatchdogState {
    deadline: Option<std::time::Instant>,
    origin: Option<WatchOrigin>,
    budget: Option<std::time::Duration>,
    terminating: bool,
    grace_pending: Option<std::time::Duration>,
    expired_this_task: bool,
    credit: std::time::Duration,
    regex: (Option<std::time::Instant>, bool),
    wall: Option<std::time::Instant>,
}

rabbithole_tls::thread_local! {
    /// Time spent in host work that must not count against the running
    /// task's watchdog budget (see [`exclude_from_watchdog`]).
    static WATCHDOG_CREDIT: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// How long a task may wait for work done for it on other threads (large WebGL
/// draws) when it does nothing else. Waiting costs its own thread next to
/// nothing, so without a limit an endless loop of such work goes on for as long
/// as its few steps take to add up. The wait uses the task's budget up in
/// proportion, whatever the budget is: with the usual 30 s it counts at 1/32.
///
/// The limit is that far off because waiting, unlike CPU time, grows when the
/// machine is hot or busy: a frame that takes minutes to draw there is slow and
/// not endless. It is no further off because an endless loop of large draws
/// then stops about as soon as when the drawing threads were started anew for
/// each draw, which its own thread paid for.
const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(960);

static WAITED_CLOCK: std::sync::OnceLock<fn() -> std::time::Duration> = std::sync::OnceLock::new();

/// Set the clock of the time the calling thread has slept while others worked
/// for its scripts. It only goes forward. The first one set stays.
pub fn set_waited_clock(clock: fn() -> std::time::Duration) {
    let _ = WAITED_CLOCK.set(clock);
}

fn waited_time() -> std::time::Duration {
    WAITED_CLOCK.get().map_or(std::time::Duration::ZERO, |clock| clock())
}

/// The part of the CPU time of other threads that counts as the task's own:
/// one second in this many. It is work that would be the task's own if it were
/// not shared out (the vertices of a draw); without it an endless loop of such
/// work does as many times more of it as there are threads before it is stopped.
///
/// It does not count in full because a slow frame is not an endless one: on a
/// hot phone a page that loads or draws a large scene comes near its budget
/// with half of that time counted, and would be stopped with all of it.
///
/// Measured on a phone of 2017 with eight cores: an endless loop of large
/// vertex draws is stopped after 27 s and 120 s of CPU time (all threads), on
/// the same phone hot and busy with other work after 54 s and 142 s. Without
/// this share it ran for 121 s and used 493 s. When vertices were shaded by the
/// task's own thread alone it was 35 s and 36 s.
const HELPED_PER_COUNTED: u32 = 4;

static HELPED_CLOCK: std::sync::OnceLock<fn() -> std::time::Duration> = std::sync::OnceLock::new();

/// Set the clock of the CPU time other threads have spent on work of the
/// calling thread's scripts that counts. It only goes forward. The first one
/// set stays.
pub fn set_helped_clock(clock: fn() -> std::time::Duration) {
    let _ = HELPED_CLOCK.set(clock);
}

fn helped_time() -> std::time::Duration {
    HELPED_CLOCK.get().map_or(std::time::Duration::ZERO, |clock| clock())
}

/// What a wait counts of `budget` when `limit` of it is all a task may wait.
fn wait_cost(waited: std::time::Duration, budget: std::time::Duration, limit: std::time::Duration) -> std::time::Duration {
    if waited.is_zero() || limit.is_zero() {
        return std::time::Duration::ZERO;
    }
    budget.mul_f64((waited.as_secs_f64() / limit.as_secs_f64()).min(1000.0))
}

/// Where the clocks of the watchdog stood when its deadline was set.
#[derive(Clone, Copy)]
struct WatchOrigin {
    wall: std::time::Instant,
    cpu: std::time::Duration,
    waited: std::time::Duration,
    helped: std::time::Duration,
    /// The time until the deadline.
    budget: std::time::Duration,
}

impl WatchOrigin {
    /// What a task has used of its budget when the clocks stand at `cpu`,
    /// `waited` and `helped`.
    fn used(&self, cpu: std::time::Duration, waited: std::time::Duration, helped: std::time::Duration, wait_limit: std::time::Duration) -> std::time::Duration {
        cpu.saturating_sub(self.cpu)
            + wait_cost(waited.saturating_sub(self.waited), self.budget, wait_limit)
            + helped.saturating_sub(self.helped) / HELPED_PER_COUNTED
    }
}

/// Exclude `spent` from the watchdog budget of the running task on this
/// thread: hosts call it after work done on behalf of a script that is not
/// script execution itself (forced style/layout, synchronous network
/// loads), so a page is not killed for the browser's own slowness.
pub fn exclude_from_watchdog(spent: std::time::Duration) {
    WATCHDOG_CREDIT.with(|c| c.set(c.get() + spent));
    crate::regex::shift_deadline(spent);
    obey_stop_soon();
}

/// For natives that can take long (a synchronous request, a large draw), when
/// they are done: if the thread's scripts were asked to stop meanwhile (see
/// [`StopSignal`]), the running one stops at its next step. It would only look
/// after hundreds of them, each with such a call in it.
pub fn obey_stop_soon() {
    if StopSignal::due_here() {
        request_post_native();
    }
}

rabbithole_tls::thread_local! {
    // A bounded host operation spans tasks and child realms on this thread.
    // Task restarts and excluded host-work credits cannot extend this cap.
    static WALL_DEADLINE: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// Thread-bound absolute deadline scope, including nested realms and host
/// callbacks. It borrows no Realm, so embedders can cover layout/lifecycle too.
pub struct WallDeadlineGuard {
    previous: Option<std::time::Instant>,
    _thread: std::marker::PhantomData<Rc<()>>,
}
impl WallDeadlineGuard {
    pub fn new(deadline: std::time::Instant) -> Self {
        let previous = WALL_DEADLINE.with(|slot| {
            let previous = slot.get();
            slot.set(Some(previous.map(|old| old.min(deadline)).unwrap_or(deadline)));
            previous
        });
        Self { previous, _thread: std::marker::PhantomData }
    }
}
impl WallDeadlineGuard {
    pub fn expired(&self) -> bool { wall_deadline().is_some_and(|deadline| std::time::Instant::now() >= deadline) }
}
impl Drop for WallDeadlineGuard {
    fn drop(&mut self) { WALL_DEADLINE.with(|slot| slot.set(self.previous)); }
}

fn remaining_cpu_allowance(deadline: std::time::Instant, now: std::time::Instant, credit: std::time::Duration) -> std::time::Duration {
    // Preserve overdue time before applying host credit. Overflow is rejected
    // conservatively rather than reviving an unbounded allowance.
    deadline.checked_add(credit).map(|credited| credited.saturating_duration_since(now)).unwrap_or(std::time::Duration::ZERO)
}

pub(crate) fn wall_deadline() -> Option<std::time::Instant> {
    let cap = WALL_DEADLINE.with(|deadline| deadline.get());
    match STOP.with(|stop| stop.borrow().as_ref().and_then(StopSignal::deadline)) {
        Some(stop) => Some(cap.map_or(stop, |cap| cap.min(stop))),
        None => cap,
    }
}

rabbithole_tls::thread_local! {
    static STOP: std::cell::RefCell<Option<StopSignal>> = const { std::cell::RefCell::new(None) };
}

/// Lets another thread stop the scripts of the thread it is installed on, all
/// realms included: from the asked instant on, a running script ends with an
/// error it cannot catch, and so does each one started later, until the thread
/// itself calls [`StopSignal::clear_here`].
#[derive(Clone, Default)]
pub struct StopSignal(std::sync::Arc<std::sync::atomic::AtomicU64>);

impl StopSignal {
    fn clock() -> std::time::Instant {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        *START.get_or_init(std::time::Instant::now)
    }

    /// Have the calling thread's scripts obey this signal.
    pub fn install(&self) {
        STOP.with(|stop| *stop.borrow_mut() = Some(self.clone()));
    }

    /// Stop the scripts once `grace` has passed (the first request counts).
    pub fn stop_after(&self, grace: std::time::Duration) {
        // (Zero stands for no request.)
        let at = (Self::clock().elapsed() + grace).as_millis().min(u64::MAX as u128) as u64 + 1;
        let _ = self.0.compare_exchange(0, at, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed);
    }

    fn deadline(&self) -> Option<std::time::Instant> {
        let at = self.0.load(std::sync::atomic::Ordering::Relaxed);
        (at != 0).then(|| Self::clock() + std::time::Duration::from_millis(at - 1))
    }

    /// Whether the calling thread's scripts are stopped now.
    pub fn due_here() -> bool {
        STOP.with(|stop| stop.borrow().as_ref().and_then(StopSignal::deadline)).is_some_and(|at| std::time::Instant::now() >= at)
    }

    /// Withdraw a request made to the calling thread: what it runs from here on
    /// is not stopped by it.
    pub fn clear_here() {
        STOP.with(|stop| if let Some(stop) = stop.borrow().as_ref() { stop.0.store(0, std::sync::atomic::Ordering::Relaxed); });
    }
}

rabbithole_tls::thread_local! {
    static POST_NATIVE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Ask for [`Realm::post_native`] to run when the native function now
/// running returns.
pub fn request_post_native() {
    POST_NATIVE.with(|p| p.set(p.get() | POST_NATIVE_ALL));
}

/// Ask for [`Realm::follow_native`] in the same way.
pub fn request_follow_native() {
    POST_NATIVE.with(|p| p.set(p.get() | POST_NATIVE_FOLLOW));
}

const POST_NATIVE_ALL: u8 = 1;
const POST_NATIVE_FOLLOW: u8 = 2;

#[inline]
pub(crate) fn take_post_native() -> u8 {
    POST_NATIVE.with(|p| p.replace(0))
}

impl Realm {
    /// What was asked for while the native function that just returned ran.
    #[inline(never)]
    pub(crate) fn run_post_native(&mut self, asked: u8) {
        if asked & POST_NATIVE_FOLLOW != 0 {
            if let Some(h) = self.follow_native { h(self); }
        }
        if asked & POST_NATIVE_ALL != 0 {
            if let Some(h) = self.post_native { h(self); }
            if StopSignal::due_here() {
                self.tick = 1;
                self.entry_ticks = 1;
            }
        }
    }
}

/// How much the calling thread gives way to others, for work that takes every
/// core it can get and nobody presses a button on: 3D pixels. Alone it is as
/// fast; beside the browser's own drawing it has a third of a core each.
pub const YIELDING: i32 = 5;

/// Make the calling thread give way ([`YIELDING`]). There is no way back.
/// Only Linux and Android: on macOS a lower class keeps a thread off the fast
/// cores for good.
pub fn yield_to_others() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        // SAFETY: plain libc call; 0, 0 is PRIO_PROCESS of the calling thread.
        unsafe { setpriority(0, 0, YIELDING) };
    }
}

/// CPU time used by the calling thread.
pub fn thread_cpu_time() -> Option<std::time::Duration> {
    #[cfg(any(target_os = "linux", all(target_os = "android", target_arch = "aarch64")))]
    {
        #[repr(C)]
        struct Timespec {
            sec: i64,
            nsec: i64,
        }
        extern "C" {
            fn clock_gettime(clk: i32, ts: *mut Timespec) -> i32;
        }
        let mut ts = Timespec { sec: 0, nsec: 0 };
        // SAFETY: plain libc call writing into `ts`.
        // CLOCK_THREAD_CPUTIME_ID = 3.
        if unsafe { clock_gettime(3, &mut ts) } == 0 {
            return Some(std::time::Duration::new(ts.sec as u64, ts.nsec as u32));
        }
        None
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct FileTime {
            lo: u32,
            hi: u32,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentThread() -> isize;
            fn GetThreadTimes(t: isize, creation: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
        }
        let (mut c, mut e, mut k, mut u) = (FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
        // SAFETY: plain Win32 call writing into the four structs.
        if unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) } != 0 {
            let t = |f: &FileTime| ((f.hi as u64) << 32 | f.lo as u64) * 100;
            return Some(std::time::Duration::from_nanos(t(&k) + t(&u)));
        }
        None
    }
    #[cfg(not(any(target_os = "linux", all(target_os = "android", target_arch = "aarch64"), windows)))]
    {
        None
    }
}

/// `RH_DEBUG_TASKS=<ms>`: report tasks that ran longer than that (the
/// time between one task start and the next, including host work).
fn task_debug(prev_deadline: Option<std::time::Instant>, budget: std::time::Duration) {
    rabbithole_tls::thread_local! {
        static LIMIT: Option<u64> = std::env::var("RH_DEBUG_TASKS").ok().and_then(|v| v.parse().ok());
        static PREV: std::cell::Cell<Option<(std::time::Instant, std::time::Duration, Option<std::time::Duration>)>> = const { std::cell::Cell::new(None) };
    }
    let Some(limit) = LIMIT.with(|l| *l) else { return };
    let now = std::time::Instant::now();
    let cpu = thread_cpu_time();
    if let Some((start, b, cpu0)) = PREV.with(|p| p.get()) {
        let took = now - start;
        if took.as_millis() as u64 >= limit {
            let over = prev_deadline.map(|d| now > d).unwrap_or(false);
            let used = match (cpu, cpu0) {
                (Some(a), Some(b)) => format!(", cpu {:?}", a.saturating_sub(b)),
                _ => String::new(),
            };
            eprintln!("[task] {:?}{} (budget {:?}{})", took, used, b, if over { ", past deadline" } else { "" });
        }
    }
    PREV.with(|p| p.set(Some((now, budget, cpu))));
}

impl Default for Realm {
    fn default() -> Self {
        Self::new()
    }
}

impl Realm {
    pub fn new() -> Realm {
        crate::sampler::start_from_env();
        crate::alloc::enable_for_this_thread();
        crate::panics::install_hook();
        let mut heap = Heap::new();
        #[cfg(feature = "gc-detector")]
        heap.set_quarantine(crate::heap::Quarantine::from_setting(std::env::var("RH_GC_QUARANTINE").ok().as_deref()));
        let (intrinsics, global) = Self::bootstrap_intrinsics(&mut heap, 0);
        let mut symbols = Vec::new();
        for (name, _) in WELL_KNOWN_SYMBOLS.iter() {
            symbols.push(SymbolInfo { description: Some(JsStr::new(&format!("Symbol.{}", name))), is_private: false, registered: false });
        }
        let mut realm = Realm {
            heap,
            intrinsics,
            symbols,
            symbol_registry: HashMap::new(),
            global,
            global_lex: Default::default(),
            jobs: VecDeque::new(),
            job_roots: Vec::new(),
            async_ctx: Value::Undefined,
            frames: Vec::new(),
            roots: Rc::new(RefCell::new(RootTable::default())),
            console_sink: None,
            compile_strings_hook: None,
            template_cache: HashMap::new(),
            native_depth: 0,
            gc_block: 0,
            native_roots: Vec::new(),
            left_realms: Vec::new(),
            array_protos_index_free: 0,
            array_iteration: Default::default(),
            parked_box: None,
            await_native: None,
            closure_shapes: None,
            new_target_stack: Vec::new(),
            gc_threshold: 200_000,
            live: LiveRealm::new(),
            gc_bytes_base: 0,
            gc_trim_pending: false,
            gc_started: GcStarted::default(),
            gc_headroom: 0,
            gc_headroom_enabled: true,
            gc_external_bytes: 0,
            gc_external_due: false,
            gc_requested: false,
            gc_idle_requested: false,
            gc_followup_enabled: false,
            gc_followup: false,
            compactor: None,
            compact_alloc: 0,
            compacted_at: 0,
            compaction_passes: 0,
            live_before: 0,
            growing_cycles: 0,
            last_compaction: None,
            gc_bytes_budget: GC_MIN_BYTES,
            gcx: GcPacing::from_env(),
            deadline: None,
            watch_origin: None,
            wait_limit: WAIT_LIMIT,
            task_budget: None,
            terminating: false,
            gc_enabled: true,
            unhandled_rejections: Vec::new(),
            muted: Default::default(),
            rejections_handled_late: Vec::new(),
            max_frames: 12_500,
            max_native_depth: 100_000,
            heap_limit: 60_000_000,
            can_block: false,
            atomics_async_waiters: 0,
            eval_site: u32::MAX,
            resume_mode: 0,
            ystar: (0, 0),
            yield_raw: false,
            host_data: None,
            slot_key: None,
            extra_roots: Vec::new(),
            ops_executed: 0,
            current_callee: None,
            join_stack: Vec::new(),
            modules: Default::default(),
            tick: if std::env::var_os("RH_GC_STRESS").is_some() { 1 } else { crate::vm::TICK_INTERVAL },
            entry_ticks: if std::env::var_os("RH_GC_STRESS").is_some() { 1 } else { crate::vm::TICK_INTERVAL },
            loop_end: None,
            #[cfg(feature = "jit")]
            jit: Default::default(),
            vstack: Vec::with_capacity(1 << 14),
            arg_buf: Vec::new(),
            mega: Vec::new(),
            regexp_pristine: None,
            regexp_last: None,
            post_native: None,
            follow_native: None,
            after_job_checkpoint: None,
            on_realm_switch: None,
            foreign_native: None,
            on_realm_collected: None,
            on_keyed_collected: None,
            weak_realms: Vec::new(),
            free_realms: Vec::new(),
            current_realm: 0,
            realm_serial: 0,
            last_realm_serial: 0,
            entry_realm: 0,
            realms: Vec::new(),
            watchdog_aborts: 0,
            watchdog_expiries: 0,
            watchdog_grace: None,
            grace_pending: None,
            expired_this_task: false,
        };
        realm.install_builtins();
        realm.gc_bytes_base = crate::alloc::thread_bytes_in_use();
        realm
    }

    /// The first objects of a realm (the prototypes the others need) and
    /// its global object; the rest is filled in by `register_builtins`.
    pub(crate) fn bootstrap_intrinsics(heap: &mut Heap, realm: u16) -> (Intrinsics, ObjectId) {
        let object_proto = heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let function_proto = heap.alloc(Object::new(
            Some(object_proto),
            ObjectKind::Native(Box::new(NativeFunction { func: |_, _, _| Ok(Value::Undefined), name: JsStr::empty(), data: None, captures: vec![], is_constructor: false, intrinsic: 0, gc_safe: false, realm })),
        ));
        let mk = |heap: &mut Heap, proto: ObjectId| heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        let array_proto = heap.alloc(Object::new(Some(object_proto), ObjectKind::Array { elements: vec![], length: 0 }));
        let string_proto = heap.alloc(Object::new(Some(object_proto), ObjectKind::String(JsStr::empty())));
        let number_proto = heap.alloc(Object::new(Some(object_proto), ObjectKind::Number(0.0)));
        let boolean_proto = heap.alloc(Object::new(Some(object_proto), ObjectKind::Boolean(false)));
        let symbol_proto = mk(heap, object_proto);
        let bigint_proto = mk(heap, object_proto);
        let error_proto = mk(heap, object_proto);
        let iterator_proto = mk(heap, object_proto);
        let array_iterator_proto = mk(heap, iterator_proto);
        let generator_proto = mk(heap, iterator_proto);
        let async_generator_proto = mk(heap, object_proto);
        let promise_proto = mk(heap, object_proto);
        let global = mk(heap, object_proto);
        let intrinsics = Intrinsics {
            object_proto,
            function_proto,
            array_proto,
            string_proto,
            number_proto,
            boolean_proto,
            symbol_proto,
            bigint_proto,
            error_proto,
            iterator_proto,
            array_iterator_proto,
            generator_proto,
            async_generator_proto,
            promise_proto,
            promise_ctor: object_proto,
            object_ctor: object_proto,
            array_ctor: object_proto,
            function_ctor: object_proto,
            eval_fn: object_proto,
            others: HashMap::default(),
        };
        (intrinsics, global)
    }

    /// Fill the running realm's intrinsics and global object.
    pub(crate) fn install_builtins(&mut self) {
        crate::builtins::register_builtins(self);
        self.mark_intrinsics();
        let (ap, gp) = (self.intrinsics.array_proto, self.intrinsics.generator_proto);
        for name in ["forEach", "map", "filter", "some", "every", "find", "findIndex", "findLast", "findLastIndex", "reduce", "reduceRight"] {
            self.mark_gc_safe(ap, name);
        }
        for name in ["next", "return", "throw"] {
            self.mark_gc_safe(gp, name);
        }
    }

    /// Tag the built-ins the interpreter inlines (see `vm::INTRINSIC_*`).
    fn mark_intrinsics(&mut self) {
        let string_ctor = self.obj(self.intrinsics.string_proto).props.get(&PropertyKey::str("constructor")).map(|p| p.value.clone());
        let math = self.obj(self.global).props.get(&PropertyKey::str("Math")).map(|p| p.value.clone());
        let object_ctor = self.obj(self.intrinsics.object_proto).props.get(&PropertyKey::str("constructor")).map(|p| p.value.clone());
        let array_ctor = self.obj(self.intrinsics.array_proto).props.get(&PropertyKey::str("constructor")).map(|p| p.value.clone());
        let marks = [
            (Some(Value::Object(self.intrinsics.object_proto)), "hasOwnProperty", crate::vm::INTRINSIC_HAS_OWN),
            (object_ctor, "is", crate::vm::INTRINSIC_OBJECT_IS),
            (array_ctor, "isArray", crate::vm::INTRINSIC_IS_ARRAY),
            (math.clone(), "round", crate::vm::INTRINSIC_ROUND),
            (Some(Value::Object(self.global)), "isNaN", crate::vm::INTRINSIC_IS_NAN),
            (Some(Value::Object(self.intrinsics.string_proto)), "charCodeAt", crate::vm::INTRINSIC_CHAR_CODE_AT),
            (string_ctor, "fromCharCode", crate::vm::INTRINSIC_FROM_CHAR_CODE),
            (math, "imul", crate::vm::INTRINSIC_IMUL),
            (Some(Value::Object(self.intrinsics.function_proto)), "call", crate::vm::INTRINSIC_FN_CALL),
            (Some(Value::Object(self.intrinsics.function_proto)), "apply", crate::vm::INTRINSIC_FN_APPLY),
        ];
        for (holder, name, tag) in marks {
            let Some(V::Object(h)) = holder.as_ref().map(Value::v) else { continue };
            let Some(V::Object(f)) = (self.obj(h).props.get(&PropertyKey::str(name)).map(|p| p.value.clone())).as_ref().map(Value::v) else { continue };
            if let ObjectKind::Native(n) = &mut self.obj_mut(f).kind {
                n.intrinsic = tag;
            }
        }
    }

    // ------------------------------------------------------------ objects

    pub fn alloc(&mut self, obj: Object) -> ObjectId {
        self.heap.alloc(obj)
    }

    pub fn obj(&self, id: ObjectId) -> &Object {
        self.heap.get(id)
    }

    pub fn obj_mut(&mut self, id: ObjectId) -> &mut Object {
        self.heap.get_mut(id)
    }

    pub fn global(&self) -> ObjectId {
        self.global
    }

    pub fn new_object(&mut self) -> ObjectId {
        let proto = self.intrinsics.object_proto;
        self.alloc(Object::new(Some(proto), ObjectKind::Ordinary))
    }

    pub fn new_object_with_proto(&mut self, proto: Option<ObjectId>) -> ObjectId {
        self.alloc(Object::new(proto, ObjectKind::Ordinary))
    }

    pub fn new_array(&mut self, values: Vec<Value>) -> ObjectId {
        let proto = self.intrinsics.array_proto;
        let length = values.len() as u32;
        self.alloc(Object::new(Some(proto), ObjectKind::Array { elements: values, length }))
    }

    pub fn new_array_value(&mut self, values: Vec<Value>) -> Value {
        Value::Object(self.new_array(values))
    }

    pub fn new_string(&mut self, s: &str) -> Value {
        Value::String(JsStr::new(s))
    }

    pub fn new_native_function(&mut self, name: &str, arity: u32, func: NativeFn) -> ObjectId {
        self.new_native_function_full(name, arity, func, None, Vec::new(), false)
    }

    /// Native function with captured Rust data and/or captured JS values
    /// (kept alive by the GC).
    pub fn new_native_function_full(&mut self, name: &str, arity: u32, func: NativeFn, data: Option<Rc<dyn Any>>, captures: Vec<Value>, is_constructor: bool) -> ObjectId {
        let proto = self.intrinsics.function_proto;
        // One string for the function and its `name` property, the instance
        // that equal property keys use too.
        let name = JsStr::intern(name);
        let length = Property::data(Value::Number(arity as f64), CONFIGURABLE);
        let prop = Property::data(Value::String(name.clone()), CONFIGURABLE);
        let shape = self.closure_shapes().ln.clone();
        let mut obj = Object::new(Some(proto), ObjectKind::Native(Box::new(NativeFunction { func, name, data, captures, is_constructor, intrinsic: 0, gc_safe: false, realm: self.current_realm })));
        obj.props.replace_keeping_flags(crate::shape::PropertyMap::with_shape_exact(shape, &[length, prop], 0));
        self.alloc(obj)
    }

    /// Native constructor: creates the `prototype` object (with `constructor`
    /// back-link) using `proto` as the prototype object's prototype.
    pub fn new_native_constructor(&mut self, name: &str, arity: u32, func: NativeFn, prototype: ObjectId) -> ObjectId {
        let f = self.new_native_function_full(name, arity, func, None, Vec::new(), true);
        self.obj_mut(f).props.insert(names::prototype(), Property::data(Value::Object(prototype), 0));
        self.obj_mut(prototype).props.insert(PropertyKey::str("constructor"), Property::data(Value::Object(f), HIDDEN));
        f
    }

    /// Data captured by the native function currently executing (looked up on the callee object).
    pub fn native_data<T: 'static>(&self, func: ObjectId) -> Option<Rc<T>> {
        match &self.obj(func).kind {
            ObjectKind::Native(n) => n.data.clone().and_then(|d| d.downcast::<T>().ok()),
            _ => None,
        }
    }

    pub fn native_captures(&self, func: ObjectId) -> Vec<Value> {
        match &self.obj(func).kind {
            ObjectKind::Native(n) => n.captures.clone(),
            _ => Vec::new(),
        }
    }

    /// The first captured value of `func`.
    pub(crate) fn native_capture(&self, func: ObjectId) -> Option<Value> {
        match &self.obj(func).kind {
            ObjectKind::Native(n) => n.captures.first().cloned(),
            _ => None,
        }
    }

    pub fn current_native(&self) -> Option<ObjectId> {
        self.current_callee
    }

    /// Define a data property (own) with the given flags.
    pub fn define_property(&mut self, obj: ObjectId, key: impl Into<PropertyKey>, value: Value, flags: u8) {
        self.unlazy(obj);
        self.obj_mut(obj).props.insert(key.into(), Property::data(value, flags));
    }

    /// Define a method (non-enumerable).
    pub fn define_method(&mut self, obj: ObjectId, name: &str, arity: u32, func: NativeFn) -> ObjectId {
        let f = self.new_native_function(name, arity, func);
        self.define_property(obj, name, Value::Object(f), HIDDEN);
        f
    }

    pub fn define_symbol_method(&mut self, obj: ObjectId, sym: SymbolId, name: &str, arity: u32, func: NativeFn) -> ObjectId {
        let f = self.new_native_function(name, arity, func);
        self.define_property(obj, sym, Value::Object(f), HIDDEN);
        f
    }

    pub fn define_accessor(&mut self, obj: ObjectId, key: impl Into<PropertyKey>, getter: Option<NativeFn>, setter: Option<NativeFn>, flags: u8) {
        let key = key.into();
        let name = match &key {
            PropertyKey::String(s) => s.to_rust_string(),
            PropertyKey::Symbol(s) => format!("[{}]", self.symbol_description(*s)),
        };
        let g = getter.map(|f| Value::Object(self.new_native_function(&format!("get {}", name), 0, f)));
        let s = setter.map(|f| Value::Object(self.new_native_function(&format!("set {}", name), 1, f)));
        self.unlazy(obj);
        self.obj_mut(obj).props.insert(key, Property::accessor(g, s, flags));
    }

    pub fn define_accessor_values(&mut self, obj: ObjectId, key: impl Into<PropertyKey>, getter: Option<Value>, setter: Option<Value>, flags: u8) {
        self.unlazy(obj);
        self.obj_mut(obj).props.insert(key.into(), Property::accessor(getter, setter, flags));
    }

    pub fn define_global(&mut self, name: &str, value: Value) {
        let g = self.global;
        self.define_property(g, name, value, HIDDEN);
    }

    /// Host data for `obj`; `holds` says what it refers to.
    pub fn set_host_data(&mut self, obj: ObjectId, data: Box<dyn Any>, holds: Holds) {
        let o = self.obj_mut(obj);
        o.kind = ObjectKind::Host(data);
        o.props.set_traced_host(matches!(holds, Holds::Objects | Holds::NodeAndObjects));
    }

    /// Host data for an object with an indexed getter: array-index keys are
    /// answered by the installed [`crate::heap::IndexedHostHook`].
    pub fn set_indexed_host_data(&mut self, obj: ObjectId, data: Box<dyn Any>, holds: Holds) {
        self.set_host_data(obj, data, holds);
        self.obj_mut(obj).set_indexed(true);
    }

    /// The host keeps something under the number of `obj` that must go with
    /// it (see [`Realm::on_keyed_collected`]).
    pub fn set_host_keyed(&mut self, obj: ObjectId) {
        self.obj_mut(obj).props.set_host_keyed();
    }

    pub fn host_data<T: 'static>(&self, obj: ObjectId) -> Option<&T> {
        match &self.obj(obj).kind {
            ObjectKind::Host(d) => d.downcast_ref::<T>(),
            _ => None,
        }
    }

    pub fn host_data_mut<T: 'static>(&mut self, obj: ObjectId) -> Option<&mut T> {
        match &mut self.obj_mut(obj).kind {
            ObjectKind::Host(d) => d.downcast_mut::<T>(),
            _ => None,
        }
    }

    pub fn set_class_name(&mut self, obj: ObjectId, name: &str) {
        self.obj_mut(obj).set_class_name(name);
    }

    // ------------------------------------------------------------ symbols

    pub fn new_symbol(&mut self, description: Option<JsStr>) -> SymbolId {
        self.symbols.push(SymbolInfo { description, is_private: false, registered: false });
        SymbolId((self.symbols.len() - 1) as u32)
    }

    pub fn new_private_symbol(&mut self, description: JsStr) -> SymbolId {
        self.symbols.push(SymbolInfo { description: Some(description), is_private: true, registered: false });
        SymbolId((self.symbols.len() - 1) as u32)
    }

    pub fn symbol_for(&mut self, key: JsStr) -> SymbolId {
        if let Some(s) = self.symbol_registry.get(&key) {
            return *s;
        }
        self.symbols.push(SymbolInfo { description: Some(key.clone()), is_private: false, registered: true });
        let id = SymbolId((self.symbols.len() - 1) as u32);
        self.symbol_registry.insert(key, id);
        id
    }

    pub fn symbol_key_for(&self, sym: SymbolId) -> Option<JsStr> {
        let info = &self.symbols[sym.0 as usize];
        if info.registered {
            info.description.clone()
        } else {
            None
        }
    }

    pub fn symbol_description(&self, sym: SymbolId) -> String {
        self.symbols.get(sym.0 as usize).and_then(|s| s.description.as_ref()).map(|d| d.to_rust_string()).unwrap_or_default()
    }

    /// Embedder data tied to an ordinary object, which keeps its kind,
    /// prototype and properties. Scripts can neither see nor forge it: it
    /// hangs off a private symbol that is never handed out, so a proxy of
    /// the object or an object inheriting from it does not have it.
    pub fn slot(&self, obj: ObjectId) -> Option<ObjectId> {
        let key = PropertyKey::Symbol(self.slot_key?);
        self.obj(obj).props.get(&key).and_then(|p| p.value.as_object())
    }

    /// Give `obj` its slot, holding `data` for as long as `obj` lives. An
    /// object is given one only once: None, and `data` is dropped, when it
    /// has a slot already. The data may not refer to objects.
    pub fn set_slot(&mut self, obj: ObjectId, data: Box<dyn Any>) -> Option<ObjectId> {
        if self.slot(obj).is_some() {
            return None;
        }
        let key = match self.slot_key {
            Some(key) => key,
            None => {
                let key = self.new_private_symbol(JsStr::new("slot"));
                *self.slot_key.insert(key)
            }
        };
        let holder = self.new_object_with_proto(None);
        self.set_host_data(holder, data, Holds::Nothing);
        self.obj_mut(obj).props.insert(PropertyKey::Symbol(key), Property::data(Value::Object(holder), 0));
        Some(holder)
    }

    pub fn is_private_symbol(&self, sym: SymbolId) -> bool {
        self.symbols.get(sym.0 as usize).map(|s| s.is_private).unwrap_or(false)
    }

    // ------------------------------------------------------------- errors

    pub fn error_proto_for(&self, kind: &str) -> ObjectId {
        match kind {
            "Error" => self.intrinsics.error_proto,
            other => self.intrinsics.others.get(format!("{}Prototype", other).as_str()).copied().unwrap_or(self.intrinsics.error_proto),
        }
    }

    /// Create an error object of the given kind ("TypeError", ...).
    pub fn new_error(&mut self, kind: &str, message: &str) -> Value {
        let proto = self.error_proto_for(kind);
        let id = self.alloc(Object::new(Some(proto), ObjectKind::Error));
        self.define_property(id, "message", Value::str(message), HIDDEN);
        self.note_new_error(id);
        let stack = self.build_stack_string(kind, message);
        if error_log_enabled() {
            let snippet = self.frames.last().and_then(|f| {
                let code = f.code();
                let src = code.source.as_ref()?;
                let pos = code.position_at(f.pc.saturating_sub(1));
                let line = src.lines().nth(pos.line.saturating_sub(1) as usize)?;
                let chars: Vec<char> = line.chars().collect();
                let c = (pos.column as usize).saturating_sub(1).min(chars.len());
                let a = c.saturating_sub(160);
                let b = (c + 80).min(chars.len());
                Some(format!("{}<<HERE>>{}", chars[a..c].iter().collect::<String>(), chars[c..b].iter().collect::<String>()))
            });
            log_engine_error(&stack, snippet.as_deref());
        }
        self.define_property(id, "stack", Value::String(JsStr::new(&stack)), HIDDEN);
        Value::Object(id)
    }

    pub fn throw_type_error(&mut self, message: &str) -> Value {
        self.new_error("TypeError", message)
    }
    pub fn throw_range_error(&mut self, message: &str) -> Value {
        self.new_error("RangeError", message)
    }
    pub fn throw_reference_error(&mut self, message: &str) -> Value {
        self.new_error("ReferenceError", message)
    }
    pub fn throw_syntax_error(&mut self, message: &str) -> Value {
        self.new_error("SyntaxError", message)
    }

    pub fn type_error<T>(&mut self, message: &str) -> Result<T, Value> {
        Err(self.new_error("TypeError", message))
    }
    pub fn range_error<T>(&mut self, message: &str) -> Result<T, Value> {
        Err(self.new_error("RangeError", message))
    }

    /// The script file, line and column the innermost running JavaScript
    /// frame whose file satisfies `wanted` is at.
    pub fn current_position(&self, wanted: impl Fn(&str) -> bool) -> Option<(String, u32, u32)> {
        let f = self.frames.iter().rev().find(|f| wanted(&f.code().filename))?;
        let pos = f.code().position_at(f.pc.saturating_sub(1));
        Some((f.code().filename.to_string(), pos.line as u32, pos.column as u32))
    }

    /// Render a stack trace from the current frames.
    pub fn build_stack_string(&self, kind: &str, message: &str) -> String {
        let mut s = if message.is_empty() { kind.to_string() } else { format!("{}: {}", kind, message) };
        for f in self.frames.iter().rev().take(32) {
            let pos = f.code().position_at(f.pc.saturating_sub(1));
            let name = if f.code().name.is_empty() { "<anonymous>".to_string() } else { f.code().name.to_rust_string() };
            s.push_str(&format!("\n    at {} ({}:{}:{})", name, f.code().filename, pos.line, pos.column));
        }
        s
    }

    // ------------------------------------------------------------- roots

    /// A GC root slot holding `v` for the rest of the running `gc_safe`
    /// native (see [`NativeFunction::gc_safe`]); update it with
    /// [`Realm::set_native_root`].
    pub fn native_root(&mut self, v: Value) -> usize {
        self.native_roots.push(v);
        self.native_roots.len() - 1
    }

    /// Run `f` with `held` as roots. What `f` adds to `native_roots` goes with them.
    #[inline]
    pub(crate) fn holding<const N: usize, T>(&mut self, held: [&Value; N], f: impl FnOnce(&mut Realm) -> T) -> T {
        let mark = self.native_roots.len();
        self.native_roots.extend(held.into_iter().cloned());
        let r = f(self);
        self.native_roots.truncate(mark);
        r
    }

    /// Run `f` in the async context `ctx`.
    pub(crate) fn in_async_ctx<T>(&mut self, ctx: Value, f: impl FnOnce(&mut Realm) -> T) -> T {
        let saved = std::mem::replace(&mut self.async_ctx, ctx);
        if saved.is_undefined() {
            let r = f(self);
            self.async_ctx = saved;
            return r;
        }
        let r = self.holding([&saved], f);
        self.async_ctx = saved;
        r
    }

    pub fn set_native_root(&mut self, slot: usize, v: Value) {
        if let Some(s) = self.native_roots.get_mut(slot) {
            *s = v;
        }
    }

    /// Let the collector run while the built-in `holder[name]` calls back
    /// into JavaScript (it must follow the rules of
    /// [`NativeFunction::gc_safe`]).
    /// Tests: a full collection now, if the realm runs in a collector stress
    /// mode and a collection could really run here: `maybe_gc` does nothing
    /// while a native that is not `gc_safe` is on the stack (`gc_block`), and
    /// so does this. `point` numbers the call site (see `HOOK_COLLECTS`).
    #[cfg(test)]
    pub(crate) fn test_collect_here(&mut self, point: usize) {
        if self.gcx.stress != 0 && self.gc_enabled && self.gc_block == 0 {
            HOOK_COLLECTS.with(|c| {
                let mut a = c.get();
                a[point] += 1;
                c.set(a);
            });
            self.gc();
        }
    }

    /// Like [`Realm::mark_gc_safe`] for a native function object at hand.
    pub fn set_gc_safe(&mut self, f: ObjectId) {
        if let ObjectKind::Native(n) = &mut self.obj_mut(f).kind {
            n.gc_safe = true;
        }
    }

    pub fn mark_gc_safe(&mut self, holder: ObjectId, name: &str) {
        let Some(V::Object(f)) = self.obj(holder).props.get(&PropertyKey::str(name)).map(|p| p.value.clone()).as_ref().map(Value::v) else { return };
        if let ObjectKind::Native(n) = &mut self.obj_mut(f).kind {
            n.gc_safe = true;
        }
    }

    pub fn root(&mut self, value: Value) -> Root {
        let mut t = self.roots.borrow_mut();
        t.next += 1;
        let id = t.next;
        t.values.insert(id, value.clone());
        Root { id, table: self.roots.clone(), value }
    }

    pub fn root_object(&mut self, id: ObjectId) -> Root {
        self.root(Value::Object(id))
    }

    /// Install the host's HostEnsureCanCompileStrings check.
    pub fn set_compile_strings_hook(&mut self, hook: CompileStringsHook) {
        self.compile_strings_hook = Some(hook);
    }

    /// HostEnsureCanCompileStrings for `kind` (`"eval"`, `"Function"`).
    #[inline]
    pub fn ensure_can_compile_strings(&mut self, kind: &str, source: &str) -> crate::interop::JsResult<()> {
        match self.compile_strings_hook {
            None => Ok(()),
            Some(hook) => hook(self, kind, source),
        }
    }

    // ------------------------------------------------------------ console

    pub fn set_console_sink(&mut self, sink: ConsoleSink) {
        self.console_sink = Some(sink);
    }

    pub fn console_emit(&mut self, level: &str, text: String) {
        match &mut self.console_sink {
            Some(s) => s(level, text),
            None => eprintln!("[console.{}] {}", level, text),
        }
    }

    // --------------------------------------------------------------- GC

    /// Every object the collector must keep besides what they reference:
    /// intrinsics, the global, frames and their value stack, queued and
    /// running jobs, handles, host roots, ...
    fn gc_roots(&self) -> Vec<ObjectId> {
        let mut roots: Vec<ObjectId> = Vec::with_capacity(1024 + self.extra_roots.len());
        let i = &self.intrinsics;
        roots.extend([
            i.object_proto, i.function_proto, i.array_proto, i.string_proto, i.number_proto, i.boolean_proto, i.symbol_proto,
            i.bigint_proto, i.error_proto, i.iterator_proto, i.array_iterator_proto, i.generator_proto, i.async_generator_proto,
            i.promise_proto, i.promise_ctor, i.object_ctor, i.array_ctor, i.function_ctor, i.eval_fn, self.global,
        ]);
        roots.extend(i.others.values().copied());
        self.trace_realms(&mut roots);
        for (v, _) in self.global_lex.values() {
            if let V::Object(o) = v.v() {
                roots.push(o);
            }
        }
        for f in &self.frames {
            crate::heap::visit_frame(f, &mut |o| roots.push(o));
        }
        roots.extend(self.vstack.iter().filter_map(|v| v.as_object()));
        let mut tmp = Vec::new();
        for j in &self.jobs {
            match j {
                Job::Reaction { reaction, argument, .. } => {
                    trace_reaction(reaction, &mut tmp);
                    tmp.push(argument.clone());
                }
                Job::ResolveThenable { promise, thenable, then, ctx } => {
                    tmp.push(ctx.clone());
                    tmp.push(Value::Object(*promise));
                    tmp.push(thenable.clone());
                    tmp.push(then.clone());
                }
                Job::Callback { func, this, args, ctx } => {
                    tmp.push(ctx.clone());
                    tmp.push(func.clone());
                    tmp.push(this.clone());
                    tmp.extend(args.iter().cloned());
                }
            }
        }
        tmp.extend(self.roots.borrow().values.values().cloned());
        roots.extend(self.extra_roots.iter().filter_map(|v| v.as_object()));
        roots.extend(self.native_roots.iter().filter_map(|v| v.as_object()));
        for r in &self.job_roots {
            roots.extend(r.iter().filter_map(|v| v.as_object()));
        }
        tmp.push(self.async_ctx.clone());
        tmp.extend(self.new_target_stack.iter().cloned());
        roots.extend(self.muted.errors);
        roots.extend(self.unhandled_rejections.iter().copied());
        roots.extend(self.rejections_handled_late.iter().copied());
        // (A weak realm's templates live with it, see `prepare_weak_realms`.)
        let weak = |r: u16| self.weak_realms.get(r as usize).is_some_and(Option::is_some) && r != self.current_realm;
        roots.extend(self.template_cache.values().filter(|(_, r, w)| !weak(*r) && w.alive()).map(|(o, _, _)| *o));
        self.modules.trace(&mut tmp, |r| !weak(r));
        roots.extend(self.current_callee);
        roots.extend(self.await_native);
        roots.extend(tmp.iter().filter_map(|v| v.as_object()));
        roots
    }

    /// The roots of a cycle that starts now.
    fn cycle_roots(&mut self) -> Vec<ObjectId> {
        #[cfg(feature = "gc-detector")]
        if self.heap.has_quarantine() {
            self.heap.note_script(self.build_stack_string("", ""));
        }
        let mut roots = self.gc_roots();
        self.gcx.stack_roots = 0;
        self.gcx.exact_running = false;
        if !self.something_runs() {
            self.gcx.exact_running = self.gcx.exact_owed.take().is_some();
        } else {
            if self.gcx.scan {
                if let Some(top) = crate::conservative::stack_top() {
                    self.gcx.stack_roots = crate::conservative::stack_roots(&self.heap, top, &mut roots);
                }
            }
            // (Also in the test mode that leaves the stack out: the cycles come as in the others.)
            if (self.gcx.stack_roots > 0 || !self.gcx.scan) && self.gcx.exact_owed.is_none() {
                self.gcx.exact_owed = Some(std::time::Instant::now());
            }
        }
        roots
    }

    /// Whether the last cycle had roots from the native stack: it may have kept
    /// objects that nothing uses.
    #[cfg(test)]
    pub(crate) fn stack_was_read(&self) -> bool {
        self.gcx.stack_roots > 0
    }

    /// Whether a cycle with exact roots is owed or under way.
    pub fn exact_cycle_pending(&self) -> bool {
        self.gcx.exact_owed.is_some() || self.gcx.exact_running
    }

    /// The cycle owed starts when the running task ends.
    pub fn hasten_exact_cycle(&mut self) {
        self.gcx.exact_soon = self.gcx.exact_owed.is_some();
    }

    /// The cycle owed, to its end or until `deadline`; for a host that has
    /// nothing to do and no idle slices to give. Returns whether more remains.
    pub fn finish_owed_gc(&mut self, deadline: std::time::Instant) -> bool {
        while self.exact_cycle_pending() && self.gc_idle_slices_work() && self.gc_block == 0 && !self.something_runs() {
            if std::time::Instant::now() >= deadline {
                return true;
            }
            self.gc_idle(deadline);
        }
        false
    }

    /// The host calls this after a task, with nothing running. A number on the
    /// native stack that equals the number of an object keeps that object (and
    /// all it refers to) in every cycle that starts while the number is there,
    /// so one cycle with exact roots follows a cycle that read the stack. Idle
    /// time has it first ([`Realm::gc_idle`]); a page that has none, or whose
    /// idle slices do nothing, gets it here, a slice after each task.
    pub fn gc_after_task(&mut self) {
        if !self.exact_cycle_pending() || !self.gc_enabled || self.gc_block != 0 || self.gcx.no_gc || self.something_runs() {
            return;
        }
        // (Once it has started it goes on.)
        if !self.gcx.exact_soon && self.gc_idle_slices_work() && self.gcx.exact_owed.is_some_and(|since| since.elapsed() < GC_EXACT_WAIT) {
            return;
        }
        if !self.gcx.incremental {
            self.gc();
            return;
        }
        let deadline = std::time::Instant::now() + self.gcx.slice;
        // (The cycle that read the stack may still be under way.)
        while self.exact_cycle_pending() && self.gc_slice(crate::heap::GcBudget::until(deadline), false) && std::time::Instant::now() < deadline {}
    }

    /// A script or a native is running: native code may hold values.
    fn something_runs(&self) -> bool {
        !self.frames.is_empty() || self.native_depth > 0
    }

    /// Whether a cycle can start here. Where the stack cannot be read none starts
    /// while something runs: it waits until nothing does, and a script that goes on
    /// allocating meets the limits of [`Realm::check_watchdog`].
    fn cycle_can_start(&self) -> bool {
        !self.gcx.scan || !self.something_runs() || crate::conservative::stack_top().is_some()
    }

    /// A cycle waits for the running script to end ([`Realm::cycle_can_start`]),
    /// and the script allocated too much meanwhile.
    #[cold]
    fn allocated_while_blocked(&self) -> bool {
        let slots = (self.heap.allocated_since_gc * crate::heap::SLOT_BYTES) as isize;
        !self.cycle_can_start() && crate::alloc::thread_bytes_in_use() - self.gc_bytes_base + slots > self.gcx.blocked_bytes
    }

    /// The heap is over its limits.
    #[inline]
    pub(crate) fn heap_is_full(&self) -> bool {
        self.heap.live_count > self.heap_limit || (self.gc_requested && self.allocated_while_blocked())
    }

    /// Collect, then shrink the object table (memory trim).
    pub fn gc_and_shrink(&mut self) -> usize {
        self.gc_headroom = 0;
        let freed = self.gc();
        self.flush_cold_code();
        self.heap.shrink_slots();
        freed
    }

    /// `RH_FLUSH_STRESS` (tests): after every collection, send the code of
    /// every closure that no frame is running back to its lazy function,
    /// whatever its age, native code included. Off by default.
    fn flush_stress(&mut self) {
        if !crate::heap::flush_stress_enabled() || !crate::heap::flush_enabled() {
            return;
        }
        let running: Vec<usize> = self.frames.iter().map(|f| f.code.as_ptr() as usize).collect();
        let rule = crate::heap::FlushRule { now: self.heap.gc_cycles, min_age: 0, native: true, running: &running };
        self.heap.flush_with(rule);
    }

    /// Put the cold compiled code of closures back on their lazy functions
    /// (see `heap::flush_closure`), when no script runs; returns the closures
    /// affected.
    pub fn flush_cold_code(&mut self) -> usize {
        if !crate::heap::flush_enabled() || !self.frames.is_empty() || self.native_depth > 0 {
            return 0;
        }
        self.heap.flush_cold_code()
    }

    /// Slots of object-table capacity (length is `heap_report().1`).
    pub fn heap_slot_capacity(&self) -> usize {
        self.heap.slot_capacity()
    }

    /// (live objects, heap slots, bytes this thread has allocated and not freed).
    pub fn heap_report(&self) -> (usize, usize, isize) {
        (self.heap.live_objects(), self.heap.len(), crate::alloc::thread_bytes_in_use())
    }

    /// Walk the live heap once and measure where its memory goes (on
    /// demand diagnostics; see [`crate::heap::HeapCensus`]).
    pub fn heap_census(&self) -> crate::heap::HeapCensus {
        self.heap.census()
    }

    /// Run a full garbage collection now (finishing an incremental cycle
    /// in progress first); returns the objects freed.
    pub fn gc(&mut self) -> usize {
        if !self.cycle_can_start() {
            self.gc_requested = true;
            return 0;
        }
        let t0 = std::time::Instant::now();
        self.note_gc_start();
        self.heap.finish_cycle();
        self.gc_requested = false;
        // Nothing is allocated while this cycle runs.
        self.gcx.cycle_alloc = self.heap.allocated_total;
        self.reap_realms();
        let mut roots = self.cycle_roots();
        self.prepare_weak_realms(&mut roots);
        if crate::gcstats::enabled() {
            crate::gcstats::record_phase(0, t0.elapsed());
        }
        let freed = self.heap.collect(&roots);
        if crate::gcstats::enabled() {
            crate::gcstats::record_pause(t0.elapsed(), false);
        }
        self.reap_realms();
        self.gc_cycle_done(t0);
        freed
    }

    /// Count `bytes` the host holds for heap objects that may now be
    /// garbage (a weak realm's documents, styles and layout) towards the
    /// growth that triggers the next collection: those bytes are not this
    /// thread's accounted allocations, so without this a page that drops
    /// frames while allocating little never collects them.
    pub fn note_external_bytes(&mut self, bytes: isize) {
        self.gc_external_bytes += bytes.max(0);
        // Past the budget: a collection is due, even if the script reaches
        // few safe points outside natives (see `call_native`).
        if self.gc_external_bytes > self.gc_bytes_budget.max(GC_EXTERNAL_MIN_BYTES) {
            self.gc_external_due = true;
        }
    }

    /// Give back `bytes` noted with [`Realm::note_external_bytes`] that the
    /// host has released itself.
    pub fn release_external_bytes(&mut self, bytes: isize) {
        self.gc_external_bytes = (self.gc_external_bytes - bytes.max(0)).max(0);
        if self.gc_external_bytes <= self.gc_bytes_budget.max(GC_EXTERNAL_MIN_BYTES) {
            self.gc_external_due = false;
        }
    }

    /// A collection is wanted: the next safe points run it in slices.
    pub fn request_collection(&mut self) {
        self.gc_requested = true;
    }

    /// A collection is due whatever the heap grew by.
    pub(crate) fn collection_wanted(&self) -> bool {
        self.gc_external_due || self.gc_requested
    }

    /// Collect now, from within a native that is not `gc_safe`, to get back
    /// what garbage holds. `held` are the heap values its Rust frames still
    /// use. Nothing is done (false) while another native forbids it.
    ///
    /// The callers' values are roots already: [`Realm::gc_roots`] walks every
    /// frame and the whole value stack, a call from script leaves `this` and
    /// the arguments on that stack while the native runs, and compiled code
    /// keeps its registers in the same slots.
    pub fn collect_in_native(&mut self, held: &[Value]) -> bool {
        if !self.gc_enabled || self.gc_block != 1 {
            return false;
        }
        let mark = self.native_roots.len();
        self.native_roots.extend_from_slice(held);
        self.native_roots.extend(self.current_callee.map(Value::Object));
        self.gc_block -= 1;
        self.gc();
        self.gc_block += 1;
        self.native_roots.truncate(mark);
        true
    }

    /// The host data of every object that [`Realm::collect_in_native`], just
    /// called with the same `held`, kept only for a number on the native stack.
    /// (No cycle runs, and nothing is freed.)
    pub fn for_each_kept_by_stack(&mut self, held: &[Value], f: &mut dyn FnMut(&dyn Any)) {
        if self.gcx.stack_roots == 0 || self.heap.phase() != crate::heap::GcPhase::Idle {
            return;
        }
        let mut roots = self.gc_roots();
        roots.extend(held.iter().filter_map(|v| v.as_object()));
        self.prepare_weak_realms(&mut roots);
        self.heap.visit_unreached(&roots, f);
    }

    /// How much more scripts may allocate until the next cycle, by what the
    /// one that ends now took from them.
    fn set_headroom(&mut self) {
        let now = std::time::Instant::now();
        let since = now - std::mem::replace(&mut self.gcx.last_done, now);
        let max = if self.gc_headroom_enabled { GC_HEADROOM_MAX.load(std::sync::atomic::Ordering::Relaxed) } else { 0 };
        self.gc_headroom = next_headroom(self.gc_headroom, self.gcx.busy_work, since, max);
    }

    /// Thresholds for the next cycle, from the heap left by this one.
    fn gc_cycle_done(&mut self, cycle_start: std::time::Instant) {
        let was_exact = std::mem::take(&mut self.gcx.exact_running);
        self.gcx.exact_soon &= self.gcx.exact_owed.is_some();
        self.flush_stress();
        let keyed = self.heap.withheld();
        if !keyed.is_empty() && self.on_keyed_collected.is_none_or(|forget| forget(self, &keyed)) {
            self.heap.release_withheld();
        }
        // Sites of sources that died are forgotten (their arrays are no longer roots).
        self.template_cache.retain(|_, (_, _, w)| w.alive());
        let freed = self.heap.last_freed;
        // A cycle that freed most of a large table leaves its survivors spread over
        // slot numbers that were just in use (the objects made at the end of the
        // burst, mostly garbage by the time the next cycle runs): one more cycle
        // then lets the table's empty tail go. Never a second one for that, and
        // none once a follow-up has run. (The cycle owed after one that read the
        // stack does not count as one: it frees what that one left of the burst.)
        let pending = std::mem::take(&mut self.gc_followup);
        if self.gc_followup_enabled && (!pending || was_exact) && (pending || freed >= GC_FOLLOWUP_MIN_FREED) && self.heap.live_count * 8 <= self.heap.len() {
            self.gc_followup = true;
        }
        let g = self.gcx.growth;
        // The objects allocated while an incremental cycle ran are all kept
        // by it (allocated black), so a busy page's count after the cycle
        // is mostly garbage that the next cycle frees; sizing the next
        // trigger from it made every cycle later and longer. With a cap set
        // (devices with little memory) the trigger follows the objects the
        // cycle itself found alive.
        let during = self.heap.allocated_total.saturating_sub(self.gcx.cycle_alloc);
        let live = if GC_MAX_OBJECTS.load(std::sync::atomic::Ordering::Relaxed) == usize::MAX { self.heap.live_count } else { self.heap.live_count.saturating_sub(during) };
        self.gc_threshold = capped_gc_threshold((live.max(50_000) * g / 100).max(freed / 2), live);
        let in_use = crate::alloc::thread_bytes_in_use();
        if let Some(log) = GC_LOG.get() {
            log(&format!(
                "gc cycle {:.1}ms slices={} freed={freed} live={} found_alive={live} slots={} threshold={} in_use={}",
                cycle_start.elapsed().as_secs_f64() * 1000.0,
                self.gcx.slices,
                self.heap.live_count,
                self.heap.len(),
                self.gc_threshold,
                in_use
            ));
        }
        if crate::gcstats::enabled() {
            crate::gcstats::record_cycle(self.gcx.stack_roots);
        }
        if std::env::var_os("RH_GC_TRACE").is_some() {
            let p = &self.gcx;
            eprintln!(
                "[gc] cycle {:.1}ms slices={} max_slice={:.2}ms work={:.2}ms freed={freed} live={} heap_slots={} stack_roots={} in_use_before={} in_use_after={in_use}",
                cycle_start.elapsed().as_secs_f64() * 1000.0,
                p.slices,
                p.max_slice.as_secs_f64() * 1000.0,
                p.work.as_secs_f64() * 1000.0,
                self.heap.live_count,
                self.heap.len(),
                p.stack_roots,
                self.gc_bytes_base + self.gc_bytes_budget,
            );
        }
        // A big heap that is never idle gets its equal strings shared and
        // its vector slack trimmed in small slices between tasks, after
        // every few cycles (see `paced_compaction`); no cold-code flush. Not
        // before as many objects as are alive were made since the last pass:
        // most of what it would walk is what that one left compact.
        // Nor while the heap still grows by much (a page that loads): what comes next is
        // walked in the same pass then; for some cycles only, as a heap may grow for good.
        let turned_over = self.compacted_at == 0 || self.heap.allocated_total - self.compacted_at >= self.heap.live_count;
        let steady = self.heap.live_count <= self.live_before + self.live_before / 4;
        self.live_before = self.heap.live_count;
        if self.heap.live_count >= PACED_COMPACT_MIN_LIVE {
            self.growing_cycles = if steady { 0 } else { self.growing_cycles + 1 };
        }
        if turned_over && (steady || self.growing_cycles >= PACED_COMPACT_GROWING) && self.compactor.is_none() && !self.gc_idle_requested && self.heap.live_count >= PACED_COMPACT_MIN_LIVE && self.heap.gc_cycles % PACED_COMPACT_EVERY == 0 && paced_compaction_enabled() {
            self.compactor = Some(Box::new(crate::heap::Compactor::new()));
            self.compact_alloc = self.heap.allocated_total;
        }
        self.gc_bytes_base = in_use;
        self.gc_trim_pending = true;
        self.gc_external_bytes = 0;
        self.gc_external_due = false;
        self.gc_bytes_budget = ((in_use + GC_HEAD_BYTES) / GC_GROWTH_DIVISOR.load(std::sync::atomic::Ordering::Relaxed).max(1) as isize).max(GC_MIN_BYTES);
    }

    /// Count a collection that starts now by the trigger that is met
    /// (object count first; the others may be met as well).
    fn note_gc_start(&mut self) {
        let (objects, bytes) = self.gc_trigger();
        let by_objects = self.heap.allocated_since_gc > objects;
        let grown = crate::alloc::thread_bytes_in_use() - self.gc_bytes_base + (self.heap.allocated_since_gc * crate::heap::SLOT_BYTES) as isize;
        let by_bytes = grown > bytes;
        let wanted = self.collection_wanted();
        let g = &mut self.gc_started;
        g.total += 1;
        if by_objects {
            g.by_objects += 1;
        }
        if by_bytes {
            g.by_bytes += 1;
        }
        if by_bytes && !by_objects {
            g.by_bytes_only += 1;
        }
        if wanted {
            g.by_external += 1;
        }
        if !by_objects && !by_bytes && !wanted {
            g.other += 1;
        }
    }

    /// Pacing state for reports: (bytes base, bytes budget, object
    /// threshold, collections started, by objects, by bytes, by bytes only,
    /// by external, other: idle or explicit).
    pub fn gc_pacing_report(&self) -> [i64; 9] {
        let g = &self.gc_started;
        [self.gc_bytes_base as i64, self.gc_bytes_budget as i64, self.gc_threshold as i64, g.total as i64, g.by_objects as i64, g.by_bytes as i64, g.by_bytes_only as i64, g.by_external as i64, g.other as i64]
    }

    /// Whether the heap grew enough since the last cycle for a new one
    /// (`num`/`den` of the trigger: an idle-time cycle starts earlier).
    /// Without the headroom, that is for scripts only (see `gc_trigger`).
    fn gc_due(&self, num: usize, den: usize) -> bool {
        self.gc_grew(num, den, self.gc_threshold, self.gc_bytes_budget)
    }

    /// Objects and bytes a running script may allocate between two cycles.
    fn gc_trigger(&self) -> (usize, isize) {
        (self.gc_threshold + self.gc_headroom as usize / crate::heap::SLOT_BYTES, self.gc_bytes_budget + self.gc_headroom)
    }

    /// Whether a new cycle interrupts the running script.
    fn gc_due_now(&self) -> bool {
        let (objects, bytes) = self.gc_trigger();
        self.gc_grew(1, 1, objects, bytes)
    }

    fn gc_grew(&self, num: usize, den: usize, objects: usize, bytes: isize) -> bool {
        if self.heap.allocated_since_gc * den > objects * num {
            return true;
        }
        // A new object reuses a free heap slot without allocating, so the
        // slots are counted separately.
        let grown = crate::alloc::thread_bytes_in_use() - self.gc_bytes_base + (self.heap.allocated_since_gc * crate::heap::SLOT_BYTES) as isize;
        grown * den as isize > bytes * num as isize || self.collection_wanted()
    }

    /// One step of the incremental collector (starting a cycle when none
    /// is running) within `budget`; returns whether the cycle finished.
    pub(crate) fn gc_slice(&mut self, budget: crate::heap::GcBudget, idle: bool) -> bool {
        let t0 = std::time::Instant::now();
        let mut budget = budget;
        let stats = crate::gcstats::enabled();
        if self.heap.phase() == crate::heap::GcPhase::Idle {
            if !self.cycle_can_start() {
                self.gc_requested = true;
                return false;
            }
            self.note_gc_start();
            // (Still due, for the pace of this cycle.)
            self.gc_external_due |= std::mem::take(&mut self.gc_requested);
            self.reap_realms();
            let mut roots = self.cycle_roots();
            self.prepare_weak_realms(&mut roots);
            self.heap.start_cycle(&roots);
            self.gcx.cycle_start = t0;
            self.gcx.cycle_alloc = self.heap.allocated_total;
            self.gcx.cycle_bytes = crate::alloc::thread_bytes_in_use();
            self.gcx.slices = 0;
            self.gcx.max_slice = std::time::Duration::ZERO;
            self.gcx.work = std::time::Duration::ZERO;
            self.gcx.busy_work = std::time::Duration::ZERO;
            if stats {
                crate::gcstats::record_phase(0, t0.elapsed());
            }
        }
        let mut done = false;
        if self.heap.phase() == crate::heap::GcPhase::Marking {
            let tm = std::time::Instant::now();
            self.heap.mark_step(&mut budget);
            self.reap_realms();
            if stats {
                crate::gcstats::record_phase(1, tm.elapsed());
            }
        }
        if self.heap.phase() == crate::heap::GcPhase::Sweeping {
            let ts = std::time::Instant::now();
            done = self.heap.sweep_step(&mut budget);
            if stats {
                crate::gcstats::record_phase(3, ts.elapsed());
            }
        }
        let spent = t0.elapsed();
        if stats {
            crate::gcstats::record_pause(spent, idle);
        }
        let p = &mut self.gcx;
        p.slices += 1;
        p.max_slice = p.max_slice.max(spent);
        p.work += spent;
        if !idle {
            p.busy_work += spent;
        }
        p.last_alloc = self.heap.allocated_total;
        p.last_bytes = crate::alloc::thread_bytes_in_use();
        if done {
            let start = self.gcx.cycle_start;
            self.set_headroom();
            self.gc_cycle_done(start);
        }
        done
    }

    /// Collect when enough objects were allocated since the last
    /// collection, or when this thread's memory grew enough (objects are
    /// not all the same size: a closure with its scope, an error with its
    /// stack string or a long string cost far more than a plain object, so
    /// counting objects alone let garbage reach hundreds of megabytes).
    ///
    /// Collections are incremental: a cycle starts when the heap grew
    /// enough, then runs in slices of `RH_GC_SLICE_US` (1 ms) paced by
    /// allocation, and in idle time between tasks ([`Realm::gc_idle`]).
    pub(crate) fn maybe_gc(&mut self) {
        if !self.gc_enabled || self.gc_block != 0 {
            return;
        }
        if self.gcx.stress == GC_STRESS_INCREMENTAL {
            // Vary the slice size to exercise collections across safe points.
            // Realm setup can allocate thousands of objects between two safe
            // points, so also budget mark and sweep work for new allocations.
            self.gcx.stress_n = self.gcx.stress_n.wrapping_add(1);
            let allocations = self.heap.allocated_total - self.gcx.last_alloc;
            let units = 1 + (self.gcx.stress_n.wrapping_mul(7919) % 48) as usize + 2 * allocations;
            self.gc_slice(crate::heap::GcBudget::units(units), false);
            return;
        }
        if self.heap.phase() != crate::heap::GcPhase::Idle {
            if let Some(c) = self.compactor.as_mut() {
                // A cycle started: the pass waits for it (it only runs with
                // the collector idle) and forgets the strings it remembered,
                // which a cycle may free.
                c.forget_strings();
            }
            self.gc_pace();
            return;
        }
        if self.compactor.is_some() && self.frames.is_empty() && self.native_depth == 0 && self.heap.allocated_total - self.compact_alloc >= GC_SLICE_OBJECTS && !self.gc_due_now() {
            self.paced_compaction_slice();
        }
        if !self.gc_due_now() || self.gcx.no_gc || self.exact_cycle_first() {
            return;
        }
        if !self.gcx.incremental {
            self.gc();
            return;
        }
        let slice = self.gcx.slice;
        self.gc_slice(crate::heap::GcBudget::until(std::time::Instant::now() + slice), false);
    }

    /// A cycle is due while something runs, and the last one read the stack: one
    /// more like it would keep what that one kept wrongly, and what was made
    /// since. So it waits for the end of the task, with exact roots then, unless
    /// the task goes on to allocate much more (the object table does not shrink
    /// as easily as the rest: it has the least room).
    fn exact_cycle_first(&mut self) -> bool {
        if self.gcx.exact_owed.is_none() || !self.something_runs() {
            return false;
        }
        let (objects, bytes) = self.gc_trigger();
        let grown = crate::alloc::thread_bytes_in_use() - self.gc_bytes_base + (self.heap.allocated_since_gc * crate::heap::SLOT_BYTES) as isize;
        if self.heap.allocated_since_gc > objects + objects / 4 || grown > bytes + bytes / 2 || self.gc_external_bytes > 2 * self.gc_bytes_budget.max(GC_EXTERNAL_MIN_BYTES) {
            return false;
        }
        self.gcx.exact_soon = true;
        // (That cycle answers these: while they stand, each call of a native looks again.)
        self.gc_requested = false;
        self.gc_external_due = false;
        true
    }

    /// One short slice of the compaction pass started after a paced cycle
    /// (shares equal strings, trims vector slack). Runs only between
    /// cycles, only with no script frame and no native running (so no
    /// Rust or native code holds a pointer into a property vector, element
    /// vector or scope while it moves; the same condition as the idle
    /// pass), and never flushes code. The pass keeps no reference across
    /// slices except its table of canonical strings, whose entries are
    /// strong handles (a string cannot be freed under them; strings are
    /// immutable); everything else is re-read from the object table by
    /// index at each slice.
    #[cold]
    fn paced_compaction_slice(&mut self) {
        let Some(mut c) = self.compactor.take() else { return };
        self.compact_alloc = self.heap.allocated_total;
        let done = self.heap.compact_step(&mut c, &mut crate::heap::GcBudget::until(std::time::Instant::now() + std::time::Duration::from_micros(500)));
        if done {
            self.last_compaction = Some(c.stats);
            self.compacted_at = self.heap.allocated_total;
            self.compaction_passes += 1;
        } else {
            self.compactor = Some(c);
        }
    }

    /// During a cycle: a slice once the program allocated enough since the
    /// last one; longer slices when allocation outpaces the collector, and
    /// the rest of the cycle at once when the heap ran far past its budget.
    fn gc_pace(&mut self) {
        let p = &self.gcx;
        let alloc = self.heap.allocated_total - p.last_alloc;
        let bytes = crate::alloc::thread_bytes_in_use() - p.last_bytes;
        if alloc < GC_SLICE_OBJECTS && bytes < GC_SLICE_BYTES && !self.collection_wanted() {
            return;
        }
        let during = (self.heap.allocated_total - p.cycle_alloc) as isize;
        let grown = crate::alloc::thread_bytes_in_use() - p.cycle_bytes;
        let (objects, budget_bytes) = self.gc_trigger();
        let (objects, budget_bytes) = (objects.max(1) as isize, budget_bytes.max(1));
        // How far into the next cycle's allowance this one has run.
        let pressure = (during * 4 / objects).max(grown * 4 / budget_bytes);
        let mut slice = p.slice;
        if pressure >= 16 {
            let t0 = std::time::Instant::now();
            self.heap.finish_cycle();
            self.reap_realms();
            if crate::gcstats::enabled() {
                crate::gcstats::record_pause(t0.elapsed(), false);
            }
            self.gcx.slices += 1;
            self.gcx.busy_work += t0.elapsed();
            self.set_headroom();
            self.gc_cycle_done(self.gcx.cycle_start);
            return;
        }
        if pressure >= 4 {
            slice *= (pressure as u32 / 2).min(8);
        }
        self.gc_slice(crate::heap::GcBudget::until(std::time::Instant::now() + slice), false);
    }

    /// Collector work in idle time (no script running), until `deadline`:
    /// continue the running cycle, or start one when the heap is past half
    /// its trigger. Returns whether collector work remains.
    pub fn gc_idle(&mut self, deadline: std::time::Instant) -> bool {
        if !self.gc_enabled || self.gc_block != 0 || self.native_depth > 0 || !self.frames.is_empty() || self.gcx.no_gc || !self.gcx.incremental || self.gcx.stress != 0 {
            return false;
        }
        #[cfg(feature = "jit")]
        if crate::jit::release_deferred_code(Some(deadline)) {
            return true;
        }
        loop {
            let now = std::time::Instant::now();
            if deadline <= now + GC_IDLE_MIN {
                return self.heap.phase() != crate::heap::GcPhase::Idle || self.compactor.is_some() || self.gcx.exact_owed.is_some();
            }
            if self.heap.phase() == crate::heap::GcPhase::Idle {
                if let Some(mut c) = self.compactor.take() {
                    // Only after a requested cycle (never for the cycles the
                    // allocator paces): see `crate::heap::Compactor`.
                    let t0 = std::time::Instant::now();
                    let done = self.heap.compact_step(&mut c, &mut crate::heap::GcBudget::until(deadline));
                    if std::env::var_os("RH_GC_TRACE").is_some() {
                        eprintln!("[gc] compaction slice {:.2}ms done={done}", t0.elapsed().as_secs_f64() * 1000.0);
                    }
                    if done {
                        self.last_compaction = Some(c.stats);
                        self.compacted_at = self.heap.allocated_total;
                        self.compaction_passes += 1;
                        return self.gcx.exact_owed.is_some();
                    }
                    self.compactor = Some(c);
                    return true;
                }
                if self.gc_trim_pending || self.heap.trim_pending() {
                    self.gc_trim_pending = false;
                    self.heap.trim_slots();
                }
                if !self.gc_idle_requested && !self.gc_followup && self.gcx.exact_owed.is_none() && !self.gc_due(1, 2) {
                    return false;
                }
            }
            if self.gc_slice(crate::heap::GcBudget::until(deadline), true) {
                if !self.gc_idle_requested {
                    // The cycle is over: give the table's empty tail back now
                    // (the next idle call would do it, but may not come).
                    self.gc_trim_pending = false;
                    self.heap.trim_slots();
                    // (A host that is told that nothing is left may not come back.)
                    return self.gcx.exact_owed.is_some();
                }
                if self.gcx.exact_owed.is_some() {
                    // The cycle that ended was under way when this one was asked for, and
                    // had roots from the stack: the one asked for has exact ones.
                    continue;
                }
                self.gc_idle_requested = false;
                self.heap.shrink_slots();
                let mut c = crate::heap::Compactor::new();
                c.flush = crate::heap::flush_enabled();
                self.compactor = Some(Box::new(c));
            }
        }
    }

    /// Ask for one full collection in idle time even if the heap is not
    /// past its trigger: the next `gc_idle` calls run a cycle and then
    /// shrink the object table (what `gc_and_shrink` does, without the
    /// pause). The request is dropped when that cycle finishes.
    pub fn request_idle_gc(&mut self) {
        self.gc_headroom = 0;
        self.gc_idle_requested = true;
    }

    /// One more cycle is wanted after the last one, which freed most of a large
    /// table (see `gc_cycle_done`); run by `gc_idle`. The host should offer idle
    /// slices until this is false again.
    pub fn gc_followup_pending(&self) -> bool {
        self.gc_followup
    }

    /// Can idle slices ([`Realm::gc_idle`]) advance a collection of this heap?
    /// Not under `RH_GC_STRESS`: the stress modes drive the collector from the
    /// script's own safe points, so a quiet realm would wait for slices that
    /// never do anything (and keep its host ticking for them).
    pub fn gc_idle_slices_work(&self) -> bool {
        self.gc_enabled && !self.gcx.no_gc && self.gcx.incremental && self.gcx.stress == 0
    }

    /// Result of the last finished compaction pass.
    pub fn last_compaction(&self) -> Option<crate::heap::CompactStats> {
        self.last_compaction
    }

    /// Compaction passes that ran to their end between tasks or in idle time.
    pub fn compaction_passes(&self) -> u32 {
        self.compaction_passes
    }

    /// Run a full collection and the whole compaction pass now (measurement
    /// and tests; the host gets the same work in idle slices).
    pub fn compact_now(&mut self) -> crate::heap::CompactStats {
        self.gc_and_shrink();
        let mut c = crate::heap::Compactor::new();
        c.flush = crate::heap::flush_enabled() && self.frames.is_empty() && self.native_depth == 0;
        self.heap.compact_step(&mut c, &mut crate::heap::GcBudget::unlimited());
        self.last_compaction = Some(c.stats);
        c.stats
    }

    /// Whether a requested idle cycle has not finished yet.
    pub fn idle_gc_requested(&self) -> bool {
        self.gc_idle_requested
    }

    /// Whether a collection cycle is in progress.
    pub fn gc_in_progress(&self) -> bool {
        self.heap.phase() != crate::heap::GcPhase::Idle
    }

    /// Called by the VM at safe points.
    /// Set (or clear) the execution deadline for subsequent JavaScript.
    pub fn set_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.set_deadline_from(std::time::Instant::now(), deadline);
    }

    fn set_deadline_from(&mut self, wall: std::time::Instant, deadline: Option<std::time::Instant>) {
        self.deadline = deadline;
        let budget = deadline.map_or(std::time::Duration::ZERO, |d| d.saturating_duration_since(wall));
        self.watch_origin = thread_cpu_time().map(|cpu| WatchOrigin { wall, cpu, waited: waited_time(), helped: helped_time(), budget });
        self.terminating = false;
        self.grace_pending = None;
        self.expired_this_task = false;
        crate::regex::set_deadline(deadline);
        WATCHDOG_CREDIT.with(|c| c.set(std::time::Duration::ZERO));
    }

    /// Thread-local host wall cap, inherited by reentrant/child realms.
    pub fn wall_deadline(&self) -> Option<std::time::Instant> { wall_deadline() }

    /// Replace a scoped host cap. Embedders restore the returned previous cap.
    pub fn replace_wall_deadline(&mut self, deadline: Option<std::time::Instant>) -> Option<std::time::Instant> {
        WALL_DEADLINE.with(|slot| slot.replace(deadline))
    }

    /// Save all watchdog clocks/flags before a host-owned bounded entry.
    pub fn save_watchdog(&self) -> WatchdogState {
        WatchdogState { deadline: self.deadline, origin: self.watch_origin, budget: self.task_budget,
            terminating: self.terminating, grace_pending: self.grace_pending,
            expired_this_task: self.expired_this_task, credit: WATCHDOG_CREDIT.with(|c| c.get()),
            regex: crate::regex::watchdog_state(), wall: WALL_DEADLINE.with(|c| c.get()) }
    }

    pub fn restore_watchdog(&mut self, state: WatchdogState) {
        self.deadline = state.deadline;
        self.watch_origin = state.origin;
        self.task_budget = state.budget;
        self.terminating = state.terminating;
        self.grace_pending = state.grace_pending;
        self.expired_this_task = state.expired_this_task;
        WATCHDOG_CREDIT.with(|c| c.set(state.credit));
        crate::regex::restore_watchdog_state(state.regex);
        WALL_DEADLINE.with(|c| c.set(state.wall));
    }

    /// Remaining CPU allowance, including any already earned host-work credit.
    pub fn remaining_watchdog_budget(&self) -> Option<std::time::Duration> {
        self.deadline.map(|deadline| {
            if self.terminating { return std::time::Duration::ZERO; }
            let credit = WATCHDOG_CREDIT.with(|c| c.get());
            remaining_cpu_allowance(deadline, self.watch_now(), credit)
        })
    }

    /// How long a task may wait for work of other threads when it does nothing
    /// else, for tests (see `WAIT_LIMIT`).
    pub fn set_wait_limit(&mut self, limit: std::time::Duration) {
        self.wait_limit = limit;
    }

    /// Set the per-task watchdog budget used by [`Realm::begin_task`].
    pub fn set_task_budget(&mut self, budget: Option<std::time::Duration>) {
        self.task_budget = budget;
    }

    /// Grace period tasks started by [`Realm::begin_task`] get after their
    /// budget expires for the first time. That first expiry throws an
    /// ordinary, catchable `Error("Script execution timed out")` and moves
    /// the deadline `grace` (at most the task's budget) ahead; a task still
    /// running when that passes is stopped with the uncatchable hard abort.
    /// `None` (the default) keeps the legacy behaviour: the first expiry is
    /// the hard abort. Deadlines set directly with [`Realm::set_deadline`]
    /// are always hard.
    pub fn set_watchdog_grace(&mut self, grace: Option<std::time::Duration>) {
        self.watchdog_grace = grace;
    }

    /// A new task starts (timer callback, event listener, microtask
    /// checkpoint, script): when no JavaScript is on the stack and a task
    /// budget is set, the watchdog deadline restarts at now + budget and a
    /// previous timeout stops unwinding. Nested calls (a listener run by
    /// `el.click()` inside a timer) keep the enclosing task's deadline, so a
    /// runaway script cannot extend its own budget. Also arms the task's
    /// grace period (see [`Realm::set_watchdog_grace`]). Returns whether a
    /// new deadline was set.
    pub fn begin_task(&mut self) -> bool {
        if self.frames.is_empty() {
            self.begin_job_muting(None);
        }
        match self.task_budget {
            Some(budget) => self.begin_task_with(budget),
            None => false,
        }
    }

    /// [`Realm::begin_task`] with a specific budget (e.g. a large script),
    /// when a task budget is set at all.
    pub fn begin_task_with(&mut self, budget: std::time::Duration) -> bool {
        if self.task_budget.is_none() || !self.frames.is_empty() || self.native_depth > 0 {
            return false;
        }
        task_debug(self.deadline, budget);
        let now = std::time::Instant::now();
        self.set_deadline_from(now, Some(now + budget));
        self.grace_pending = self.watchdog_grace.map(|g| g.min(budget));
        true
    }

    /// Push the watchdog deadline forward by the time spent since `start`
    /// outside JavaScript (see [`exclude_from_watchdog`]).
    pub(crate) fn apply_watchdog_credit(&mut self) -> bool {
        let credit = WATCHDOG_CREDIT.with(|c| c.replace(std::time::Duration::ZERO));
        if credit.is_zero() {
            return false;
        }
        if let Some(d) = self.deadline.as_mut() {
            *d += credit;
        }
        true
    }

    /// The watchdog's clock: the wall clock at [`Realm::set_deadline`]
    /// advanced by the CPU time this thread used since, by a share of the
    /// time it waited (see `WAIT_LIMIT`) and by the work of other threads that
    /// counts as its own (see `HELPED_PER_COUNTED`), so a script is
    /// stopped for what it costs, not for the machine being busy with
    /// other processes (wall clock where thread CPU time is unavailable).
    #[inline]
    pub(crate) fn watch_now(&self) -> std::time::Instant {
        match (self.watch_origin, thread_cpu_time()) {
            (Some(o), Some(cpu)) => o.wall + o.used(cpu, waited_time(), helped_time(), self.wait_limit),
            _ => std::time::Instant::now(),
        }
    }

    /// Did the last run hit the deadline?
    pub fn timed_out(&self) -> bool {
        self.terminating
    }

    /// Number of tasks that exceeded their watchdog budget, whether the
    /// first expiry was caught (soft error, grace period) or the task was
    /// stopped at once. At least [`Realm::watchdog_abort_count`].
    pub fn watchdog_expiry_count(&self) -> u64 {
        self.watchdog_expiries
    }

    /// Number of tasks hard-stopped (uncatchably) by the execution
    /// watchdog. Observing an
    /// already-aborted task does not increment it; starting a new task
    /// does not erase earlier aborts.
    pub fn watchdog_abort_count(&self) -> u64 {
        self.watchdog_aborts
    }

    // --------------------------------------------------------- evaluation

    /// Tagged-template sites the realm remembers (see `template_cache`).
    pub fn template_cache_len(&self) -> usize {
        self.template_cache.len()
    }

    /// Scripts this thread ran as a fresh copy of cached code so far.
    pub fn script_cache_copies() -> usize {
        SCRIPT_COPIES.with(|n| n.get())
    }

    /// Compile and run a script in the global scope.
    pub fn eval(&mut self, source: &str, filename: &str) -> Result<Value, Value> {
        let code = self.compile_script_cached(source, filename, true)?;
        self.run_script(code)
    }

    /// Compile a classic script, reusing (a fresh copy of) the code of the
    /// same script compiled earlier on this thread by any realm: pages and
    /// their frames load the same bundles, and so do the documents of a
    /// site. Small scripts are compiled anew; the cache keeps the most
    /// recent scripts up to a total source size.
    pub(crate) fn compile_script_cached(&mut self, source: &str, filename: &str, completion: bool) -> Result<Rc<FunctionCode>, Value> {
        const MIN_LEN: usize = 4 * 1024;
        const MAX_TOTAL: usize = 32 * 1024 * 1024;
        if source.len() < MIN_LEN || source.len() > MAX_TOTAL / 4 {
            return self.compile_with(source, filename, false, completion);
        }
        let hit = SCRIPT_CODE.with(|c| {
            let c = c.borrow();
            c.0.iter().rev().find(|(f, comp, src, _)| *comp == completion && &**f == filename && &**src == source).map(|e| e.3.clone())
        });
        if let Some(t) = hit {
            SCRIPT_COPIES.with(|n| n.set(n.get() + 1));
            let code = FunctionCode::fresh_copy(&t);
            self.adopt_code(&code);
            return Ok(code);
        }
        let t = self.compile_with(source, filename, false, completion)?;
        SCRIPT_CODE.with(|c| {
            let mut c = c.borrow_mut();
            c.1 += source.len();
            // The compiler retains escaped source for toString. Reuse it as
            // the cache key when its bytes are identical to the caller's input.
            let key = t.source.as_ref().filter(|text| text.as_ref() == source)
                .cloned().unwrap_or_else(|| crate::srcshare::share(source));
            c.0.push_back((Rc::from(filename), completion, key, t.clone()));
            while c.1 > MAX_TOTAL {
                let Some(old) = c.0.pop_front() else { break };
                c.1 -= old.2.len();
            }
        });
        Ok(t)
    }

    /// [`Realm::eval`] of a script built into the program (the same text
    /// for every realm): it is compiled once per thread. The first realm
    /// runs that code; the next ones run fresh copies of it (see
    /// [`FunctionCode::fresh_copy`]), which also share the functions it
    /// compiled lazily.
    pub fn eval_builtin(&mut self, source: &'static str, filename: &str) -> Result<Value, Value> {
        rabbithole_tls::thread_local! {
            static BUILTIN_CODE: std::cell::RefCell<HashMap<(usize, usize), Rc<FunctionCode>>> = Default::default();
        }
        let key = (source.as_ptr() as usize, source.len());
        let code = match BUILTIN_CODE.with(|c| c.borrow().get(&key).cloned()) {
            Some(t) => {
                let code = FunctionCode::fresh_copy(&t);
                self.adopt_code(&code);
                code
            }
            None => {
                let t = self.compile_builtin(source, filename)?;
                BUILTIN_CODE.with(|c| c.borrow_mut().insert(key, t.clone()));
                t
            }
        };
        self.run_script(code)
    }

    /// Compile, link (through the installed module loader) and evaluate a
    /// module; see [`Realm::run_module`]. Returns the evaluation promise.
    pub fn eval_module(&mut self, source: &str, filename: &str) -> Result<Value, Value> {
        self.run_module(source, filename)
    }

    /// Run a classic script for its effects (its completion value is not
    /// computed).
    pub fn exec(&mut self, source: &str, filename: &str) -> Result<(), Value> {
        let code = self.compile_script_cached(source, filename, false)?;
        self.run_script(code)?;
        Ok(())
    }

    /// Like [`Realm::exec`], telling a compile (early) error from an
    /// exception thrown while running: `Err((true, error))` is a compile error.
    pub fn exec_phased(&mut self, source: &str, filename: &str) -> Result<(), (bool, Value)> {
        let code = self.compile_script_cached(source, filename, false).map_err(|e| (true, e))?;
        self.run_script(code).map_err(|e| (false, e))?;
        Ok(())
    }

    pub fn compile(&mut self, source: &str, filename: &str, is_module: bool) -> Result<Rc<FunctionCode>, Value> {
        self.compile_with(source, filename, is_module, true)
    }

    fn compile_with(&mut self, source: &str, filename: &str, is_module: bool, completion: bool) -> Result<Rc<FunctionCode>, Value> {
        let source = crate::value::escape_source(source);
        self.compile_escaped(&source, filename, is_module, completion)
    }

    /// [`Realm::compile`] of a script built into the program (see
    /// [`crate::compiler::compile_builtin_program`]).
    fn compile_builtin(&mut self, source: &str, filename: &str) -> Result<Rc<FunctionCode>, Value> {
        let source = crate::value::escape_source(source);
        self.compile_escaped_by(&source, filename, false, |program| crate::compiler::compile_builtin_program(program, filename, &source))
    }

    /// Compile source already in source-escaped form (`eval`, `Function`:
    /// see [`crate::value::SOURCE_ESC`]).
    pub(crate) fn compile_escaped(&mut self, source: &str, filename: &str, is_module: bool, completion: bool) -> Result<Rc<FunctionCode>, Value> {
        self.compile_escaped_by(source, filename, is_module, |program| crate::compiler::compile_program_with(program, filename, source, completion))
    }

    fn compile_escaped_by(&mut self, source: &str, filename: &str, is_module: bool, compile: impl FnOnce(&crate::ast::Program) -> Result<Rc<FunctionCode>, crate::compiler::CompileError>) -> Result<Rc<FunctionCode>, Value> {
        // Bodies the lazy parse skips are checked on other threads
        // meanwhile: their early errors reject the script.
        let validation = crate::validate::start(source);
        let program = match crate::parser::parse_program_validating(source, is_module, validation.as_ref()) {
            Ok(p) => p,
            Err(e) => {
                // Drain checks already queued before the top-level error:
                // a zero-worker pool otherwise retains abandoned jobs.
                if let Some(v) = validation {
                    let _ = v.finish();
                }
                let msg = format!("{} ({}:{}:{})", e.message, filename, e.line, e.column);
                return Err(self.new_error("SyntaxError", &msg));
            }
        };
        let r = compile(&program);
        if let Some(e) = validation.and_then(|v| v.finish()) {
            let msg = format!("{} ({}:{}:{})", e.message, filename, e.line, e.column);
            return Err(self.new_error("SyntaxError", &msg));
        }
        match r {
            Ok(c) => {
                self.adopt_code(&c);
                Ok(c)
            }
            Err(e) => Err(self.new_error("SyntaxError", &e.message)),
        }
    }

    /// Enqueue a host callback to run on the job queue.
    pub fn enqueue_callback(&mut self, func: Value, this: Value, args: Vec<Value>) {
        let ctx = self.async_ctx.clone();
        self.jobs.push_back(Job::Callback { func, this, args, ctx });
    }

    /// Drain the job (microtask) queue. Errors thrown by jobs are reported
    /// to the console and do not stop the drain.
    pub fn run_jobs(&mut self) {
        crate::builtins::typed_array::poll_async_waiters(self);
        while let Some(job) = self.jobs.pop_front() {
            if self.atomics_async_waiters > 0 {
                crate::builtins::typed_array::poll_async_waiters(self);
            }
            if self.wall_deadline().is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                self.jobs.push_front(job);
                let _ = self.check_watchdog();
                break;
            }
            // Keep the running job's values alive: it is no longer in the
            // queue, and the code it runs may trigger a collection.
            let mut job_roots = Vec::new();
            match &job {
                Job::Reaction { reaction, argument, .. } => {
                    crate::heap::trace_reaction(reaction, &mut job_roots);
                    job_roots.push(argument.clone());
                }
                Job::ResolveThenable { promise, thenable, then, ctx } => {
                    job_roots.push(ctx.clone());
                    job_roots.push(Value::Object(*promise));
                    job_roots.push(thenable.clone());
                    job_roots.push(then.clone());
                }
                Job::Callback { func, this, args, ctx } => {
                    job_roots.push(ctx.clone());
                    job_roots.push(func.clone());
                    job_roots.push(this.clone());
                    job_roots.extend(args.iter().cloned());
                }
            }
            self.job_roots.push(job_roots);
            let r = match job {
                Job::Reaction { reaction, argument, muted } => {
                    self.begin_job_muting(muted.then_some(&argument));
                    self.run_reaction(reaction, argument)
                }
                Job::ResolveThenable { promise, thenable, then, ctx } => {
                    self.begin_job_muting(None);
                    self.in_async_ctx(ctx, |r| r.run_resolve_thenable(promise, thenable, then))
                }
                Job::Callback { func, this, args, ctx } => {
                    self.begin_job_muting(None);
                    self.in_async_ctx(ctx, |r| r.call(func, this, &args).map(|_| ()))
                }
            };
            self.job_roots.pop();
            if let Err(e) = r {
                let msg = if self.is_muted_error(&e) { "Script error.".to_string() } else { self.error_to_string(&e) };
                self.console_emit("error", format!("Uncaught (in job) {}", msg));
            }
            if self.terminating {
                // The checkpoint ran out of time: the remaining jobs stay
                // queued for the next checkpoint (with a fresh budget)
                // instead of each failing at once.
                break;
            }
        }
        if self.jobs.is_empty() && !self.terminating {
            if let Some(cleanup) = self.after_job_checkpoint { cleanup(self); }
        }
    }

    pub fn has_pending_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// Are `Atomics.waitAsync` promises of this realm still pending?
    pub fn has_pending_atomics_waiters(&self) -> bool {
        self.atomics_async_waiters > 0
    }

    /// Best-effort textual form of a thrown value (for logging).
    pub fn error_to_string(&mut self, v: &Value) -> String {
        if let V::Object(o) = v.v() {
            if let Some(p) = self.obj(o).props.get(&PropertyKey::str("stack")) {
                if let V::String(s) = p.value.v() {
                    return s.to_rust_string();
                }
            }
        }
        match self.to_string(v.clone()) {
            Ok(s) => s.to_rust_string(),
            Err(_) => "<error>".into(),
        }
    }

    pub fn is_callable(&self, v: &Value) -> bool {
        match v.v() {
            V::Object(o) => match &self.obj(o).kind {
                ObjectKind::Proxy { target, .. } => self.is_callable(&Value::Object(*target)),
                k => k.is_callable(),
            },
            _ => false,
        }
    }

    pub fn is_constructor(&self, v: &Value) -> bool {
        match v.v() {
            V::Object(o) => match &self.obj(o).kind {
                ObjectKind::Function(c) => !c.code.flags.is_arrow && !c.code.flags.is_method && !c.code.flags.is_generator && !c.code.flags.is_async,
                ObjectKind::Native(n) => n.is_constructor,
                ObjectKind::Bound(b) => self.is_constructor(&Value::Object(b.target)),
                ObjectKind::Proxy { target, .. } => self.is_constructor(&Value::Object(*target)),
                _ => false,
            },
            _ => false,
        }
    }

    /// `new.target` inside a native constructor (Undefined when called).
    pub fn new_target(&self) -> Value {
        self.new_target_stack.last().cloned().unwrap_or(Value::Undefined)
    }

    pub fn is_construct_call(&self) -> bool {
        !self.new_target().is_undefined()
    }

    /// Prototype for an object created by a native constructor, honouring
    /// subclassing via `new.target.prototype`; falls back to `default`.
    /// [`Realm::proto_from_new_target`] with abrupt completions of
    /// `new.target.prototype` (or a revoked proxy) propagated.
    pub fn proto_from_new_target_checked(&mut self, default: ObjectId) -> crate::interop::JsResult<ObjectId> {
        let nt = self.new_target();
        self.proto_from_ctor(nt, default)
    }

    pub fn proto_from_new_target(&mut self, default: ObjectId) -> ObjectId {
        let nt = self.new_target();
        self.proto_from_ctor(nt, default).unwrap_or(default)
    }

    // ------------------------------------------------------------ promises

    /// Create a pending promise plus native resolve/reject functions.
    pub fn new_promise(&mut self) -> (ObjectId, ObjectId, ObjectId) {
        crate::builtins::promise::new_promise_capability(self)
    }

    pub fn new_promise_object(&mut self) -> ObjectId {
        let proto = self.intrinsics.promise_proto;
        let muted = self.makes_muted_promise();
        self.alloc(Object::new(Some(proto), ObjectKind::Promise(Box::new(PromiseData { state: PromiseState::Pending, value: Value::Undefined, fulfill_reactions: vec![], reject_reactions: vec![], handled: false, reported: false, muted, rejection_realm: 0 }))))
    }

    pub fn resolve_promise(&mut self, promise: ObjectId, value: Value) {
        crate::builtins::promise::resolve_promise(self, promise, value);
    }

    pub fn reject_promise(&mut self, promise: ObjectId, reason: Value) {
        crate::builtins::promise::reject_promise(self, promise, reason);
    }

    pub fn take_unhandled_rejections(&mut self) -> Vec<Value> {
        self.take_unhandled_rejection_promises().into_iter().map(|p| self.promise_reason(p)).collect()
    }

    /// The rejected promises still without a handler, marked as reported to
    /// the host: a handler attached later is queued for
    /// [`take_rejections_handled_late`].
    pub fn take_unhandled_rejection_promises(&mut self) -> Vec<ObjectId> {
        let list = std::mem::take(&mut self.unhandled_rejections);
        for &p in &list {
            if let ObjectKind::Promise(pd) = &mut self.obj_mut(p).kind {
                pd.reported = true;
            }
        }
        list
    }

    /// Promises reported as unhandled that have since received a handler.
    pub fn take_rejections_handled_late(&mut self) -> Vec<ObjectId> {
        std::mem::take(&mut self.rejections_handled_late)
    }

    /// The settled value of a promise (its rejection reason).
    pub fn promise_reason(&self, p: ObjectId) -> Value {
        match &self.obj(p).kind {
            ObjectKind::Promise(pd) => pd.value.clone(),
            _ => Value::Undefined,
        }
    }


    /// The realm current when the host recorded the rejection, if still
    /// alive. A pending notification must neither retain a retired document
    /// nor be delivered to a new document that reused the same realm slot.
    pub fn rejection_realm(&self, p: ObjectId) -> Option<u16> {
        let ObjectKind::Promise(pd) = &self.obj(p).kind else { return None };
        let serial = pd.rejection_realm;
        if serial == u32::MAX { return None; }
        if serial == self.realm_serial { return Some(self.current_realm); }
        self.realms.iter().position(|r| r.as_ref().is_some_and(|r| r.serial == serial)).map(|r| r as u16)
    }
}

#[cfg(test)]
mod console_watchdog_tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn console_cpu_credit_preserves_overdue_debt() {
        let deadline = Instant::now();
        let now = deadline + Duration::from_millis(100);
        assert_eq!(remaining_cpu_allowance(deadline, now, Duration::from_millis(10)), Duration::ZERO);
        assert_eq!(remaining_cpu_allowance(deadline, now, Duration::from_millis(100)), Duration::ZERO);
        assert_eq!(remaining_cpu_allowance(deadline, now, Duration::from_millis(150)), Duration::from_millis(50));
        assert_eq!(remaining_cpu_allowance(now, deadline, Duration::from_millis(10)), Duration::from_millis(110));
        assert_eq!(remaining_cpu_allowance(deadline, now, Duration::MAX), Duration::ZERO);
    }

    /// A small budget (a frame that hogged its page) does not make a wait
    /// dearer: the limit is the same for every task.
    #[test]
    fn a_wait_uses_up_any_budget_at_the_same_limit() {
        let s = Duration::from_secs;
        assert_eq!(wait_cost(s(96), s(30), WAIT_LIMIT), s(3));
        for budget in [Duration::from_millis(250), s(1), s(30), s(60)] {
            assert_eq!(wait_cost(Duration::ZERO, budget, WAIT_LIMIT), Duration::ZERO);
            assert_eq!(wait_cost(s(90), budget, WAIT_LIMIT), budget.mul_f64(90.0 / 960.0));
            assert_eq!(wait_cost(WAIT_LIMIT, budget, WAIT_LIMIT), budget);
        }
        wait_cost(Duration::MAX, s(30), WAIT_LIMIT);
    }

    /// Only what other threads did since the task began counts, beside its own
    /// time and its waiting.
    #[test]
    fn the_work_of_other_threads_counts_with_the_tasks_own() {
        let s = Duration::from_secs;
        let o = WatchOrigin { wall: std::time::Instant::now(), cpu: s(100), waited: s(200), helped: s(300), budget: s(30) };
        assert_eq!(o.used(s(100), s(200), s(300), WAIT_LIMIT), Duration::ZERO);
        assert_eq!(o.used(s(102), s(200), s(300), WAIT_LIMIT), s(2));
        assert_eq!(o.used(s(102), s(232), s(300), WAIT_LIMIT), s(3));
        assert_eq!(o.used(s(102), s(232), s(300 + 5 * u64::from(HELPED_PER_COUNTED)), WAIT_LIMIT), s(8));
    }
}

/// `RH_JS_ERRORS=<file>`: append every error the engine raises (including
/// those the page catches and never reports to the console) with its stack.
/// A diagnostic for sites that swallow their own startup failures.
static ERROR_LOG: std::sync::OnceLock<Option<std::sync::Mutex<(std::fs::File, usize)>>> = std::sync::OnceLock::new();

fn error_log() -> Option<&'static std::sync::Mutex<(std::fs::File, usize)>> {
    ERROR_LOG
        .get_or_init(|| {
            let path = std::env::var_os("RH_JS_ERRORS")?;
            std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(|f| std::sync::Mutex::new((f, 0)))
        })
        .as_ref()
}

fn error_log_enabled() -> bool {
    error_log().is_some()
}

fn log_engine_error(stack: &str, snippet: Option<&str>) {
    use std::io::Write;
    let Some(log) = error_log() else {
        return;
    };
    if let Ok(mut g) = log.lock() {
        if g.1 < 5000 {
            g.1 += 1;
            let _ = writeln!(g.0, "{}\n  code: {}\n", stack, snippet.unwrap_or("-"));
        }
    }
}

#[cfg(test)]
mod script_cache_tests {
    use super::*;

    #[test]
    fn cache_key_shares_unescaped_code_source() {
        let mut realm = Realm::new();
        for (suffix, shared) in [('x', true), (crate::value::SOURCE_ESC, false)] {
            let source = format!("/* {}{} */ 1", "x".repeat(4096), suffix);
            let code = realm.compile_script_cached(&source, "cache-key.js", false).unwrap();
            SCRIPT_CODE.with(|cache| {
                let cache = cache.borrow();
                let (_, _, key, entry) = cache.0.back().unwrap();
                assert_eq!(key.as_ref(), source);
                assert!(Rc::ptr_eq(entry, &code));
                assert_eq!(std::sync::Arc::ptr_eq(key, code.source.as_ref().unwrap()), shared);
            });
        }
    }
}

#[cfg(test)]
mod gc_cap_tests {
    use super::cap_threshold;

    #[test]
    fn cap_limits_the_trigger() {
        assert_eq!(cap_threshold(750_000, 290_000, 150_000), 150_000);
        // No cap: unchanged.
        assert_eq!(cap_threshold(750_000, 290_000, usize::MAX), 750_000);
        // A trigger below the cap is kept.
        assert_eq!(cap_threshold(100_000, 50_000, 150_000), 100_000);
    }

    #[test]
    fn cap_never_goes_below_half_the_live_heap() {
        assert_eq!(cap_threshold(4_000_000, 2_000_000, 150_000), 1_000_000);
    }
}

#[cfg(test)]
mod headroom_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn headroom_grows_while_collections_crowd_and_goes_back() {
        let ms = Duration::from_millis;
        let max = 64 << 20;
        let mut h = 0;
        for want in [8, 16, 32, 64, 64] {
            h = next_headroom(h, ms(6), ms(100), max);
            assert_eq!(h, want << 20);
        }
        // Between the two rates it stays.
        assert_eq!(next_headroom(h, ms(3), ms(100), max), h);
        for want in [32, 16, 8, 0, 0] {
            h = next_headroom(h, ms(1), ms(1000), max);
            assert_eq!(h, want << 20);
        }
        assert_eq!(next_headroom(0, ms(6), ms(10), 0), 0, "none where it is not allowed");
    }

    #[test]
    fn a_requested_collection_is_not_lost() {
        let start = |realm: &mut Realm| assert!(!realm.gc_slice(crate::heap::GcBudget::units(1), false));
        let finish = |realm: &mut Realm| while !realm.gc_slice(crate::heap::GcBudget::units(1000), false) {};
        let mut realm = Realm::new();
        realm.gc();
        assert!(!realm.collection_wanted());
        // Host memory given back is no answer to it.
        realm.request_collection();
        realm.release_external_bytes(0);
        assert!(realm.collection_wanted());
        // The cycle that runs may have marked what is wanted back.
        start(&mut realm);
        realm.request_collection();
        finish(&mut realm);
        assert!(realm.collection_wanted());
        start(&mut realm);
        finish(&mut realm);
        assert!(!realm.collection_wanted(), "one more is enough");
        // A whole collection starts from the roots again.
        start(&mut realm);
        realm.request_collection();
        realm.gc();
        assert!(!realm.collection_wanted());
    }

    #[test]
    fn a_realm_without_headroom_never_gets_any() {
        let mut realm = Realm::new();
        for (enabled, any) in [(true, true), (false, false)] {
            realm.gc_headroom = 0;
            realm.gc_headroom_enabled = enabled;
            realm.gcx.busy_work = Duration::from_secs(3600);
            realm.set_headroom();
            assert_eq!(realm.gc_headroom > 0, any);
        }
    }

    #[test]
    fn settling_gives_the_headroom_back_and_idle_collections_ignore_it() {
        let mut realm = Realm::new();
        realm.gc();
        realm.gc_headroom = 64 << 20;
        realm.heap.allocated_since_gc = realm.gc_threshold + 1;
        assert!(realm.gc_due(1, 1) && !realm.gc_due_now());
        realm.request_idle_gc();
        assert!(realm.gc_due_now());
    }
}
