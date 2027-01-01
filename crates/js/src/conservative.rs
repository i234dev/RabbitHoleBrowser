//! What native code holds when a collection cycle starts.
//!
//! The roots of [`crate::Realm`] are exact: frames, the value stack, jobs,
//! handles. Rust code that runs in between (a built-in, a host function, an
//! instruction that calls script) also has object ids in its locals and in
//! saved registers. When a cycle starts with a script or a native running, the
//! words of the native stack that could be the id of an object in use are
//! roots of that cycle as well. So are the object values in the block of memory
//! that such a word points to (the arguments of a call, a list a built-in has
//! made), up to the size the engine's allocator serves ([`crate::alloc`]); longer
//! lists of arguments are roots for the length of the call.
//!
//! A word that only looks like an id keeps an object for one cycle more. A
//! cycle that starts with nothing running takes the exact roots alone.
//!
//! Only the start matters: a cycle keeps everything that was reachable then
//! and everything made later (see [`crate::heap::Heap`]).

use crate::heap::Heap;
use crate::value::{ObjectId, Value};

/// Whether the registers of this processor can be saved here.
const SUPPORTED: bool = cfg!(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri)));

/// Top of the running thread's stack, if its stack can be read.
pub(crate) fn stack_top() -> Option<usize> {
    if SUPPORTED { crate::stack::top() } else { None }
}

/// Room for the registers a call must preserve (pairs of xmm words included).
type Saved = [u64; 32];

/// The registers that a called function must preserve: a caller may have a
/// value in one of them. (The others are on the stack already, as this is
/// several calls away from any code that holds one.)
#[inline(always)]
fn save_registers(to: &mut Saved) {
    let p = to.as_mut_ptr();
    // SAFETY: stores within the array; no register or flag changes.
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    unsafe {
        std::arch::asm!(
            "mov [{p}], rbx", "mov [{p} + 8], rbp", "mov [{p} + 16], r12", "mov [{p} + 24], r13", "mov [{p} + 32], r14", "mov [{p} + 40], r15",
            p = in(reg) p, options(nostack, preserves_flags)
        );
        #[cfg(windows)]
        std::arch::asm!(
            "mov [{p} + 48], rdi", "mov [{p} + 56], rsi",
            "movups [{p} + 64], xmm6", "movups [{p} + 80], xmm7", "movups [{p} + 96], xmm8", "movups [{p} + 112], xmm9", "movups [{p} + 128], xmm10",
            "movups [{p} + 144], xmm11", "movups [{p} + 160], xmm12", "movups [{p} + 176], xmm13", "movups [{p} + 192], xmm14", "movups [{p} + 208], xmm15",
            p = in(reg) p, options(nostack, preserves_flags)
        );
    }
    // SAFETY: the same.
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    unsafe {
        std::arch::asm!(
            "stp x19, x20, [{p}]", "stp x21, x22, [{p}, #16]", "stp x23, x24, [{p}, #32]", "stp x25, x26, [{p}, #48]", "stp x27, x28, [{p}, #64]", "str x29, [{p}, #80]",
            "stp d8, d9, [{p}, #96]", "stp d10, d11, [{p}, #112]", "stp d12, d13, [{p}, #128]", "stp d14, d15, [{p}, #144]",
            p = in(reg) p, options(nostack, preserves_flags)
        );
    }
    #[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    let _ = p;
}

/// Add the objects in use that the stack of this thread, up to `top`, and the
/// saved registers name to `roots`; returns how many were added. The same one
/// may be added more than once.
#[inline(never)]
pub(crate) fn stack_roots(heap: &Heap, top: usize, roots: &mut Vec<ObjectId>) -> usize {
    let mut saved: Saved = [0; 32];
    save_registers(&mut saved);
    // (The array is in this function's frame, which the scan reads.)
    std::hint::black_box(&mut saved);
    let before = roots.len();
    scan(heap, top, roots);
    std::hint::black_box(&saved);
    roots.len() - before
}

/// Ids and blocks met lately, to look at most of the repeated ones once.
const RECENT: usize = 256;

#[inline(never)]
fn scan(heap: &Heap, top: usize, roots: &mut Vec<ObjectId>) {
    let mut recent = [u32::MAX; RECENT];
    let mut recent_blocks = [0u64; RECENT];
    let mut block = [0u64; crate::alloc::MAX_SMALL / 8];
    let slots = heap.len();
    let mut at = crate::stack::current_sp().next_multiple_of(8);
    while at + 8 <= top {
        // SAFETY: `at` is aligned and between this function's frame and the top of the running
        // thread's stack, which stays mapped; any bit pattern is a u64. The words belong to
        // callers, which do not run meanwhile; they are read, never written. (An address
        // sanitizer must leave this function out.)
        let word = unsafe { std::ptr::read_volatile(at as *const u64) };
        at += 8;
        // An id is 32 bits: alone in either half, or the low half of a tagged value.
        for id in [word as u32, (word >> 32) as u32] {
            if (id as usize) < slots && recent[id as usize % RECENT] != id && heap.in_use(ObjectId(id)) {
                recent[id as usize % RECENT] = id;
                roots.push(ObjectId(id));
            }
        }
        // (Blocks are 16 bytes or more; no user address has the top bits.)
        if word % 16 == 0 && word >> 48 == 0 && word > u32::MAX as u64 / 2 && recent_blocks[(word >> 4) as usize % RECENT] != word {
            recent_blocks[(word >> 4) as usize % RECENT] = word;
            let n = crate::alloc::copy_block(word as usize, &mut block);
            for id in block[..n].iter().filter_map(|&w| Value::object_in(w)) {
                if recent[id.0 as usize % RECENT] != id.0 && heap.in_use(id) {
                    recent[id.0 as usize % RECENT] = id.0;
                    roots.push(id);
                }
            }
        }
    }
}
