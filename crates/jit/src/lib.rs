//! Shared infrastructure of RabbitHole's baseline (template) compilers:
//!
//! * [`ExecMem`]: executable memory with W^X — mapped read-write, filled,
//!   then switched to read-execute; never writable and executable at once.
//!   Freed on drop.
//! * [`x64::Asm`]: a small x86-64 assembler (the instructions templates
//!   need, labels with rel32 fixups, and an optional listing with offsets
//!   and mnemonics for debug dumps; there is no disassembler here).
//! * [`aarch64::Asm`]: the same for AArch64 (A64 encodings, labels with
//!   branch fixups, listings).
//!
//! Each engine owns its templates, helpers and calling convention
//! (see docs/jit-design.md).
//!
//! The baseline compilers load source literal payloads from data allocations
//! that have no execute permission. This is code/data separation with
//! direct loads, distinct from randomized constant blinding. Native images
//! can still contain template constants, runtime addresses, and bounded
//! instruction operands such as stack displacements.

pub mod aarch64;
pub mod x64;

use std::sync::atomic::{AtomicUsize, Ordering};

/// Page-rounded bytes in a single JIT image. Bound even an individual
/// WebAssembly function to the size of one JS thread's entire code budget.
pub const MAX_MAPPING_BYTES: usize = 48 << 20;

// Shared by all JS and Wasm compilers, including trampolines, writable
// allocations in progress and mappings still awaiting unwind retirement.
// Allow four full JS thread budgets. This counts pages, not RSS or Windows
// virtual address granularity.
const MAX_PROCESS_BYTES: usize = 4 * MAX_MAPPING_BYTES;
static PROCESS_BUDGET: Budget = Budget::new(MAX_PROCESS_BYTES);

struct Budget {
    used: AtomicUsize,
    limit: usize,
}

impl Budget {
    const fn new(limit: usize) -> Self {
        Self { used: AtomicUsize::new(0), limit }
    }

    fn reserve(&self, bytes: usize) -> bool {
        // This atomic bounds the total only. It never publishes code.
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let Some(next) = used.checked_add(bytes).filter(|&n| n <= self.limit) else { return false };
            match self.used.compare_exchange_weak(used, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(actual) => used = actual,
            }
        }
    }

    fn release(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// A mapping of native code, executable and not writable. Unmapped on drop.
pub struct ExecMem {
    ptr: *mut u8,
    len: usize,
    mapped_len: usize,
    budget: &'static Budget,
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    // Lifecycle accounting also covers unwinding from the patch callback.
    static LIVE_MAPPED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// The deliberate RWX detector fixture must not race the whole-process check.
#[cfg(all(test, windows))]
static RWX_FIXTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl std::fmt::Debug for ExecMem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ExecMem({:p}, {} bytes)", self.ptr, self.len)
    }
}

impl ExecMem {
    /// Map `code`, apply `patch` to the writable copy (e.g. absolute
    /// addresses that depend on where it landed), then make it
    /// read-execute. Empty images, budget exhaustion and OS failures all
    /// return `None` so the engine can continue with the interpreter.
    pub fn new(code: &[u8], patch: impl FnOnce(*mut u8, &mut [u8])) -> Option<ExecMem> {
        Self::new_in(&PROCESS_BUDGET, code, patch)
    }

    fn new_in(budget: &'static Budget, code: &[u8], patch: impl FnOnce(*mut u8, &mut [u8])) -> Option<ExecMem> {
        let len = code.len();
        let mapped_len = Self::image_size(len)?;
        if !budget.reserve(mapped_len) {
            return None;
        }
        // SAFETY: a fresh private mapping of `len` bytes, written while
        // read-write and switched to read-execute before any use.
        unsafe {
            let Some(p) = sys::alloc(mapped_len) else {
                budget.release(mapped_len);
                return None;
            };
            // Install the owner before invoking caller code: a panicking
            // patch must release the still-writable mapping as well.
            let mem = ExecMem { ptr: p, len, mapped_len, budget };
            #[cfg(test)]
            LIVE_MAPPED_BYTES.with(|n| n.set(n.get() + mapped_len));
            #[cfg(windows)]
            if !sys::writable(p, mapped_len) {
                return None;
            }
            // Apple silicon: JIT mappings are writable by this thread only
            // between begin_write and protect (the guard restores execute
            // mode if the patch panics).
            let _write = sys::begin_write();
            std::ptr::copy_nonoverlapping(code.as_ptr(), p, code.len());
            patch(p, std::slice::from_raw_parts_mut(p, code.len()));
            if !sys::protect(p, mapped_len) {
                return None;
            }
            Some(mem)
        }
    }

    pub fn ptr(&self) -> *const u8 {
        self.ptr
    }

    /// Bytes requested (the mapping is rounded up to whole pages).
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Page-rounded mapping bytes (committed pages on Windows). This is
    /// neither physical RSS nor Windows virtual-address reservation size.
    pub fn mapped_len(&self) -> usize {
        self.mapped_len
    }

    /// Mapping bytes required for code of this length, before allocating.
    /// Uses the host's protection/commitment page size, not its address
    /// allocation granularity. A zero-length estimate returns one page,
    /// though an empty image cannot be published by `new`.
    pub fn mapped_len_for(code_len: usize) -> Option<usize> {
        static PAGE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        let page = (*PAGE.get_or_init(sys::page_size))?;
        code_len.max(1).checked_add(page - 1)?.checked_div(page)?.checked_mul(page)
    }

    fn image_size(len: usize) -> Option<usize> {
        Self::mapped_len_for(len).filter(|&bytes| len != 0 && bytes <= MAX_MAPPING_BYTES)
    }

    pub fn contains(&self, addr: usize) -> bool {
        addr >= self.ptr as usize && addr < self.ptr as usize + self.len
    }
}

impl Drop for ExecMem {
    fn drop(&mut self) {
        // SAFETY: allocated by `sys::alloc` with this length.
        if unsafe { sys::free(self.ptr, self.mapped_len) } {
            self.budget.release(self.mapped_len);
            #[cfg(test)]
            let _ = LIVE_MAPPED_BYTES.try_with(|n| n.set(n.get() - self.mapped_len));
        }
        // A failed OS release remains charged for the life of this process.
    }
}

/// Is native code generation possible on this target (x86-64 Linux,
/// macOS without hardened runtime, Windows; AArch64 macOS and Linux)?
pub const fn supported() -> bool {
    memory_supported()
}

/// Can [`ExecMem`] map code on this target (independently of whether an
/// engine has a code generator for it)?
pub const fn memory_supported() -> bool {
    cfg!(any(all(target_arch = "x86_64", any(unix, windows)), all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux", target_os = "android"))))
}

/// Linux/Windows: does the process have any writable and executable mapping?
/// An instantaneous observation, not a lock on protection changes by other
/// threads. Query failure or unsupported platforms return `None`.
pub fn has_rwx_mapping() -> Option<bool> {
    #[cfg(windows)]
    { sys::has_rwx_mapping() }
    #[cfg(not(windows))]
    {
        if !cfg!(target_os = "linux") { return None; }
        let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
        Some(maps.lines().any(|l| l.split_whitespace().nth(1).map(|p| p.starts_with("rwx")).unwrap_or(false)))
    }
}

/// Windows: whether any committed page in this byte range has execute
/// permission. Empty ranges, overflow and query failures return `None`.
/// The query observes permissions without reading from the supplied address.
#[cfg(windows)]
pub fn range_has_executable_pages(addr: usize, len: usize) -> Option<bool> {
    sys::range_has_executable_pages(addr, addr.checked_add(len)?)
}

#[cfg(unix)]
mod sys {
    extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
        fn munmap(addr: *mut u8, len: usize) -> i32;
        fn getpagesize() -> i32;
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    extern "C" {
        fn pthread_jit_write_protect_np(enabled: i32);
        fn sys_icache_invalidate(start: *mut u8, len: usize);
    }
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const PROT_EXEC: i32 = 4;
    const MAP_PRIVATE: i32 = 2;
    #[cfg(target_os = "macos")]
    const MAP_ANON: i32 = 0x1000;
    #[cfg(not(target_os = "macos"))]
    const MAP_ANON: i32 = 0x20;
    pub fn page_size() -> Option<usize> {
        // SAFETY: getpagesize takes no arguments and returns process-wide
        // memory-management configuration.
        usize::try_from(unsafe { getpagesize() }).ok().filter(|n| *n != 0)
    }

    /// Apple silicon: code goes in `MAP_JIT` mappings, which each thread
    /// sees either writable or executable (`pthread_jit_write_protect_np`),
    /// never both; no protection change is needed.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub unsafe fn alloc(len: usize) -> Option<*mut u8> {
        const MAP_JIT: i32 = 0x800;
        let p = mmap(std::ptr::null_mut(), len, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANON | MAP_JIT, -1, 0);
        if p.is_null() || p as isize == -1 {
            return None;
        }
        Some(p)
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    pub unsafe fn alloc(len: usize) -> Option<*mut u8> {
        let p = mmap(std::ptr::null_mut(), len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        if p.is_null() || p as isize == -1 {
            return None;
        }
        Some(p)
    }

    /// While alive, this thread may write its JIT mappings (Apple silicon;
    /// elsewhere fresh mappings are simply read-write until `protect`).
    pub struct WriteWindow(());
    pub unsafe fn begin_write() -> WriteWindow {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        pthread_jit_write_protect_np(0);
        WriteWindow(())
    }
    impl Drop for WriteWindow {
        fn drop(&mut self) {
            // SAFETY: switches this thread's view of JIT mappings back to
            // executable (idempotent).
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            unsafe {
                pthread_jit_write_protect_np(1)
            };
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub unsafe fn protect(p: *mut u8, len: usize) -> bool {
        pthread_jit_write_protect_np(1);
        sys_icache_invalidate(p, len);
        true
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    pub unsafe fn protect(p: *mut u8, len: usize) -> bool {
        if mprotect(p, len, PROT_READ | PROT_EXEC) != 0 {
            return false;
        }
        #[cfg(target_arch = "aarch64")]
        flush_icache(p, len);
        true
    }

    /// Make freshly written code visible to instruction fetch on every
    /// core (clean data cache lines to the point of unification, then
    /// invalidate the instruction cache lines), like `__clear_cache`.
    #[cfg(all(target_arch = "aarch64", not(target_os = "macos")))]
    unsafe fn flush_icache(p: *const u8, len: usize) {
        use std::arch::asm;
        let ctr: u64;
        asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
        let dline = 4usize << ((ctr >> 16) & 15);
        let iline = 4usize << (ctr & 15);
        let (start, end) = (p as usize, p as usize + len);
        let mut a = start & !(dline - 1);
        while a < end {
            asm!("dc cvau, {}", in(reg) a, options(nostack, preserves_flags));
            a += dline;
        }
        asm!("dsb ish", options(nostack, preserves_flags));
        let mut a = start & !(iline - 1);
        while a < end {
            asm!("ic ivau, {}", in(reg) a, options(nostack, preserves_flags));
            a += iline;
        }
        asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }

    pub unsafe fn free(p: *mut u8, len: usize) -> bool {
        munmap(p, len) == 0
    }
}

#[cfg(windows)]
mod sys {
    #[repr(C)]
    struct SystemInfo {
        processor_architecture: u32,
        page_size: u32,
        minimum_address: *mut u8,
        maximum_address: *mut u8,
        active_processor_mask: usize,
        processor_count: u32,
        processor_type: u32,
        allocation_granularity: u32,
        processor_level: u16,
        processor_revision: u16,
    }
    // Native SDK layout: PartitionId is present on 64-bit Windows, not x86.
    // https://learn.microsoft.com/windows/win32/api/winnt/ns-winnt-memory_basic_information
    #[repr(C)]
    struct MemoryBasicInformation {
        base_address: *mut u8,
        allocation_base: *mut u8,
        allocation_protect: u32,
        #[cfg(target_pointer_width = "64")]
        partition_id: u16,
        region_size: usize,
        state: u32,
        protect: u32,
        kind: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemInfo(info: *mut SystemInfo);
        fn VirtualAlloc(addr: *mut u8, size: usize, ty: u32, protect: u32) -> *mut u8;
        fn VirtualProtect(addr: *mut u8, size: usize, protect: u32, old: *mut u32) -> i32;
        fn VirtualFree(addr: *mut u8, size: usize, ty: u32) -> i32;
        fn VirtualQuery(addr: *const u8, info: *mut MemoryBasicInformation, size: usize) -> usize;
        fn FlushInstructionCache(process: isize, addr: *const u8, size: usize) -> i32;
        fn GetCurrentProcess() -> isize;
    }
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE: u32 = 0x10;
    const PAGE_EXECUTE_READ: u32 = 0x20;
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;
    const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
    #[cfg(test)]
    rabbithole_tls::thread_local! {
        static FAIL_NEXT_FLUSH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static FAIL_QUERY_AT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    }
    fn query(addr: usize) -> Option<MemoryBasicInformation> {
        query_with(addr, |p, info, size| unsafe { VirtualQuery(p, info, size) })
    }
    fn query_with(addr: usize, call: impl FnOnce(*const u8, *mut MemoryBasicInformation, usize) -> usize) -> Option<MemoryBasicInformation> {
        let mut info = std::mem::MaybeUninit::<MemoryBasicInformation>::zeroed();
        let size = std::mem::size_of::<MemoryBasicInformation>();
        // VirtualQuery inspects this address; Rust never dereferences it.
        let written = call(addr as *const u8, info.as_mut_ptr(), size);
        if written != size { return None; }
        Some(unsafe { info.assume_init() })
    }
    fn scan_regions(
        mut cursor: usize, end: usize,
        mut query_region: impl FnMut(usize) -> Option<MemoryBasicInformation>,
        mut matches: impl FnMut(&MemoryBasicInformation) -> bool,
    ) -> Option<bool> {
        if cursor >= end { return None; }
        while cursor < end {
            let info = query_region(cursor)?;
            let base = info.base_address as usize;
            let next = base.checked_add(info.region_size)?;
            if base > cursor || next <= cursor { return None; }
            if matches(&info) { return Some(true); }
            cursor = next;
        }
        Some(false)
    }
    pub fn has_rwx_mapping() -> Option<bool> {
        let mut info = std::mem::MaybeUninit::<SystemInfo>::zeroed();
        unsafe { GetSystemInfo(info.as_mut_ptr()); }
        let info = unsafe { info.assume_init() };
        let end = (info.maximum_address as usize).checked_add(1)?;
        scan_regions(info.minimum_address as usize, end, query, |region| {
            // Protect is undefined for free/reserved regions. AllocationProtect
            // describes the initial state, not the permissions in force now.
            region.state == MEM_COMMIT && matches!(region.protect & 0xff,
                PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
        })
    }
    pub fn range_has_executable_pages(start: usize, end: usize) -> Option<bool> {
        scan_regions(start, end, query, |region| {
            region.state == MEM_COMMIT && matches!(region.protect & 0xff,
                PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
        })
    }
    // Each image has its own VirtualAlloc reservation. A short region
    // indicates a split in protections or commitment within the mapping.
    fn range_is(p: *const u8, len: usize, protection: u32) -> Option<bool> {
        const MEM_PRIVATE: u32 = 0x20000;
        #[cfg(test)]
        if FAIL_QUERY_AT.with(|n| n.replace(n.get().saturating_sub(1)) == 1) { return None; }
        let info = query(p as usize)?;
        Some(info.base_address.cast_const() == p
            && info.allocation_base.cast_const() == p
            && info.kind == MEM_PRIVATE
            && info.state == MEM_COMMIT
            && info.region_size == len
            && info.protect == protection)
    }
    pub fn writable(p: *const u8, len: usize) -> bool {
        range_is(p, len, PAGE_READWRITE) == Some(true)
    }
    pub fn page_size() -> Option<usize> {
        let mut info = std::mem::MaybeUninit::<SystemInfo>::zeroed();
        // SAFETY: the repr(C) layout matches SYSTEM_INFO and the API
        // initializes the provided writable structure before returning.
        let size = unsafe {
            GetSystemInfo(info.as_mut_ptr());
            info.assume_init().page_size as usize
        };
        (size != 0).then_some(size)
    }
    pub unsafe fn alloc(len: usize) -> Option<*mut u8> {
        let p = VirtualAlloc(std::ptr::null_mut(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if p.is_null() {
            None
        } else {
            Some(p)
        }
    }
    pub unsafe fn protect(p: *mut u8, len: usize) -> bool {
        let mut old = 0;
        // Recheck the whole mapping after patching. VirtualProtect reports
        // only the previous protection on the first page.
        if !writable(p, len) || VirtualProtect(p, len, PAGE_EXECUTE_READ, &mut old) == 0 || old != PAGE_READWRITE {
            return false;
        }
        // Cache coherency is part of sealing generated code. A failed flush
        // rejects the block; ExecMem's existing owner releases its RX mapping.
        #[cfg(test)]
        if FAIL_NEXT_FLUSH.with(|fail| fail.replace(false)) { return false; }
        FlushInstructionCache(GetCurrentProcess(), p, len) != 0 && range_is(p, len, PAGE_EXECUTE_READ) == Some(true)
    }
    pub unsafe fn free(p: *mut u8, _len: usize) -> bool {
        VirtualFree(p, 0, MEM_RELEASE) != 0
    }
    pub unsafe fn begin_write() {}

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::{ExecMem, LIVE_MAPPED_BYTES};

        #[test]
        fn native_memory_information_layout_matches_sdk() {
            #[cfg(target_pointer_width = "64")]
            {
                assert_eq!(std::mem::size_of::<MemoryBasicInformation>(), 48);
                assert_eq!(std::mem::offset_of!(MemoryBasicInformation, region_size), 24);
            }
            #[cfg(target_pointer_width = "32")]
            {
                assert_eq!(std::mem::size_of::<MemoryBasicInformation>(), 28);
                assert_eq!(std::mem::offset_of!(MemoryBasicInformation, region_size), 12);
            }
        }

        #[test]
        fn virtual_query_observes_rw_then_rx_over_all_code_pages() {
            let page = page_size().unwrap();
            let data = vec![7u8; page + 1];
            assert_eq!(crate::range_has_executable_pages(data.as_ptr() as usize, data.len()), Some(false));
            let mem = ExecMem::new(&vec![0xC3; page + 1], |p, bytes| {
                assert_eq!(bytes.len(), page + 1);
                assert_eq!(range_is(p, page * 2, PAGE_READWRITE), Some(true));
                assert_eq!(range_is(p, page * 2, PAGE_EXECUTE_READ), Some(false));
                assert_eq!(crate::range_has_executable_pages(p as usize, page * 2), Some(false));
            }).expect("seal actual mapping and flush instruction cache");
            assert_eq!(range_is(mem.ptr(), mem.mapped_len(), PAGE_EXECUTE_READ), Some(true));
            assert_eq!(range_is(mem.ptr(), mem.mapped_len(), PAGE_READWRITE), Some(false));
            assert_eq!(crate::range_has_executable_pages(mem.ptr() as usize, mem.mapped_len()), Some(true));
            eprintln!("windows-wx mapped_bytes={} patch=RW sealed=RX verified_with=VirtualQuery", mem.mapped_len());
        }

        #[test]
        fn virtual_query_detects_a_writable_executable_fixture() {
            let _fixture = crate::RWX_FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let page = page_size().unwrap();
            let mem = ExecMem::new(&[0xC3], |p, _| {
                let mut old = 0;
                // A deliberately RWX detector fixture, never executed.
                // The altered protection must prevent publication.
                assert_ne!(unsafe { VirtualProtect(p, page, PAGE_EXECUTE_READWRITE, &mut old) }, 0);
                assert_eq!(range_is(p, page, PAGE_EXECUTE_READWRITE), Some(true));
                assert_eq!(super::has_rwx_mapping(), Some(true));
            });
            assert!(mem.is_none(), "mapping changed by the fixture must be rejected");
        }

        #[test]
        fn unknown_protection_denies_writing_and_publication() {
            static BUDGET: crate::Budget = crate::Budget::new(crate::MAX_MAPPING_BYTES);
            let before = LIVE_MAPPED_BYTES.with(|n| n.get());
            // Fail the RW check before patching, the RW check afterwards,
            // then the final RX check after the instruction cache flush.
            for query in 1..=3 {
                FAIL_QUERY_AT.with(|fail| fail.set(query));
                let mut patched = false;
                let mem = ExecMem::new_in(&BUDGET, &[0xC3], |_, _| patched = true);
                assert!(mem.is_none());
                assert_eq!(patched, query > 1);
                assert_eq!(FAIL_QUERY_AT.with(|fail| fail.get()), 0);
                assert_eq!(LIVE_MAPPED_BYTES.with(|n| n.get()), before);
                assert_eq!(BUDGET.used.load(std::sync::atomic::Ordering::Relaxed), 0);
            }
        }

        #[test]
        fn failed_flush_rejects_mapping_and_releases_its_owner() {
            struct ResetFlush(bool);
            impl Drop for ResetFlush {
                fn drop(&mut self) { FAIL_NEXT_FLUSH.with(|flag| flag.set(self.0)); }
            }
            let reset = ResetFlush(FAIL_NEXT_FLUSH.with(|flag| flag.replace(true)));
            assert!(!reset.0, "this thread has no pending injection");
            let before = LIVE_MAPPED_BYTES.with(|n| n.get());
            let patched = std::cell::Cell::new(false);
            let mem = ExecMem::new(&[0xC3], |p, _| {
                patched.set(true);
                assert_eq!(range_is(p, page_size().unwrap(), PAGE_READWRITE), Some(true));
                assert!(LIVE_MAPPED_BYTES.with(|n| n.get()) > before);
            });
            assert!(patched.get());
            assert!(mem.is_none(), "injected flush failure must not publish executable code");
            assert_eq!(LIVE_MAPPED_BYTES.with(|n| n.get()), before);
            assert!(!FAIL_NEXT_FLUSH.with(|flag| flag.get()), "injection was consumed");
            let next = ExecMem::new(&[0xC3], |_, _| {}).expect("next real flush is unaffected");
            drop(next);
            assert_eq!(LIVE_MAPPED_BYTES.with(|n| n.get()), before);
            drop(reset);
            eprintln!("windows-wx flush_failure=injected executable_owner=None mapped_bytes_restored={before}");
        }

        #[test]
        fn query_errors_and_nonprogress_never_report_safe_memory() {
            fn region(base: usize, size: usize) -> MemoryBasicInformation {
                let mut info: MemoryBasicInformation = unsafe { std::mem::zeroed() };
                info.base_address = base as *mut u8;
                info.region_size = size;
                info
            }
            assert!(query(usize::MAX).is_none(), "Windows rejects an address beyond its user range");
            assert!(query_with(1, |_, _, _| 0).is_none());
            assert!(query_with(1, |_, _, size| size - 1).is_none(), "partial information is not trusted");
            assert_eq!(scan_regions(1, 10, |_| None, |_| false), None);
            assert_eq!(scan_regions(1, 10, |_| Some(region(1, 0)), |_| false), None);
            assert_eq!(scan_regions(1, 10, |_| Some(region(2, 8)), |_| false), None);
            assert_eq!(scan_regions(1, 10, |_| Some(region(0, 1)), |_| false), None);
            assert_eq!(scan_regions(1, 10, |_| Some(region(1, usize::MAX)), |_| false), None);
            assert_eq!(scan_regions(1, 10, |_| Some(region(0, 10)), |_| false), Some(false));
        }
    }

}

#[cfg(not(any(unix, windows)))]
mod sys {
    pub fn page_size() -> Option<usize> {
        None
    }
    pub unsafe fn alloc(_len: usize) -> Option<*mut u8> {
        None
    }
    pub unsafe fn protect(_p: *mut u8, _len: usize) -> bool {
        false
    }
    pub unsafe fn free(_p: *mut u8, _len: usize) -> bool { false }
    pub unsafe fn begin_write() {}
}

#[cfg(test)]
mod mapping_tests {
    use super::*;

    #[test]
    fn mapping_size_uses_host_pages_and_rejects_overflow() {
        let Some(page) = sys::page_size() else { return };
        for size in [0, 1, page - 1, page] {
            assert_eq!(ExecMem::mapped_len_for(size), Some(page));
        }
        assert_eq!(ExecMem::mapped_len_for(page + 1), Some(2 * page));
        assert!(ExecMem::mapped_len_for(usize::MAX).is_none());
        if supported() {
            let mem = ExecMem::new(&vec![0; page + 1], |_, _| {}).expect("map");
            assert_eq!(mem.len(), page + 1);
            assert_eq!(mem.mapped_len(), 2 * page);
        }
    }

    #[test]
    fn empty_and_oversized_images_are_rejected_before_patching() {
        assert!(ExecMem::new(&[], |_, _| panic!("empty image")).is_none());
        assert_eq!(ExecMem::image_size(MAX_MAPPING_BYTES + 1), None);
        if supported() {
            assert_eq!(ExecMem::image_size(MAX_MAPPING_BYTES), Some(MAX_MAPPING_BYTES));
        }
    }

    #[test]
    fn budget_includes_writable_and_sealed_pages_until_drop() {
        if !supported() { return; }
        static BUDGET: Budget = Budget::new(MAX_MAPPING_BYTES);
        let page = ExecMem::mapped_len_for(1).unwrap();
        let held = BUDGET.limit - page;
        assert!(BUDGET.reserve(held));
        let denied = || {
            assert!(ExecMem::new_in(&BUDGET, &[0], |_, _| panic!("budget exhausted")).is_none());
        };
        let mem = ExecMem::new_in(&BUDGET, &[0], |_, _| denied()).expect("last available page");
        denied();
        assert_eq!(BUDGET.used.load(Ordering::Relaxed), BUDGET.limit);
        drop(mem);
        assert_eq!(BUDGET.used.load(Ordering::Relaxed), held);
        assert!(ExecMem::new_in(&BUDGET, &vec![0; page + 1], |_, _| panic!("partial page ignored")).is_none());
        drop(ExecMem::new_in(&BUDGET, &[0], |_, _| {}).expect("released page reusable"));
        BUDGET.release(held);
        assert_eq!(BUDGET.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn concurrent_compilers_cannot_both_claim_the_last_page() {
        let budget = Budget::new(1);
        let start = std::sync::Barrier::new(2);
        let claim = || {
            start.wait();
            budget.reserve(1)
        };
        std::thread::scope(|scope| {
            let other = scope.spawn(claim);
            assert_ne!(claim(), other.join().unwrap());
        });
        assert!(!budget.reserve(usize::MAX));
        assert_eq!(budget.used.load(Ordering::Relaxed), 1);
        budget.release(1);
        assert_eq!(budget.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn patch_panic_releases_writable_mapping() {
        if !supported() { return; }
        let before = LIVE_MAPPED_BYTES.with(|n| n.get());
        static BUDGET: Budget = Budget::new(MAX_MAPPING_BYTES);
        let panic = std::panic::catch_unwind(|| {
            ExecMem::new_in(&BUDGET, &[0; 32], |_, bytes| {
                assert!(LIVE_MAPPED_BYTES.with(|n| n.get()) > before);
                bytes.fill(0xC3);
                panic!("patch failed");
            });
        });
        assert!(panic.is_err());
        assert_eq!(BUDGET.used.load(Ordering::Relaxed), 0);
        assert_eq!(LIVE_MAPPED_BYTES.with(|n| n.get()), before);
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::x64::*;
    use super::*;

    #[test]
    fn stub_runs_and_no_rwx() {
        #[cfg(windows)]
        let _fixture = RWX_FIXTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        if !supported() {
            return;
        }
        // mov eax, 0 ; ret  — then a function returning its argument + 7.
        let mut a = Asm::new(true);
        a.mov_imm32(RAX, 0);
        a.ret();
        let m = ExecMem::new(&a.buf, |_, _| {}).expect("map");
        let f: extern "sysv64" fn() -> u32 = unsafe { std::mem::transmute(m.ptr()) };
        assert_eq!(f(), 0);
        let mut a = Asm::new(false);
        a.mov_rr64(RAX, RDI);
        a.add_ri64(RAX, 7);
        a.ret();
        let m2 = ExecMem::new(&a.buf, |_, _| {}).expect("map");
        let g: extern "sysv64" fn(u64) -> u64 = unsafe { std::mem::transmute(m2.ptr()) };
        assert_eq!(g(35), 42);
        #[cfg(windows)]
        assert_eq!(has_rwx_mapping(), Some(false), "Windows must complete the query and find no RWX mapping");
        #[cfg(not(windows))]
        if let Some(rwx) = has_rwx_mapping() {
            assert!(!rwx, "a writable+executable mapping exists");
        }
        drop(m);
        drop(m2);
    }

    #[test]
    fn labels_and_loops() {
        if !supported() {
            return;
        }
        // sum = 0; for i in 0..n { sum += i }  (n in rdi)
        let mut a = Asm::new(true);
        let (top, done) = (a.label(), a.label());
        a.xor_rr32(RAX, RAX);
        a.xor_rr32(RCX, RCX);
        a.bind(top);
        a.cmp_rr64(RCX, RDI);
        a.jcc(CC_AE, done);
        a.add_rr64(RAX, RCX);
        a.add_ri64(RCX, 1);
        a.jmp(top);
        a.bind(done);
        a.ret();
        a.finish_labels();
        assert!(a.listing().unwrap().contains("add rax, rcx"));
        let m = ExecMem::new(&a.buf, |_, _| {}).expect("map");
        let f: extern "sysv64" fn(u64) -> u64 = unsafe { std::mem::transmute(m.ptr()) };
        assert_eq!(f(10), 45);
        assert_eq!(f(0), 0);
    }

    #[test]
    fn sse_and_memory() {
        if !supported() {
            return;
        }
        // [rdi] = [rsi] + [rsi+8] as f64
        let mut a = Asm::new(false);
        a.movsd_load(XMM0, Mem::base(RSI, 0));
        a.movsd_load(XMM1, Mem::base(RSI, 8));
        a.sse_rr(SSE_ADD, XMM0, XMM1);
        a.movq_r_x(RAX, XMM0);
        a.store64(Mem::base(RDI, 0), RAX);
        a.ret();
        let m = ExecMem::new(&a.buf, |_, _| {}).expect("map");
        let f: extern "sysv64" fn(*mut f64, *const f64) = unsafe { std::mem::transmute(m.ptr()) };
        let mut out = 0.0;
        let inp = [1.5, 2.25];
        f(&mut out, inp.as_ptr());
        assert_eq!(out, 3.75);
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests_aarch64 {
    use super::aarch64::*;
    use super::*;

    #[test]
    fn stub_runs_and_no_rwx() {
        if !memory_supported() {
            return;
        }
        // mov w0, #0 ; ret  — then a function returning its argument + 7.
        let mut a = Asm::new(true);
        a.mov_imm32(X0, 0);
        a.ret();
        let m = ExecMem::new(&a.buf, |_, _| {}).expect("map");
        let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(m.ptr()) };
        assert_eq!(f(), 0);
        let mut a = Asm::new(false);
        a.add_imm(X0, X0, 7);
        a.ret();
        let m2 = ExecMem::new(&a.buf, |_, _| {}).expect("map");
        let g: extern "C" fn(u64) -> u64 = unsafe { std::mem::transmute(m2.ptr()) };
        assert_eq!(g(35), 42);
        if let Some(rwx) = has_rwx_mapping() {
            assert!(!rwx, "a writable+executable mapping exists");
        }
        drop(m);
        drop(m2);
    }

    #[test]
    fn labels_loops_and_reuse_of_freed_memory() {
        if !memory_supported() {
            return;
        }
        // sum = 0; for i in 0..n { sum += i }  (n in x0), compiled many
        // times: freed mappings are reused, and stale instructions must
        // never run (instruction cache maintenance).
        for k in 0..200u64 {
            let mut a = Asm::new(true);
            let (top, done) = (a.label(), a.label());
            a.mov_imm(X1, k);
            a.mov_imm(X2, 0);
            a.bind(top);
            a.cmp(X2, X0);
            a.b_cond(HS, done);
            a.rrr(Op::Add, X1, X1, X2);
            a.add_imm(X2, X2, 1);
            a.b(top);
            a.bind(done);
            a.mov(X0, X1);
            a.ret();
            a.finish_labels().unwrap();
            assert!(a.listing().unwrap().contains("add x1, x1, x2"));
            let m = ExecMem::new(&a.buf, |_, _| {}).expect("map");
            let f: extern "C" fn(u64) -> u64 = unsafe { std::mem::transmute(m.ptr()) };
            assert_eq!(f(10), 45 + k);
            assert_eq!(f(0), k);
        }
    }

    #[test]
    fn floating_point_and_memory() {
        if !memory_supported() {
            return;
        }
        // [x0] = [x1] + [x1+8] as f64; returns [x1] < [x1+8]
        let mut a = Asm::new(false);
        a.ldr(Sz::D, D0, X1, 0);
        a.ldr(Sz::D, D1, X1, 8);
        a.fcmp(D0, D1);
        a.cset(W::W32, X2, MI);
        a.fop(FOp::Add, D0, D0, D1);
        a.fmov_xd(X3, D0);
        a.stx(X3, X0, 0);
        a.mov(X0, X2);
        a.ret();
        let m = ExecMem::new(&a.buf, |_, _| {}).expect("map");
        let f: extern "C" fn(*mut f64, *const f64) -> u64 = unsafe { std::mem::transmute(m.ptr()) };
        let mut out = 0.0;
        assert_eq!(f(&mut out, [1.5, 2.25].as_ptr()), 1);
        assert_eq!(out, 3.75);
        assert_eq!(f(&mut out, [f64::NAN, 2.25].as_ptr()), 0, "unordered is not less");
    }

    #[test]
    fn patch_panic_restores_execute_mode() {
        if !memory_supported() {
            return;
        }
        let r = std::panic::catch_unwind(|| ExecMem::new(&[0; 8], |_, _| panic!("patch failed")));
        assert!(r.is_err());
        // The thread can still run generated code.
        let mut a = Asm::new(false);
        a.mov_imm32(X0, 9);
        a.ret();
        let m = ExecMem::new(&a.buf, |_, _| {}).expect("map");
        let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(m.ptr()) };
        assert_eq!(f(), 9);
    }
}

#[cfg(all(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[test]
fn native_backend_is_unavailable() {
    assert!(!supported());
}
