//! Thread-local variables stored in one per-thread table, reached through
//! a single pthread key.
//!
//! Each [`Key`] gets a process-wide slot number on its first use; a
//! thread's table maps slot numbers to boxed values, created on the
//! thread's first use of each variable. At thread exit the values are
//! dropped in the reverse order of their creation, like the native
//! thread-local destructors of `std`, and the table stays reachable
//! meanwhile: a destructor may use the variables not dropped yet, while
//! a variable already dropped is unavailable ([`Key::try_with`] fails).

use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::c_void;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// A thread-local variable (see [`crate::thread_local!`]); the methods are
/// those of `std::thread::LocalKey`.
pub struct Key<T: 'static> {
    /// Slot number + 1; 0 until the first use.
    slot: AtomicUsize,
    init: fn() -> T,
}

/// The variable was dropped (or is being dropped) at thread exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessError;

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("already destroyed")
    }
}

impl std::error::Error for AccessError {}

static NEXT_SLOT: AtomicUsize = AtomicUsize::new(1);

impl<T: 'static> Key<T> {
    #[doc(hidden)]
    pub const fn new(init: fn() -> T) -> Self {
        Key { slot: AtomicUsize::new(0), init }
    }

    fn slot(&'static self) -> usize {
        let s = self.slot.load(Ordering::Relaxed);
        if s != 0 {
            return s - 1;
        }
        let fresh = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
        match self.slot.compare_exchange(0, fresh, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => fresh - 1,
            Err(won) => won - 1,
        }
    }

    /// Run `f` on this thread's value (initialized on first use).
    ///
    /// # Panics
    /// If the value was dropped at thread exit, or `f` panics.
    pub fn with<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        match self.try_with(f) {
            Ok(r) => r,
            Err(_) => panic!("cannot access a Thread Local Storage value during or after destruction"),
        }
    }

    /// Run `f` on this thread's value, or fail if it was dropped at
    /// thread exit.
    pub fn try_with<F, R>(&'static self, f: F) -> Result<R, AccessError>
    where
        F: FnOnce(&T) -> R,
    {
        let slot = self.slot();
        // SAFETY: the value lives until the thread's table drops it at
        // thread exit, which does not happen while `f` runs on this thread
        // with a reference to it (the table only drops values from its
        // destructor, and never one that is being used: a destructor that
        // uses its own variable fails, as with `std`).
        let p = unsafe { value(slot, self.init) }.ok_or(AccessError)?;
        Ok(f(unsafe { &*p }))
    }
}

impl<T: 'static> Key<Cell<T>> {
    pub fn set(&'static self, value: T) {
        self.with(|c| c.set(value));
    }

    pub fn get(&'static self) -> T
    where
        T: Copy,
    {
        self.with(Cell::get)
    }

    pub fn take(&'static self) -> T
    where
        T: Default,
    {
        self.with(Cell::take)
    }

    pub fn replace(&'static self, value: T) -> T {
        self.with(|c| c.replace(value))
    }
}

impl<T: 'static> Key<RefCell<T>> {
    pub fn with_borrow<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        self.with(|c| f(&c.borrow()))
    }

    pub fn with_borrow_mut<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        self.with(|c| f(&mut c.borrow_mut()))
    }

    pub fn set(&'static self, value: T) {
        self.with(|c| *c.borrow_mut() = value);
    }

    pub fn take(&'static self) -> T
    where
        T: Default,
    {
        self.with(RefCell::take)
    }

    pub fn replace(&'static self, value: T) -> T {
        self.with(|c| c.replace(value))
    }
}

impl<T: 'static> fmt::Debug for Key<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Key").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
struct Entry {
    /// The boxed value; null when not created yet, or dropped.
    ptr: *mut (),
    drop: unsafe fn(*mut ()),
    dropped: bool,
}

const EMPTY: Entry = Entry { ptr: std::ptr::null_mut(), drop: drop_nothing, dropped: false };

unsafe fn drop_nothing(_: *mut ()) {}

unsafe fn drop_box<T>(p: *mut ()) {
    drop(unsafe { Box::from_raw(p.cast::<T>()) });
}

/// A thread's values. Only this thread touches it, and no reference into
/// its vectors outlives a method (values' initializers and destructors may
/// use the table again).
struct Table {
    entries: UnsafeCell<Vec<Entry>>,
    /// Slots in the order their values were created.
    order: UnsafeCell<Vec<usize>>,
}

impl Table {
    fn entry(&self, slot: usize) -> Entry {
        // SAFETY: see `Table`.
        unsafe { (&*self.entries.get()).get(slot).copied().unwrap_or(EMPTY) }
    }

    fn put(&self, slot: usize, entry: Entry) {
        // SAFETY: see `Table` (the global allocator does not use these
        // variables, so growing the vectors does not reenter the table).
        unsafe {
            let entries = &mut *self.entries.get();
            if entries.len() <= slot {
                entries.resize(slot + 1, EMPTY);
            }
            entries[slot] = entry;
            (&mut *self.order.get()).push(slot);
        }
    }
}

fn key() -> libc::pthread_key_t {
    static KEY: OnceLock<libc::pthread_key_t> = OnceLock::new();
    *KEY.get_or_init(|| {
        let mut key: libc::pthread_key_t = 0;
        // SAFETY: plain FFI call with a valid out pointer.
        let r = unsafe { libc::pthread_key_create(&mut key, Some(destroy)) };
        assert_eq!(r, 0, "rabbithole-tls: pthread_key_create failed");
        key
    })
}

/// This thread's table, created if needed.
fn table() -> *const Table {
    let key = key();
    // SAFETY: the key was created by `key()`.
    let p = unsafe { libc::pthread_getspecific(key) }.cast::<Table>().cast_const();
    if !p.is_null() {
        return p;
    }
    let t = Box::into_raw(Box::new(Table { entries: UnsafeCell::new(Vec::new()), order: UnsafeCell::new(Vec::new()) }));
    // SAFETY: as above; the table is freed by `destroy`.
    unsafe { libc::pthread_setspecific(key, t.cast::<c_void>().cast_const()) };
    t
}

/// This thread's value of `slot`, created with `init` if needed; None
/// once dropped at thread exit.
unsafe fn value<T>(slot: usize, init: fn() -> T) -> Option<*const T> {
    // SAFETY: the table outlives every use of it on this thread.
    let t = unsafe { &*table() };
    let e = t.entry(slot);
    if !e.ptr.is_null() {
        return Some(e.ptr.cast::<T>().cast_const());
    }
    if e.dropped {
        return None;
    }
    let v = Box::into_raw(Box::new(init()));
    // The initializer may itself have used this variable.
    let e = t.entry(slot);
    if !e.ptr.is_null() || e.dropped {
        drop(unsafe { Box::from_raw(v) });
        return (!e.ptr.is_null()).then(|| e.ptr.cast::<T>().cast_const());
    }
    t.put(slot, Entry { ptr: v.cast::<()>(), drop: drop_box::<T>, dropped: false });
    Some(v.cast_const())
}

/// Thread exit: drop the values, newest first.
unsafe extern "C" fn destroy(p: *mut c_void) {
    let key = key();
    // The system cleared the key before calling this; set it again so
    // that the destructors of the values can still use the others.
    unsafe { libc::pthread_setspecific(key, p.cast_const()) };
    let t = unsafe { &*p.cast::<Table>().cast_const() };
    // SAFETY: see `Table`; no reference into the vectors is held while a
    // value is dropped.
    while let Some(slot) = unsafe { (&mut *t.order.get()).pop() } {
        let e = unsafe {
            let entries = &mut *t.entries.get();
            let e = entries[slot];
            entries[slot] = Entry { ptr: std::ptr::null_mut(), drop: drop_nothing, dropped: true };
            e
        };
        if !e.ptr.is_null() {
            unsafe { (e.drop)(e.ptr) };
        }
    }
    unsafe {
        libc::pthread_setspecific(key, std::ptr::null());
        drop(Box::from_raw(p.cast::<Table>()));
    }
}
