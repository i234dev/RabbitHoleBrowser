//! A minimal AArch64 (A64) assembler for template compilers.
//!
//! Only the encodings the baseline compilers use. Every instruction is one
//! 32-bit word; "macro" operations (large immediates, memory operands whose
//! offset does not fit the instruction) expand to a few words and use `x17`
//! (`IP1`) as their scratch register, so callers must not keep anything in
//! `x17` across an assembler call. `x18` (the platform register on Apple
//! targets) is never touched.
//!
//! Branches to labels are resolved by [`Asm::finish_labels`]. Conditional
//! branches reach ±1 MiB; when a function is larger, the caller assembles
//! it again with [`Asm::far`] set, which emits every conditional branch as
//! an inverted branch over an unconditional one (±128 MiB).
//!
//! With a listing enabled, every instruction also records its offset and a
//! mnemonic, so debug dumps need no disassembler.

/// General-purpose registers (`31` is `sp` or `xzr` depending on the
/// instruction, as in the architecture).
pub const X0: u8 = 0;
pub const X1: u8 = 1;
pub const X2: u8 = 2;
pub const X3: u8 = 3;
pub const X4: u8 = 4;
pub const X5: u8 = 5;
pub const X6: u8 = 6;
pub const X7: u8 = 7;
pub const X8: u8 = 8;
pub const X9: u8 = 9;
pub const X10: u8 = 10;
pub const X11: u8 = 11;
pub const X12: u8 = 12;
pub const X13: u8 = 13;
pub const X14: u8 = 14;
pub const X15: u8 = 15;
pub const X16: u8 = 16;
pub const X17: u8 = 17;
pub const X19: u8 = 19;
pub const X20: u8 = 20;
pub const X21: u8 = 21;
pub const X22: u8 = 22;
pub const X23: u8 = 23;
pub const X24: u8 = 24;
pub const X25: u8 = 25;
pub const X26: u8 = 26;
pub const X27: u8 = 27;
pub const X28: u8 = 28;
pub const FP: u8 = 29;
pub const LR: u8 = 30;
pub const SP: u8 = 31;
pub const XZR: u8 = 31;
/// The assembler's own scratch register.
pub const SCRATCH: u8 = X17;

/// Floating-point registers (`d0`..`d31`).
pub const D0: u8 = 0;
pub const D1: u8 = 1;
pub const D2: u8 = 2;
pub const D3: u8 = 3;

/// Condition codes.
pub const EQ: u8 = 0;
pub const NE: u8 = 1;
/// Unsigned `>=` (carry set).
pub const HS: u8 = 2;
/// Unsigned `<` (carry clear).
pub const LO: u8 = 3;
pub const MI: u8 = 4;
pub const PL: u8 = 5;
pub const VS: u8 = 6;
pub const VC: u8 = 7;
/// Unsigned `>`.
pub const HI: u8 = 8;
/// Unsigned `<=`.
pub const LS: u8 = 9;
pub const GE: u8 = 10;
pub const LT: u8 = 11;
pub const GT: u8 = 12;
pub const LE: u8 = 13;

const CC_NAMES: [&str; 16] = ["eq", "ne", "hs", "lo", "mi", "pl", "vs", "vc", "hi", "ls", "ge", "lt", "gt", "le", "al", "nv"];

/// The opposite condition.
pub const fn invert(cc: u8) -> u8 {
    cc ^ 1
}

/// Operand width of integer instructions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum W {
    /// 32-bit (`w` registers; results are zero-extended).
    W32,
    /// 64-bit (`x` registers).
    X64,
}

/// Size of a memory access.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sz {
    B,
    H,
    W,
    X,
    /// A double in a floating-point register.
    D,
}

impl Sz {
    fn shift(self) -> u32 {
        match self {
            Sz::B => 0,
            Sz::H => 1,
            Sz::W => 2,
            Sz::X | Sz::D => 3,
        }
    }
}

/// Integer register-register operations (shifted-register forms).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Add,
    Adds,
    Sub,
    Subs,
    And,
    Ands,
    Orr,
    Eor,
}

/// Shift applied to the second register operand.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shift {
    Lsl,
    Lsr,
    Asr,
}

/// Scalar double operations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FOp {
    Add,
    Sub,
    Mul,
    Div,
}

/// A position in the code, bound once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Label(u32);

#[derive(Clone, Copy, Debug)]
enum Fix {
    /// `b` / `bl`: imm26 at bits 0..26.
    B26,
    /// `b.cond` / `cbz` / `cbnz`: imm19 at bits 5..24.
    B19,
    /// `tbz` / `tbnz`: imm14 at bits 5..19.
    B14,
    /// `adr`: imm21 split in immlo (29..31) and immhi (5..24).
    Adr,
    /// A data word: the label's offset from position `base`.
    Data { base: u32 },
}

pub struct Asm {
    pub buf: Vec<u8>,
    labels: Vec<Option<u32>>,
    fixups: Vec<(u32, Label, Fix)>,
    listing: Option<Vec<(u32, String)>>,
    /// Emit conditional branches with unconditional reach.
    pub far: bool,
}

fn xn(r: u8) -> String {
    match r {
        29 => "fp".into(),
        30 => "lr".into(),
        31 => "xzr".into(),
        _ => format!("x{r}"),
    }
}
fn xsp(r: u8) -> String {
    if r == 31 { "sp".into() } else { xn(r) }
}
fn wn(r: u8) -> String {
    if r == 31 { "wzr".into() } else { format!("w{r}") }
}
fn rn(w: W, r: u8) -> String {
    match w {
        W::X64 => xn(r),
        W::W32 => wn(r),
    }
}
fn sf(w: W) -> u32 {
    match w {
        W::X64 => 1 << 31,
        W::W32 => 0,
    }
}

/// Encode `imm` as a logical (bitmask) immediate: `N:immr:imms` (13 bits),
/// or `None` when it has no such encoding.
pub fn bitmask_imm(imm: u64, w: W) -> Option<u32> {
    let reg_size = if w == W::X64 { 64 } else { 32 };
    let mut imm = if w == W::W32 { (imm & 0xffff_ffff) | (imm << 32) } else { imm };
    if w == W::W32 && imm >> 32 != imm & 0xffff_ffff {
        return None;
    }
    if imm == 0 || imm == u64::MAX {
        return None;
    }
    let mut size: u32 = reg_size;
    loop {
        size /= 2;
        let mask = (1u64 << size) - 1;
        if (imm & mask) != ((imm >> size) & mask) {
            size *= 2;
            break;
        }
        if size <= 2 {
            break;
        }
    }
    let is_mask = |x: u64| x != 0 && (x.wrapping_add(1) & x) == 0;
    let is_shifted_mask = |x: u64| x != 0 && is_mask((x.wrapping_sub(1)) | x);
    let mask = u64::MAX >> (64 - size);
    imm &= mask;
    let (i, cto);
    if is_shifted_mask(imm) {
        i = imm.trailing_zeros();
        cto = (imm >> i).trailing_ones();
    } else {
        imm |= !mask;
        if !is_shifted_mask(!imm) {
            return None;
        }
        let clo = imm.leading_ones();
        i = 64 - clo;
        cto = clo + imm.trailing_ones() - (64 - size);
    }
    let immr = (size - i) & (size - 1);
    let mut nimms: u64 = !((size as u64) - 1) << 1;
    nimms |= (cto - 1) as u64;
    let n = (((nimms >> 6) & 1) ^ 1) as u32;
    Some(n << 12 | immr << 6 | (nimms as u32 & 0x3f))
}

impl Asm {
    /// A new assembler; `listing` records a mnemonic per instruction.
    pub fn new(listing: bool) -> Asm {
        Asm { buf: Vec::with_capacity(4096), labels: Vec::new(), fixups: Vec::new(), listing: if listing { Some(Vec::new()) } else { None }, far: false }
    }

    #[inline]
    pub fn pos(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    fn note(&mut self, at: usize, f: impl FnOnce() -> String) {
        if let Some(l) = &mut self.listing {
            l.push((at as u32, f()));
        }
    }

    /// Add a free-form comment line to the listing.
    pub fn comment(&mut self, f: impl FnOnce() -> String) {
        let at = self.pos();
        if let Some(l) = &mut self.listing {
            l.push((at as u32, format!("; {}", f())));
        }
    }

    pub fn listing_enabled(&self) -> bool {
        self.listing.is_some()
    }

    /// The listing: one line per instruction, `offset: word  mnemonic`.
    pub fn listing(&self) -> Option<String> {
        let l = self.listing.as_ref()?;
        let mut out = String::new();
        for (i, (at, text)) in l.iter().enumerate() {
            if text.starts_with(';') || text.ends_with(':') {
                out += &format!("{text}\n");
                continue;
            }
            let end = l[i + 1..].iter().find(|(_, t)| !t.starts_with(';') && !t.ends_with(':')).map(|(a, _)| *a as usize).unwrap_or(self.buf.len());
            let words: Vec<String> = self.buf[*at as usize..end.max(*at as usize)].chunks(4).map(|c| {
                let mut w = [0u8; 4];
                w[..c.len()].copy_from_slice(c);
                format!("{:08x}", u32::from_le_bytes(w))
            }).collect();
            let first = words.first().cloned().unwrap_or_default();
            out += &format!("{at:6x}: {first:<10} {text}\n");
            for w in words.iter().skip(1) {
                out += &format!("        {w}\n");
            }
        }
        Some(out)
    }

    /// Emit a raw instruction word.
    #[inline]
    pub fn word(&mut self, x: u32) {
        self.buf.extend_from_slice(&x.to_le_bytes());
    }

    /// Emit a 32-bit data word.
    pub fn d32(&mut self, x: i32) {
        self.buf.extend_from_slice(&x.to_le_bytes());
    }

    fn put(&mut self, x: u32, f: impl FnOnce() -> String) {
        let at = self.pos();
        self.word(x);
        self.note(at, f);
    }

    // ------------------------------------------------------------ labels

    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() as u32 - 1)
    }
    pub fn bind(&mut self, l: Label) {
        debug_assert!(self.labels[l.0 as usize].is_none(), "label bound twice");
        let at = self.pos();
        self.labels[l.0 as usize] = Some(at as u32);
        self.note(at, || format!("L{}:", l.0));
    }
    pub fn is_bound(&self, l: Label) -> bool {
        self.labels[l.0 as usize].is_some()
    }
    pub fn label_offset(&self, l: Label) -> Option<usize> {
        self.labels[l.0 as usize].map(|x| x as usize)
    }
    fn fix(&mut self, l: Label, kind: Fix) {
        let at = self.pos() as u32;
        self.fixups.push((at, l, kind));
    }

    /// Patch every branch. Panics on an unbound label (a compiler bug);
    /// `Err` when a conditional branch does not reach (assemble again with
    /// [`Asm::far`]).
    pub fn finish_labels(&mut self) -> Result<(), String> {
        for &(at, l, kind) in &self.fixups {
            let target = self.labels[l.0 as usize].expect("unbound label") as i64;
            let p = at as usize;
            let rel = target - at as i64;
            let mut w = u32::from_le_bytes(self.buf[p..p + 4].try_into().unwrap());
            match kind {
                Fix::B26 => {
                    let d = rel >> 2;
                    if !(-(1 << 25)..(1 << 25)).contains(&d) {
                        return Err("branch out of range".into());
                    }
                    w |= (d as u32) & 0x03ff_ffff;
                }
                Fix::B19 => {
                    let d = rel >> 2;
                    if !(-(1 << 18)..(1 << 18)).contains(&d) {
                        return Err("conditional branch out of range".into());
                    }
                    w |= ((d as u32) & 0x7ffff) << 5;
                }
                Fix::B14 => {
                    let d = rel >> 2;
                    if !(-(1 << 13)..(1 << 13)).contains(&d) {
                        return Err("test branch out of range".into());
                    }
                    w |= ((d as u32) & 0x3fff) << 5;
                }
                Fix::Adr => {
                    if !(-(1 << 20)..(1 << 20)).contains(&rel) {
                        return Err("adr out of range".into());
                    }
                    let r = rel as u32;
                    w |= (r & 3) << 29 | ((r >> 2) & 0x7ffff) << 5;
                }
                Fix::Data { base } => {
                    w = (target - base as i64) as i32 as u32;
                }
            }
            self.buf[p..p + 4].copy_from_slice(&w.to_le_bytes());
        }
        self.fixups.clear();
        Ok(())
    }

    /// A data word holding `l`'s offset from position `base` (an entry
    /// table).
    pub fn data_label(&mut self, l: Label, base: usize) {
        self.fix(l, Fix::Data { base: base as u32 });
        self.d32(0);
    }

    // ------------------------------------------------------------ moves

    /// `mov xd, xm` (`orr xd, xzr, xm`; not for `sp`).
    pub fn mov(&mut self, rd: u8, rm: u8) {
        self.put(0xAA00_03E0 | (rm as u32) << 16 | rd as u32, || format!("mov {}, {}", xn(rd), xn(rm)));
    }
    /// `mov wd, wm` (zero-extends).
    pub fn mov_w(&mut self, rd: u8, rm: u8) {
        self.put(0x2A00_03E0 | (rm as u32) << 16 | rd as u32, || format!("mov {}, {}", wn(rd), wn(rm)));
    }
    /// `mov` to or from `sp` (`add xd, xn, #0`).
    pub fn mov_sp(&mut self, rd: u8, rn_: u8) {
        self.put(0x9100_0000 | (rn_ as u32) << 5 | rd as u32, || format!("mov {}, {}", xsp(rd), xsp(rn_)));
    }

    /// `rd` = `v` (movz/movn + movk, the shortest sequence).
    pub fn mov_imm(&mut self, rd: u8, v: u64) {
        let at = self.pos();
        let halves = [v as u16, (v >> 16) as u16, (v >> 32) as u16, (v >> 48) as u16];
        let zeros = halves.iter().filter(|&&h| h == 0).count();
        let ones = halves.iter().filter(|&&h| h == 0xffff).count();
        if let (Some(enc), true) = (bitmask_imm(v, W::X64), zeros < 3 && ones < 3) {
            // orr xd, xzr, #imm
            self.word(0xB200_03E0 | enc << 10 | rd as u32);
        } else if ones > zeros {
            // movn with the first non-0xffff half, then movk
            let mut first = true;
            for (i, &h) in halves.iter().enumerate() {
                if h == 0xffff {
                    continue;
                }
                if first {
                    self.word(0x9280_0000 | (i as u32) << 21 | (!h as u32) << 5 | rd as u32);
                    first = false;
                } else {
                    self.word(0xF280_0000 | (i as u32) << 21 | (h as u32) << 5 | rd as u32);
                }
            }
            if first {
                self.word(0x9280_0000 | rd as u32); // movn xd, #0 = -1
            }
        } else {
            let mut first = true;
            for (i, &h) in halves.iter().enumerate() {
                if h == 0 {
                    continue;
                }
                if first {
                    self.word(0xD280_0000 | (i as u32) << 21 | (h as u32) << 5 | rd as u32);
                    first = false;
                } else {
                    self.word(0xF280_0000 | (i as u32) << 21 | (h as u32) << 5 | rd as u32);
                }
            }
            if first {
                self.word(0xD280_0000 | rd as u32); // movz xd, #0
            }
        }
        self.note(at, || format!("mov {}, #{v:#x}", xn(rd)));
    }
    /// `wd` = `v` (zero-extended to 64 bits).
    pub fn mov_imm32(&mut self, rd: u8, v: u32) {
        let at = self.pos();
        let (lo, hi) = (v as u16, (v >> 16) as u16);
        if lo == 0 || hi == 0 {
            let (h, i) = if hi == 0 { (lo, 0) } else { (hi, 1) };
            self.word(0x5280_0000 | i << 21 | (h as u32) << 5 | rd as u32);
        } else if hi == 0xffff {
            self.word(0x1280_0000 | (!lo as u32) << 5 | rd as u32);
        } else if lo == 0xffff {
            self.word(0x1280_0000 | 1 << 21 | (!hi as u32) << 5 | rd as u32);
        } else {
            self.word(0x5280_0000 | (lo as u32) << 5 | rd as u32);
            self.word(0x7280_0000 | 1 << 21 | (hi as u32) << 5 | rd as u32);
        }
        self.note(at, || format!("mov {}, #{v:#x}", wn(rd)));
    }

    // ------------------------------------------------------------ ALU

    /// `op rd, rn, rm{, shift #amount}` (`rd` / `rn` 31 is `xzr`).
    pub fn alu(&mut self, w: W, op: Op, rd: u8, rn_: u8, rm: u8, shift: Shift, amount: u8) {
        let base: u32 = match op {
            Op::Add => 0x0B00_0000,
            Op::Adds => 0x2B00_0000,
            Op::Sub => 0x4B00_0000,
            Op::Subs => 0x6B00_0000,
            Op::And => 0x0A00_0000,
            Op::Ands => 0x6A00_0000,
            Op::Orr => 0x2A00_0000,
            Op::Eor => 0x4A00_0000,
        };
        let sh = match shift {
            Shift::Lsl => 0,
            Shift::Lsr => 1,
            Shift::Asr => 2,
        };
        let x = base | sf(w) | sh << 22 | (rm as u32) << 16 | (amount as u32) << 10 | (rn_ as u32) << 5 | rd as u32;
        self.put(x, || {
            let name = match (op, rd) {
                (Op::Subs, 31) => "cmp".to_string(),
                (Op::Adds, 31) => "cmn".to_string(),
                (Op::Ands, 31) => "tst".to_string(),
                _ => format!("{op:?}").to_lowercase(),
            };
            let sfx = if amount != 0 { format!(", {} #{amount}", format!("{shift:?}").to_lowercase()) } else { String::new() };
            if rd == 31 && matches!(op, Op::Subs | Op::Adds | Op::Ands) {
                format!("{name} {}, {}{sfx}", rn(w, rn_), rn(w, rm))
            } else {
                format!("{name} {}, {}, {}{sfx}", rn(w, rd), rn(w, rn_), rn(w, rm))
            }
        });
    }
    /// `op rd, rn, rm` (64-bit, no shift).
    pub fn rrr(&mut self, op: Op, rd: u8, rn_: u8, rm: u8) {
        self.alu(W::X64, op, rd, rn_, rm, Shift::Lsl, 0);
    }
    /// `cmp xn, xm`
    pub fn cmp(&mut self, rn_: u8, rm: u8) {
        self.alu(W::X64, Op::Subs, XZR, rn_, rm, Shift::Lsl, 0);
    }
    /// `cmp wn, wm`
    pub fn cmp_w(&mut self, rn_: u8, rm: u8) {
        self.alu(W::W32, Op::Subs, XZR, rn_, rm, Shift::Lsl, 0);
    }
    /// `tst xn, xm`
    pub fn tst(&mut self, rn_: u8, rm: u8) {
        self.alu(W::X64, Op::Ands, XZR, rn_, rm, Shift::Lsl, 0);
    }

    /// `add/adds/sub/subs rd, rn, #imm` with any immediate (`rd` / `rn`
    /// 31 is `sp`, except `rd` of the flag-setting forms, which is `xzr`).
    /// Immediates outside 12 bits (optionally shifted by 12) go through
    /// the scratch register (then `sp` operands are not allowed).
    pub fn alu_imm(&mut self, w: W, op: Op, rd: u8, rn_: u8, imm: i64) {
        let (op, imm) = match (op, imm < 0 && imm != i64::MIN) {
            (Op::Add, true) => (Op::Sub, -imm),
            (Op::Sub, true) => (Op::Add, -imm),
            (Op::Adds, true) => (Op::Subs, -imm),
            (Op::Subs, true) => (Op::Adds, -imm),
            (o, _) => (o, imm),
        };
        let base: u32 = match op {
            Op::Add => 0x1100_0000,
            Op::Adds => 0x3100_0000,
            Op::Sub => 0x5100_0000,
            Op::Subs => 0x7100_0000,
            _ => panic!("not an arithmetic immediate"),
        };
        let enc = if (0..4096).contains(&imm) {
            Some((0, imm as u32))
        } else if imm & 0xfff == 0 && (0..(4096 << 12)).contains(&imm) {
            Some((1, (imm >> 12) as u32))
        } else {
            None
        };
        match enc {
            Some((sh, imm12)) => {
                let x = base | sf(w) | sh << 22 | imm12 << 10 | (rn_ as u32) << 5 | rd as u32;
                self.put(x, || {
                    let v = (imm12 as i64) << (12 * sh);
                    let name = match (op, rd) {
                        (Op::Subs, 31) => return format!("cmp {}, #{v:#x}", if w == W::X64 { xsp(rn_) } else { wn(rn_) }),
                        (Op::Adds, 31) => return format!("cmn {}, #{v:#x}", if w == W::X64 { xsp(rn_) } else { wn(rn_) }),
                        _ => format!("{op:?}").to_lowercase(),
                    };
                    let r = |r: u8| if w == W::X64 { xsp(r) } else { wn(r) };
                    format!("{name} {}, {}, #{v:#x}", r(rd), r(rn_))
                });
            }
            None => {
                debug_assert!(rn_ != SCRATCH && rd != SCRATCH || matches!(op, Op::Add | Op::Sub));
                self.mov_imm(SCRATCH, imm as u64);
                self.alu(w, op, rd, rn_, SCRATCH, Shift::Lsl, 0);
            }
        }
    }
    pub fn add_imm(&mut self, rd: u8, rn_: u8, imm: i64) {
        self.alu_imm(W::X64, Op::Add, rd, rn_, imm);
    }
    pub fn sub_imm(&mut self, rd: u8, rn_: u8, imm: i64) {
        self.alu_imm(W::X64, Op::Sub, rd, rn_, imm);
    }
    /// `cmp xn, #imm`
    pub fn cmp_imm(&mut self, rn_: u8, imm: i64) {
        self.alu_imm(W::X64, Op::Subs, XZR, rn_, imm);
    }
    /// `cmp wn, #imm`
    pub fn cmp_imm_w(&mut self, rn_: u8, imm: i64) {
        self.alu_imm(W::W32, Op::Subs, XZR, rn_, imm);
    }

    /// `and/ands/orr/eor rd, rn, #imm` (bitmask immediate, or through the
    /// scratch register).
    pub fn logic_imm(&mut self, w: W, op: Op, rd: u8, rn_: u8, imm: u64) {
        let base: u32 = match op {
            Op::And => 0x1200_0000,
            Op::Orr => 0x3200_0000,
            Op::Eor => 0x5200_0000,
            Op::Ands => 0x7200_0000,
            _ => panic!("not a logical immediate"),
        };
        match bitmask_imm(imm, w) {
            Some(enc) => {
                let x = base | sf(w) | enc << 10 | (rn_ as u32) << 5 | rd as u32;
                self.put(x, || {
                    if op == Op::Ands && rd == 31 {
                        format!("tst {}, #{imm:#x}", rn(w, rn_))
                    } else {
                        format!("{} {}, {}, #{imm:#x}", format!("{op:?}").to_lowercase(), rn(w, rd), rn(w, rn_))
                    }
                });
            }
            None => {
                if w == W::X64 {
                    self.mov_imm(SCRATCH, imm);
                } else {
                    self.mov_imm32(SCRATCH, imm as u32);
                }
                self.alu(w, op, rd, rn_, SCRATCH, Shift::Lsl, 0);
            }
        }
    }
    /// `tst xn, #imm`
    pub fn tst_imm(&mut self, rn_: u8, imm: u64) {
        self.logic_imm(W::X64, Op::Ands, XZR, rn_, imm);
    }

    /// `lsl rd, rn, #n`
    pub fn lsl_imm(&mut self, w: W, rd: u8, rn_: u8, n: u8) {
        let size = if w == W::X64 { 64 } else { 32 };
        let n = n as u32 % size;
        let (immr, imms) = ((size - n) % size, size - 1 - n);
        let base = if w == W::X64 { 0xD340_0000 } else { 0x5300_0000 };
        self.put(base | immr << 16 | imms << 10 | (rn_ as u32) << 5 | rd as u32, || format!("lsl {}, {}, #{n}", rn(w, rd), rn(w, rn_)));
    }
    /// `lsr rd, rn, #n`
    pub fn lsr_imm(&mut self, w: W, rd: u8, rn_: u8, n: u8) {
        let size: u32 = if w == W::X64 { 64 } else { 32 };
        let base = if w == W::X64 { 0xD340_0000 } else { 0x5300_0000 };
        self.put(base | (n as u32) << 16 | (size - 1) << 10 | (rn_ as u32) << 5 | rd as u32, || format!("lsr {}, {}, #{n}", rn(w, rd), rn(w, rn_)));
    }
    /// `asr rd, rn, #n`
    pub fn asr_imm(&mut self, w: W, rd: u8, rn_: u8, n: u8) {
        let size: u32 = if w == W::X64 { 64 } else { 32 };
        let base = if w == W::X64 { 0x9340_0000 } else { 0x1300_0000 };
        self.put(base | (n as u32) << 16 | (size - 1) << 10 | (rn_ as u32) << 5 | rd as u32, || format!("asr {}, {}, #{n}", rn(w, rd), rn(w, rn_)));
    }
    /// `ubfx rd, rn, #lsb, #width`
    pub fn ubfx(&mut self, w: W, rd: u8, rn_: u8, lsb: u8, width: u8) {
        let base = if w == W::X64 { 0xD340_0000 } else { 0x5300_0000 };
        let imms = (lsb + width - 1) as u32;
        self.put(base | (lsb as u32) << 16 | imms << 10 | (rn_ as u32) << 5 | rd as u32, || format!("ubfx {}, {}, #{lsb}, #{width}", rn(w, rd), rn(w, rn_)));
    }
    /// Variable shifts: `lslv` / `lsrv` / `asrv rd, rn, rm`.
    pub fn shift_reg(&mut self, w: W, shift: Shift, rd: u8, rn_: u8, rm: u8) {
        let op2 = match shift {
            Shift::Lsl => 0x2000,
            Shift::Lsr => 0x2400,
            Shift::Asr => 0x2800,
        };
        self.put(0x1AC0_0000 | sf(w) | op2 | (rm as u32) << 16 | (rn_ as u32) << 5 | rd as u32, || format!("{}v {}, {}, {}", format!("{shift:?}").to_lowercase(), rn(w, rd), rn(w, rn_), rn(w, rm)));
    }
    /// `mul rd, rn, rm` (`madd rd, rn, rm, xzr`).
    pub fn mul(&mut self, w: W, rd: u8, rn_: u8, rm: u8) {
        self.put(0x1B00_7C00 | sf(w) | (rm as u32) << 16 | (rn_ as u32) << 5 | rd as u32, || format!("mul {}, {}, {}", rn(w, rd), rn(w, rn_), rn(w, rm)));
    }
    /// `sdiv rd, rn, rm` (truncating; division by zero gives 0).
    pub fn sdiv(&mut self, w: W, rd: u8, rn_: u8, rm: u8) {
        self.put(0x1AC0_0C00 | sf(w) | (rm as u32) << 16 | (rn_ as u32) << 5 | rd as u32, || format!("sdiv {}, {}, {}", rn(w, rd), rn(w, rn_), rn(w, rm)));
    }
    /// `msub rd, rn, rm, ra` (`ra - rn * rm`).
    pub fn msub(&mut self, w: W, rd: u8, rn_: u8, rm: u8, ra: u8) {
        self.put(0x1B00_8000 | sf(w) | (rm as u32) << 16 | (ra as u32) << 10 | (rn_ as u32) << 5 | rd as u32, || format!("msub {}, {}, {}, {}", rn(w, rd), rn(w, rn_), rn(w, rm), rn(w, ra)));
    }
    /// `mvn wd, wm`
    pub fn mvn_w(&mut self, rd: u8, rm: u8) {
        self.put(0x2A20_03E0 | (rm as u32) << 16 | rd as u32, || format!("mvn {}, {}", wn(rd), wn(rm)));
    }
    /// `csel rd, rn, rm, cc`
    pub fn csel(&mut self, w: W, rd: u8, rn_: u8, rm: u8, cc: u8) {
        self.put(0x1A80_0000 | sf(w) | (rm as u32) << 16 | (cc as u32) << 12 | (rn_ as u32) << 5 | rd as u32, || format!("csel {}, {}, {}, {}", rn(w, rd), rn(w, rn_), rn(w, rm), CC_NAMES[cc as usize]));
    }
    /// `cset rd, cc` (`csinc rd, xzr, xzr, !cc`).
    pub fn cset(&mut self, w: W, rd: u8, cc: u8) {
        self.put(0x1A9F_07E0 | sf(w) | (invert(cc) as u32) << 12 | rd as u32, || format!("cset {}, {}", rn(w, rd), CC_NAMES[cc as usize]));
    }
    /// `csinc rd, rn, rm, cc`
    pub fn csinc(&mut self, w: W, rd: u8, rn_: u8, rm: u8, cc: u8) {
        self.put(0x1A80_0400 | sf(w) | (rm as u32) << 16 | (cc as u32) << 12 | (rn_ as u32) << 5 | rd as u32, || format!("csinc {}, {}, {}, {}", rn(w, rd), rn(w, rn_), rn(w, rm), CC_NAMES[cc as usize]));
    }

    // ------------------------------------------------------------ memory

    fn ls_name(load: bool, sz: Sz) -> &'static str {
        match (load, sz) {
            (true, Sz::B) => "ldrb",
            (true, Sz::H) => "ldrh",
            (true, _) => "ldr",
            (false, Sz::B) => "strb",
            (false, Sz::H) => "strh",
            (false, _) => "str",
        }
    }
    fn ls_reg(sz: Sz, r: u8) -> String {
        match sz {
            Sz::X => xn(r),
            Sz::D => format!("d{r}"),
            _ => wn(r),
        }
    }

    /// Load (`load`) or store register `rt` of size `sz` at `[base + off]`
    /// (`base` 31 is `sp`). Offsets that fit neither the scaled unsigned
    /// nor the unscaled signed form go through the scratch register.
    pub fn ls(&mut self, load: bool, sz: Sz, rt: u8, base: u8, off: i32) {
        let (uimm, unscaled): (u32, u32) = match (sz, load) {
            (Sz::B, true) => (0x3940_0000, 0x3840_0000),
            (Sz::B, false) => (0x3900_0000, 0x3800_0000),
            (Sz::H, true) => (0x7940_0000, 0x7840_0000),
            (Sz::H, false) => (0x7900_0000, 0x7800_0000),
            (Sz::W, true) => (0xB940_0000, 0xB840_0000),
            (Sz::W, false) => (0xB900_0000, 0xB800_0000),
            (Sz::X, true) => (0xF940_0000, 0xF840_0000),
            (Sz::X, false) => (0xF900_0000, 0xF800_0000),
            (Sz::D, true) => (0xFD40_0000, 0xFC40_0000),
            (Sz::D, false) => (0xFD00_0000, 0xFC00_0000),
        };
        let s = sz.shift();
        let name = Self::ls_name(load, sz);
        if off >= 0 && off & ((1 << s) - 1) == 0 && (off >> s) < 4096 {
            let x = uimm | ((off >> s) as u32) << 10 | (base as u32) << 5 | rt as u32;
            self.put(x, || format!("{name} {}, [{}, #{off:#x}]", Self::ls_reg(sz, rt), xsp(base)));
        } else if (-256..256).contains(&off) {
            let x = unscaled | ((off as u32) & 0x1ff) << 12 | (base as u32) << 5 | rt as u32;
            let name = if load { name.replace("ldr", "ldur") } else { name.replace("str", "stur") };
            self.put(x, || format!("{name} {}, [{}, #{off}]", Self::ls_reg(sz, rt), xsp(base)));
        } else {
            debug_assert!(base != SCRATCH && !(load && rt == SCRATCH && false));
            self.mov_imm(SCRATCH, off as i64 as u64);
            self.ls_idx(load, sz, rt, base, SCRATCH, false);
        }
    }
    /// `ldr` of size `sz` at `[base + off]`.
    pub fn ldr(&mut self, sz: Sz, rt: u8, base: u8, off: i32) {
        self.ls(true, sz, rt, base, off);
    }
    /// `str` of size `sz` at `[base + off]`.
    pub fn str(&mut self, sz: Sz, rt: u8, base: u8, off: i32) {
        self.ls(false, sz, rt, base, off);
    }
    /// 64-bit load / store shorthands.
    pub fn ldx(&mut self, rt: u8, base: u8, off: i32) {
        self.ls(true, Sz::X, rt, base, off);
    }
    pub fn stx(&mut self, rt: u8, base: u8, off: i32) {
        self.ls(false, Sz::X, rt, base, off);
    }
    pub fn ldw(&mut self, rt: u8, base: u8, off: i32) {
        self.ls(true, Sz::W, rt, base, off);
    }
    pub fn stw(&mut self, rt: u8, base: u8, off: i32) {
        self.ls(false, Sz::W, rt, base, off);
    }
    pub fn ldb(&mut self, rt: u8, base: u8, off: i32) {
        self.ls(true, Sz::B, rt, base, off);
    }
    pub fn stb(&mut self, rt: u8, base: u8, off: i32) {
        self.ls(false, Sz::B, rt, base, off);
    }

    /// Load or store at `[base + index{, lsl #size}]` (`scaled`: the index
    /// counts elements of `sz`).
    pub fn ls_idx(&mut self, load: bool, sz: Sz, rt: u8, base: u8, index: u8, scaled: bool) {
        let opc: u32 = match (sz, load) {
            (Sz::B, true) => 0x3860_6800,
            (Sz::B, false) => 0x3820_6800,
            (Sz::H, true) => 0x7860_6800,
            (Sz::H, false) => 0x7820_6800,
            (Sz::W, true) => 0xB860_6800,
            (Sz::W, false) => 0xB820_6800,
            (Sz::X, true) => 0xF860_6800,
            (Sz::X, false) => 0xF820_6800,
            (Sz::D, true) => 0xFC60_6800,
            (Sz::D, false) => 0xFC20_6800,
        };
        let s = (scaled && sz != Sz::B) as u32;
        let x = opc | (index as u32) << 16 | s << 12 | (base as u32) << 5 | rt as u32;
        let name = Self::ls_name(load, sz);
        self.put(x, || {
            let sh = if s == 1 { format!(", lsl #{}", sz.shift()) } else { String::new() };
            format!("{name} {}, [{}, {}{sh}]", Self::ls_reg(sz, rt), xsp(base), xn(index))
        });
    }
    /// `ldrsw xt, [base, index, lsl #2]`
    pub fn ldrsw_idx(&mut self, rt: u8, base: u8, index: u8) {
        self.put(0xB8A0_7800 | (index as u32) << 16 | (base as u32) << 5 | rt as u32, || format!("ldrsw {}, [{}, {}, lsl #2]", xn(rt), xsp(base), xn(index)));
    }
    /// `stp xa, xb, [base, #off]!` (pre-index; `off` a multiple of 8).
    pub fn stp_pre(&mut self, a: u8, b: u8, base: u8, off: i32) {
        let imm = ((off / 8) as u32) & 0x7f;
        self.put(0xA980_0000 | imm << 15 | (b as u32) << 10 | (base as u32) << 5 | a as u32, || format!("stp {}, {}, [{}, #{off}]!", xn(a), xn(b), xsp(base)));
    }
    /// `stp xa, xb, [base, #off]`
    pub fn stp(&mut self, a: u8, b: u8, base: u8, off: i32) {
        let imm = ((off / 8) as u32) & 0x7f;
        self.put(0xA900_0000 | imm << 15 | (b as u32) << 10 | (base as u32) << 5 | a as u32, || format!("stp {}, {}, [{}, #{off}]", xn(a), xn(b), xsp(base)));
    }
    /// `ldp xa, xb, [base, #off]`
    pub fn ldp(&mut self, a: u8, b: u8, base: u8, off: i32) {
        let imm = ((off / 8) as u32) & 0x7f;
        self.put(0xA940_0000 | imm << 15 | (b as u32) << 10 | (base as u32) << 5 | a as u32, || format!("ldp {}, {}, [{}, #{off}]", xn(a), xn(b), xsp(base)));
    }
    /// `stp xa, xb, [base], #off` (post-index).
    pub fn stp_post(&mut self, a: u8, b: u8, base: u8, off: i32) {
        let imm = ((off / 8) as u32) & 0x7f;
        self.put(0xA880_0000 | imm << 15 | (b as u32) << 10 | (base as u32) << 5 | a as u32, || format!("stp {}, {}, [{}], #{off}", xn(a), xn(b), xsp(base)));
    }
    /// `ldp xa, xb, [base], #off` (post-index).
    pub fn ldp_post(&mut self, a: u8, b: u8, base: u8, off: i32) {
        let imm = ((off / 8) as u32) & 0x7f;
        self.put(0xA8C0_0000 | imm << 15 | (b as u32) << 10 | (base as u32) << 5 | a as u32, || format!("ldp {}, {}, [{}], #{off}", xn(a), xn(b), xsp(base)));
    }

    /// `stp da, db, [base, #off]` (doubles; `off` a multiple of 8).
    pub fn stp_d(&mut self, a: u8, b: u8, base: u8, off: i32) {
        let imm = ((off / 8) as u32) & 0x7f;
        self.put(0x6D00_0000 | imm << 15 | (b as u32) << 10 | (base as u32) << 5 | a as u32, || format!("stp d{a}, d{b}, [{}, #{off}]", xsp(base)));
    }
    /// `ldp da, db, [base, #off]`
    pub fn ldp_d(&mut self, a: u8, b: u8, base: u8, off: i32) {
        let imm = ((off / 8) as u32) & 0x7f;
        self.put(0x6D40_0000 | imm << 15 | (b as u32) << 10 | (base as u32) << 5 | a as u32, || format!("ldp d{a}, d{b}, [{}, #{off}]", xsp(base)));
    }

    // ------------------------------------------------------------ floating point

    /// `fmov dd, xn`
    pub fn fmov_dx(&mut self, dd: u8, xn_: u8) {
        self.put(0x9E67_0000 | (xn_ as u32) << 5 | dd as u32, || format!("fmov d{dd}, {}", xn(xn_)));
    }
    /// `fmov xd, dn`
    pub fn fmov_xd(&mut self, xd: u8, dn: u8) {
        self.put(0x9E66_0000 | (dn as u32) << 5 | xd as u32, || format!("fmov {}, d{dn}", xn(xd)));
    }
    /// `fmov dd, dn`
    pub fn fmov_dd(&mut self, dd: u8, dn: u8) {
        self.put(0x1E60_4000 | (dn as u32) << 5 | dd as u32, || format!("fmov d{dd}, d{dn}"));
    }
    /// `fmov dd, #1.0`
    pub fn fmov_one(&mut self, dd: u8) {
        self.put(0x1E6E_1000 | dd as u32, || format!("fmov d{dd}, #1.0"));
    }
    /// `fjcvtzs wd, dn`: ECMAScript ToInt32 (FEAT_JSCVT).
    pub fn fjcvtzs(&mut self, wd: u8, dn: u8) {
        self.put(0x1E7E_0000 | (dn as u32) << 5 | wd as u32, || format!("fjcvtzs {}, d{dn}", wn(wd)));
    }
    /// `fadd/fsub/fmul/fdiv dd, dn, dm`
    pub fn fop(&mut self, op: FOp, dd: u8, dn: u8, dm: u8) {
        let opc = match op {
            FOp::Mul => 0x0800,
            FOp::Div => 0x1800,
            FOp::Add => 0x2800,
            FOp::Sub => 0x3800,
        };
        self.put(0x1E60_0000 | opc | (dm as u32) << 16 | (dn as u32) << 5 | dd as u32, || format!("f{} d{dd}, d{dn}, d{dm}", format!("{op:?}").to_lowercase()));
    }
    /// `fneg dd, dn`
    pub fn fneg(&mut self, dd: u8, dn: u8) {
        self.put(0x1E61_4000 | (dn as u32) << 5 | dd as u32, || format!("fneg d{dd}, d{dn}"));
    }
    /// `fcmp dn, dm`: unordered sets C and V; equal Z and C; less N.
    pub fn fcmp(&mut self, dn: u8, dm: u8) {
        self.put(0x1E60_2000 | (dm as u32) << 16 | (dn as u32) << 5, || format!("fcmp d{dn}, d{dm}"));
    }
    /// `fcmp dn, #0.0`
    pub fn fcmp_zero(&mut self, dn: u8) {
        self.put(0x1E60_2008 | (dn as u32) << 5, || format!("fcmp d{dn}, #0.0"));
    }
    /// `fcvtzs xd, dn` (saturating; NaN gives 0).
    pub fn fcvtzs(&mut self, xd: u8, dn: u8) {
        self.put(0x9E78_0000 | (dn as u32) << 5 | xd as u32, || format!("fcvtzs {}, d{dn}", xn(xd)));
    }
    /// `fcvtzs wd, dn` (saturating; NaN gives 0).
    pub fn fcvtzs_w(&mut self, wd: u8, dn: u8) {
        self.put(0x1E78_0000 | (dn as u32) << 5 | wd as u32, || format!("fcvtzs {}, d{dn}", wn(wd)));
    }
    /// `fcvtnu wd, dn`: to nearest, ties to even (saturating; NaN gives 0).
    pub fn fcvtnu_w(&mut self, wd: u8, dn: u8) {
        self.put(0x1E61_0000 | (dn as u32) << 5 | wd as u32, || format!("fcvtnu {}, d{dn}", wn(wd)));
    }
    /// `fmov sd, wn`
    pub fn fmov_sw(&mut self, sd: u8, wn_: u8) {
        self.put(0x1E27_0000 | (wn_ as u32) << 5 | sd as u32, || format!("fmov s{sd}, {}", wn(wn_)));
    }
    /// `fmov wd, sn`
    pub fn fmov_ws(&mut self, wd: u8, sn: u8) {
        self.put(0x1E26_0000 | (sn as u32) << 5 | wd as u32, || format!("fmov {}, s{sn}", wn(wd)));
    }
    /// `fcvt dd, sn`
    pub fn fcvt_ds(&mut self, dd: u8, sn: u8) {
        self.put(0x1E22_C000 | (sn as u32) << 5 | dd as u32, || format!("fcvt d{dd}, s{sn}"));
    }
    /// `fcvt sd, dn`
    pub fn fcvt_sd(&mut self, sd: u8, dn: u8) {
        self.put(0x1E62_4000 | (dn as u32) << 5 | sd as u32, || format!("fcvt s{sd}, d{dn}"));
    }
    /// `scvtf dd, xn`
    pub fn scvtf(&mut self, dd: u8, xn_: u8) {
        self.put(0x9E62_0000 | (xn_ as u32) << 5 | dd as u32, || format!("scvtf d{dd}, {}", xn(xn_)));
    }
    /// `scvtf dd, wn`
    pub fn scvtf_w(&mut self, dd: u8, wn_: u8) {
        self.put(0x1E62_0000 | (wn_ as u32) << 5 | dd as u32, || format!("scvtf d{dd}, {}", wn(wn_)));
    }
    /// `ucvtf dd, wn`
    pub fn ucvtf_w(&mut self, dd: u8, wn_: u8) {
        self.put(0x1E63_0000 | (wn_ as u32) << 5 | dd as u32, || format!("ucvtf d{dd}, {}", wn(wn_)));
    }

    // ------------------------------------------------------------ control

    /// `b label`
    pub fn b(&mut self, l: Label) {
        let at = self.pos();
        self.fix(l, Fix::B26);
        self.word(0x1400_0000);
        self.note(at, || format!("b L{}", l.0));
    }
    /// `b.cc label` (with [`Asm::far`]: `b.!cc +8 ; b label`).
    pub fn b_cond(&mut self, cc: u8, l: Label) {
        let at = self.pos();
        if self.far {
            self.word(0x5400_0040 | invert(cc) as u32);
            self.fix(l, Fix::B26);
            self.word(0x1400_0000);
        } else {
            self.fix(l, Fix::B19);
            self.word(0x5400_0000 | cc as u32);
        }
        self.note(at, || format!("b.{} L{}", CC_NAMES[cc as usize], l.0));
    }
    /// `cbz` (`nz` false) / `cbnz` (`nz` true) on a 32- or 64-bit register.
    pub fn cbz(&mut self, w: W, nz: bool, rt: u8, l: Label) {
        let at = self.pos();
        let op = if w == W::X64 { 0xB400_0000 } else { 0x3400_0000 };
        if self.far {
            // the opposite test over an unconditional branch
            self.word(op | ((!nz) as u32) << 24 | 2 << 5 | rt as u32);
            self.fix(l, Fix::B26);
            self.word(0x1400_0000);
        } else {
            self.fix(l, Fix::B19);
            self.word(op | (nz as u32) << 24 | rt as u32);
        }
        self.note(at, || format!("{} {}, L{}", if nz { "cbnz" } else { "cbz" }, rn(w, rt), l.0));
    }
    /// `tbz` (`nz` false) / `tbnz` (`nz` true): test bit `bit` of `rt`.
    pub fn tbz(&mut self, nz: bool, rt: u8, bit: u8, l: Label) {
        let at = self.pos();
        let b = (bit as u32 >> 5) << 31 | (bit as u32 & 31) << 19;
        if self.far {
            self.word(0x3600_0000 | ((!nz) as u32) << 24 | b | 2 << 5 | rt as u32);
            self.fix(l, Fix::B26);
            self.word(0x1400_0000);
        } else {
            self.fix(l, Fix::B14);
            self.word(0x3600_0000 | (nz as u32) << 24 | b | rt as u32);
        }
        self.note(at, || format!("{} {}, #{bit}, L{}", if nz { "tbnz" } else { "tbz" }, xn(rt), l.0));
    }
    /// `adr xd, label` (±1 MiB).
    pub fn adr(&mut self, rd: u8, l: Label) {
        let at = self.pos();
        self.fix(l, Fix::Adr);
        self.word(0x1000_0000 | rd as u32);
        self.note(at, || format!("adr {}, L{}", xn(rd), l.0));
    }
    /// `br xn`
    pub fn br(&mut self, r: u8) {
        self.put(0xD61F_0000 | (r as u32) << 5, || format!("br {}", xn(r)));
    }
    /// `blr xn`
    pub fn blr(&mut self, r: u8) {
        self.put(0xD63F_0000 | (r as u32) << 5, || format!("blr {}", xn(r)));
    }
    /// Call an absolute address (through `x16`).
    pub fn call_abs(&mut self, f: usize, name: &str) {
        self.mov_imm(X16, f as u64);
        let at = self.pos();
        self.word(0xD63F_0000 | (X16 as u32) << 5);
        self.note(at, || format!("blr x16 ; {name}"));
    }
    pub fn ret(&mut self) {
        self.put(0xD65F_03C0, || "ret".into());
    }
    /// `brk #imm` (a trap: never reached).
    pub fn brk(&mut self, imm: u16) {
        self.put(0xD420_0000 | (imm as u32) << 5, || format!("brk #{imm:#x}"));
    }
    pub fn nop(&mut self) {
        self.put(0xD503_201F, || "nop".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(f: impl FnOnce(&mut Asm)) -> Vec<u32> {
        let mut a = Asm::new(true);
        f(&mut a);
        a.finish_labels().unwrap();
        a.buf.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    #[test]
    fn bitmask_immediates() {
        // Reference encodings (N:immr:imms) from the architecture manual.
        assert_eq!(bitmask_imm(0xffff_0000_0000_0000, W::X64), Some(0x1 << 12 | 16 << 6 | 15));
        assert_eq!(bitmask_imm(0x5555_5555_5555_5555, W::X64), Some(0x3c));
        assert_eq!(bitmask_imm(0xff, W::X64), Some(1 << 12 | 7));
        assert_eq!(bitmask_imm(0xff, W::W32), Some(7));
        assert_eq!(bitmask_imm(0x0000_ffff_ffff_ffff, W::X64), Some(1 << 12 | 47));
        assert_eq!(bitmask_imm(0, W::X64), None);
        assert_eq!(bitmask_imm(u64::MAX, W::X64), None);
        assert_eq!(bitmask_imm(0x1234, W::X64), None);
        assert_eq!(bitmask_imm(0x8000_0000_0000_0000, W::X64), Some(1 << 12 | 1 << 6));
    }

    // Expected words were produced by the system assembler (clang -c,
    // otool -tv) for the instruction in each comment.
    #[test]
    fn encodings() {
        assert_eq!(enc(|a| a.mov(X19, X0)), [0xaa0003f3]); // mov x19, x0
        assert_eq!(enc(|a| a.mov_w(X1, X2)), [0x2a0203e1]); // mov w1, w2
        // (These six from the architecture manual, by hand.)
        assert_eq!(enc(|a| a.stp_post(X21, X21, X9, 16)), [0xa8815535]); // stp x21, x21, [x9], #16
        assert_eq!(enc(|a| a.fcvtnu_w(X1, D0)), [0x1e610001]); // fcvtnu w1, d0
        assert_eq!(enc(|a| a.fmov_sw(D0, X1)), [0x1e270020]); // fmov s0, w1
        assert_eq!(enc(|a| a.fmov_ws(X1, D0)), [0x1e260001]); // fmov w1, s0
        assert_eq!(enc(|a| a.fcvt_ds(D0, D0)), [0x1e22c000]); // fcvt d0, s0
        assert_eq!(enc(|a| a.fcvt_sd(D0, D0)), [0x1e624000]); // fcvt s0, d0
        assert_eq!(enc(|a| a.mov_sp(FP, SP)), [0x910003fd]); // mov x29, sp
        assert_eq!(enc(|a| a.mov_imm(X21, 0xFFF9_0000_0000_0000)), [0xd2ffff35]); // movz x21, #0xfff9, lsl #48
        assert_eq!(enc(|a| a.mov_imm(X0, 0x1234_5678)), [0xd28acf00, 0xf2a24680]); // movz x0,#0x5678; movk x0,#0x1234,lsl #16
        assert_eq!(enc(|a| a.mov_imm(X1, u64::MAX)), [0x92800001]); // movn x1, #0
        assert_eq!(enc(|a| a.mov_imm(X2, 0xffff_ffff_ffff_fffe)), [0x92800022]); // movn x2, #1
        assert_eq!(enc(|a| a.mov_imm(X3, 0x7FF8_0000_0000_0000)), [0xd2efff03]); // movz x3, #0x7ff8, lsl #48
        assert_eq!(enc(|a| a.mov_imm32(X1, 5)), [0x528000a1]); // mov w1, #5
        assert_eq!(enc(|a| a.mov_imm32(X1, 0x12345)), [0x528468a1, 0x72a00021]); // movz w1,#0x2345; movk w1,#1,lsl #16
        assert_eq!(enc(|a| a.cmp(X0, X21)), [0xeb15001f]); // cmp x0, x21
        assert_eq!(enc(|a| a.cmp_w(X2, X3)), [0x6b03005f]); // cmp w2, w3
        assert_eq!(enc(|a| a.cmp_imm(X1, 2)), [0xf100083f]); // cmp x1, #2
        assert_eq!(enc(|a| a.cmp_imm(X1, -2)), [0xb100083f]); // cmn x1, #2
        assert_eq!(enc(|a| a.cmp_imm_w(X9, 0xFFF9)), [0xd29fff31, 0x6b11013f]); // mov x17,#0xfff9; cmp w9, w17
        assert_eq!(enc(|a| a.add_imm(X0, X1, 0x1000)), [0x91400420]); // add x0, x1, #1, lsl #12
        assert_eq!(enc(|a| a.sub_imm(SP, SP, 16)), [0xd10043ff]); // sub sp, sp, #16
        assert_eq!(enc(|a| a.alu(W::X64, Op::Add, X0, X1, X2, Shift::Lsl, 3)), [0x8b020c20]); // add x0, x1, x2, lsl #3
        assert_eq!(enc(|a| a.rrr(Op::Sub, X0, X1, X21)), [0xcb150020]); // sub x0, x1, x21
        assert_eq!(enc(|a| a.rrr(Op::Eor, X0, X0, X1)), [0xca010000]); // eor x0, x0, x1
        assert_eq!(enc(|a| a.alu(W::W32, Op::And, X0, X0, X1, Shift::Lsl, 0)), [0x0a010000]); // and w0, w0, w1
        assert_eq!(enc(|a| a.alu(W::W32, Op::Orr, X0, X0, X1, Shift::Lsl, 0)), [0x2a010000]); // orr w0, w0, w1
        assert_eq!(enc(|a| a.alu(W::X64, Op::Eor, X17, X0, X0, Shift::Asr, 63)), [0xca80fc11]); // eor x17, x0, x0, asr #63
        assert_eq!(enc(|a| a.tst(X1, X2)), [0xea02003f]); // tst x1, x2
        assert_eq!(enc(|a| a.logic_imm(W::X64, Op::And, X0, X1, 0x0000_ffff_ffff_ffff)), [0x9240bc20]); // and x0, x1, #0xffffffffffff
        assert_eq!(enc(|a| a.tst_imm(X1, 1)), [0xf240003f]); // tst x1, #1
        assert_eq!(enc(|a| a.lsl_imm(W::X64, X0, X1, 16)), [0xd370bc20]); // lsl x0, x1, #16
        assert_eq!(enc(|a| a.lsr_imm(W::X64, X0, X1, 48)), [0xd370fc20]); // lsr x0, x1, #48
        assert_eq!(enc(|a| a.asr_imm(W::X64, X0, X1, 63)), [0x937ffc20]); // asr x0, x1, #63
        assert_eq!(enc(|a| a.lsr_imm(W::X64, X0, X1, 32)), [0xd360fc20]); // lsr x0, x1, #32
        assert_eq!(enc(|a| a.ubfx(W::X64, X0, X1, 0, 48)), [0xd340bc20]); // ubfx x0, x1, #0, #48
        assert_eq!(enc(|a| a.shift_reg(W::W32, Shift::Lsl, X0, X0, X1)), [0x1ac12000]); // lsl w0, w0, w1
        assert_eq!(enc(|a| a.shift_reg(W::W32, Shift::Lsr, X0, X0, X1)), [0x1ac12400]); // lsr w0, w0, w1
        assert_eq!(enc(|a| a.shift_reg(W::W32, Shift::Asr, X0, X0, X1)), [0x1ac12800]); // asr w0, w0, w1
        assert_eq!(enc(|a| a.mul(W::X64, X0, X1, X2)), [0x9b027c20]); // mul x0, x1, x2
        assert_eq!(enc(|a| a.mvn_w(X0, X0)), [0x2a2003e0]); // mvn w0, w0
        assert_eq!(enc(|a| a.csel(W::X64, X0, X1, X2, EQ)), [0x9a820020]); // csel x0, x1, x2, eq
        assert_eq!(enc(|a| a.cset(W::W32, X0, NE)), [0x1a9f07e0]); // cset w0, ne
        assert_eq!(enc(|a| a.ldx(X0, X20, 8)), [0xf9400680]); // ldr x0, [x20, #8]
        assert_eq!(enc(|a| a.ldx(X0, X20, -16)), [0xf85f0280]); // ldur x0, [x20, #-16]
        assert_eq!(enc(|a| a.stx(X1, X20, 0x7ff8)), [0xf93ffe81]); // str x1, [x20, #0x7ff8]
        assert_eq!(enc(|a| a.ldx(X0, X20, 0x8000)), [0xd2900011, 0xf8716a80]); // mov x17,#0x8000; ldr x0,[x20,x17]
        assert_eq!(enc(|a| a.ldw(X0, X1, 4)), [0xb9400420]); // ldr w0, [x1, #4]
        assert_eq!(enc(|a| a.stw(X0, X1, 2)), [0xb8002020]); // stur w0, [x1, #2]
        assert_eq!(enc(|a| a.ldb(X0, X1, 0x41)), [0x39410420]); // ldrb w0, [x1, #0x41]
        assert_eq!(enc(|a| a.stb(XZR, X1, 0x10)), [0x3900403f]); // strb wzr, [x1, #0x10]
        assert_eq!(enc(|a| a.ldr(Sz::H, X0, X1, 0x20)), [0x79404020]); // ldrh w0, [x1, #0x20]
        assert_eq!(enc(|a| a.ldr(Sz::D, D0, X23, 16)), [0xfd400ae0]); // ldr d0, [x23, #16]
        assert_eq!(enc(|a| a.ls_idx(true, Sz::X, X0, X1, X2, true)), [0xf8627820]); // ldr x0, [x1, x2, lsl #3]
        assert_eq!(enc(|a| a.ls_idx(false, Sz::X, X0, X1, X2, false)), [0xf8226820]); // str x0, [x1, x2]
        assert_eq!(enc(|a| a.ls_idx(true, Sz::B, X0, X1, X2, false)), [0x38626820]); // ldrb w0, [x1, x2]
        assert_eq!(enc(|a| a.ldrsw_idx(X1, X0, X2)), [0xb8a27801]); // ldrsw x1, [x0, x2, lsl #2]
        assert_eq!(enc(|a| a.stp_pre(FP, LR, SP, -64)), [0xa9bc7bfd]); // stp x29, x30, [sp, #-64]!
        assert_eq!(enc(|a| a.stp(X19, X20, SP, 16)), [0xa90153f3]); // stp x19, x20, [sp, #16]
        assert_eq!(enc(|a| a.ldp(X19, X20, SP, 16)), [0xa94153f3]); // ldp x19, x20, [sp, #16]
        assert_eq!(enc(|a| a.ldp_post(FP, LR, SP, 64)), [0xa8c47bfd]); // ldp x29, x30, [sp], #64
        assert_eq!(enc(|a| a.fmov_dx(D0, X0)), [0x9e670000]); // fmov d0, x0
        assert_eq!(enc(|a| a.fmov_xd(X0, D1)), [0x9e660020]); // fmov x0, d1
        assert_eq!(enc(|a| a.fop(FOp::Add, D0, D0, D1)), [0x1e612800]); // fadd d0, d0, d1
        assert_eq!(enc(|a| a.fop(FOp::Sub, D0, D0, D1)), [0x1e613800]); // fsub d0, d0, d1
        assert_eq!(enc(|a| a.fop(FOp::Mul, D0, D0, D1)), [0x1e610800]); // fmul d0, d0, d1
        assert_eq!(enc(|a| a.fop(FOp::Div, D0, D0, D1)), [0x1e611800]); // fdiv d0, d0, d1
        assert_eq!(enc(|a| a.fcmp(D0, D1)), [0x1e612000]); // fcmp d0, d1
        assert_eq!(enc(|a| a.fcmp_zero(D0)), [0x1e602008]); // fcmp d0, #0.0
        assert_eq!(enc(|a| a.fcvtzs(X9, D0)), [0x9e780009]); // fcvtzs x9, d0
        assert_eq!(enc(|a| a.scvtf(D1, X9)), [0x9e620121]); // scvtf d1, x9
        assert_eq!(enc(|a| a.scvtf_w(D0, X0)), [0x1e620000]); // scvtf d0, w0
        assert_eq!(enc(|a| a.ucvtf_w(D0, X0)), [0x1e630000]); // ucvtf d0, w0
        assert_eq!(enc(|a| a.sdiv(W::W32, X2, X0, X1)), [0x1ac10c02]); // sdiv w2, w0, w1
        assert_eq!(enc(|a| a.msub(W::W32, X0, X2, X1, X0)), [0x1b018040]); // msub w0, w2, w1, w0
        assert_eq!(enc(|a| a.fmov_one(D2)), [0x1e6e1002]); // fmov d2, #1.0
        assert_eq!(enc(|a| a.fjcvtzs(X0, D0)), [0x1e7e0000]); // fjcvtzs w0, d0
        assert_eq!(enc(|a| a.stp_d(8, 9, SP, 64)), [0x6d0427e8]); // stp d8, d9, [sp, #64]
        assert_eq!(enc(|a| a.ldp_d(14, 15, SP, 112)), [0x6d473fee]); // ldp d14, d15, [sp, #112]
        assert_eq!(enc(|a| a.fmov_dd(8, D0)), [0x1e604008]); // fmov d8, d0
        assert_eq!(enc(|a| a.br(X16)), [0xd61f0200]); // br x16
        assert_eq!(enc(|a| a.blr(X16)), [0xd63f0200]); // blr x16
        assert_eq!(enc(|a| a.ret()), [0xd65f03c0]); // ret
        assert_eq!(enc(|a| a.brk(0)), [0xd4200000]); // brk #0
    }

    #[test]
    fn branches() {
        // b.ne +8 ; b -4 (to the first instruction)
        assert_eq!(
            enc(|a| {
                let (top, end) = (a.label(), a.label());
                a.bind(top);
                a.b_cond(NE, end);
                a.b(top);
                a.bind(end);
            }),
            [0x54000041, 0x17ffffff]
        );
        // cbz x0, +8 ; cbnz w1, +4 ; tbnz x2, #63, +0
        assert_eq!(
            enc(|a| {
                let (l1, l2, l3) = (a.label(), a.label(), a.label());
                a.cbz(W::X64, false, X0, l1);
                a.cbz(W::W32, true, X1, l2);
                a.bind(l1);
                a.bind(l2);
                a.bind(l3);
                a.tbz(true, X2, 63, l3);
            }),
            [0xb4000040, 0x35000021, 0xb7f80002]
        );
        // far: b.eq L becomes b.ne +8 ; b L
        assert_eq!(
            enc(|a| {
                a.far = true;
                let l = a.label();
                a.b_cond(EQ, l);
                a.bind(l);
            }),
            [0x54000041, 0x14000001]
        );
        // adr x0, +8
        assert_eq!(
            enc(|a| {
                let l = a.label();
                a.adr(X0, l);
                a.nop();
                a.bind(l);
            }),
            [0x10000040, 0xd503201f]
        );
    }

    #[test]
    fn out_of_range_conditional_branch_is_reported() {
        let mut a = Asm::new(false);
        let l = a.label();
        a.b_cond(EQ, l);
        a.buf.resize(a.buf.len() + (1 << 20) + 4, 0);
        a.bind(l);
        assert!(a.finish_labels().is_err());
        let mut a = Asm::new(false);
        a.far = true;
        let l = a.label();
        a.b_cond(EQ, l);
        a.buf.resize(a.buf.len() + (1 << 20) + 4, 0);
        a.bind(l);
        assert!(a.finish_labels().is_ok());
    }
}
