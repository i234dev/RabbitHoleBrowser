//! Classic BPF program generator for the seccomp filter.
//!
//! The filter is data driven: a list of [`Entry`] values (syscall number plus
//! a [`Rule`]) is turned into a linear chain of blocks. Every block starts
//! with `JEQ nr` and skips over its own body when the syscall number does not
//! match, so the accumulator still holds the syscall number for the next
//! block. A block that matches always ends in a `RET`; nothing flows out of
//! it. This module has no platform dependency so the generator and its
//! interpreter-based tests run on every host.

// Only the Linux backend uses the generator.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

/// One classic BPF instruction (same layout as `struct sock_filter`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Insn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

const LD_W_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
const JEQ_K: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
const JSET_K: u16 = 0x45; // BPF_JMP | BPF_JSET | BPF_K
const AND_K: u16 = 0x54; // BPF_ALU | BPF_AND | BPF_K
const RET_K: u16 = 0x06; // BPF_RET | BPF_K

/// `SECCOMP_RET_ALLOW`.
pub const RET_ALLOW: u32 = 0x7fff_0000;
/// `SECCOMP_RET_KILL_PROCESS`.
pub const RET_KILL_PROCESS: u32 = 0x8000_0000;
/// `SECCOMP_RET_ERRNO | errno`.
pub const fn ret_errno(errno: i32) -> u32 {
    0x0005_0000 | (errno as u32 & 0xffff)
}

/// Offsets inside `struct seccomp_data` (little endian targets only).
const OFF_NR: u32 = 0;
const OFF_ARCH: u32 = 4;
const fn off_arg_lo(i: u8) -> u32 {
    16 + 8 * i as u32
}
const fn off_arg_hi(i: u8) -> u32 {
    off_arg_lo(i) + 4
}

/// `AUDIT_ARCH_*` bit that marks x32 system calls on x86-64.
pub const X32_SYSCALL_BIT: u32 = 0x4000_0000;

/// A condition on one syscall argument. A rule with conditions allows the
/// call only when every condition holds.
#[derive(Clone, Debug)]
pub enum Cond {
    /// Low 32 bits of argument `i` equal one of the values.
    Eq32(u8, Vec<u32>),
    /// Low 32 bits of argument `i` have at least one of the mask bits set.
    AnyBits32(u8, u32),
    /// Low 32 bits of argument `i` do not have all of the mask bits set.
    NotAllBits32(u8, u32),
    /// All 64 bits of argument `i` are zero (a NULL pointer).
    Zero64(u8),
}

/// What the filter does for a syscall number.
#[derive(Clone, Debug)]
pub enum Rule {
    /// Always allowed.
    Allow,
    /// Always fails with this errno.
    Errno(i32),
    /// Allowed when all conditions hold, `EPERM` otherwise.
    When(Vec<Cond>),
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub nr: u32,
    pub rule: Rule,
}

fn insn(code: u16, jt: u8, jf: u8, k: u32) -> Insn {
    Insn { code, jt, jf, k }
}

fn jump(from: usize, to: usize) -> Result<u8, String> {
    u8::try_from(to - (from + 1)).map_err(|_| "seccomp block too large for a u8 jump".to_string())
}

/// Emit one conditional block. Failures jump to the trailing `EPERM`.
fn when_block(conds: &[Cond]) -> Result<Vec<Insn>, String> {
    let mut blk: Vec<Insn> = Vec::new();
    // (instruction index, true = jt / false = jf) patched to the deny `RET`.
    let mut fails: Vec<(usize, bool)> = Vec::new();
    for c in conds {
        match c {
            Cond::Eq32(i, vals) => {
                if vals.is_empty() {
                    return Err("Eq32 without values".into());
                }
                blk.push(insn(LD_W_ABS, 0, 0, off_arg_lo(*i)));
                let n = vals.len();
                for (j, v) in vals.iter().enumerate() {
                    if j + 1 == n {
                        fails.push((blk.len(), false));
                        blk.push(insn(JEQ_K, 0, 0, *v));
                    } else {
                        // Equal: skip the remaining comparisons.
                        blk.push(insn(JEQ_K, (n - 1 - j) as u8, 0, *v));
                    }
                }
            }
            Cond::AnyBits32(i, mask) => {
                blk.push(insn(LD_W_ABS, 0, 0, off_arg_lo(*i)));
                fails.push((blk.len(), false));
                blk.push(insn(JSET_K, 0, 0, *mask));
            }
            Cond::NotAllBits32(i, mask) => {
                blk.push(insn(LD_W_ABS, 0, 0, off_arg_lo(*i)));
                blk.push(insn(AND_K, 0, 0, *mask));
                fails.push((blk.len(), true));
                blk.push(insn(JEQ_K, 0, 0, *mask));
            }
            Cond::Zero64(i) => {
                blk.push(insn(LD_W_ABS, 0, 0, off_arg_lo(*i)));
                fails.push((blk.len(), false));
                blk.push(insn(JEQ_K, 0, 0, 0));
                blk.push(insn(LD_W_ABS, 0, 0, off_arg_hi(*i)));
                fails.push((blk.len(), false));
                blk.push(insn(JEQ_K, 0, 0, 0));
            }
        }
    }
    blk.push(insn(RET_K, 0, 0, RET_ALLOW));
    let deny = blk.len();
    blk.push(insn(RET_K, 0, 0, ret_errno(1)));
    for (idx, is_jt) in fails {
        let off = jump(idx, deny)?;
        if is_jt {
            blk[idx].jt = off;
        } else {
            blk[idx].jf = off;
        }
    }
    Ok(blk)
}

/// Build the whole program: architecture check, optional x32 rejection, the
/// entries in order, then the default action.
pub fn build(
    audit_arch: u32,
    reject_x32: bool,
    entries: &[Entry],
    default: u32,
) -> Result<Vec<Insn>, String> {
    let mut p: Vec<Insn> = Vec::new();
    // Wrong architecture (e.g. a 32-bit compat call): kill.
    p.push(insn(LD_W_ABS, 0, 0, OFF_ARCH));
    p.push(insn(JEQ_K, 1, 0, audit_arch));
    p.push(insn(RET_K, 0, 0, RET_KILL_PROCESS));
    p.push(insn(LD_W_ABS, 0, 0, OFF_NR));
    if reject_x32 {
        // Bit 30 set means an x32 syscall: kill.
        p.push(insn(JSET_K, 0, 1, X32_SYSCALL_BIT));
        p.push(insn(RET_K, 0, 0, RET_KILL_PROCESS));
    }
    for e in entries {
        let body = match &e.rule {
            Rule::Allow => vec![insn(RET_K, 0, 0, RET_ALLOW)],
            Rule::Errno(n) => vec![insn(RET_K, 0, 0, ret_errno(*n))],
            Rule::When(conds) => when_block(conds)?,
        };
        let skip = u8::try_from(body.len()).map_err(|_| "seccomp block too large".to_string())?;
        p.push(insn(JEQ_K, 0, skip, e.nr));
        p.extend(body);
    }
    p.push(insn(RET_K, 0, 0, default));
    if p.len() >= 4096 {
        return Err("seccomp program longer than BPF_MAXINSNS".into());
    }
    Ok(p)
}

/// Minimal classic BPF interpreter over a fake `seccomp_data`, for tests.
#[cfg(test)]
pub fn run(prog: &[Insn], arch: u32, nr: u32, args: [u64; 6]) -> u32 {
    let mut a: u32 = 0;
    let mut pc = 0usize;
    loop {
        let i = prog[pc];
        pc += 1;
        match i.code {
            LD_W_ABS => {
                a = match i.k {
                    OFF_NR => nr,
                    OFF_ARCH => arch,
                    k if (16..64).contains(&k) && k % 4 == 0 => {
                        let arg = args[((k - 16) / 8) as usize];
                        if (k - 16) % 8 == 0 {
                            arg as u32
                        } else {
                            (arg >> 32) as u32
                        }
                    }
                    k => panic!("bad load offset {k}"),
                }
            }
            AND_K => a &= i.k,
            JEQ_K => pc += if a == i.k { i.jt } else { i.jf } as usize,
            JSET_K => pc += if a & i.k != 0 { i.jt } else { i.jf } as usize,
            RET_K => return i.k,
            c => panic!("bad opcode {c:#x}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCH: u32 = 0xC000_003E;
    const NO_ARGS: [u64; 6] = [0; 6];

    fn sample() -> Vec<Insn> {
        let entries = vec![
            Entry { nr: 1, rule: Rule::Allow },
            Entry { nr: 2, rule: Rule::Errno(38) },
            Entry { nr: 3, rule: Rule::When(vec![Cond::NotAllBits32(2, 6)]) },
            Entry { nr: 4, rule: Rule::When(vec![Cond::AnyBits32(0, 0x10000)]) },
            Entry { nr: 5, rule: Rule::When(vec![Cond::Eq32(0, vec![7, 9, 11])]) },
            Entry { nr: 6, rule: Rule::When(vec![Cond::Eq32(0, vec![0]), Cond::Zero64(2)]) },
        ];
        build(ARCH, true, &entries, ret_errno(1)).unwrap()
    }

    #[test]
    fn plain_rules() {
        let p = sample();
        assert_eq!(run(&p, ARCH, 1, NO_ARGS), RET_ALLOW);
        assert_eq!(run(&p, ARCH, 2, NO_ARGS), ret_errno(38));
        assert_eq!(run(&p, ARCH, 99, NO_ARGS), ret_errno(1));
    }

    #[test]
    fn arch_and_x32() {
        let p = sample();
        assert_eq!(run(&p, 0x4000_0003, 1, NO_ARGS), RET_KILL_PROCESS);
        assert_eq!(run(&p, ARCH, 1 | X32_SYSCALL_BIT, NO_ARGS), RET_KILL_PROCESS);
    }

    #[test]
    fn write_exec_check() {
        let p = sample();
        let call = |prot: u64| run(&p, ARCH, 3, [0, 0, prot, 0, 0, 0]);
        assert_eq!(call(0), RET_ALLOW);
        assert_eq!(call(1 | 2), RET_ALLOW);
        assert_eq!(call(1 | 4), RET_ALLOW);
        assert_eq!(call(2 | 4), ret_errno(1));
        assert_eq!(call(7), ret_errno(1));
        // A high bit in the upper half does not matter.
        assert_eq!(call((1 << 40) | 3), RET_ALLOW);
    }

    #[test]
    fn flag_and_value_checks() {
        let p = sample();
        let arg0 = |nr: u32, v: u64| run(&p, ARCH, nr, [v, 0, 0, 0, 0, 0]);
        assert_eq!(arg0(4, 0x10000 | 0x100), RET_ALLOW);
        assert_eq!(arg0(4, 0x100), ret_errno(1));
        assert_eq!(arg0(5, 7), RET_ALLOW);
        assert_eq!(arg0(5, 9), RET_ALLOW);
        assert_eq!(arg0(5, 11), RET_ALLOW);
        assert_eq!(arg0(5, 8), ret_errno(1));
        assert_eq!(arg0(5, 12), ret_errno(1));
    }

    #[test]
    fn multiple_conditions_and_64_bit_zero() {
        let p = sample();
        assert_eq!(run(&p, ARCH, 6, NO_ARGS), RET_ALLOW);
        assert_eq!(run(&p, ARCH, 6, [1, 0, 0, 0, 0, 0]), ret_errno(1));
        assert_eq!(run(&p, ARCH, 6, [0, 0, 8, 0, 0, 0]), ret_errno(1));
        assert_eq!(run(&p, ARCH, 6, [0, 0, 1 << 32, 0, 0, 0]), ret_errno(1));
    }

    #[test]
    fn rejects_oversized_blocks_and_programs() {
        assert!(build(ARCH, false, &[Entry { nr: 1, rule: Rule::When(vec![Cond::Eq32(0, vec![])]) }], 0).is_err());
        let many: Vec<Entry> = (0..5000).map(|nr| Entry { nr, rule: Rule::Allow }).collect();
        assert!(build(ARCH, false, &many, 0).is_err());
        let wide = Entry { nr: 1, rule: Rule::When(vec![Cond::Eq32(0, (0..300).collect())]) };
        assert!(build(ARCH, false, &[wide], 0).is_err());
    }
}
