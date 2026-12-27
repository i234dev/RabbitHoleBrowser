//! Baseline compiler ("Level 1", docs/jit-design.md).
//!
//! Hot functions are translated whole into x86-64 or AArch64 templates over the
//! interpreter's own frame: every value lives in its `vstack` slot, so
//! native code and the interpreter can hand a frame to each other at any
//! instruction boundary without reconstructing state. Native code never
//! calls JavaScript recursively on the native stack: calls and returns
//! leave to the run loop, which continues with the callee (interpreted or
//! compiled) and later re-enters the caller's code at its resume point.
//!
//! Both backends load script literals from the non-executable
//! `FunctionCode::constants` array via the native context. This includes
//! literal operands in specialized arithmetic templates. Sites can still
//! carry VM-assigned handles for property names in their inline caches.
//!
//! Runtime switches (environment; the browser maps `--jit=on|off` and
//! `--jit-threshold=N` to them):
//!
//! * `RABBITHOLE_JIT=on|off` (default on where native code is supported;
//!   `off`, `0`, `false` or `no` select the interpreter)
//! * `RABBITHOLE_JIT_THRESHOLD=N`: hotness needed to compile (calls, plus
//!   loop iterations weighted through the safe-point tick); 0 compiles
//!   every function the first time it runs
//! * `RABBITHOLE_JIT_TRACE=1`: report compiled and rejected functions
//! * `RABBITHOLE_JIT_DUMP=name`: listing of the native code of functions
//!   whose name contains `name` (`*`: all)
//! * `RABBITHOLE_JIT_EXCLUDE=a,b` / `RABBITHOLE_JIT_ONLY=a,b`: function
//!   name patterns (substring; `name@file` also matches the file)
//! * `RABBITHOLE_JIT_MAX=n`: compile at most n functions (bisection)
//! * `RABBITHOLE_JIT_STATS=1`: coverage report when the realm is dropped
//!   (share of safe-point samples in hot / compiled functions, functions
//!   compiled, code bytes)

use crate::bytecode::FunctionCode;
use crate::realm::Realm;
use std::cell::{Cell, OnceCell};

#[cfg(target_arch = "x86_64")]
mod emit;
#[cfg(target_arch = "aarch64")]
#[path = "emit_a64.rs"]
mod emit;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod plan;
#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(crate) use plan::PHASE;
#[cfg(all(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
pub(crate) const PHASE: u8 = 0;
mod debug;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod helpers;
#[cfg(all(any(test, windows), target_arch = "x86_64"))]
mod windows_unwind;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod layout;


/// Process-wide options, read once from the environment.
#[derive(Debug, Clone)]
pub struct Options {
    pub on: bool,
    pub threshold: u32,
    pub trace: bool,
    pub dump: Option<String>,
    pub exclude: Vec<String>,
    pub only: Vec<String>,
    pub max: Option<u32>,
    pub stats: bool,
    /// Loop-free functions shorter than this run interpreted when called
    /// from interpreted code (`RABBITHOLE_JIT_ENTRY_MIN`, default
    /// [`ENTRY_MIN_OPS`]).
    pub entry_min_ops: usize,
}

/// Default hotness threshold (calls; a loop adds [`LOOP_WEIGHT`] per
/// safe-point tick it is caught in).
pub const DEFAULT_THRESHOLD: u32 = 1000;
/// Hotness added to the running function at each safe-point tick (every
/// 1024 backward jumps or calls in the realm).
pub const LOOP_WEIGHT: u32 = 100;
/// Loop OSR: a backward jump caught by the interpreter's safe-point tick
/// in a hot function continues the frame in native code (stage 2 phase 7).
pub(crate) const LOOP_OSR: bool = true;
/// Loop-free functions shorter than this are entered from interpreted
/// callers only when they are already running natively (see
/// `Slot::from_interp`). Measured per architecture with Speedometer 3.1
/// on 5 December 2026: on AArch64 (MacBook Air M5) 4 was 0.66 % faster
/// than 24 (8 of 8 rounds), on x86-64 (i7-12700H) about 1.5 % slower (3 of
/// 12 pairs faster).
#[cfg(target_arch = "aarch64")]
pub(crate) const ENTRY_MIN_OPS: usize = 4;
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const ENTRY_MIN_OPS: usize = 24;
/// Functions longer than this stay interpreted.
pub const MAX_OPS: usize = 20_000;
/// Frames larger than this stay interpreted (slot offsets fit in disp32
/// comfortably, and untranslated code is excluded).
pub const MAX_FRAME: usize = 60_000;
/// Native code per thread beyond which nothing more is compiled. Inline
/// property caches and direct calls make each function's code larger: with
/// 16 MiB, a full Speedometer run stopped compiling the suites that run last.
pub const MAX_CODE_BYTES: usize = 48 << 20;

pub fn options() -> &'static Options {
    static O: std::sync::OnceLock<Options> = std::sync::OnceLock::new();
    O.get_or_init(|| {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let list = |k: &str| var(k).map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
        let on = !matches!(var("RABBITHOLE_JIT").map(|v| v.to_ascii_lowercase()).as_deref(), Some("off" | "0" | "false" | "no"));
        Options {
            // Windows mappings register unwind metadata before publication and
            // remain alive through nested generated entries. The CLI canary
            // exercises this selector without a Realm::set_jit override.
            on: on && rabbithole_jit::supported(),
            threshold: var("RABBITHOLE_JIT_THRESHOLD").and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_THRESHOLD),
            trace: var("RABBITHOLE_JIT_TRACE").is_some(),
            dump: var("RABBITHOLE_JIT_DUMP"),
            exclude: list("RABBITHOLE_JIT_EXCLUDE"),
            only: list("RABBITHOLE_JIT_ONLY"),
            max: var("RABBITHOLE_JIT_MAX").and_then(|v| v.parse().ok()),
            stats: var("RABBITHOLE_JIT_STATS").is_some(),
            entry_min_ops: var("RABBITHOLE_JIT_ENTRY_MIN").and_then(|v| v.parse().ok()).unwrap_or(ENTRY_MIN_OPS),
        }
    })
}

/// Native code adjusts the reference counts of strings and BigInts inline:
/// the strong count of an `Rc` is the word 16 bytes before the pointer
/// `Rc::into_raw` gives (`RcInner` is `repr(C)`: strong, weak, value).
/// Checked once at run time; when it does not hold, values with a count
/// take helpers.
pub(crate) fn rc_inline() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        use crate::value::{JsStr, Value};
        let probe = |v: Value| -> bool {
            let p = (v.bits() & 0x0000_FFFF_FFFF_FFFF) as *const usize;
            // SAFETY: `p` points into a live `Rc` allocation (the counts
            // precede the value).
            unsafe {
                let c0 = std::ptr::read_volatile(p.sub(2));
                let w = v.clone();
                let c1 = std::ptr::read_volatile(p.sub(2));
                drop(w);
                let c2 = std::ptr::read_volatile(p.sub(2));
                c1 == c0 + 1 && c2 == c0 && c0 >= 1
            }
        };
        probe(Value::String(JsStr::from("rc probe"))) && probe(Value::BigInt(std::rc::Rc::new(crate::bigint::BigInt::from_i64(7))))
    })
}

/// Are typed array elements accessed inline?
#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(crate) fn typed_layout_ok() -> bool {
    layout::typed_layout().is_some()
}

/// Compilation state of a function.
pub(crate) const UNTRIED: u8 = 0;
pub(crate) const COMPILED: u8 = 1;
pub(crate) const REJECTED: u8 = 2;

/// Per-function state ([`crate::bytecode::JitSlot`]).
#[derive(Default)]
pub struct Slot {
    /// Entry point of the native code (0: none).
    pub(crate) entry: Cell<usize>,
    /// Hotness.
    pub(crate) counter: Cell<u32>,
    pub(crate) state: Cell<u8>,
    /// Worth entering from the interpreter at a call: the function has a
    /// loop or is long. A short loop-free function called from interpreted
    /// code runs faster interpreted than through a native entry and exit;
    /// from native code (or resumed mid-way) it always runs natively.
    pub(crate) from_interp: Cell<bool>,
    /// Owner of the native code: freed with the `FunctionCode`, which
    /// outlives every frame running it.
    pub(crate) code: OnceCell<JitCode>,
}

/// Native code of one function.
pub struct JitCode {
    mem: std::mem::ManuallyDrop<CodeMem>,
}

#[cfg(all(windows, target_arch = "x86_64"))]
type CodeMem = windows_unwind::RegisteredCode;
#[cfg(not(all(windows, target_arch = "x86_64")))]
type CodeMem = rabbithole_jit::ExecMem;

/// Per-realm state.
pub(crate) struct State {
    /// Compile and run native code.
    pub on: bool,
    /// Count hotness (JIT on, or statistics wanted).
    pub active: bool,
    pub threshold: u32,
    /// A panic caught in a helper, resumed once native code has returned.
    pub panic: Option<Box<dyn std::any::Any + Send>>,
    pub stats: Stats,
    /// Entries into native code.
    pub entries: u64,
    /// Calls of Entry still on the native stack, including helpers and
    /// reentrant JS. A live return address prevents compaction.
    pub live_entries: u32,
    /// `typeof` results by kind (undefined, object, boolean, number,
    /// string, symbol, bigint, function), read by native code.
    pub typeof_strs: [crate::value::Value; 8],
}

#[derive(Default)]
pub(crate) struct Stats {
    pub enabled: bool,
    /// Safe-point samples: all, in functions past the threshold, in
    /// native code.
    pub samples: u64,
    pub hot_samples: u64,
    pub jit_samples: u64,
    pub compiled: u32,
    pub rejected: u32,
    pub code_bytes: usize,
    pub ops_compiled: usize,
    pub compile_ns: u128,
    /// Entries into native code.
    pub entries: u64,
    /// Calls and returns that continued in native code.
    pub switches: u64,
}

impl Default for State {
    fn default() -> State {
        let o = options();
        debug::install_fault_reporter();
        let typeof_strs = ["undefined", "object", "boolean", "number", "string", "symbol", "bigint", "function"].map(|s| crate::value::Value::String(crate::value::JsStr::intern(s)));
        State { on: o.on, active: o.on || o.stats, threshold: o.threshold, panic: None, stats: Stats { enabled: o.stats, ..Default::default() }, entries: 0, live_entries: 0, typeof_strs }
    }
}

impl Drop for Stats {
    fn drop(&mut self) {
        if !self.enabled || self.samples + self.entries + self.compiled as u64 + self.rejected as u64 == 0 {
            return;
        }
        let pct = |n: u64| if self.samples == 0 { 0.0 } else { 100.0 * n as f64 / self.samples as f64 };
        eprintln!(
            "[jit] samples {} | in hot functions {:.1}% | in native code {:.1}% | compiled {} ({} ops, {} bytes, {:.2} ms, {:.3} us/op; mapping {:.2} ms in this thread) | rejected {} | entries {} | native calls/returns {}",
            self.samples,
            pct(self.hot_samples),
            pct(self.jit_samples),
            self.compiled,
            self.ops_compiled,
            self.code_bytes,
            self.compile_ns as f64 / 1e6,
            if self.ops_compiled == 0 { 0.0 } else { self.compile_ns as f64 / 1e3 / self.ops_compiled as f64 },
            MAP_NS.with(|m| m.get()) as f64 / 1e6,
            self.rejected,
            self.entries,
            self.switches
        );
    }
}

rabbithole_tls::thread_local! {
    /// Native code bytes of this thread (realms are per thread).
    static CODE_BYTES: Cell<usize> = const { Cell::new(0) };
    /// Time spent mapping and protecting native code (part of compile time).
    pub(crate) static MAP_NS: Cell<u64> = const { Cell::new(0) };
    /// Functions compiled by this thread (for `RABBITHOLE_JIT_MAX`).
    static COMPILED_COUNT: Cell<u32> = const { Cell::new(0) };
}

impl Realm {
    /// Override the process-wide options for this realm: compile and run
    /// native code (`on`), with hotness `threshold` (0: everything at
    /// first run). For differential tests and tools.
    pub fn set_jit(&mut self, on: bool, threshold: u32) {
        self.jit.on = on && rabbithole_jit::supported();
        self.jit.active = self.jit.on || self.jit.stats.enabled;
        self.jit.threshold = threshold;
    }

    /// Is native code enabled for this realm?
    pub fn jit_enabled(&self) -> bool {
        self.jit.on
    }

    /// Entries into native code from the run loop so far (calls, resumes,
    /// loop OSR; calls and returns between native frames are not entries).
    pub fn jit_entries(&self) -> u64 {
        self.jit.entries
    }
}

/// Native code bytes currently mapped by this thread.
pub fn code_bytes() -> usize {
    CODE_BYTES.with(|c| c.get())
}

rabbithole_tls::thread_local! {
    /// Native code of functions that died, not unmapped yet (see
    /// [`release_deferred_code`]).
    static DEFERRED: std::cell::RefCell<Vec<CodeMem>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Collector work in progress: code that dies now is queued.
    static DEFERRING: Cell<u32> = const { Cell::new(0) };
}

/// While alive, native code of functions that die is queued instead of
/// unmapped (see [`JitCode`]'s `Drop`).
pub(crate) struct DeferCode;

impl DeferCode {
    pub(crate) fn begin() -> DeferCode {
        let _ = DEFERRING.try_with(|d| d.set(d.get() + 1));
        DeferCode
    }
}

impl Drop for DeferCode {
    fn drop(&mut self) {
        let _ = DEFERRING.try_with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Dead functions whose native code is freed right away beyond this many.
const MAX_DEFERRED: usize = 4096;

impl Drop for JitCode {
    /// Unmapping native code is a system call per function, and on Windows
    /// also unregisters its unwind table under a process-wide lock. Code
    /// that dies in bulk during collector work (the functions of a
    /// document gone, found while scripts run) is queued and unmapped
    /// later, in idle time or when the code budget needs room.
    fn drop(&mut self) {
        // Windows accounts at actual unregistration/free, including retired
        // mappings.
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        {
            let n = self.mem.mapped_len();
            let _ = CODE_BYTES.try_with(|c| c.set(c.get().saturating_sub(n)));
        }
        // SAFETY: `mem` is not used after this.
        let mut mem = Some(unsafe { std::mem::ManuallyDrop::take(&mut self.mem) });
        if DEFERRING.try_with(Cell::get).unwrap_or(0) > 0 {
            let _ = DEFERRED.try_with(|d| {
                if let Ok(mut d) = d.try_borrow_mut() {
                    d.push(mem.take().expect("queued once"));
                }
            });
        }
        drop(mem);
    }
}

/// Unmap the native code of dead functions, until `deadline` (all of it
/// without one). Returns whether some is left.
pub fn release_deferred_code(deadline: Option<std::time::Instant>) -> bool {
    loop {
        // (Also reached from a realm dropped by another thread-local's
        // destructor: the queue may be gone or in use then.)
        let batch: Vec<CodeMem> = DEFERRED
            .try_with(|d| match d.try_borrow_mut() {
                Ok(mut d) => {
                    let n = d.len().saturating_sub(64);
                    d.split_off(n)
                }
                Err(_) => Vec::new(),
            })
            .unwrap_or_default();
        if batch.is_empty() {
            return false;
        }
        drop(batch);
        if deadline.is_some_and(|t| std::time::Instant::now() >= t) {
            return deferred_code() > 0;
        }
    }
}

impl Drop for Realm {
    fn drop(&mut self) {
        // A big heap is freed later, in slices (see `heap::defer_teardown`).
        crate::heap::park(&mut self.heap);
        // The code its collections queued goes with the realm (embedders
        // and tests expect a dropped realm's code budget back).
        release_deferred_code(None);
    }
}

fn deferred_code() -> usize {
    DEFERRED.try_with(|d| d.try_borrow().map_or(0, |d| d.len())).unwrap_or(0)
}

fn matches(pats: &[String], code: &FunctionCode) -> bool {
    let name = code.name.to_rust_string();
    pats.iter().any(|p| match p.split_once('@') {
        Some((n, f)) => name.contains(n) && code.filename.contains(f),
        None => name.contains(p.as_str()) || (p == "*"),
    })
}

/// Why a function is not compiled (None: it can be).
fn exclusion(code: &FunctionCode) -> Option<String> {
    let o = options();
    if code.lazy.is_some() {
        return Some("lazy".into());
    }
    if code.ops.len() > MAX_OPS {
        return Some(format!("{} ops", code.ops.len()));
    }
    if code.frame_size() > MAX_FRAME {
        return Some(format!("frame of {} slots", code.frame_size()));
    }
    if !o.only.is_empty() && !matches(&o.only, code) {
        return Some("not in RABBITHOLE_JIT_ONLY".into());
    }
    if matches(&o.exclude, code) {
        return Some("RABBITHOLE_JIT_EXCLUDE".into());
    }
    if let Some(max) = o.max {
        if COMPILED_COUNT.with(|c| c.get()) >= max {
            return Some("RABBITHOLE_JIT_MAX reached".into());
        }
    }
    if code_bytes() >= MAX_CODE_BYTES || deferred_code() > MAX_DEFERRED {
        // Make room with the code of dead functions first.
        release_deferred_code(None);
    }
    if code_bytes() >= MAX_CODE_BYTES {
        return Some("code memory limit".into());
    }
    None
}

/// Does `code` have a backward jump?
fn has_loop(code: &FunctionCode) -> bool {
    use crate::bytecode::Op;
    code.ops.iter().enumerate().any(|(pc, op)| {
        let t = match *op {
            Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) | Op::JumpIfNullish(t) | Op::JumpIfNotNullishKeep(t) | Op::JumpIfFalseKeep(t) | Op::JumpIfTrueKeep(t) | Op::JumpIfUndefined(t) | Op::JumpIfNotUndefined(t) | Op::JumpIfStrictEq(t) => t,
            Op::JumpUnlessLtRR(_, _, t) | Op::JumpUnlessLtEqRR(_, _, t) | Op::JumpUnlessGtRR(_, _, t) | Op::JumpUnlessGtEqRR(_, _, t) => t,
            Op::JumpUnlessLtRK(_, _, t) | Op::JumpUnlessLtEqRK(_, _, t) | Op::JumpUnlessGtRK(_, _, t) | Op::JumpUnlessGtEqRK(_, _, t) => t,
            Op::JumpIfLtRR(_, _, t) | Op::JumpIfLtEqRR(_, _, t) | Op::JumpIfGtRR(_, _, t) | Op::JumpIfGtEqRR(_, _, t) => t,
            Op::JumpIfLtRK(_, _, t) | Op::JumpIfLtEqRK(_, _, t) | Op::JumpIfGtRK(_, _, t) | Op::JumpIfGtEqRK(_, _, t) => t,
            Op::JumpIfStrictEqRR(_, _, t) | Op::JumpIfStrictNotEqRR(_, _, t) | Op::JumpIfStrictEqRK(_, _, t) | Op::JumpIfStrictNotEqRK(_, _, t) => t,
            Op::IncJumpIfLtRR(_, _, t) | Op::IncJumpIfLtRK(_, _, t) => t,
            Op::JumpIfTrueR(_, t) | Op::JumpIfFalseR(_, t) | Op::JumpIfNullishR(_, t) | Op::JumpIfNotNullishR(_, t) | Op::JumpIfUndefinedR(_, t) | Op::JumpIfNotUndefinedR(_, t) => t,
            _ => return false,
        };
        (t as usize) <= pc
    })
}

fn describe(code: &FunctionCode) -> String {
    let name = code.name.to_rust_string();
    let line = code.positions.first().map(|p| p.line).unwrap_or(0);
    format!("{}@{}:{}", if name.is_empty() { "<anonymous>" } else { &name }, code.filename, line)
}

/// Try to compile `code` (once): sets its entry on success.
#[inline(never)]
pub(crate) fn compile(code: &FunctionCode, stats: &mut Stats) {
    let slot = &code.jit.s;
    if slot.state.get() != UNTRIED {
        return;
    }
    let o = options();
    let t0 = std::time::Instant::now();
    let r = match exclusion(code) {
        Some(why) => Err(why),
        None => build(code),
    };
    let dt = t0.elapsed();
    match r {
        Ok((mem, listing)) => {
            let bytes = mem.mapped_len();
            CODE_BYTES.with(|c| c.set(c.get() + bytes));
            #[cfg(all(windows, target_arch = "x86_64"))]
            mem.account();
            COMPILED_COUNT.with(|c| c.set(c.get() + 1));
            stats.compiled += 1;
            stats.code_bytes += mem.len();
            stats.ops_compiled += code.ops.len();
            stats.compile_ns += dt.as_nanos();
            if o.trace {
                eprintln!("[jit] compiled {} ({} ops, {} bytes, {} us)", describe(code), code.ops.len(), mem.len(), dt.as_micros());
            }
            if let Some(l) = listing {
                eprintln!("[jit] ---- {} ({} ops, {} bytes at {:p})\n{l}", describe(code), code.ops.len(), mem.len(), mem.ptr());
            }
            slot.from_interp.set(code.ops.len() >= o.entry_min_ops || has_loop(code));
            slot.entry.set(mem.ptr() as usize);
            let _ = slot.code.set(JitCode { mem: std::mem::ManuallyDrop::new(mem) });
            slot.state.set(COMPILED);
        }
        Err(why) => {
            stats.rejected += 1;
            if o.trace {
                eprintln!("[jit] rejected {}: {why}", describe(code));
            }
            slot.state.set(REJECTED);
        }
    }
}

/// Generate the native code of `code` (and its listing when dumping).
fn build(code: &FunctionCode) -> Result<(CodeMem, Option<String>), String> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        let o = options();
        let dump = o.dump.as_ref().map(|d| d == "*" || code.name.to_rust_string().contains(d.as_str())).unwrap_or(false);
        emit::compile(code, dump)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = code;
        Err("no code generator for this architecture".into())
    }
}

// Keep the VM hook available when the feature is enabled without a backend.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
impl Realm {
    #[inline(always)]
    pub(crate) fn jit_reload(&mut self, _code: &FunctionCode, _pc: usize) -> crate::vm::Ctl {
        crate::vm::Ctl::Next
    }
}

#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod budget_tests {
    use super::*;

    struct RestoreCodeBytes(usize);
    impl Drop for RestoreCodeBytes {
        fn drop(&mut self) {
            CODE_BYTES.with(|n| n.set(self.0));
        }
    }

    #[test]
    fn projected_mapping_cannot_exceed_code_budget() {
        if !rabbithole_jit::supported() { return; }
        let _restore = RestoreCodeBytes(code_bytes());
        let mut realm = Realm::new();
        realm.set_jit(true, 0);
        let code = realm.compile("21 + 21", "budget.js", false).unwrap();
        // The small function's bytes fit in the remaining space, but
        // the page-rounded mapping would cross the limit by one byte.
        let remaining = rabbithole_jit::ExecMem::mapped_len_for(1).unwrap() - 1;
        let baseline = MAX_CODE_BYTES - remaining;
        CODE_BYTES.with(|n| n.set(baseline));
        let mut stats = Stats::default();
        compile(&code, &mut stats);
        assert_eq!(code.jit.s.state.get(), REJECTED);
        assert_eq!(code.jit.s.entry.get(), 0);
        assert!(code.jit.s.code.get().is_none());
        assert_eq!(stats.compiled, 0);
        assert_eq!(code_bytes(), baseline);
        // Rejecting compilation leaves the same script runnable by the VM.
        let result = realm.run_script(code).unwrap();
        assert_eq!(realm.to_string(result).unwrap().to_rust_string(), "42");
    }

    #[test]
    fn final_page_fits_exactly_and_is_released() {
        if !rabbithole_jit::supported() { return; }
        let _restore = RestoreCodeBytes(code_bytes());
        let page = rabbithole_jit::ExecMem::mapped_len_for(1).unwrap();
        let baseline = MAX_CODE_BYTES - page;
        let start = code_bytes();
        let extra;
        {
            let mut realm = Realm::new();
            let code = realm.compile("21 + 21", "last-page.js", false).unwrap();
            // With RABBITHOLE_JIT_THRESHOLD=0 the realm's own builtin
            // scripts compile first; their code is released with the realm.
            extra = code_bytes() - start;
            CODE_BYTES.with(|n| n.set(baseline));
            let mut stats = Stats::default();
            compile(&code, &mut stats);
            assert_eq!(code.jit.s.state.get(), COMPILED);
            assert_eq!(stats.compiled, 1);
            assert_eq!(code_bytes(), MAX_CODE_BYTES);
            let result = realm.run_script(code).unwrap();
            assert_eq!(realm.to_string(result).unwrap().to_rust_string(), "42");
        }
        assert_eq!(code_bytes(), baseline - extra);
    }
}

#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod literal_tests {
    use super::*;
    use crate::bytecode::Op;

    #[test]
    fn numeric_literals_change_data_and_results_without_changing_native_instructions() {
        if !rabbithole_jit::supported() { return; }
        let mut realm = Realm::new();
        realm.set_jit(true, 0);
        let mut first_image: Option<Vec<u8>> = None;
        for (local, right) in [(12.3456789012345, 3456.78901234567), (98.7654321098765, 8765.43210987654)] {
            let source = format!("(function(input) {{ let local = {local}; while (input < 3) input++; return (input + {right}) + local; }})(0)");
            let script = realm.compile(&source, "literal-data.js", false).unwrap();
            let before = realm.jit_entries();
            assert_eq!(realm.run_script(script.clone()).unwrap().as_number(), Some((3.0 + right) + local));
            assert!(realm.jit_entries() > before);
            // A nested function can start as a lazy placeholder. Inspect the
            // actual compiled function and its live image after invocation.
            let function = &script.functions[0];
            let compiled = function.compiled_code();
            let code = compiled.as_ref().unwrap_or(function);
            let literal_index = |value| code.constants.iter().position(|v| v.as_number() == Some(value)).unwrap();
            let (local_index, right_index) = (literal_index(local), literal_index(right));
            assert!(code.ops.iter().any(|op| matches!(op, Op::LoadK(_, index) if *index as usize == local_index)));
            assert!(code.ops.iter().any(|op| matches!(op, Op::AddRK(_, _, index) if *index as usize == right_index)));

            let native = &code.jit.s.code.get().expect("native function image").mem;
            #[cfg(windows)]
            {
                use rabbithole_jit::range_has_executable_pages;
                let constants = code.constants.as_slice();
                assert_eq!(range_has_executable_pages(constants.as_ptr() as usize, std::mem::size_of_val(constants)), Some(false));
                assert_eq!(range_has_executable_pages(native.ptr() as usize, native.len()), Some(true));
            }
            // SAFETY: the live native image contains native.len() initialized bytes.
            let image = unsafe { std::slice::from_raw_parts(native.ptr(), native.len()) };
            if let Some(first) = &first_image {
                // This covers encodings that could split a literal into
                // multiple instructions as well as a raw immediate.
                assert!(first.as_slice() == image, "literal values changed the native instructions");
            } else {
                first_image = Some(image.to_vec());
            }
        }
    }
}
