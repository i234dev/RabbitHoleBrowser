//! AArch64 templates for the register bytecode (the counterpart of the
//! x86-64 `emit.rs`, instruction for instruction).
//!
//! Fixed registers (callee-saved in AAPCS64): `x19` = [`Ctx`], `x20` =
//! frame slots (reloaded from `ctx.slots` after every helper), `x21` =
//! `TAG_MIN` (first non-number bit pattern, also `undefined`), `x22` =
//! `TAG_BIGINT` (first reference counted pattern), `x23` = constants,
//! `x24` = the hole (`TAG_MIN + 2`), `x29` = frame pointer. Values are never
//! kept in registers across instructions: every instruction reads its
//! operands from the frame and writes its result back, so any instruction
//! boundary is a valid entry or exit point.
//!
//! Scratch registers: `x0`..`x12` within a template, `x16` for call targets
//! and memory operands of comparisons, `x17` for the assembler's own
//! expansions (large offsets and immediates), `d0`..`d2` for doubles. `x18`
//! is never touched.
//!
//! Number cache: within straight-line code, `d8`..`d15` (callee-saved, so
//! helper calls keep them) hold the values of recently read or written
//! slots known to be numbers. Slots are still written through, so the frame
//! stays exact at every boundary; the cache only saves loads and tag checks.
//! An instruction reached other than by falling through (a jump, the entry
//! table, a slow path's continuation) enters at its label, where an
//! out-of-line block reloads the cached slots and continues at the
//! fall-through point; if one of them no longer holds a number, an
//! out-of-line copy of the instruction compiled without the cache runs
//! instead and continues at the next instruction's label.
//!
//! Native code never copies or overwrites a reference-counted value
//! (strings, BigInts) without adjusting its count; JavaScript constants are
//! loaded from the constant table, never embedded as immediates.

use super::helpers::*;
use super::plan::{classify, validate, Class};
use crate::bytecode::{FunctionCode, Op};
use crate::value::{Value, TAG_MIN};
use rabbithole_jit::aarch64::*;
use rabbithole_jit::ExecMem;

const CTX: u8 = X19;
const SLOTS: u8 = X20;
const TAGMIN: u8 = X21;
const RCMIN: u8 = X22;
const CONSTS: u8 = X23;
const HOLE: u8 = X24;
/// Temporary for memory operands (`x17` belongs to the assembler).
const T: u8 = X16;

const TAG_BIGINT: u64 = 0xFFFC_0000_0000_0000;
const TAG_OBJECT: u64 = 0xFFFB_0000_0000_0000;
const TAG_STRING: u64 = 0xFFFD_0000_0000_0000;
/// `PropIc` field offsets (`repr(C)`).
const IC_KIND: i32 = std::mem::offset_of!(crate::bytecode::PropIc, kind) as i32;
const IC_SHAPE: i32 = std::mem::offset_of!(crate::bytecode::PropIc, shape) as i32;
const IC_SLOT: i32 = std::mem::offset_of!(crate::bytecode::PropIc, slot) as i32;
const IC_HOLDER: i32 = std::mem::offset_of!(crate::bytecode::PropIc, holder) as i32;
const IC_HOLDER_SHAPE: i32 = std::mem::offset_of!(crate::bytecode::PropIc, holder_shape) as i32;
const IC_MID: i32 = std::mem::offset_of!(crate::bytecode::PropIc, mid) as i32;
const IC_MID_SHAPE: i32 = std::mem::offset_of!(crate::bytecode::PropIc, mid_shape) as i32;
const CANON_NAN: u64 = 0x7FF8_0000_0000_0000;
const PTR_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// Offsets from `TAG_MIN` of the special values.
const NULL: i64 = 1;
const EMPTY: i64 = 2;
const FALSE: i64 = 4;
const TRUE: i64 = 5;

fn soff(i: u16) -> i32 {
    i as i32 * 8
}

fn koff(i: u32) -> i32 {
    i as i32 * 8
}

/// An out-of-line path, emitted after the function body.
enum Stub {
    /// Call `helper(ctx, arg)`, then continue at `resume` (or follow the
    /// status).
    Helper { from: Label, helper: usize, name: &'static str, arg: u32, resume: Label },
    /// Release the reference-counted value whose bits are in `reg`, then
    /// continue at `resume`.
    Release { from: Label, reg: u8, resume: Label },
    /// `GetPropR` of a prototype kind: `x1` = the cache record, `x0` = the
    /// receiver's entry (shape checked), `x9` = the kind; continues at
    /// `own` with `x0` = the holder's entry, or at `miss`.
    ProtoGet { from: Label, own: Label, miss: Label, l: super::layout::Layout },
    /// `GetPropR` whose receiver (`x0` = its entry, `w2` = its shape, `x8`
    /// = realm) does not have the site's shape: the megamorphic cache's
    /// entry for (shape, `key`), when it holds an own or prototype record,
    /// becomes the record (`x1`, kind in `x9`) at `checked`.
    MegaGet { from: Label, checked: Label, absent: Label, miss: Label, l: super::layout::Layout, key: u64 },
    /// `GetElemR` / `SetElemR` whose receiver (`x0` = its entry, `x8` =
    /// realm) is not an array: a typed array element through the function's
    /// shared access code, or `slow`.
    Typed { from: Label, k: u16, dst: Result<u16, u16>, slow: Label, resume: Label },
    /// `CallR` through `h_call` (packed static operands in `args`).
    Call { from: Label, pc: usize, args: u64 },
    /// `ReturnR` through `h_return` (never continues in line).
    Return { from: Label, slot: u16 },
    /// A NaN result in `reg`: replace it by the canonical NaN (a quieted
    /// signaling NaN could fall in the tag space), then continue.
    Canon { from: Label, resume: Label, reg: u8 },
    /// Entry of an instruction whose fall-through point expects cached
    /// slots: reload them and continue at `fast`; when one no longer holds
    /// a number, run a copy of the instruction compiled without the cache.
    Reload { from: Label, fast: Label, regs: Vec<(u16, u8)>, pc: usize },
}

/// First and last number cache registers.
const CACHE_FIRST: u8 = 8;
const CACHE_LAST: u8 = 15;

struct Gen<'a> {
    a: Asm,
    code: &'a FunctionCode,
    labels: Vec<Label>,
    stubs: Vec<Stub>,
    /// Shared: non-zero helper status (exit or internal jump).
    status: Label,
    /// Reference counts are adjusted inline ([`super::rc_inline`]).
    rc: bool,
    /// Object layout for inline property access ([`super::layout`]).
    lay: Option<super::layout::Layout>,
    /// Frame and closure layout for native calls and returns.
    cl: Option<super::layout::CallLayout>,
    /// Typed array layout, and the function's shared code that loads and
    /// stores their elements (bound when some instruction uses it).
    ty: Option<super::layout::TypedLayout>,
    typed_load: Option<Label>,
    typed_store: Option<Label>,
    /// Number cache: (slot, register, last use).
    cache: Vec<(u16, u8, u32)>,
    stamp: u32,
    /// Cache registers the current instruction reads (not to be evicted).
    pinned: u32,
    /// Slot whose new value the current instruction left in the cache.
    produced: Option<u16>,
}

/// Calls with more arguments than this take `h_call`.
const MAX_INLINE_ARGS: u16 = 8;

impl Gen<'_> {
    fn lbl(&self, pc: usize) -> Label {
        self.labels[pc]
    }

    /// The cache register holding slot `s`.
    fn cached(&mut self, s: u16) -> Option<u8> {
        self.stamp += 1;
        let st = self.stamp;
        let e = self.cache.iter_mut().find(|e| e.0 == s)?;
        e.2 = st;
        self.pinned |= 1 << e.1;
        Some(e.1)
    }

    /// A cache register to (re)use: a free one, else the least recently
    /// used one not read by the current instruction (its slots leave the
    /// cache).
    fn pick(&mut self) -> u8 {
        let free = (CACHE_FIRST..=CACHE_LAST).find(|r| self.pinned & (1 << r) == 0 && !self.cache.iter().any(|e| e.1 == *r));
        let r = match free {
            Some(r) => r,
            None => {
                let pinned = self.pinned;
                self.cache.iter().filter(|e| pinned & (1 << e.1) == 0).min_by_key(|e| e.2).map(|e| e.1).expect("a cache register")
            }
        };
        self.cache.retain(|e| e.1 != r);
        r
    }

    /// A cache register for slot `s` about to be loaded.
    fn alloc(&mut self, s: u16) -> u8 {
        self.cache.retain(|e| e.0 != s);
        let r = self.pick();
        self.stamp += 1;
        self.cache.push((s, r, self.stamp));
        self.pinned |= 1 << r;
        r
    }

    /// The register for the new value of slot `d` (written last by the
    /// instruction): its own register when no other slot shares it.
    fn result(&mut self, d: u16) -> u8 {
        self.produced = Some(d);
        self.stamp += 1;
        if let Some(i) = self.cache.iter().position(|e| e.0 == d) {
            let r = self.cache[i].1;
            if self.cache.iter().filter(|e| e.1 == r).count() == 1 {
                self.cache[i].2 = self.stamp;
                return r;
            }
            self.cache.remove(i);
        }
        let r = self.pick();
        self.cache.push((d, r, self.stamp));
        r
    }

    /// Slot `d` now holds the value of cache register `r` too.
    fn alias(&mut self, d: u16, r: u8) {
        self.produced = Some(d);
        self.cache.retain(|e| e.0 != d);
        self.stamp += 1;
        self.cache.push((d, r, self.stamp));
    }

    fn invalidate(&mut self, d: u16) {
        self.cache.retain(|e| e.0 != d);
    }

    /// A number operand in a register: slot `s`'s cache register, or the
    /// slot loaded into one (jumping to `slow` unless it is a number).
    fn num(&mut self, s: u16, slow: Label) -> u8 {
        if let Some(r) = self.cached(s) {
            return r;
        }
        let r = self.alloc(s);
        self.load_num_d(r, T, s, slow);
        r
    }

    /// Store number register `r` into slot `d`, canonicalizing a NaN out
    /// of line first when `canon`.
    fn store_num(&mut self, r: u8, d: u16, slow: Label, canon: bool) {
        if canon {
            self.canon_d(r);
        }
        self.store_d(r, d, slow);
    }

    /// Replace a NaN in `r` by the canonical NaN (out of line).
    fn canon_d(&mut self, r: u8) {
        let (from, resume) = (self.a.label(), self.a.label());
        self.a.fcmp(r, r);
        self.a.b_cond(VS, from);
        self.a.bind(resume);
        self.stubs.push(Stub::Canon { from, resume, reg: r });
    }

    /// `d0` = `ra`, `d1` = `rb` (arguments of `h_mod` / `h_pow`).
    fn args_d0_d1(&mut self, ra: u8, rb: u8) {
        if rb == D0 && ra == D1 {
            self.a.fmov_dd(D2, D0);
            self.a.fmov_dd(D0, D1);
            self.a.fmov_dd(D1, D2);
            return;
        }
        if rb == D0 {
            self.a.fmov_dd(D1, D0);
            if ra != D0 {
                self.a.fmov_dd(D0, ra);
            }
            return;
        }
        if ra != D0 {
            self.a.fmov_dd(D0, ra);
        }
        if rb != D1 {
            self.a.fmov_dd(D1, rb);
        }
    }

    fn lds(&mut self, r: u8, s: u16) {
        self.a.ldx(r, SLOTS, soff(s));
    }
    fn sts(&mut self, r: u8, s: u16) {
        self.a.stx(r, SLOTS, soff(s));
    }

    /// Flags of `cmp w(reg), #v` for a 32-bit value.
    fn cmp_w(&mut self, reg: u8, v: u32) {
        self.a.cmp_imm_w(reg, v as i32 as i64);
    }
    /// Flags of comparing the 32-bit word at `[base + off]` with `v`.
    fn cmp_mem_w_imm(&mut self, base: u8, off: i32, v: u32) {
        self.a.ldw(T, base, off);
        self.cmp_w(T, v);
    }
    /// Flags of `cmp w(reg), w[base + off]`.
    fn cmp_w_mem(&mut self, reg: u8, base: u8, off: i32) {
        self.a.ldw(T, base, off);
        self.a.cmp_w(reg, T);
    }
    /// Flags of `cmp reg, [base + off]` (64-bit).
    fn cmp_x_mem(&mut self, reg: u8, base: u8, off: i32) {
        self.a.ldx(T, base, off);
        self.a.cmp(reg, T);
    }
    /// Flags of comparing the 64-bit word at `[base + off]` with `v`.
    fn cmp_mem_x_imm(&mut self, base: u8, off: i32, v: i64) {
        self.a.ldx(T, base, off);
        self.a.cmp_imm(T, v);
    }
    /// `[base + off] += delta` (64-bit).
    fn add_mem_x(&mut self, base: u8, off: i32, delta: i64) {
        self.a.ldx(T, base, off);
        self.a.add_imm(T, T, delta);
        self.a.stx(T, base, off);
    }
    /// `dst = id * size + [x8 + ptr_off]` style address computation:
    /// `dst = base_reg_value + idx * size`.
    fn scaled_add(&mut self, dst: u8, idx: u8, size: i32, base: u8, base_off: i32) {
        if size > 0 && (size as u32).is_power_of_two() {
            let sh = (size as u32).trailing_zeros() as u8;
            self.a.ldx(T, base, base_off);
            self.a.alu(W::X64, rabbithole_jit::aarch64::Op::Add, dst, T, idx, Shift::Lsl, sh);
        } else {
            self.a.mov_imm(T, size as i64 as u64);
            self.a.mul(W::X64, dst, idx, T);
            self.a.ldx(T, base, base_off);
            self.a.rrr(rabbithole_jit::aarch64::Op::Add, dst, dst, T);
        }
    }

    /// Call `helper(ctx, arg)` inline (`x2` passes through); on a non-zero
    /// status leave through the status stub; reload the slot base.
    fn call_helper(&mut self, helper: usize, name: &str, arg: u32) {
        self.a.mov(X0, CTX);
        self.a.mov_imm32(X1, arg);
        self.a.call_abs(helper, name);
        self.a.ldx(SLOTS, CTX, CTX_SLOTS);
        self.a.cbz(W::X64, true, X0, self.status);
    }

    /// A jump to an out-of-line call of `helper(ctx, pc)` that continues
    /// at `resume`.
    fn slow(&mut self, helper: usize, name: &'static str, pc: usize, resume: Label) -> Label {
        let from = self.a.label();
        self.stubs.push(Stub::Helper { from, helper, name, arg: pc as u32, resume });
        from
    }

    /// The generic slow path of the instruction at `pc`, continuing with
    /// the next one.
    fn exec_slow(&mut self, pc: usize) -> Label {
        let next = self.lbl(pc + 1);
        self.slow(h_exec as *const () as usize, "h_exec", pc, next)
    }

    /// Decrement the safe-point tick; at zero, `h_tick(ctx, fpc)` and
    /// continue at `resume`.
    fn tick(&mut self, fpc: usize, resume: Label) {
        self.a.ldx(X0, CTX, CTX_TICK);
        self.a.ldw(X1, X0, 0);
        self.a.alu_imm(W::W32, rabbithole_jit::aarch64::Op::Subs, X1, X1, 1);
        self.a.stw(X1, X0, 0);
        let s = self.slow(h_tick as *const () as usize, "h_tick", fpc, resume);
        self.a.b_cond(EQ, s);
    }

    /// Jump to instruction `t` from instruction `pc` (backward jumps tick).
    fn jump(&mut self, pc: usize, t: usize) {
        if t <= pc {
            let target = self.lbl(t);
            self.tick(t, target);
        }
        let l = self.lbl(t);
        self.a.b(l);
    }

    /// Conditional jump to `t` on `cc` (backward jumps tick).
    fn jump_if(&mut self, cc: u8, pc: usize, t: usize) {
        if t > pc {
            let l = self.lbl(t);
            self.a.b_cond(cc, l);
        } else {
            let skip = self.a.label();
            self.a.b_cond(invert(cc), skip);
            self.jump(pc, t);
            self.a.bind(skip);
        }
    }

    /// `r` = slot `s`, jumping to `slow` unless it is a number.
    fn load_num(&mut self, r: u8, s: u16, slow: Label) {
        self.lds(r, s);
        self.a.cmp(r, TAGMIN);
        self.a.b_cond(HS, slow);
    }

    /// `dn` = slot `s` as a double, jumping to `slow` unless it is a
    /// number (`r` gets the bits for the check; the double is loaded
    /// directly, off the conversion's latency).
    fn load_num_d(&mut self, dn: u8, r: u8, s: u16, slow: Label) {
        self.lds(r, s);
        self.a.ldr(Sz::D, dn, SLOTS, soff(s));
        self.a.cmp(r, TAGMIN);
        self.a.b_cond(HS, slow);
    }

    /// `d` = constant `k` when it is a number (`false`: it is not).
    fn load_knum(&mut self, d: u8, k: u32) -> bool {
        if !self.code.constants[k as usize].is_number() {
            return false;
        }
        self.a.ldr(Sz::D, d, CONSTS, koff(k));
        true
    }

    /// Store `x0` (an owned value) into slot `d`, releasing the old value.
    /// Without inline reference counts, a counted old value takes `slow`
    /// (which redoes the whole instruction) instead. Must end the
    /// template: the release may call out (caller-saved registers die).
    fn store(&mut self, d: u16, slow: Label) {
        self.lds(X2, d);
        if self.rc {
            self.sts(X0, d);
            self.release_if_counted(X2);
        } else {
            self.a.cmp(X2, RCMIN);
            self.a.b_cond(HS, slow);
            self.sts(X0, d);
        }
    }

    /// Release the value in `reg` (a reference given up) if it is counted,
    /// out of line.
    fn release_if_counted(&mut self, reg: u8) {
        let (from, resume) = (self.a.label(), self.a.label());
        self.a.cmp(reg, RCMIN);
        self.a.b_cond(HS, from);
        self.a.bind(resume);
        self.stubs.push(Stub::Release { from, reg, resume });
    }

    /// Take a new reference to the value in `reg` if it is counted
    /// (`scratch` is clobbered). Only with inline reference counts.
    fn retain_if_counted(&mut self, reg: u8, scratch: u8) {
        debug_assert!(self.rc);
        let skip = self.a.label();
        self.a.cmp(reg, RCMIN);
        self.a.b_cond(LO, skip);
        self.retain(reg, scratch);
        self.a.bind(skip);
    }

    /// Take a new reference to the counted value in `reg`.
    fn retain(&mut self, reg: u8, scratch: u8) {
        self.a.logic_imm(W::X64, rabbithole_jit::aarch64::Op::And, scratch, reg, PTR_MASK);
        self.a.ldx(X17, scratch, -16);
        self.a.add_imm(X17, X17, 1);
        self.a.stx(X17, scratch, -16);
    }

    /// Store the number in `dn` (not a NaN in the tag space) into slot `d`,
    /// releasing the old value as [`Gen::store`] does.
    fn store_d(&mut self, dn: u8, d: u16, slow: Label) {
        self.lds(X2, d);
        if self.rc {
            self.a.str(Sz::D, dn, SLOTS, soff(d));
            self.release_if_counted(X2);
        } else {
            self.a.cmp(X2, RCMIN);
            self.a.b_cond(HS, slow);
            self.a.str(Sz::D, dn, SLOTS, soff(d));
        }
    }

    /// `x % y` of two numbers in `d0` / `d1` into `d0`: integer division
    /// when `x` is a non-negative int32 and `y` a non-zero int32 (the
    /// remainder is exact and has `x`'s sign, so +0 stays +0), `fmod`
    /// otherwise. Clobbers `x0`..`x2`, `d2`.
    fn modulo(&mut self) {
        let (call, done) = (self.a.label(), self.a.label());
        self.a.fmov_xd(X0, D0);
        self.a.tbz(true, X0, 63, call);
        self.a.fcvtzs_w(X0, D0);
        self.a.scvtf_w(D2, X0);
        self.a.fcmp(D0, D2);
        self.a.b_cond(NE, call);
        self.a.fcvtzs_w(X1, D1);
        self.a.scvtf_w(D2, X1);
        self.a.fcmp(D1, D2);
        self.a.b_cond(NE, call);
        self.a.cbz(W::W32, false, X1, call);
        self.a.sdiv(W::W32, X2, X0, X1);
        self.a.msub(W::W32, X0, X2, X1, X0);
        self.a.scvtf_w(D0, X0);
        self.a.b(done);
        self.a.bind(call);
        self.a.call_abs(h_mod as *const () as usize, "h_mod");
        self.a.bind(done);
    }

    /// ToInt32 of the number in `dn` into `w(r)`, or `slow` (outside the
    /// range of the 64-bit truncation). NaN converts to 0, as ToInt32 wants.
    fn to_int32(&mut self, r: u8, dn: u8, slow: Label) {
        if jscvt() {
            self.a.fjcvtzs(r, dn);
            return;
        }
        self.a.fcvtzs(r, dn);
        // Saturated results (i64::MIN, i64::MAX) are the only ones whose
        // `x ^ (x >> 63)` is i64::MAX.
        self.a.alu(W::X64, rabbithole_jit::aarch64::Op::Eor, X17, r, r, Shift::Asr, 63);
        self.a.alu_imm(W::X64, rabbithole_jit::aarch64::Op::Adds, XZR, X17, 1);
        self.a.b_cond(VS, slow);
    }

    /// Truthiness of `x0` (a slot value): jumps to `yes` or `no`.
    fn truthy(&mut self, yes: Label, no: Label) {
        let nonnum = self.a.label();
        self.a.cmp(X0, TAGMIN);
        self.a.b_cond(HS, nonnum);
        self.a.fmov_dx(D0, X0);
        self.a.fcmp_zero(D0);
        // equal to zero or unordered (NaN): falsy
        self.a.b_cond(EQ, no);
        self.a.b_cond(VS, no);
        self.a.b(yes);
        self.a.bind(nonnum);
        self.a.add_imm(X1, TAGMIN, TRUE);
        self.a.cmp(X0, X1);
        self.a.b_cond(EQ, yes);
        // undefined / null / empty / false: the TAG_MIN group
        self.a.rrr(rabbithole_jit::aarch64::Op::Sub, X1, X0, TAGMIN);
        self.a.lsr_imm(W::X64, X1, X1, 48);
        self.a.cbz(W::X64, false, X1, no);
        // strings, objects, symbols, BigInts: the runtime decides.
        self.a.mov(X1, X0);
        self.a.mov(X0, CTX);
        self.a.call_abs(h_truthy as *const () as usize, "h_truthy");
        self.a.cbz(W::W32, true, X0, yes);
        self.a.b(no);
    }

    /// Numeric comparison of `ra` (a) and `rb` (b): the condition under
    /// which the relation holds (false when unordered). `rel` 0 `<`, 1
    /// `<=`, 2 `>`, 3 `>=`.
    fn compare(&mut self, rel: u8, ra: u8, rb: u8) -> u8 {
        self.a.fcmp(ra, rb);
        match rel {
            0 => MI,
            1 => LS,
            2 => GT,
            _ => GE,
        }
    }

    /// Operands `a` (slot) and `b` (slot or constant) as numbers in
    /// registers, or a jump to `slow`. `None`: `b` is a constant that is
    /// not a number (the instruction always takes the slow path).
    fn operands(&mut self, a: u16, b: Result<u16, u32>, slow: Label) -> Option<(u8, u8)> {
        match b {
            Ok(b) => {
                let ra = self.num(a, slow);
                let rb = self.num(b, slow);
                Some((ra, rb))
            }
            Err(k) => {
                if !self.code.constants[k as usize].is_number() {
                    return None;
                }
                let ra = self.num(a, slow);
                self.load_knum(D1, k);
                Some((ra, D1))
            }
        }
    }

    fn arith(&mut self, pc: usize, op: Option<FOp>, d: u16, a: u16, b: Result<u16, u32>) {
        let slow = if op == Some(FOp::Add) {
            let next = self.lbl(pc + 1);
            self.slow(h_add as *const () as usize, "h_add", pc, next)
        } else {
            self.exec_slow(pc)
        };
        let Some((ra, rb)) = self.operands(a, b, slow) else {
            self.a.b(slow);
            return;
        };
        match op {
            Some(op) => {
                let r = self.result(d);
                self.a.fop(op, r, ra, rb);
                self.store_num(r, d, slow, true);
            }
            None => {
                self.args_d0_d1(ra, rb);
                self.modulo();
                let r = self.result(d);
                self.a.fmov_dd(r, D0);
                self.store_num(r, d, slow, true);
            }
        }
    }

    fn bitop(&mut self, pc: usize, kd: u8, d: u16, a: u16, b: Result<u16, u32>) {
        use rabbithole_jit::aarch64::Op as A;
        let slow = self.exec_slow(pc);
        let Some((ra, rb)) = self.operands(a, b, slow) else {
            self.a.b(slow);
            return;
        };
        match kd {
            0..=3 => {
                let op = [FOp::Add, FOp::Sub, FOp::Mul, FOp::Div][kd as usize];
                let r = self.result(d);
                self.a.fop(op, r, ra, rb);
                self.store_num(r, d, slow, true);
            }
            4 | 11 => {
                self.args_d0_d1(ra, rb);
                if kd == 4 {
                    self.modulo();
                } else {
                    self.a.call_abs(h_pow as *const () as usize, "h_pow");
                }
                let r = self.result(d);
                self.a.fmov_dd(r, D0);
                self.store_num(r, d, slow, true);
            }
            5..=10 => {
                self.to_int32(X0, ra, slow);
                self.to_int32(X1, rb, slow);
                match kd {
                    5 => self.a.alu(W::W32, A::And, X0, X0, X1, Shift::Lsl, 0),
                    6 => self.a.alu(W::W32, A::Orr, X0, X0, X1, Shift::Lsl, 0),
                    7 => self.a.alu(W::W32, A::Eor, X0, X0, X1, Shift::Lsl, 0),
                    8 => self.a.shift_reg(W::W32, Shift::Lsl, X0, X0, X1),
                    9 => self.a.shift_reg(W::W32, Shift::Asr, X0, X0, X1),
                    _ => self.a.shift_reg(W::W32, Shift::Lsr, X0, X0, X1),
                }
                let r = self.result(d);
                if kd == 10 {
                    self.a.ucvtf_w(r, X0);
                } else {
                    self.a.scvtf_w(r, X0);
                }
                // never a NaN
                self.store_d(r, d, slow);
            }
            _ => self.a.b(slow),
        }
    }

    /// `x0` = slot `a`, `x1` = slot or constant `b`.
    fn load_pair(&mut self, a: u16, b: Result<u16, u32>) {
        self.lds(X0, a);
        match b {
            Ok(b) => self.lds(X1, b),
            Err(k) => self.a.ldx(X1, CONSTS, koff(k)),
        }
    }

    fn cmp(&mut self, pc: usize, kd: u8, d: u16, a: u16, b: Result<u16, u32>) {
        let slow = self.exec_slow(pc);
        let done = self.a.label();
        let (yes, no) = (self.a.label(), self.a.label());
        if (4..=7).contains(&kd) {
            // (In)equality: numbers inline, anything else through the
            // runtime's strict_equals (pure) or, for loose equality, the
            // cases that run no JavaScript (h_loose_eq; 2: undecided).
            let generic = self.a.label();
            self.load_pair(a, b);
            self.a.cmp(X0, TAGMIN);
            self.a.b_cond(HS, generic);
            self.a.cmp(X1, TAGMIN);
            self.a.b_cond(HS, generic);
            self.a.fmov_dx(D0, X0);
            self.a.fmov_dx(D1, X1);
            self.a.fcmp(D0, D1);
            let (eq, ne) = if kd == 4 || kd == 6 { (yes, no) } else { (no, yes) };
            self.a.b_cond(EQ, eq);
            self.a.b(ne);
            self.a.bind(generic);
            self.eq_generic(kd < 6, eq, ne, slow);
        } else {
            let Some((ra, rb)) = self.operands(a, b, slow) else {
                self.a.b(slow);
                return;
            };
            match kd {
                0..=3 => {
                    let cc = self.compare(kd, ra, rb);
                    self.a.b_cond(cc, yes);
                    self.a.b(no);
                }
                6 => {
                    self.a.fcmp(ra, rb);
                    self.a.b_cond(EQ, yes);
                    self.a.b(no);
                }
                _ => {
                    self.a.fcmp(ra, rb);
                    self.a.b_cond(NE, yes);
                    self.a.b(no);
                }
            }
        }
        self.a.bind(yes);
        self.a.add_imm(X0, TAGMIN, TRUE);
        self.a.b(done);
        self.a.bind(no);
        self.a.add_imm(X0, TAGMIN, FALSE);
        self.a.bind(done);
        self.store(d, slow);
    }

    /// Equality of `x0` and `x1` when at least one is not a number:
    /// identical bits are equal (the same string, object, symbol or
    /// special value); for strict equality, different bits are unequal
    /// unless both are strings or BigInts (contents) or one is the hole
    /// (equal to undefined). Anything undecided calls the runtime
    /// (`h_strict_eq`, or `h_loose_eq`, whose 2 takes `slow`).
    fn eq_generic(&mut self, strict: bool, eq: Label, ne: Label, slow: Label) {
        self.a.cmp(X0, X1);
        self.a.b_cond(EQ, eq);
        let call = self.a.label();
        if strict {
            let small = self.a.label();
            self.a.cmp(X0, RCMIN);
            self.a.b_cond(LO, small);
            self.a.cmp(X1, RCMIN);
            self.a.b_cond(LO, ne);
            self.a.b(call);
            self.a.bind(small);
            self.a.cmp(X1, RCMIN);
            self.a.b_cond(HS, ne);
            self.a.cmp(X0, HOLE);
            self.a.b_cond(EQ, call);
            self.a.cmp(X1, HOLE);
            self.a.b_cond(NE, ne);
        }
        self.a.bind(call);
        self.a.mov(X2, X1);
        self.a.mov(X1, X0);
        self.a.mov(X0, CTX);
        if strict {
            self.a.call_abs(h_strict_eq as *const () as usize, "h_strict_eq");
        } else {
            self.a.call_abs(h_loose_eq as *const () as usize, "h_loose_eq");
            self.a.cmp_imm_w(X0, 2);
            self.a.b_cond(EQ, slow);
        }
        self.a.cbz(W::W32, true, X0, eq);
        self.a.b(ne);
    }

    /// Fused compare-and-jump: `jump_when` true jumps when the relation
    /// holds (JumpIf*), false when it does not (JumpUnless*).
    fn cmp_jump(&mut self, pc: usize, rel: u8, jump_when: bool, a: u16, b: Result<u16, u32>, t: u32) {
        let slow = self.exec_slow(pc);
        let Some((ra, rb)) = self.operands(a, b, slow) else {
            self.a.b(slow);
            return;
        };
        let cc = self.compare(rel, ra, rb);
        // NaN: the relation is false (unordered fails mi/ls/gt/ge).
        self.jump_if(if jump_when { cc } else { invert(cc) }, pc, t as usize);
    }

    /// `JumpIfStrict(Not)Eq`.
    fn eq_jump(&mut self, pc: usize, eq: bool, a: u16, b: Result<u16, u32>, t: u32) {
        let (yes, no) = (self.a.label(), self.a.label());
        let generic = self.a.label();
        self.load_pair(a, b);
        self.a.cmp(X0, TAGMIN);
        self.a.b_cond(HS, generic);
        self.a.cmp(X1, TAGMIN);
        self.a.b_cond(HS, generic);
        self.a.fmov_dx(D0, X0);
        self.a.fmov_dx(D1, X1);
        self.a.fcmp(D0, D1);
        self.a.b_cond(EQ, yes);
        self.a.b(no);
        self.a.bind(generic);
        // NaN is handled above.
        self.eq_generic(true, yes, no, yes);
        let (taken, fall) = if eq { (yes, no) } else { (no, yes) };
        self.a.bind(taken);
        self.jump(pc, t as usize);
        self.a.bind(fall);
    }

    /// Move slot `s` to slot `d` (`empty` converts `Empty` to undefined;
    /// `checked` throws on `Empty` through the helper).
    fn mov(&mut self, pc: usize, d: u16, s: u16, empty: bool, checked: bool) {
        let slow = self.exec_slow(pc);
        if let Some(r) = self.cached(s) {
            // a number: copied as is
            self.store_d(r, d, slow);
            self.alias(d, r);
            return;
        }
        self.lds(X0, s);
        if self.rc {
            self.retain_if_counted(X0, X1);
        } else {
            self.a.cmp(X0, RCMIN);
            self.a.b_cond(HS, slow);
        }
        if empty || checked {
            self.a.cmp(X0, HOLE);
            if checked {
                self.a.b_cond(EQ, slow);
            } else {
                self.a.csel(W::X64, X0, TAGMIN, X0, EQ);
            }
        }
        self.store(d, slow);
    }

    /// `GetGlobalR` (`Ok(dst)`) / `SetGlobalR` (`Err(src)`) through the
    /// site's cache: script `let`/`const` bindings (`IC_GLOBAL_LEX`) and
    /// global object data properties (`IC_GLOBAL_OBJ`) inline; misses,
    /// reference-counted values, TDZ and constants through the helper.
    fn global(&mut self, pc: usize, ic: u32, dst: Result<u16, u16>) {
        use rabbithole_jit::aarch64::Op as A;
        let (h, name) = match dst {
            Ok(_) => (h_get_global as *const () as usize, "h_get_global"),
            Err(_) => (h_set_global as *const () as usize, "h_set_global"),
        };
        let next = self.lbl(pc + 1);
        let slow = self.slow(h, name, pc, next);
        let Some(cell) = self.code.ics.get(ic as usize) else {
            self.a.b(slow);
            return;
        };
        let realm_gl = std::mem::offset_of!(crate::realm::Realm, global_lex);
        let gl_epoch = (realm_gl + std::mem::offset_of!(crate::ic::GlobalLex, epoch)) as i32;
        let gl_raw = (realm_gl + std::mem::offset_of!(crate::ic::GlobalLex, raw)) as i32;
        let lex_stride = std::mem::size_of::<(crate::value::Value, bool)>();
        let lex_val = std::mem::offset_of!((crate::value::Value, bool), 0) as i64;
        let lex_const = std::mem::offset_of!((crate::value::Value, bool), 1) as i32;
        let p_value = std::mem::offset_of!(crate::heap::Property, value) as i64;
        let p_flags = std::mem::offset_of!(crate::heap::Property, flags) as i32;
        let ic_kind = std::mem::offset_of!(crate::bytecode::PropIc, kind) as i32;
        let ic_shape = std::mem::offset_of!(crate::bytecode::PropIc, shape) as i32;
        let ic_slot = std::mem::offset_of!(crate::bytecode::PropIc, slot) as i32;
        let ic_holder = std::mem::offset_of!(crate::bytecode::PropIc, holder) as i32;
        let ic_mid = std::mem::offset_of!(crate::bytecode::PropIc, mid) as i32;
        if lex_stride != 16 {
            self.a.b(slow);
            return;
        }
        let (obj, have) = (self.a.label(), self.a.label());
        // x1 = the cache record, x0 = realm
        self.a.mov_imm(X1, cell as *const std::cell::Cell<crate::bytecode::PropIc> as u64);
        self.a.ldx(X0, CTX, CTX_REALM);
        self.a.ldw(X2, X1, ic_shape);
        self.cmp_w_mem(X2, X0, gl_epoch);
        self.a.b_cond(NE, slow);
        self.a.ldb(X2, X1, ic_kind);
        self.cmp_w(X2, crate::ic::IC_GLOBAL_LEX as u32);
        self.a.b_cond(NE, obj);
        // Lexical binding: x2 = &vals[slot]
        self.a.ldw(X2, X1, ic_slot);
        self.a.ldx(X0, X0, gl_raw);
        self.a.alu(W::X64, A::Add, X2, X0, X2, Shift::Lsl, 4);
        if dst.is_err() {
            // `const`: the helper throws
            self.a.ldb(X3, X2, lex_const);
            self.a.tbz(true, X3, 0, slow);
        }
        if lex_val != 0 {
            self.a.add_imm(X2, X2, lex_val);
        }
        self.a.b(have);
        // Global object data property: x2 = &property.value
        self.a.bind(obj);
        self.cmp_w(X2, crate::ic::IC_GLOBAL_OBJ as u32);
        self.a.b_cond(NE, slow);
        if dst.is_err() {
            // x0 = realm; x8 = the global object's id
            self.a.ldw(X8, X0, std::mem::offset_of!(crate::realm::Realm, global) as i32);
            self.barrier_check(X0, X8, X9, slow);
        }
        self.a.mov_imm(X0, crate::shape::proto_epoch_addr() as u64);
        self.a.ldw(X0, X0, 0);
        self.cmp_w_mem(X0, X1, ic_holder);
        self.a.b_cond(NE, slow);
        self.a.ldx(X2, X1, ic_mid);
        let mask = if dst.is_ok() { crate::heap::ACCESSOR } else { crate::heap::ACCESSOR | crate::heap::WRITABLE };
        let want = if dst.is_ok() { 0 } else { crate::heap::WRITABLE };
        self.a.ldb(X0, X2, p_flags);
        self.a.logic_imm(W::W32, A::And, X0, X0, mask as u64);
        self.cmp_w(X0, want as u32);
        self.a.b_cond(NE, slow);
        if p_value != 0 {
            self.a.add_imm(X2, X2, p_value);
        }
        // x2 = the binding's value cell
        self.a.bind(have);
        match dst {
            Ok(d) => {
                self.a.ldx(X0, X2, 0);
                // Uninitialized lexical binding (TDZ) or a counted value.
                self.a.cmp(X0, HOLE);
                self.a.b_cond(EQ, slow);
                if self.rc {
                    self.retain_if_counted(X0, X1);
                } else {
                    self.a.cmp(X0, RCMIN);
                    self.a.b_cond(HS, slow);
                }
                self.store(d, slow);
            }
            Err(s) => {
                self.a.ldx(X1, X2, 0);
                // TDZ, or the old value is counted
                self.a.cmp(X1, HOLE);
                self.a.b_cond(EQ, slow);
                if self.rc {
                    // x1 = old value, x0 = new value (retained)
                    self.lds(X0, s);
                    self.a.cmp(X0, HOLE);
                    self.a.b_cond(EQ, slow);
                    self.retain_if_counted(X0, X8);
                    self.a.stx(X0, X2, 0);
                    self.release_if_counted(X1);
                } else {
                    self.a.cmp(X1, RCMIN);
                    self.a.b_cond(HS, slow);
                    self.lds(X0, s);
                    self.a.cmp(X0, RCMIN);
                    self.a.b_cond(HS, slow);
                    self.a.cmp(X0, HOLE);
                    self.a.b_cond(EQ, slow);
                    self.a.stx(X0, X2, 0);
                }
            }
        }
    }

    /// Write barrier of an inline store into object `idr` (a register
    /// holding the zero-extended id; `realm` = realm, `tmp` clobbered):
    /// while the collector marks, an object it has not scanned yet goes to
    /// the helper, whose `get_mut` scans it first.
    fn barrier_check(&mut self, realm: u8, idr: u8, tmp: u8, slow: Label) {
        let marking = (std::mem::offset_of!(crate::realm::Realm, heap) + crate::heap::Heap::MARKING_OFFSET) as i32;
        let ok = self.a.label();
        self.a.ldb(tmp, realm, marking);
        self.a.tbz(false, tmp, 0, ok);
        match self.lay {
            Some(l) => {
                self.a.ldx(tmp, realm, l.marks_ptr);
                self.a.ls_idx(true, Sz::B, tmp, tmp, idr, false);
                self.cmp_w(tmp, crate::heap::BLACK as u32);
                self.a.b_cond(NE, slow);
            }
            None => self.a.b(slow),
        }
        self.a.bind(ok);
    }

    /// `x0` = address of the object table entry of the object in slot `o`
    /// (`x8` = realm), or `miss` when it is not an object.
    fn object_entry(&mut self, l: &super::layout::Layout, o: u16, miss: Label) {
        self.lds(X0, o);
        self.a.lsr_imm(W::X64, X2, X0, 32);
        self.cmp_w(X2, (TAG_OBJECT >> 32) as u32);
        self.a.b_cond(NE, miss);
        self.a.mov_w(X0, X0); // the id, zero-extended
        self.a.ldx(X8, CTX, CTX_REALM);
        self.object_at(l, X0, X0, miss);
    }

    /// `dst` = address of the object table entry of object id `id` (a
    /// zero-extended register; `x8` = realm), or `miss` past the table.
    fn object_at(&mut self, l: &super::layout::Layout, dst: u8, id: u8, miss: Label) {
        self.cmp_x_mem(id, X8, l.heap_len);
        self.a.b_cond(HS, miss);
        self.scaled_add(dst, id, l.obj_size, X8, l.heap_ptr);
    }

    /// Flags for `ne` = the object table entry at `x0` is not a scope
    /// (`scope`) / not an array (`x9` clobbered).
    fn is_kind(&mut self, l: &super::layout::Layout, scope: bool) {
        match (l.tag_niche, scope) {
            (false, true) => {
                self.a.ldb(X9, X0, l.scope_tag);
                self.cmp_w(X9, l.scope_tag_value as u32);
            }
            (false, false) => {
                self.a.ldb(X9, X0, l.scope_tag);
                self.cmp_w(X9, l.array_tag_value as u32);
            }
            (true, true) => {
                self.a.mov_imm(X9, l.scope_tag_value);
                self.cmp_x_mem(X9, X0, l.scope_tag);
            }
            (true, false) => {
                // Arrays: the capacity word has its top bit clear.
                self.a.ldx(X9, X0, l.scope_tag);
                self.a.lsr_imm(W::X64, X9, X9, 63);
                self.a.cmp_imm(X9, 0);
            }
        }
    }

    /// The running frame (the last one) into `dst` (`x8` = realm).
    fn last_frame(&mut self, l: &super::layout::Layout, dst: u8) {
        self.a.ldx(X1, X8, l.frames_len);
        self.scaled_add(dst, X1, l.frame_size, X8, l.frames_ptr);
        self.a.sub_imm(dst, dst, l.frame_size as i64);
    }

    /// `x0` = the `ScopeData` `depth` levels up the running frame's scope
    /// chain, or `slow` if some link is not a scope object (`x8` = realm,
    /// `w2` = the last scope's id).
    fn scope_data(&mut self, l: &super::layout::Layout, depth: u16, slow: Label) {
        self.a.ldx(X8, CTX, CTX_REALM);
        self.last_frame(l, X1);
        self.a.ldw(X2, X1, l.frame_scope);
        for i in 0..=depth {
            self.object_at(l, X0, X2, slow);
            self.is_kind(l, true);
            self.a.b_cond(NE, slow);
            self.a.ldx(X0, X0, l.scope_box);
            if i < depth {
                self.cmp_mem_w_imm(X0, l.sd_parent_tag, l.proto_some);
                self.a.b_cond(NE, slow);
                self.a.ldw(X2, X0, l.sd_parent_id);
            }
        }
    }

    /// Closure variable `s` of the scope `depth` levels up into slot `d`:
    /// the hole reads as undefined, or (`checked`) takes `slow`.
    fn get_local(&mut self, d: u16, depth: u16, s: u16, checked: bool, slow: Label) {
        let Some(l) = self.lay else {
            self.a.b(slow);
            return;
        };
        self.scope_data(&l, depth, slow);
        self.cmp_mem_x_imm(X0, l.sd_slots_len, s as i64);
        self.a.b_cond(LS, slow);
        self.a.ldx(X0, X0, l.sd_slots_ptr);
        self.a.ldx(X0, X0, s as i32 * 8);
        self.a.cmp(X0, HOLE);
        if checked {
            self.a.b_cond(EQ, slow);
        } else {
            self.a.csel(W::X64, X0, TAGMIN, X0, EQ);
        }
        self.retain_if_counted(X0, X1);
        self.store(d, slow);
    }

    /// `GetElemR` (`Ok(dst)`) / `SetElemR` (`Err(src)`) of an array
    /// element in range that is not a hole, with an integer index, inline,
    /// and of a typed array out of line ([`Gen::typed_access`]); anything
    /// else (strings, appends, holes) through the helpers.
    fn elem(&mut self, pc: usize, o: u16, k: u16, dst: Result<u16, u16>) {
        let next = self.lbl(pc + 1);
        let (h, name) = match dst {
            Ok(_) => (h_get_elem as *const () as usize, "h_get_elem"),
            Err(_) => (h_set_elem as *const () as usize, "h_set_elem"),
        };
        let slow = self.slow(h, name, pc, next);
        let Some(l) = self.lay else {
            self.a.b(slow);
            return;
        };
        self.object_entry(&l, o, slow);
        if dst.is_err() {
            // x2 = the array's id
            self.a.ldw(X2, SLOTS, soff(o));
            self.barrier_check(X8, X2, X9, slow);
        }
        self.is_kind(&l, false);
        let other = if self.ty.is_some() {
            let from = self.a.label();
            self.stubs.push(Stub::Typed { from, k, dst, slow, resume: next });
            from
        } else {
            slow
        };
        self.a.b_cond(NE, other);
        // x9 = the index: a number with an exact 64-bit integer value
        // (negative ones fail the unsigned bounds check).
        let ri = match self.cached(k) {
            Some(r) => r,
            None => {
                self.lds(X1, k);
                self.a.cmp(X1, TAGMIN);
                self.a.b_cond(HS, slow);
                self.a.fmov_dx(D0, X1);
                D0
            }
        };
        self.a.fcvtzs(X9, ri);
        self.a.scvtf(D1, X9);
        self.a.fcmp(ri, D1);
        self.a.b_cond(NE, slow);
        self.cmp_x_mem(X9, X0, l.array_elems_len);
        self.a.b_cond(HS, slow);
        self.a.ldx(X2, X0, l.array_elems_ptr);
        // x2 = &elements[index]
        self.a.alu(W::X64, rabbithole_jit::aarch64::Op::Add, X2, X2, X9, Shift::Lsl, 3);
        self.a.ldx(X0, X2, 0);
        self.a.cmp(X0, HOLE);
        self.a.b_cond(EQ, slow);
        match dst {
            Ok(d) => {
                self.retain_if_counted(X0, X1);
                self.store(d, slow);
            }
            Err(v) => {
                // x8 = the old element; x0 = the new one (not the hole)
                self.a.mov(X8, X0);
                self.lds(X0, v);
                self.a.cmp(X0, HOLE);
                self.a.b_cond(EQ, slow);
                self.retain_if_counted(X0, X1);
                self.a.stx(X0, X2, 0);
                self.release_if_counted(X8);
            }
        }
    }

    /// Flags for `ne` = the variant tag of the entry at `x0` is not `tag`
    /// (`x1` clobbered).
    fn has_tag(&mut self, l: &super::layout::Layout, tag: u64) {
        if l.tag_niche {
            self.a.mov_imm(X1, tag);
            self.cmp_x_mem(X1, X0, l.scope_tag);
        } else {
            self.a.ldb(X1, X0, l.scope_tag);
            self.cmp_w(X1, tag as u32);
        }
    }

    /// The function's shared code for a typed array element: `x0` = the
    /// receiver's entry, `x8` = realm, `x9` = the index (any 64-bit value),
    /// `x10` = where to return, `d0` = the element (a load's result, never
    /// a NaN in the tag space; a store's value). Returns `w11` = 0, or 1
    /// when nothing was done and the helper must decide: not a typed array
    /// of numbers with a fixed length, out of range, or an immutable buffer
    /// on a store. View and buffer are read and checked at every access
    /// (a buffer can be detached or resized by any call in between).
    /// Clobbers `x0`..`x9`, `x16`, `x17`.
    fn typed_access(&mut self, load: bool) {
        use crate::heap::TypedArrayKind as K;
        use rabbithole_jit::aarch64::Op as A;
        let (Some(l), Some(t)) = (self.lay, self.ty) else { unreachable!("typed access without a layout") };
        let (fail, done, canon) = (self.a.label(), self.a.label(), self.a.label());
        self.has_tag(&l, t.ta_tag);
        self.a.b_cond(NE, fail);
        self.a.ldx(X1, X0, t.ta_box);
        // x3 = the length in elements; the index is below it
        self.cmp_mem_w_imm(X1, t.t_len_tag, t.t_len_some);
        self.a.b_cond(NE, fail);
        self.a.ldx(X3, X1, t.t_len);
        self.a.cmp(X9, X3);
        self.a.b_cond(HS, fail);
        // w2 = kind, x4 = byte offset, x0 = the buffer's entry
        self.a.ldb(X2, X1, t.t_kind);
        self.a.ldx(X4, X1, t.t_offset);
        self.a.ldw(X5, X1, t.t_buffer);
        self.object_at(&l, X0, X5, fail);
        self.has_tag(&l, t.ab_tag);
        self.a.b_cond(NE, fail);
        self.a.ldx(X5, X0, t.ab_box);
        if !load {
            self.a.ldb(T, X5, t.b_immutable);
            self.a.tbz(true, T, 0, fail);
        }
        self.a.ldx(X5, X5, t.b_bytes);
        // w6 = log2 of the element size
        self.a.mov_imm32(X6, super::layout::TYPED_SHIFTS);
        self.a.lsl_imm(W::W32, X7, X2, 1);
        self.a.shift_reg(W::W32, Shift::Lsr, X6, X6, X7);
        self.a.logic_imm(W::W32, A::And, X6, X6, 3);
        // the whole view lies within the buffer's current bytes
        self.a.shift_reg(W::X64, Shift::Lsl, X3, X3, X6);
        self.a.rrr(A::Add, X3, X3, X4);
        self.cmp_x_mem(X3, X5, t.v_len);
        self.a.b_cond(HI, fail);
        // x5 = the element's address
        self.a.shift_reg(W::X64, Shift::Lsl, X9, X9, X6);
        self.a.ldx(X5, X5, t.v_ptr);
        self.a.rrr(A::Add, X5, X5, X4);
        self.a.rrr(A::Add, X5, X5, X9);
        for k in [K::Float32, K::Float64, K::Uint8, K::Uint8Clamped, K::Uint16, K::Int32, K::Uint32, K::Int16, K::Int8] {
            let next = self.a.label();
            self.cmp_w(X2, k as u32);
            self.a.b_cond(NE, next);
            match (k, load) {
                (K::Float32, true) => {
                    self.a.ldw(X1, X5, 0);
                    self.a.fmov_sw(D0, X1);
                    self.a.fcvt_ds(D0, D0);
                    self.a.b(canon);
                }
                (K::Float64, true) => {
                    self.a.ldr(Sz::D, D0, X5, 0);
                    self.a.b(canon);
                }
                (K::Uint32, true) => {
                    self.a.ldw(X1, X5, 0);
                    self.a.ucvtf_w(D0, X1);
                    self.a.b(done);
                }
                (_, true) => {
                    match k {
                        K::Uint8 | K::Uint8Clamped => self.a.ldb(X1, X5, 0),
                        K::Uint16 => self.a.ldr(Sz::H, X1, X5, 0),
                        K::Int32 => self.a.ldw(X1, X5, 0),
                        K::Int16 => {
                            self.a.ldr(Sz::H, X1, X5, 0);
                            self.a.lsl_imm(W::W32, X1, X1, 16);
                            self.a.asr_imm(W::W32, X1, X1, 16);
                        }
                        _ => {
                            self.a.ldb(X1, X5, 0);
                            self.a.lsl_imm(W::W32, X1, X1, 24);
                            self.a.asr_imm(W::W32, X1, X1, 24);
                        }
                    }
                    self.a.scvtf_w(D0, X1);
                    self.a.b(done);
                }
                (K::Float32, false) => {
                    self.a.fcvt_sd(D0, D0);
                    self.a.fmov_ws(X1, D0);
                    self.a.stw(X1, X5, 0);
                    self.a.b(done);
                }
                (K::Float64, false) => {
                    self.a.str(Sz::D, D0, X5, 0);
                    self.a.b(done);
                }
                (K::Uint8Clamped, false) => {
                    self.a.fcvtnu_w(X1, D0);
                    self.a.mov_imm32(X3, 255);
                    self.a.cmp_w(X1, X3);
                    self.a.csel(W::W32, X1, X3, X1, HI);
                    self.a.stb(X1, X5, 0);
                    self.a.b(done);
                }
                (_, false) => {
                    self.to_int32(X1, D0, fail);
                    match k {
                        K::Uint8 | K::Int8 => self.a.stb(X1, X5, 0),
                        K::Uint16 | K::Int16 => self.a.str(Sz::H, X1, X5, 0),
                        _ => self.a.stw(X1, X5, 0),
                    }
                    self.a.b(done);
                }
            }
            self.a.bind(next);
        }
        // BigInt and half-precision elements.
        self.a.bind(fail);
        self.a.mov_imm32(X11, 1);
        self.a.br(X10);
        // any NaN becomes the canonical one
        self.a.bind(canon);
        self.a.fcmp(D0, D0);
        self.a.b_cond(VC, done);
        self.a.mov_imm(T, CANON_NAN);
        self.a.fmov_dx(D0, T);
        self.a.bind(done);
        self.a.mov_imm32(X11, 0);
        self.a.br(X10);
    }

    /// `GetPropR` through the site's cache: own data properties and data
    /// properties of the prototype (`IC_PROTO` one level up,
    /// `IC_PROTO_DEEP`) inline; anything else through `h_get_prop`.
    fn get_prop(&mut self, pc: usize, d: u16, o: u16, ic: u32) {
        let next = self.lbl(pc + 1);
        let other = self.slow(h_get_prop as *const () as usize, "h_get_prop", pc, next);
        let (Some(l), Some(cell)) = (self.lay, self.code.ics.get(ic as usize)) else {
            self.a.b(other);
            return;
        };
        let miss = self.slow(h_access as *const () as usize, "h_access", pc, next);
        let recv = self.a.label();
        self.a.mov_imm(X1, cell as *const std::cell::Cell<crate::bytecode::PropIc> as u64);
        self.a.ldb(X2, X1, IC_KIND);
        self.cmp_w(X2, crate::ic::IC_OWN as u32);
        self.a.b_cond(EQ, recv);
        self.cmp_w(X2, crate::ic::IC_PROTO as u32);
        self.a.b_cond(EQ, recv);
        self.cmp_w(X2, crate::ic::IC_PROTO_DEEP as u32);
        self.a.b_cond(EQ, recv);
        // A string primitive's property, found on `String.prototype`.
        let (have, own, not_prim) = (self.a.label(), self.a.label(), self.a.label());
        self.cmp_w(X2, crate::ic::IC_PRIM as u32);
        self.a.b_cond(NE, not_prim);
        self.lds(X0, o);
        self.a.lsr_imm(W::X64, X0, X0, 48);
        self.cmp_w(X0, (TAG_STRING >> 48) as u32);
        self.a.b_cond(NE, other);
        let sp = (std::mem::offset_of!(crate::realm::Realm, intrinsics) + std::mem::offset_of!(crate::realm::Intrinsics, string_proto)) as i32;
        self.a.ldx(X8, CTX, CTX_REALM);
        self.a.ldw(X2, X8, sp);
        self.cmp_w_mem(X2, X1, IC_HOLDER);
        self.a.b_cond(NE, other);
        self.object_at(&l, X0, X2, other);
        self.a.ldw(X2, X0, l.sid);
        self.cmp_w_mem(X2, X1, IC_HOLDER_SHAPE);
        self.a.b_cond(NE, other);
        self.a.b(own);
        self.a.bind(not_prim);
        // A property absent from the receiver (shape) and its prototype
        // chain (prototype `mid`, unchanged while the epoch is `mid_shape`).
        let not_absent = self.a.label();
        let absent = self.a.label();
        let checked = self.a.label();
        let key = self.site_key(ic);
        self.cmp_w(X2, crate::ic::IC_ABSENT as u32);
        self.a.b_cond(NE, not_absent);
        self.object_entry(&l, o, other);
        self.a.ldw(X2, X0, l.sid);
        self.cmp_w_mem(X2, X1, IC_SHAPE);
        match key {
            Some(key) => {
                let from = self.a.label();
                self.a.b_cond(NE, from);
                self.stubs.push(Stub::MegaGet { from, checked, absent, miss, l, key });
            }
            None => self.a.b_cond(NE, other),
        }
        self.cmp_mem_w_imm(X1, IC_SHAPE, crate::shape::ROOT_SHAPE_ID);
        self.a.b_cond(EQ, other);
        self.a.mov_imm(X2, crate::shape::proto_epoch_addr() as u64);
        self.a.ldw(X2, X2, 0);
        self.cmp_w_mem(X2, X1, IC_MID_SHAPE);
        self.a.b_cond(NE, other);
        let no_proto = self.a.label();
        self.cmp_mem_w_imm(X0, l.proto_tag, l.proto_some);
        self.a.b_cond(NE, no_proto);
        self.a.ldw(X2, X0, l.proto_id);
        self.cmp_w_mem(X2, X1, IC_MID);
        self.a.b_cond(NE, other);
        self.a.b(absent);
        self.a.bind(no_proto);
        self.cmp_mem_w_imm(X1, IC_MID, crate::ic::NO_OBJ);
        self.a.b_cond(NE, other);
        self.a.bind(absent);
        self.a.mov(X0, TAGMIN);
        self.a.b(have);
        self.a.bind(not_absent);
        // `length` of an array (strings and anything else: the helper).
        let not_length = self.a.label();
        self.cmp_w(X2, crate::ic::IC_LENGTH as u32);
        self.a.b_cond(NE, not_length);
        self.object_entry(&l, o, other);
        self.is_kind(&l, false);
        self.a.b_cond(NE, other);
        self.a.ldw(X0, X0, l.array_length);
        self.a.scvtf(D0, X0);
        self.a.fmov_xd(X0, D0);
        self.a.b(have);
        // No usable record at the site: an object receiver tries the
        // megamorphic cache directly.
        self.a.bind(not_length);
        match key {
            Some(key) => {
                self.object_entry(&l, o, other);
                self.a.ldw(X2, X0, l.sid);
                let from = self.a.label();
                self.a.b(from);
                self.stubs.push(Stub::MegaGet { from, checked, absent, miss, l, key });
            }
            None => self.a.b(other),
        }
        self.a.bind(recv);
        // x9 = kind; x0 = the receiver's entry with the cached shape
        self.a.mov(X9, X2);
        self.object_entry(&l, o, other);
        self.a.ldw(X2, X0, l.sid);
        self.cmp_w_mem(X2, X1, IC_SHAPE);
        match key {
            Some(key) => {
                let from = self.a.label();
                self.a.b_cond(NE, from);
                self.stubs.push(Stub::MegaGet { from, checked, absent, miss, l, key });
            }
            None => self.a.b_cond(NE, miss),
        }
        self.a.bind(checked);
        self.cmp_w(X9, crate::ic::IC_OWN as u32);
        let proto = self.a.label();
        self.a.b_cond(NE, proto);
        self.stubs.push(Stub::ProtoGet { from: proto, own, miss, l });
        // x0 = entry holding the property in `slot`.
        self.a.bind(own);
        self.a.ldw(X2, X1, IC_SLOT);
        self.cmp_x_mem(X2, X0, l.vals_len);
        self.a.b_cond(HS, miss);
        self.scaled_add(X2, X2, l.prop_size, X0, l.vals_ptr);
        self.a.ldb(T, X2, l.prop_flags);
        self.a.tbz(true, T, crate::heap::ACCESSOR.trailing_zeros() as u8, miss);
        self.a.ldx(X0, X2, l.prop_value);
        self.retain_if_counted(X0, X1);
        self.a.bind(have);
        self.store(d, miss);
    }

    /// The identity word of the name of property cache `ic` (the
    /// megamorphic cache's key), when it is a string constant.
    fn site_key(&self, ic: u32) -> Option<u64> {
        let k = *self.code.ic_keys.get(ic as usize)?;
        let v = self.code.constants.get(k as usize)?;
        v.is_string().then(|| v.bits())
    }

    /// `SetPropR` through the site's cache: writable own data properties
    /// inline; anything else (additions, setters) through `h_set_prop`.
    fn set_prop(&mut self, pc: usize, o: u16, v: u16, ic: u32) {
        let next = self.lbl(pc + 1);
        let miss = self.slow(h_set_prop as *const () as usize, "h_set_prop", pc, next);
        let (Some(l), Some(cell)) = (self.lay, self.code.ics.get(ic as usize)) else {
            self.a.b(miss);
            return;
        };
        self.object_entry(&l, o, miss);
        // x2 = the receiver's id
        self.a.ldw(X2, SLOTS, soff(o));
        self.barrier_check(X8, X2, X9, miss);
        self.a.mov_imm(X1, cell as *const std::cell::Cell<crate::bytecode::PropIc> as u64);
        self.a.ldb(X2, X1, IC_KIND);
        self.cmp_w(X2, crate::ic::IC_OWN as u32);
        self.a.b_cond(NE, miss);
        self.a.ldw(X2, X0, l.sid);
        self.cmp_w_mem(X2, X1, IC_SHAPE);
        self.a.b_cond(NE, miss);
        self.a.ldw(X2, X1, IC_SLOT);
        self.cmp_x_mem(X2, X0, l.vals_len);
        self.a.b_cond(HS, miss);
        self.scaled_add(X2, X2, l.prop_size, X0, l.vals_ptr);
        self.a.ldb(X0, X2, l.prop_flags);
        self.a.logic_imm(W::W32, rabbithole_jit::aarch64::Op::And, X0, X0, (crate::heap::ACCESSOR | crate::heap::WRITABLE) as u64);
        self.cmp_w(X0, crate::heap::WRITABLE as u32);
        self.a.b_cond(NE, miss);
        // x0 = the new value (not the hole), retained; x1 = the old one.
        self.lds(X0, v);
        self.a.cmp(X0, HOLE);
        self.a.b_cond(EQ, miss);
        self.retain_if_counted(X0, X1);
        self.a.ldx(X1, X2, l.prop_value);
        self.a.stx(X0, X2, l.prop_value);
        self.release_if_counted(X1);
    }

    /// `CallR` of a plain closure with native code ([`crate::bytecode::CALL_SIMPLE`]
    /// code, a scope, this realm): the frame is pushed here exactly as
    /// `Realm::push_simple_frame` pushes it, and execution continues at the
    /// callee's native entry without leaving native code. Anything else
    /// takes `slow` (`h_call`). Nothing is written before every check
    /// passed.
    fn call_inline(&mut self, pc: usize, b: u16, argc: u16, slow: Label) {
        use crate::bytecode::{CALL_ARROW, CALL_SIMPLE, CALL_STRICT};
        use rabbithole_jit::aarch64::Op as A;
        let (Some(l), Some(c)) = (self.lay, self.cl) else {
            self.a.b(slow);
            return;
        };
        if !self.rc || argc > MAX_INLINE_ARGS || b as usize + 2 + argc as usize > self.code.frame_size() {
            self.a.b(slow);
            return;
        }
        // x8 = realm; native code enabled
        self.a.ldx(X8, CTX, CTX_REALM);
        self.a.ldb(T, X8, c.jit_on);
        self.a.tbz(false, T, 0, slow);
        // x11 = the callee's id (an object)
        self.lds(X0, b);
        self.a.lsr_imm(W::X64, X2, X0, 32);
        self.cmp_w(X2, (TAG_OBJECT >> 32) as u32);
        self.a.b_cond(NE, slow);
        self.a.mov_w(X0, X0);
        self.a.mov(X11, X0);
        self.object_at(&l, X0, X0, slow);
        // a closure: x9 = the `Closure`, x10 = its code
        if l.tag_niche {
            self.a.mov_imm(X2, c.fn_tag_value);
            self.cmp_x_mem(X2, X0, l.scope_tag);
        } else {
            self.a.ldb(X2, X0, l.scope_tag);
            self.cmp_w(X2, c.fn_tag_value as u32);
        }
        self.a.b_cond(NE, slow);
        self.a.ldx(X9, X0, c.closure_box);
        self.a.ldx(X10, X9, c.cl_code);
        if c.code_adj != 0 {
            self.a.add_imm(X10, X10, c.code_adj as i64);
        }
        self.a.ldb(X12, X10, c.fc_flags);
        self.a.tbz(false, X12, CALL_SIMPLE.trailing_zeros() as u8, slow);
        self.a.ldx(T, X10, c.fc_entry);
        self.a.cbz(W::X64, false, T, slow);
        self.a.ldr(Sz::H, X1, X10, c.fc_realm);
        self.a.ldr(Sz::H, X2, X8, c.current_realm);
        self.a.cmp_w(X1, X2);
        self.a.b_cond(NE, slow);
        self.cmp_mem_w_imm(X9, c.cl_scope_tag, c.some_id);
        self.a.b_cond(NE, slow);
        // x5 = this, x6 = new.target
        let (arrow, strict, obj, have, both) = (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.tbz(true, X12, CALL_ARROW.trailing_zeros() as u8, arrow);
        self.lds(X5, b + 1);
        self.a.tbz(true, X12, CALL_STRICT.trailing_zeros() as u8, strict);
        // sloppy: undefined, null or the hole is the global object
        self.a.rrr(A::Sub, X1, X5, TAGMIN);
        self.a.cmp_imm(X1, EMPTY);
        self.a.b_cond(HI, obj);
        self.a.ldw(X5, X8, c.global);
        self.a.mov_imm(X1, TAG_OBJECT);
        self.a.rrr(A::Orr, X5, X5, X1);
        self.a.b(have);
        self.a.bind(obj);
        self.a.lsr_imm(W::X64, X1, X5, 32);
        self.cmp_w(X1, (TAG_OBJECT >> 32) as u32);
        self.a.b_cond(NE, slow);
        self.a.b(have);
        // strict: the value itself (the hole reads as undefined)
        self.a.bind(strict);
        self.a.cmp(X5, HOLE);
        self.a.csel(W::X64, X5, TAGMIN, X5, EQ);
        self.a.cmp(X5, RCMIN);
        self.a.b_cond(HS, slow);
        self.a.bind(have);
        self.a.mov(X6, TAGMIN);
        self.a.b(both);
        // arrows: the lexical `this` and `new.target` (no lexical `arguments`)
        self.a.bind(arrow);
        // (an absent `extra` box reads as undefined for both)
        let noextra = self.a.label();
        self.a.mov(X5, TAGMIN);
        self.a.mov(X6, TAGMIN);
        self.a.ldx(X1, X9, c.cl_extra);
        self.a.cbz(W::X64, false, X1, noextra);
        self.cmp_x_mem(TAGMIN, X1, c.ex_args);
        self.a.b_cond(NE, slow);
        self.a.ldx(X5, X1, c.ex_this);
        self.a.cmp(X5, RCMIN);
        self.a.b_cond(HS, slow);
        self.a.ldx(X6, X1, c.ex_nt);
        self.a.cmp(X6, RCMIN);
        self.a.b_cond(HS, slow);
        self.a.bind(noextra);
        self.a.bind(both);
        // x7 = the closure's scope id
        self.a.ldw(X7, X9, c.cl_scope_id);
        // room for the frame: x1 = frames.len(), x3 = frame size, x4 = base
        self.a.ldx(X1, X8, l.frames_len);
        self.cmp_x_mem(X1, X8, c.max_frames);
        self.a.b_cond(HS, slow);
        self.cmp_x_mem(X1, X8, c.frames_cap);
        self.a.b_cond(HS, slow);
        self.a.ldw(X3, X10, c.fc_nregs);
        self.a.ldw(T, X10, c.fc_max_depth);
        self.a.alu(W::W32, A::Adds, X3, X3, T, Shift::Lsl, 0);
        self.a.b_cond(HS, slow);
        self.a.ldx(X4, X8, c.vs_len);
        // (two slots to spare: clearing writes in pairs)
        self.a.rrr(A::Add, X2, X4, X3);
        self.a.add_imm(X2, X2, 2);
        self.cmp_x_mem(X2, X8, c.vs_cap);
        self.a.b_cond(HI, slow);
        self.a.mov_imm(T, u32::MAX as u64);
        self.a.cmp(X2, T);
        self.a.b_cond(HS, slow);
        // ---- from here on, the call happens ----
        // x2 = the new frame's place; the caller resumes after the call
        self.scaled_add(X2, X1, l.frame_size, X8, l.frames_ptr);
        self.a.mov_imm(T, (pc + 1) as u64);
        self.a.stx(T, X2, c.f_pc - l.frame_size);
        // x0 = the new slots; the arguments move into the parameters
        self.a.ldx(X0, X8, c.vs_ptr);
        self.a.alu(W::X64, A::Add, X0, X0, X4, Shift::Lsl, 3);
        self.a.ldx(X1, X10, c.fc_params);
        let moved = self.a.label();
        for i in 0..argc {
            self.a.cmp_imm(X1, i as i64);
            self.a.b_cond(LS, moved);
            self.lds(X9, b + 2 + i);
            self.a.stx(X9, X0, 8 * i as i32);
            self.sts(TAGMIN, b + 2 + i);
        }
        self.a.bind(moved);
        // x1 = min(parameters, argc): the remaining slots are undefined
        let fill = self.a.label();
        self.a.mov_imm32(T, argc as u32);
        self.a.cmp(X1, T);
        self.a.csel(W::X64, X1, X1, T, LS);
        self.a.alu(W::X64, A::Add, X9, X0, X1, Shift::Lsl, 3);
        self.a.alu(W::X64, A::Add, X12, X0, X3, Shift::Lsl, 3);
        self.a.bind(fill);
        self.a.stp_post(TAGMIN, TAGMIN, X9, 16);
        self.a.cmp(X9, X12);
        self.a.b_cond(LO, fill);
        self.a.rrr(A::Add, X1, X4, X3);
        self.a.stx(X1, X8, c.vs_len);
        // the frame
        self.a.stx(X10, X2, c.f_code);
        self.a.stx(XZR, X2, c.f_pc);
        self.a.stw(X4, X2, c.f_base);
        self.a.stw(XZR, X2, c.f_argc);
        self.a.stw(X7, X2, c.f_scope);
        self.a.stw(XZR, X2, c.f_scope_depth);
        self.a.stx(X5, X2, c.f_this);
        self.a.stw(X11, X2, c.f_func_id);
        self.a.mov_imm32(T, c.some_id);
        self.a.stw(T, X2, c.f_func_tag);
        self.a.stx(X6, X2, c.f_new_target);
        self.a.mov_imm32(T, b as u32);
        self.a.stw(T, X2, c.f_ret_slot);
        self.a.stb(XZR, X2, c.f_is_construct);
        self.a.stb(XZR, X2, c.f_entry);
        self.a.stx(XZR, X2, c.f_extra);
        self.add_mem_x(X8, l.frames_len, 1);
        self.count_switch(&c);
        // the callee's context; enter its code at instruction 0
        self.a.stx(X0, CTX, CTX_SLOTS);
        self.a.mov(SLOTS, X0);
        self.a.ldx(CONSTS, X10, c.fc_consts);
        self.a.stx(CONSTS, CTX, CTX_CONSTS);
        self.a.stx(X10, CTX, CTX_CODE);
        self.a.ldx(X0, X10, c.fc_entry);
        self.a.add_imm(X0, X0, START_ENTRY as i64);
        self.a.br(X0);
    }

    /// `ReturnR` from a frame pushed by a plain call (not an entry, not a
    /// constructor, nothing extra, no counted `this`) to a caller with
    /// native code in this realm: the frame is popped here as
    /// `Realm::return_r` pops it and execution continues at the caller's
    /// resume point. Anything else takes `slow` (`h_return`).
    fn return_inline(&mut self, s: u16, slow: Label) {
        use rabbithole_jit::aarch64::Op as A;
        let (Some(l), Some(c)) = (self.lay, self.cl) else {
            self.a.b(slow);
            return;
        };
        if !self.rc {
            self.a.b(slow);
            return;
        }
        let fs = l.frame_size;
        let scr = |i: i32| CTX_SCRATCH + 8 * i;
        self.a.ldx(X8, CTX, CTX_REALM);
        self.a.ldb(T, X8, c.jit_on);
        self.a.tbz(false, T, 0, slow);
        // x2 = the returning frame (the last), with a caller
        self.a.ldx(X1, X8, l.frames_len);
        self.a.cmp_imm(X1, 2);
        self.a.b_cond(LO, slow);
        self.last_frame(&l, X2);
        self.a.ldb(T, X2, c.f_entry);
        self.a.tbz(true, T, 0, slow);
        self.a.ldb(T, X2, c.f_is_construct);
        self.a.tbz(true, T, 0, slow);
        self.a.ldx(T, X2, c.f_extra);
        self.a.cbz(W::X64, true, T, slow);
        self.a.ldx(X0, X2, c.f_this);
        self.a.cmp(X0, RCMIN);
        self.a.b_cond(HS, slow);
        self.a.ldx(X0, X2, c.f_new_target);
        self.a.cmp(X0, RCMIN);
        self.a.b_cond(HS, slow);
        // the caller has native code for this realm
        self.a.ldx(X10, X2, c.f_code - fs);
        self.a.ldx(T, X10, c.fc_entry);
        self.a.cbz(W::X64, false, T, slow);
        self.a.ldr(Sz::H, X1, X10, c.fc_realm);
        self.a.ldr(Sz::H, X0, X8, c.current_realm);
        self.a.cmp_w(X1, X0);
        self.a.b_cond(NE, slow);
        // ---- from here on, the return happens ----
        // the value (moved out; the hole returns undefined), the caller's slot
        self.lds(X0, s);
        self.sts(TAGMIN, s);
        self.a.cmp(X0, HOLE);
        self.a.csel(W::X64, X0, TAGMIN, X0, EQ);
        self.a.stx(X0, CTX, scr(0));
        self.a.ldw(X0, X2, c.f_ret_slot);
        self.a.stx(X0, CTX, scr(1));
        // pop the frame (none of its fields owns anything: checked above)
        self.add_mem_x(X8, l.frames_len, -1);
        // truncate the value stack to the frame's bottom, releasing values
        self.a.ldw(X4, X2, c.f_base);
        self.a.ldw(X1, X2, c.f_argc);
        self.a.rrr(A::Sub, X4, X4, X1);
        self.a.ldx(X3, X8, c.vs_len);
        self.a.stx(X4, X8, c.vs_len);
        self.a.ldx(X0, X8, c.vs_ptr);
        self.a.alu(W::X64, A::Add, X4, X0, X4, Shift::Lsl, 3);
        self.a.alu(W::X64, A::Add, X3, X0, X3, Shift::Lsl, 3);
        // (in pairs while neither is counted, after an odd first one)
        let (top, one, pair, done, last) = (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.bind(top);
        self.a.rrr(A::Sub, X0, X3, X4);
        self.a.tbz(true, X0, 3, one);
        self.a.bind(pair);
        self.a.cmp(X4, X3);
        self.a.b_cond(HS, done);
        self.a.ldp(X0, X1, X4, 0);
        self.a.cmp(X0, RCMIN);
        self.a.b_cond(HS, one);
        self.a.cmp(X1, RCMIN);
        self.a.b_cond(HS, one);
        self.a.add_imm(X4, X4, 16);
        self.a.b(pair);
        self.a.bind(one);
        self.a.ldx(X0, X4, 0);
        self.a.add_imm(X4, X4, 8);
        self.a.cmp(X0, RCMIN);
        self.a.b_cond(LO, top);
        self.a.logic_imm(W::X64, A::And, X1, X0, PTR_MASK);
        self.a.ldx(X17, X1, -16);
        self.a.alu_imm(W::X64, A::Subs, X17, X17, 1);
        self.a.b_cond(EQ, last);
        self.a.stx(X17, X1, -16);
        self.a.b(top);
        // last reference: leave the count and let Rust free it
        self.a.bind(last);
        self.a.stx(X4, CTX, scr(2));
        self.a.stx(X3, CTX, scr(3));
        self.a.call_abs(h_drop as *const () as usize, "h_drop");
        self.a.ldx(X4, CTX, scr(2));
        self.a.ldx(X3, CTX, scr(3));
        self.a.b(top);
        self.a.bind(done);
        // x2 = the caller (now the last frame); x1 = &its receiving slot
        self.a.ldx(X8, CTX, CTX_REALM);
        self.count_switch(&c);
        self.last_frame(&l, X2);
        self.a.ldw(X1, X2, c.f_base);
        self.a.ldx(X0, X8, c.vs_ptr);
        self.a.alu(W::X64, A::Add, X3, X0, X1, Shift::Lsl, 3);
        self.a.stx(X3, CTX, CTX_SLOTS);
        self.a.ldx(T, CTX, scr(1));
        self.a.rrr(A::Add, X1, X1, T);
        self.a.alu(W::X64, A::Add, X1, X0, X1, Shift::Lsl, 3);
        self.a.ldx(X0, CTX, scr(0));
        self.a.ldx(X9, X1, 0);
        self.a.stx(X0, X1, 0);
        // the caller's context
        self.a.ldx(X10, X2, c.f_code);
        self.a.ldx(X1, X10, c.fc_consts);
        self.a.stx(X1, CTX, CTX_CONSTS);
        self.a.stx(X10, CTX, CTX_CODE);
        self.a.ldx(X3, X2, c.f_pc);
        self.a.stw(X3, CTX, CTX_PC);
        self.a.ldx(X0, X10, c.fc_entry);
        self.a.stx(X0, CTX, scr(0));
        // release the slot's old value (may call out), then continue there
        self.release_if_counted(X9);
        self.a.ldx(X0, CTX, scr(0));
        self.a.add_imm(X0, X0, INNER_ENTRY as i64);
        self.a.ldw(X1, CTX, CTX_PC);
        self.a.br(X0);
    }

    /// `typeof` of slot `s` into slot `d`: the realm's result string by
    /// the value's tag; objects by kind; anything else through `h_unr`.
    fn type_of(&mut self, pc: usize, d: u16, s: u16) {
        use rabbithole_jit::aarch64::Op as A;
        let next = self.lbl(pc + 1);
        let slow = self.slow(h_unr as *const () as usize, "h_unr", pc, next);
        let (Some(l), Some(c)) = (self.lay, self.cl) else {
            self.a.b(slow);
            return;
        };
        if !self.rc {
            self.a.b(slow);
            return;
        }
        let (have, special, obj, func, object) = (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        // w2 = index of the result
        self.lds(X0, s);
        self.a.mov_imm32(X2, 3);
        self.a.cmp(X0, TAGMIN);
        self.a.b_cond(LO, have);
        self.a.lsr_imm(W::X64, X1, X0, 48);
        self.cmp_w(X1, (TAG_MIN >> 48) as u32);
        self.a.b_cond(EQ, special);
        self.a.mov_imm32(X2, 4);
        self.cmp_w(X1, (TAG_STRING >> 48) as u32);
        self.a.b_cond(EQ, have);
        self.a.mov_imm32(X2, 5);
        self.cmp_w(X1, 0xFFFA);
        self.a.b_cond(EQ, have);
        self.a.mov_imm32(X2, 6);
        self.cmp_w(X1, (TAG_BIGINT >> 48) as u32);
        self.a.b_cond(EQ, have);
        self.cmp_w(X1, (TAG_OBJECT >> 48) as u32);
        self.a.b_cond(EQ, obj);
        self.a.b(slow);
        // undefined (+0) and the hole (+2): 0; null (+1): 1; booleans (+4, +5): 2
        self.a.bind(special);
        self.a.rrr(A::Sub, X0, X0, TAGMIN);
        self.a.mov_imm32(X2, 0);
        self.a.cmp_imm(X0, 0);
        self.a.b_cond(EQ, have);
        self.a.cmp_imm(X0, EMPTY);
        self.a.b_cond(EQ, have);
        self.a.mov_imm32(X2, 1);
        self.a.cmp_imm(X0, NULL);
        self.a.b_cond(EQ, have);
        self.a.mov_imm32(X2, 2);
        self.a.cmp_imm(X0, FALSE);
        self.a.b_cond(EQ, have);
        self.a.cmp_imm(X0, TRUE);
        self.a.b_cond(EQ, have);
        self.a.b(slow);
        // objects: x0 = the entry
        self.a.bind(obj);
        self.a.mov_w(X0, X0);
        self.a.ldx(X8, CTX, CTX_REALM);
        self.object_at(&l, X0, X0, slow);
        self.a.ldb(T, X0, c.htmldda);
        self.a.tbz(true, T, 0, slow);
        for (v, to) in [(c.fn_tag_value, func), (c.native_tag, func), (c.ordinary_tag, object)] {
            if l.tag_niche {
                self.a.mov_imm(X1, v);
                self.cmp_x_mem(X1, X0, l.scope_tag);
            } else {
                self.a.ldb(X1, X0, l.scope_tag);
                self.cmp_w(X1, v as u32);
            }
            self.a.b_cond(EQ, to);
        }
        self.is_kind(&l, false);
        self.a.b_cond(NE, slow);
        self.a.bind(object);
        self.a.mov_imm32(X2, 1);
        self.a.b(have);
        self.a.bind(func);
        self.a.mov_imm32(X2, 7);
        // x0 = the shared string, a new reference
        self.a.bind(have);
        self.a.ldx(X8, CTX, CTX_REALM);
        self.a.alu(W::X64, A::Add, X8, X8, X2, Shift::Lsl, 3);
        self.a.ldx(X0, X8, c.typeof_strs);
        self.retain(X0, X1);
        self.store(d, slow);
    }

    /// Count a native frame switch when statistics are on (`x8` = realm).
    fn count_switch(&mut self, c: &super::layout::CallLayout) {
        let skip = self.a.label();
        self.a.ldb(T, X8, c.stats_on);
        self.a.tbz(false, T, 0, skip);
        self.add_mem_x(X8, c.switches, 1);
        self.a.bind(skip);
    }

    fn emit(&mut self, pc: usize, op: Op) {
        match op {
            Op::Mov(d, s) => self.mov(pc, d, s, true, false),
            Op::MovRaw(d, s) => self.mov(pc, d, s, false, false),
            Op::MovChecked(d, s) => self.mov(pc, d, s, false, true),
            Op::LoadK(d, c) => {
                let slow = self.exec_slow(pc);
                if self.code.constants[c as usize].bits() >= TAG_BIGINT {
                    if self.rc {
                        self.a.ldx(X0, CONSTS, koff(c));
                        self.retain(X0, X1);
                        self.store(d, slow);
                    } else {
                        self.a.b(slow);
                    }
                } else if self.code.constants[c as usize].is_number() {
                    let r = self.result(d);
                    self.a.ldr(Sz::D, r, CONSTS, koff(c));
                    self.store_d(r, d, slow);
                } else {
                    self.a.ldx(X0, CONSTS, koff(c));
                    self.store(d, slow);
                }
            }
            Op::CheckInit(r) => {
                let slow = self.exec_slow(pc);
                self.lds(X0, r);
                self.a.cmp(X0, HOLE);
                self.a.b_cond(EQ, slow);
            }
            Op::AddRR(d, a, b) => self.arith(pc, Some(FOp::Add), d, a, Ok(b)),
            Op::SubRR(d, a, b) => self.arith(pc, Some(FOp::Sub), d, a, Ok(b)),
            Op::MulRR(d, a, b) => self.arith(pc, Some(FOp::Mul), d, a, Ok(b)),
            Op::DivRR(d, a, b) => self.arith(pc, Some(FOp::Div), d, a, Ok(b)),
            Op::ModRR(d, a, b) => self.arith(pc, None, d, a, Ok(b)),
            Op::AddRK(d, a, c) => self.arith(pc, Some(FOp::Add), d, a, Err(c as u32)),
            Op::SubRK(d, a, c) => self.arith(pc, Some(FOp::Sub), d, a, Err(c as u32)),
            Op::MulRK(d, a, c) => self.arith(pc, Some(FOp::Mul), d, a, Err(c as u32)),
            Op::DivRK(d, a, c) => self.arith(pc, Some(FOp::Div), d, a, Err(c as u32)),
            Op::ModRK(d, a, c) => self.arith(pc, None, d, a, Err(c as u32)),
            Op::BinRR(kd, d, a, b) => self.bitop(pc, kd, d, a, Ok(b)),
            Op::BinRK(kd, d, a, c) => self.bitop(pc, kd, d, a, Err(c as u32)),
            Op::CmpRR(kd, d, a, b) => self.cmp(pc, kd, d, a, Ok(b)),
            Op::CmpRK(kd, d, a, c) => self.cmp(pc, kd, d, a, Err(c as u32)),
            Op::IncR(d, s) | Op::DecR(d, s) => {
                let slow = self.exec_slow(pc);
                let ra = self.num(s, slow);
                self.a.fmov_one(D1);
                let r = self.result(d);
                self.a.fop(if matches!(op, Op::IncR(..)) { FOp::Add } else { FOp::Sub }, r, ra, D1);
                self.store_num(r, d, slow, true);
            }
            Op::ToNumericR(d, s) => {
                let slow = self.exec_slow(pc);
                if let Some(r) = self.cached(s) {
                    self.store_d(r, d, slow);
                    self.alias(d, r);
                    return;
                }
                self.load_num(X0, s, slow);
                self.store(d, slow);
            }
            Op::UnR(k, d, s) => {
                let slow = self.exec_slow(pc);
                match k {
                    0 => {
                        let ra = self.num(s, slow);
                        let r = self.result(d);
                        self.a.fneg(r, ra);
                        self.store_num(r, d, slow, true);
                    }
                    1 | 5 => {
                        self.load_num(X0, s, slow);
                        self.store(d, slow);
                    }
                    2 => {
                        let ra = self.num(s, slow);
                        self.to_int32(X0, ra, slow);
                        self.a.mvn_w(X0, X0);
                        let r = self.result(d);
                        self.a.scvtf_w(r, X0);
                        self.store_d(r, d, slow);
                    }
                    3 => self.type_of(pc, d, s),
                    _ => self.a.b(slow),
                }
            }
            Op::NotR(d, s) => {
                let slow = self.exec_slow(pc);
                let (yes, no, done) = (self.a.label(), self.a.label(), self.a.label());
                self.lds(X0, s);
                self.truthy(yes, no);
                self.a.bind(yes);
                self.a.add_imm(X0, TAGMIN, FALSE);
                self.a.b(done);
                self.a.bind(no);
                self.a.add_imm(X0, TAGMIN, TRUE);
                self.a.bind(done);
                self.store(d, slow);
            }
            Op::Jump(t) => self.jump(pc, t as usize),
            Op::JumpUnlessLtRR(a, b, t) => self.cmp_jump(pc, 0, false, a, Ok(b), t),
            Op::JumpUnlessLtEqRR(a, b, t) => self.cmp_jump(pc, 1, false, a, Ok(b), t),
            Op::JumpUnlessGtRR(a, b, t) => self.cmp_jump(pc, 2, false, a, Ok(b), t),
            Op::JumpUnlessGtEqRR(a, b, t) => self.cmp_jump(pc, 3, false, a, Ok(b), t),
            Op::JumpUnlessLtRK(a, c, t) => self.cmp_jump(pc, 0, false, a, Err(c as u32), t),
            Op::JumpUnlessLtEqRK(a, c, t) => self.cmp_jump(pc, 1, false, a, Err(c as u32), t),
            Op::JumpUnlessGtRK(a, c, t) => self.cmp_jump(pc, 2, false, a, Err(c as u32), t),
            Op::JumpUnlessGtEqRK(a, c, t) => self.cmp_jump(pc, 3, false, a, Err(c as u32), t),
            Op::JumpIfLtRR(a, b, t) => self.cmp_jump(pc, 0, true, a, Ok(b), t),
            Op::JumpIfLtEqRR(a, b, t) => self.cmp_jump(pc, 1, true, a, Ok(b), t),
            Op::JumpIfGtRR(a, b, t) => self.cmp_jump(pc, 2, true, a, Ok(b), t),
            Op::JumpIfGtEqRR(a, b, t) => self.cmp_jump(pc, 3, true, a, Ok(b), t),
            Op::JumpIfLtRK(a, c, t) => self.cmp_jump(pc, 0, true, a, Err(c as u32), t),
            Op::JumpIfLtEqRK(a, c, t) => self.cmp_jump(pc, 1, true, a, Err(c as u32), t),
            Op::JumpIfGtRK(a, c, t) => self.cmp_jump(pc, 2, true, a, Err(c as u32), t),
            Op::JumpIfGtEqRK(a, c, t) => self.cmp_jump(pc, 3, true, a, Err(c as u32), t),
            Op::JumpIfStrictEqRR(a, b, t) => self.eq_jump(pc, true, a, Ok(b), t),
            Op::JumpIfStrictNotEqRR(a, b, t) => self.eq_jump(pc, false, a, Ok(b), t),
            Op::JumpIfStrictEqRK(a, c, t) => self.eq_jump(pc, true, a, Err(c as u32), t),
            Op::JumpIfStrictNotEqRK(a, c, t) => self.eq_jump(pc, false, a, Err(c as u32), t),
            Op::JumpIfTrueR(s, t) | Op::JumpIfFalseR(s, t) => {
                let (yes, no) = (self.a.label(), self.a.label());
                self.lds(X0, s);
                self.truthy(yes, no);
                let (taken, fall) = if matches!(op, Op::JumpIfTrueR(..)) { (yes, no) } else { (no, yes) };
                self.a.bind(taken);
                self.jump(pc, t as usize);
                self.a.bind(fall);
            }
            Op::JumpIfNullishR(s, t) | Op::JumpIfNotNullishR(s, t) | Op::JumpIfUndefinedR(s, t) | Op::JumpIfNotUndefinedR(s, t) => {
                // undefined (+0), null (+1), empty (+2) relative to TAG_MIN
                let (yes, no) = (self.a.label(), self.a.label());
                self.lds(X0, s);
                self.a.rrr(rabbithole_jit::aarch64::Op::Sub, X0, X0, TAGMIN);
                let nullish = matches!(op, Op::JumpIfNullishR(..) | Op::JumpIfNotNullishR(..));
                self.a.cbz(W::X64, false, X0, yes);
                if nullish {
                    self.a.cmp_imm(X0, NULL);
                    self.a.b_cond(EQ, yes);
                }
                self.a.cmp_imm(X0, EMPTY);
                self.a.b_cond(EQ, yes);
                self.a.b(no);
                let (taken, fall) = if matches!(op, Op::JumpIfNullishR(..) | Op::JumpIfUndefinedR(..)) { (yes, no) } else { (no, yes) };
                self.a.bind(taken);
                self.jump(pc, t as usize);
                self.a.bind(fall);
            }
            Op::IncJumpIfLtRR(r, _, t) | Op::IncJumpIfLtRK(r, _, t) => {
                let next = self.lbl(pc + 1);
                let slow = self.slow(h_inc as *const () as usize, "h_inc", pc, next);
                let rb = match op {
                    Op::IncJumpIfLtRR(_, b, _) => self.num(b, slow),
                    Op::IncJumpIfLtRK(_, c, _) => {
                        if !self.load_knum(D1, c as u32) {
                            self.a.b(slow);
                            return;
                        }
                        D1
                    }
                    _ => unreachable!(),
                };
                let ra = self.num(r, slow);
                self.a.fmov_one(D2);
                let rr = self.result(r);
                self.a.fop(FOp::Add, rr, ra, D2);
                // The old value was a number: overwrite freely.
                self.canon_d(rr);
                self.a.str(Sz::D, rr, SLOTS, soff(r));
                // n < lim: loop; else (or NaN) skip the entry test that follows.
                self.a.fcmp(rr, rb);
                let exit = self.lbl(pc + 2);
                self.a.b_cond(PL, exit);
                self.jump(pc, t as usize);
            }
            Op::LoadThis(d) => {
                let slow = self.slow(h_access as *const () as usize, "h_access", pc, self.lbl(pc + 1));
                let Some(l) = self.lay else {
                    self.a.b(slow);
                    return;
                };
                // The running frame is the last one.
                self.a.ldx(X8, CTX, CTX_REALM);
                self.last_frame(&l, X1);
                self.a.ldx(X0, X1, l.frame_this);
                // `this` before `super()` reads as undefined here.
                self.a.cmp(X0, HOLE);
                self.a.csel(W::X64, X0, TAGMIN, X0, EQ);
                self.retain_if_counted(X0, X1);
                self.store(d, slow);
            }
            Op::GetLocalR(d, depth, s) => {
                let slow = self.slow(h_get_local as *const () as usize, "h_get_local", pc, self.lbl(pc + 1));
                self.get_local(d, depth, s, false, slow);
            }
            Op::GetLocalChecked(depth, s) => {
                // A stack instruction: the value goes to the operand stack
                // slot at the instruction's static depth.
                let slow = self.exec_slow(pc);
                let d = self.code.nregs as usize + self.code.depths.get(pc).copied().unwrap_or(u16::MAX) as usize;
                if d >= self.code.frame_size() {
                    self.a.b(slow);
                    return;
                }
                self.get_local(d as u16, depth, s, true, slow);
            }
            Op::SetLocalR(v, depth, s) => {
                let slow = self.slow(h_set_local as *const () as usize, "h_set_local", pc, self.lbl(pc + 1));
                let Some(l) = self.lay else {
                    self.a.b(slow);
                    return;
                };
                self.scope_data(&l, depth, slow);
                // w2 = the scope's id
                self.barrier_check(X8, X2, X9, slow);
                self.cmp_mem_x_imm(X0, l.sd_slots_len, s as i64);
                self.a.b_cond(LS, slow);
                self.a.ldx(X2, X0, l.sd_slots_ptr);
                // x0 = the value (the hole stores undefined), retained
                self.lds(X0, v);
                self.a.cmp(X0, HOLE);
                self.a.csel(W::X64, X0, TAGMIN, X0, EQ);
                self.retain_if_counted(X0, X1);
                self.a.ldx(X1, X2, s as i32 * 8);
                self.a.stx(X0, X2, s as i32 * 8);
                self.release_if_counted(X1);
            }
            Op::GetElemR(d, o, k) => self.elem(pc, o, k, Ok(d)),
            Op::SetElemR(o, k, v) => self.elem(pc, o, k, Err(v)),
            Op::GetPropR(d, o, ic) => self.get_prop(pc, d, o, ic),
            Op::SetPropR(o, v, ic) => self.set_prop(pc, o, v, ic),
            Op::GetGlobalR(d, ic) => self.global(pc, ic, Ok(d)),
            Op::SetGlobalR(s, ic) => self.global(pc, ic, Err(s)),
            Op::Nop | Op::Debugger => {}
            Op::ReturnR(slot) => {
                let from = self.a.label();
                self.stubs.push(Stub::Return { from, slot });
                self.return_inline(slot, from);
            }
            Op::CallR(..) | Op::NewR(..) => {
                let here = self.a.label();
                self.tick(pc + 1, here);
                self.a.bind(here);
                if let Op::CallR(base, argc, ic, _) = op {
                    let args = base as u64 | ((argc as u64) << 16) | ((ic as u64) << 32);
                    let from = self.a.label();
                    self.stubs.push(Stub::Call { from, pc, args });
                    self.call_inline(pc, base, argc, from);
                } else {
                    self.call_helper(h_new as *const () as usize, "h_new", pc as u32);
                }
            }
            other => match classify(&other) {
                Class::Helper(h, name) => self.call_helper(h, name, pc as u32),
                Class::Native => unreachable!("{other:?} has a template"),
                Class::Reject(_) => unreachable!(),
            },
        }
    }

    fn emit_stub(&mut self, s: Stub) {
        use rabbithole_jit::aarch64::Op as A;
        match s {
            Stub::Helper { from, helper, name, arg, resume } => {
                self.a.bind(from);
                self.call_helper(helper, name, arg);
                self.a.b(resume);
            }
            Stub::ProtoGet { from, own, miss, l } => {
                self.a.bind(from);
                let (proto, holder) = (self.a.label(), self.a.label());
                // Prototype kinds: never for proxies / namespaces (they
                // have the root shape and forward elsewhere).
                self.cmp_mem_w_imm(X1, IC_SHAPE, crate::shape::ROOT_SHAPE_ID);
                self.a.b_cond(EQ, miss);
                self.cmp_mem_w_imm(X0, l.proto_tag, l.proto_some);
                self.a.b_cond(NE, miss);
                self.a.ldw(X2, X0, l.proto_id);
                self.cmp_w(X9, crate::ic::IC_PROTO as u32);
                self.a.b_cond(EQ, proto);
                // IC_PROTO_DEEP: receiver's prototype is `mid`, chain unchanged.
                self.cmp_w_mem(X2, X1, IC_MID);
                self.a.b_cond(NE, miss);
                self.a.mov_imm(X2, crate::shape::proto_epoch_addr() as u64);
                self.a.ldw(X2, X2, 0);
                self.cmp_w_mem(X2, X1, IC_MID_SHAPE);
                self.a.b_cond(NE, miss);
                self.a.ldw(X2, X1, IC_HOLDER);
                self.a.b(holder);
                // IC_PROTO: receiver's prototype is `holder`, or (two
                // levels) `mid` with shape `mid_shape`, whose prototype is
                // `holder`.
                self.a.bind(proto);
                let one = self.a.label();
                self.cmp_mem_w_imm(X1, IC_MID, crate::ic::NO_OBJ);
                self.a.b_cond(EQ, one);
                self.cmp_w_mem(X2, X1, IC_MID);
                self.a.b_cond(NE, miss);
                self.object_at(&l, X0, X2, miss);
                self.a.ldw(X2, X0, l.sid);
                self.cmp_w_mem(X2, X1, IC_MID_SHAPE);
                self.a.b_cond(NE, miss);
                self.cmp_mem_w_imm(X0, l.proto_tag, l.proto_some);
                self.a.b_cond(NE, miss);
                self.a.ldw(X2, X0, l.proto_id);
                self.a.bind(one);
                self.cmp_w_mem(X2, X1, IC_HOLDER);
                self.a.b_cond(NE, miss);
                // w2 = holder id: its entry, with the cached shape.
                self.a.bind(holder);
                self.object_at(&l, X0, X2, miss);
                self.a.ldw(X2, X0, l.sid);
                self.cmp_w_mem(X2, X1, IC_HOLDER_SHAPE);
                self.a.b_cond(NE, miss);
                self.a.b(own);
            }
            Stub::MegaGet { from, checked, absent, miss, l, key } => {
                self.a.bind(from);
                self.a.ldx(T, X8, l.mega_len);
                self.a.cbz(W::X64, false, T, miss);
                // x2 = &mega[index(shape, key)]
                self.a.mov_w(X2, X2);
                self.a.mov_imm(X9, crate::ic::MEGA_MUL_SHAPE);
                self.a.mul(W::X64, X2, X2, X9);
                self.a.mov_imm(X9, key.wrapping_mul(crate::ic::MEGA_MUL_KEY));
                self.a.rrr(A::Eor, X2, X2, X9);
                // the receiver's prototype id (none: NO_OBJ)
                let have = self.a.label();
                self.a.ldw(X10, X0, l.proto_id);
                self.cmp_mem_w_imm(X0, l.proto_tag, l.proto_some);
                self.a.b_cond(EQ, have);
                self.a.mov_imm32(X10, crate::ic::NO_OBJ);
                self.a.bind(have);
                self.a.mov_imm(X9, crate::ic::MEGA_MUL_PROTO);
                self.a.mul(W::X64, X10, X10, X9);
                self.a.rrr(A::Eor, X2, X2, X10);
                self.a.lsr_imm(W::X64, X2, X2, (64 - crate::ic::MEGA_BITS) as u8);
                self.scaled_add(X2, X2, crate::ic::MEGA_SIZE, X8, l.mega_ptr);
                self.a.ldw(X9, X0, l.sid);
                self.cmp_w_mem(X9, X2, crate::ic::MEGA_SHAPE);
                self.a.b_cond(NE, miss);
                self.a.mov_imm(X9, key);
                self.cmp_x_mem(X9, X2, crate::ic::MEGA_KEY);
                self.a.b_cond(NE, miss);
                self.a.add_imm(X1, X2, crate::ic::MEGA_IC as i64);
                // Its record is for this shape (filled for such a receiver).
                self.a.ldw(X9, X0, l.sid);
                self.cmp_w_mem(X9, X1, IC_SHAPE);
                self.a.b_cond(NE, miss);
                self.a.ldb(X9, X1, IC_KIND);
                for k in [crate::ic::IC_OWN, crate::ic::IC_PROTO, crate::ic::IC_PROTO_DEEP] {
                    self.cmp_w(X9, k as u32);
                    self.a.b_cond(EQ, checked);
                }
                // An absent key: the receiver's prototype is `mid` (none:
                // NO_OBJ) and the chain unchanged since (prototype epoch);
                // never for proxies or namespaces (root shape).
                self.cmp_w(X9, crate::ic::IC_ABSENT as u32);
                self.a.b_cond(NE, miss);
                self.cmp_mem_w_imm(X1, IC_SHAPE, crate::shape::ROOT_SHAPE_ID);
                self.a.b_cond(EQ, miss);
                let have = self.a.label();
                self.a.ldw(X10, X0, l.proto_id);
                self.cmp_mem_w_imm(X0, l.proto_tag, l.proto_some);
                self.a.b_cond(EQ, have);
                self.a.mov_imm32(X10, crate::ic::NO_OBJ);
                self.a.bind(have);
                self.cmp_w_mem(X10, X1, IC_MID);
                self.a.b_cond(NE, miss);
                self.a.mov_imm(X10, crate::shape::proto_epoch_addr() as u64);
                self.a.ldw(X10, X10, 0);
                self.cmp_w_mem(X10, X1, IC_MID_SHAPE);
                self.a.b_cond(NE, miss);
                self.a.b(absent);
            }
            Stub::Typed { from, k, dst, slow, resume } => {
                self.a.bind(from);
                self.lds(X1, k);
                self.a.cmp(X1, TAGMIN);
                self.a.b_cond(HS, slow);
                self.a.fmov_dx(D0, X1);
                self.a.fcvtzs(X9, D0);
                self.a.scvtf(D1, X9);
                self.a.fcmp(D0, D1);
                self.a.b_cond(NE, slow);
                let known = if dst.is_ok() { self.typed_load } else { self.typed_store };
                let sub = known.unwrap_or_else(|| self.a.label());
                if dst.is_ok() {
                    self.typed_load = Some(sub);
                } else {
                    self.typed_store = Some(sub);
                }
                if let Err(v) = dst {
                    self.lds(X1, v);
                    self.a.cmp(X1, TAGMIN);
                    self.a.b_cond(HS, slow);
                    self.a.fmov_dx(D0, X1);
                }
                let back = self.a.label();
                self.a.adr(X10, back);
                self.a.b(sub);
                self.a.bind(back);
                self.a.cbz(W::W32, true, X11, slow);
                if let Ok(d) = dst {
                    self.store_d(D0, d, slow);
                }
                self.a.b(resume);
            }
            Stub::Call { from, pc, args } => {
                self.a.bind(from);
                self.a.mov_imm(X2, args);
                self.call_helper(h_call as *const () as usize, "h_call", pc as u32);
                let next = self.lbl(pc + 1);
                self.a.b(next);
            }
            Stub::Return { from, slot } => {
                self.a.bind(from);
                self.a.mov(X0, CTX);
                self.a.mov_imm32(X1, slot as u32);
                self.a.call_abs(h_return as *const () as usize, "h_return");
                self.a.b(self.status);
            }
            Stub::Canon { from, resume, reg } => {
                self.a.bind(from);
                self.a.mov_imm(T, CANON_NAN);
                self.a.fmov_dx(reg, T);
                self.a.b(resume);
            }
            Stub::Reload { from, fast, regs, pc } => {
                self.a.bind(from);
                let plain = self.a.label();
                for (s, r) in regs {
                    self.load_num_d(r, T, s, plain);
                }
                self.a.b(fast);
                // The instruction without the cache.
                self.a.bind(plain);
                let op = self.code.ops[pc];
                self.cache.clear();
                self.pinned = 0;
                self.produced = None;
                self.emit(pc, op);
                self.cache.clear();
                if falls_through(&op) {
                    let next = self.lbl(pc + 1);
                    self.a.b(next);
                }
            }
            Stub::Release { from, reg, resume } => {
                // Last reference: leave the count at one and let Rust free it.
                self.a.bind(from);
                let last = self.a.label();
                self.a.logic_imm(W::X64, A::And, T, reg, PTR_MASK);
                self.a.ldx(X17, T, -16);
                self.a.alu_imm(W::X64, A::Subs, X17, X17, 1);
                self.a.b_cond(EQ, last);
                self.a.stx(X17, T, -16);
                self.a.b(resume);
                self.a.bind(last);
                self.a.mov(X0, reg);
                self.a.call_abs(h_drop as *const () as usize, "h_drop");
                self.a.b(resume);
            }
        }
    }
}

/// Can the number cache flow into `op` (its templates read cached
/// registers or leave the cache exact)? Such an instruction is compiled
/// twice when the cache is not empty there (see the module comment), so
/// large templates that do not read numbers stay out.
fn cache_flows_into(op: &Op) -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // RABBITHOLE_JIT_NO_CACHE=1: compile without the number cache (bisection).
    if *OFF.get_or_init(|| std::env::var_os("RABBITHOLE_JIT_NO_CACHE").is_some()) {
        return false;
    }
    matches!(
        op,
        Op::Mov(..) | Op::MovRaw(..) | Op::MovChecked(..) | Op::LoadK(..) | Op::CheckInit(..) | Op::Nop | Op::Debugger
            | Op::AddRR(..) | Op::SubRR(..) | Op::MulRR(..) | Op::DivRR(..) | Op::ModRR(..)
            | Op::AddRK(..) | Op::SubRK(..) | Op::MulRK(..) | Op::DivRK(..) | Op::ModRK(..)
            | Op::BinRR(..) | Op::BinRK(..) | Op::CmpRR(..) | Op::CmpRK(..)
            | Op::IncR(..) | Op::DecR(..) | Op::ToNumericR(..) | Op::NotR(..)
            | Op::UnR(0 | 1 | 2 | 5, ..)
            | Op::GetElemR(..) | Op::SetElemR(..)
            | Op::Jump(..) | Op::IncJumpIfLtRR(..) | Op::IncJumpIfLtRK(..)
            | Op::JumpUnlessLtRR(..) | Op::JumpUnlessLtEqRR(..) | Op::JumpUnlessGtRR(..) | Op::JumpUnlessGtEqRR(..)
            | Op::JumpUnlessLtRK(..) | Op::JumpUnlessLtEqRK(..) | Op::JumpUnlessGtRK(..) | Op::JumpUnlessGtEqRK(..)
            | Op::JumpIfLtRR(..) | Op::JumpIfLtEqRR(..) | Op::JumpIfGtRR(..) | Op::JumpIfGtEqRR(..)
            | Op::JumpIfLtRK(..) | Op::JumpIfLtEqRK(..) | Op::JumpIfGtRK(..) | Op::JumpIfGtEqRK(..)
            | Op::JumpIfStrictEqRR(..) | Op::JumpIfStrictNotEqRR(..) | Op::JumpIfStrictEqRK(..) | Op::JumpIfStrictNotEqRK(..)
            | Op::JumpIfTrueR(..) | Op::JumpIfFalseR(..)
            | Op::JumpIfNullishR(..) | Op::JumpIfNotNullishR(..) | Op::JumpIfUndefinedR(..) | Op::JumpIfNotUndefinedR(..)
    )
}

/// Does execution continue with the next instruction after `op` (in
/// code order)?
fn falls_through(op: &Op) -> bool {
    !matches!(op, Op::Jump(..) | Op::ReturnR(..) | Op::IncJumpIfLtRR(..) | Op::IncJumpIfLtRK(..))
}

/// The slot an instruction the cache flows into writes, if any.
fn written_slot(op: &Op) -> Option<u16> {
    match *op {
        Op::Mov(d, _) | Op::MovRaw(d, _) | Op::MovChecked(d, _) | Op::LoadK(d, _) => Some(d),
        Op::AddRR(d, ..) | Op::SubRR(d, ..) | Op::MulRR(d, ..) | Op::DivRR(d, ..) | Op::ModRR(d, ..) => Some(d),
        Op::AddRK(d, ..) | Op::SubRK(d, ..) | Op::MulRK(d, ..) | Op::DivRK(d, ..) | Op::ModRK(d, ..) => Some(d),
        Op::BinRR(_, d, ..) | Op::BinRK(_, d, ..) | Op::CmpRR(_, d, ..) | Op::CmpRK(_, d, ..) => Some(d),
        Op::IncR(d, _) | Op::DecR(d, _) | Op::ToNumericR(d, _) | Op::UnR(_, d, _) | Op::NotR(d, _) => Some(d),
        Op::IncJumpIfLtRR(r, ..) | Op::IncJumpIfLtRK(r, ..) => Some(r),
        Op::GetElemR(d, ..) | Op::GetPropR(d, ..) | Op::GetGlobalR(d, _) | Op::GetLocalR(d, ..) | Op::LoadThis(d) => Some(d),
        _ => None,
    }
}

/// Does the CPU implement `fjcvtzs` (FEAT_JSCVT: every Apple silicon
/// core; detected elsewhere)?
fn jscvt() -> bool {
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        static J: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *J.get_or_init(|| std::arch::is_aarch64_feature_detected!("jsconv"))
    }
}

/// Offset of the inner entry (past the shared prologue) in every
/// function's code.
pub(super) const INNER_ENTRY: usize = 48;

/// Offset of the entry at instruction 0 for a native caller that has set
/// `ctx`, `x20` and `x23` for the function (the other fixed registers hold
/// in all native code).
const START_ENTRY: usize = 112;

/// Frame of every compiled function: `fp`/`lr` and the callee-saved
/// registers it uses (16-byte aligned).
const FRAME: i32 = 128;

fn emit_prologue(a: &mut Asm) {
    let start = a.pos();
    // Prologue: entry(ctx = x0, pc = w1).
    a.comment(|| "prologue".into());
    a.stp_pre(FP, LR, SP, -FRAME);
    a.mov_sp(FP, SP);
    a.stp(X19, X20, SP, 16);
    a.stp(X21, X22, SP, 32);
    a.stp(X23, X24, SP, 48);
    a.stp_d(8, 9, SP, 64);
    a.stp_d(10, 11, SP, 80);
    a.stp_d(12, 13, SP, 96);
    a.stp_d(14, 15, SP, 112);
    a.mov(CTX, X0);
    a.mov_imm(TAGMIN, TAG_MIN);
    a.mov_imm(RCMIN, TAG_BIGINT);
    // Inner entry (INNER_ENTRY bytes in): the native frame is already set
    // up by some function's prologue (they are all identical) and `ctx`
    // describes this function's frame; `w1` = pc.
    assert_eq!(a.pos() - start, INNER_ENTRY, "prologue size");
}

fn emit_epilogue(a: &mut Asm) {
    a.comment(|| "epilogue".into());
    a.ldp_d(14, 15, SP, 112);
    a.ldp_d(12, 13, SP, 96);
    a.ldp_d(10, 11, SP, 80);
    a.ldp_d(8, 9, SP, 64);
    a.ldp(X23, X24, SP, 48);
    a.ldp(X21, X22, SP, 32);
    a.ldp(X19, X20, SP, 16);
    a.ldp_post(FP, LR, SP, FRAME);
    a.ret();
}

/// Compile `code` (validated here) into native code.
pub(super) fn compile(code: &FunctionCode, dump: bool) -> Result<(super::CodeMem, Option<String>), String> {
    for op in &code.ops {
        if let Class::Reject(why) = classify(op) {
            return Err(format!("{why} ({op:?})"));
        }
    }
    validate(code)?;
    // Conditional branches reach 1 MiB: a larger function is assembled
    // again with far branches.
    let (buf, listing) = match assemble(code, dump, false) {
        Ok(r) => r,
        Err(_) => assemble(code, dump, true)?,
    };
    let mapped_len = ExecMem::mapped_len_for(buf.len()).ok_or("invalid executable mapping size")?;
    if mapped_len > super::MAX_CODE_BYTES.saturating_sub(super::code_bytes()) {
        return Err("code memory limit".into());
    }
    let t = std::time::Instant::now();
    let mem = ExecMem::new(&buf, |_, _| {}).ok_or("executable memory unavailable")?;
    super::MAP_NS.with(|m| m.set(m.get() + t.elapsed().as_nanos() as u64));
    Ok((mem, listing))
}

fn assemble(code: &FunctionCode, dump: bool, far: bool) -> Result<(Vec<u8>, Option<String>), String> {
    let n = code.ops.len();
    let mut a = Asm::new(dump);
    a.far = far;
    let labels: Vec<Label> = (0..n).map(|_| a.label()).collect();
    let (status, dispatch, epilogue, table, interp) = (a.label(), a.label(), a.label(), a.label(), a.label());
    emit_prologue(&mut a);
    a.ldx(SLOTS, CTX, CTX_SLOTS);
    a.ldx(CONSTS, CTX, CTX_CONSTS);
    a.add_imm(HOLE, TAGMIN, EMPTY);
    a.mov_w(X1, X1); // zero-extend the pc
    a.bind(dispatch);
    a.cmp_imm_w(X1, n as i64);
    a.b_cond(HS, interp);
    a.adr(X16, table);
    a.ldrsw_idx(X17, X16, X1);
    a.rrr(rabbithole_jit::aarch64::Op::Add, X16, X16, X17);
    a.br(X16);
    assert!(a.pos() <= START_ENTRY, "dispatch size");
    while a.pos() < START_ENTRY {
        a.nop();
    }
    a.b(labels[0]);
    // Entry table (data in the code, never executed): offset of each
    // instruction from the table.
    a.bind(table);
    let base = a.pos();
    for l in &labels {
        a.data_label(*l, base);
    }

    let rc = super::rc_inline();
    let lay = if rc { super::layout::get() } else { None };
    let cl = if lay.is_some() { super::layout::call_layout() } else { None };
    let mut g = Gen { a, code, labels, stubs: Vec::new(), status, rc, lay, cl, ty: if lay.is_some() { super::layout::typed_layout() } else { None }, typed_load: None, typed_store: None, cache: Vec::new(), stamp: 0, pinned: 0, produced: None };
    for (pc, op) in code.ops.iter().enumerate() {
        let carry = cache_flows_into(op);
        if !carry {
            g.cache.clear();
        }
        // An instruction entered from elsewhere reloads each cached slot
        // into its register: two slots sharing one (a move) may hold
        // different values on another path, so only one keeps it.
        g.cache.sort_by_key(|e| std::cmp::Reverse(e.2));
        let mut seen = 0u32;
        g.cache.retain(|e| {
            let fresh = seen & (1 << e.1) == 0;
            seen |= 1 << e.1;
            fresh
        });
        if g.cache.is_empty() {
            g.a.bind(g.labels[pc]);
        } else {
            let fast = g.a.label();
            let regs = g.cache.iter().map(|e| (e.0, e.1)).collect();
            g.stubs.push(Stub::Reload { from: g.labels[pc], fast, regs, pc });
            g.a.bind(fast);
        }
        if g.a.listing_enabled() {
            g.a.comment(|| format!("{pc}: {op:?}"));
        }
        g.pinned = 0;
        g.produced = None;
        g.emit(pc, *op);
        if let Some(d) = written_slot(op) {
            if g.produced != Some(d) {
                g.invalidate(d);
            }
        }
        if !carry || !falls_through(op) {
            // nothing falls through with known contents
            g.cache.clear();
        }
    }
    // Defensive: execution never reaches here (validated).
    g.a.brk(0);
    // Out-of-line paths (which may add more).
    loop {
    let stubs = std::mem::take(&mut g.stubs);
    if stubs.is_empty() {
        break;
    }
    for s in stubs {
        if g.a.listing_enabled() {
            let what = match &s {
                Stub::Helper { name, arg, .. } => format!("stub {name} {arg}"),
                Stub::Release { .. } => "stub release".to_string(),
                Stub::ProtoGet { .. } => "stub proto-get".to_string(),
                Stub::MegaGet { .. } => "stub mega-get".to_string(),
                Stub::Typed { .. } => "stub typed array".to_string(),
                Stub::Call { pc, .. } => format!("stub h_call {pc}"),
                Stub::Return { .. } => "stub h_return".to_string(),
                Stub::Canon { .. } => "stub canonical NaN".to_string(),
                Stub::Reload { pc, .. } => format!("stub reload {pc}"),
            };
            g.a.comment(|| what);
        }
        g.emit_stub(s);
    }
    }
    for (sub, load) in [(g.typed_load, true), (g.typed_store, false)] {
        if let Some(sub) = sub {
            g.a.comment(|| if load { "typed array load".into() } else { "typed array store".into() });
            g.a.bind(sub);
            g.typed_access(load);
        }
    }
    let mut a = g.a;
    // Non-zero status: an address is the new last frame's native code
    // after a call or return (the helper rewrote ctx; enter at ctx.pc); an
    // internal jump continues at ctx.pc; anything else returns to the run
    // loop.
    a.comment(|| "status".into());
    a.bind(status);
    let addr = a.label();
    a.cmp_imm(X0, 64);
    a.b_cond(HS, addr);
    a.cmp_imm(X0, ST_JUMP as i64);
    a.b_cond(NE, epilogue);
    a.ldw(X1, CTX, CTX_PC);
    a.b(dispatch);
    a.bind(addr);
    a.mov(X16, X0);
    a.ldw(X1, CTX, CTX_PC);
    a.br(X16);
    a.bind(interp);
    a.mov_imm32(X0, ST_INTERP as u32);
    a.bind(epilogue);
    emit_epilogue(&mut a);
    a.finish_labels()?;
    let listing = a.listing();
    Ok((a.buf, listing))
}

#[allow(dead_code)]
fn _value_layout_checks() {
    // The templates depend on the NaN-boxing layout.
    const _: () = assert!(std::mem::size_of::<Value>() == 8);
    const _: () = assert!(TAG_MIN == 0xFFF9_0000_0000_0000);
}
