//! The shared thread-local table (used on Android), tested directly.
#![cfg(unix)]

use rabbithole_tls::shared::Key;
use std::cell::{Cell, RefCell};

fn zero() -> Cell<usize> {
    Cell::new(0)
}

/// More variables than a process has pthread keys on Android (128): with
/// one key each, the first use past the limit aborted the process.
static MANY: [Key<Cell<usize>>; 600] = [const { Key::new(zero) }; 600];

#[test]
fn many_variables_share_one_key() {
    for (i, k) in MANY.iter().enumerate() {
        k.set(i + 1);
    }
    for (i, k) in MANY.iter().enumerate() {
        assert_eq!(k.get(), i + 1);
    }
    // Every thread has its own values.
    std::thread::spawn(|| {
        assert!(MANY.iter().all(|k| k.get() == 0));
        MANY[7].set(70);
        assert_eq!(MANY[7].get(), 70);
    })
    .join()
    .unwrap();
    assert_eq!(MANY[7].get(), 8);
}

fn vec_init() -> RefCell<Vec<u32>> {
    RefCell::new(vec![1, 2])
}
static LIST: Key<RefCell<Vec<u32>>> = Key::new(vec_init);

fn nested_init() -> RefCell<Vec<u32>> {
    // An initializer that uses another variable.
    RefCell::new(LIST.with_borrow(|l| l.iter().map(|v| v * 10).collect()))
}
static DERIVED: Key<RefCell<Vec<u32>>> = Key::new(nested_init);

#[test]
fn initializers_and_helpers() {
    LIST.with_borrow_mut(|l| l.push(3));
    assert_eq!(DERIVED.with_borrow(|d| d.clone()), vec![10, 20, 30]);
    assert_eq!(LIST.replace(vec![9]), vec![1, 2, 3]);
    assert_eq!(LIST.take(), vec![9]);
    LIST.set(vec![4]);
    // Nested use of the same variable.
    LIST.with(|a| LIST.with(|b| assert!(std::ptr::eq(a, b))));
    assert_eq!(LIST.with_borrow(|l| l.clone()), vec![4]);
}

static LOG: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

struct First;
impl Drop for First {
    fn drop(&mut self) {
        // Created first, dropped last: the later variable is gone.
        LOG.lock().unwrap().push(if SECOND.try_with(|_| ()).is_err() { "first: second gone" } else { "first: second alive" });
    }
}
struct Second;
impl Drop for Second {
    fn drop(&mut self) {
        // Dropped first: the earlier variable is still there, and so is
        // this thread's table.
        let alive = FIRST.try_with(|_| ()).is_ok();
        LOG.lock().unwrap().push(if alive { "second: first alive" } else { "second: first gone" });
    }
}
static FIRST: Key<First> = Key::new(|| First);
static SECOND: Key<Second> = Key::new(|| Second);

#[test]
fn thread_exit_drops_newest_first_with_the_others_reachable() {
    std::thread::spawn(|| {
        FIRST.with(|_| ());
        SECOND.with(|_| ());
    })
    .join()
    .unwrap();
    assert_eq!(*LOG.lock().unwrap(), ["second: first alive", "first: second gone"]);
}
