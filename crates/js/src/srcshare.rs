//! Source texts shared by every thread of the process.
//!
//! Large scripts are loaded again by each same-site document of a renderer
//! process, and every document runs on a thread of its own, so the
//! thread-local code cache cannot share them. The text of a script is
//! immutable, though, so one allocation can serve all of them: [`share`]
//! returns the live allocation holding the same text when there is one.
//! Built-in scripts go through [`share_builtin`], whatever their size.
//! `RH_NO_SHARED_SOURCE` turns the sharing off.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// Texts shorter than this are copied (the lookup costs a hash of the text).
const MIN_LEN: usize = 64 * 1024;

type Table = Mutex<HashMap<(usize, u64), Vec<Weak<str>>>>;

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(Default::default)
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_NO_SHARED_SOURCE").is_none())
}

fn hash(text: &str) -> u64 {
    let b = text.as_bytes();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ b.len() as u64;
    let mut chunks = b.chunks_exact(8);
    for c in &mut chunks {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    for &x in chunks.remainder() {
        h = (h.rotate_left(5) ^ x as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    h
}

/// `text` as a shared allocation: the one other callers got for the same
/// text while they still hold it, else a new one.
pub fn share(text: &str) -> Arc<str> {
    share_large(text).unwrap_or_else(|| Arc::from(text))
}

/// Obtain shared storage only when sharing is enabled and worthwhile.
/// Owners of an existing string need not copy it for shorter scripts.
pub fn share_large(text: &str) -> Option<Arc<str>> {
    if text.len() < MIN_LEN {
        return None;
    }
    lookup(text)
}

/// The text of a script built into the program, shared whatever its size:
/// every thread loads every one of them.
pub(crate) fn share_builtin(text: &str) -> Arc<str> {
    lookup(text).unwrap_or_else(|| Arc::from(text))
}

/// The shared allocation of `text`; `None` when sharing is off.
fn lookup(text: &str) -> Option<Arc<str>> {
    if !enabled() {
        return None;
    }
    let key = (text.len(), hash(text));
    let mut t = table().lock().unwrap_or_else(|e| e.into_inner());
    t.retain(|_, v| {
        v.retain(|w| w.strong_count() > 0);
        !v.is_empty()
    });
    let slot = t.entry(key).or_default();
    slot.retain(|w| w.strong_count() > 0);
    for w in slot.iter() {
        if let Some(a) = w.upgrade() {
            if &*a == text {
                return Some(a);
            }
        }
    }
    let a: Arc<str> = Arc::from(text);
    slot.push(Arc::downgrade(&a));
    Some(a)
}

/// Forget the texts nobody holds any more. A dead entry's allocation
/// stays reserved while its weak reference lives, so this also frees it.
pub fn trim() {
    let mut t = table().lock().unwrap_or_else(|e| e.into_inner());
    t.retain(|_, v| {
        v.retain(|w| w.strong_count() > 0);
        !v.is_empty()
    });
}

/// Texts currently held in the table (tests, reporting).
pub fn live() -> usize {
    table().lock().unwrap_or_else(|e| e.into_inner()).values().flatten().filter(|w| w.strong_count() > 0).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_text_is_one_allocation_across_threads() {
        let text: String = "var a = 1;\n".repeat(10_000);
        let a = share(&text);
        let t2 = text.clone();
        let b = std::thread::spawn(move || share(&t2)).join().unwrap();
        assert!(Arc::ptr_eq(&a, &b) || !enabled());
        assert_eq!(&*a, &*b);
        let other = share(&"var b = 2;\n".repeat(10_000));
        assert!(!Arc::ptr_eq(&a, &other));
    }

    #[test]
    fn small_builtin_texts_are_one_allocation_across_threads() {
        let a = share_builtin("var builtinShared = 1;");
        let b = std::thread::spawn(|| share_builtin("var builtinShared = 1;")).join().unwrap();
        assert_eq!(Arc::ptr_eq(&a, &b), enabled());
    }

    #[test]
    fn small_texts_are_copied_and_dropped_texts_are_forgotten() {
        let a = share("let x;");
        let b = share("let x;");
        assert!(!Arc::ptr_eq(&a, &b));
        let text: String = "x".repeat(MIN_LEN + 5);
        let c = share(&text);
        // Other tests can release unrelated scripts between two live()
        // calls. Track this exact allocation through insertion and trim.
        let weak = Arc::downgrade(&c);
        let key = (text.len(), hash(&text));
        let tracked = || table().lock().unwrap_or_else(|e| e.into_inner())
            .get(&key).is_some_and(|entries| entries.iter().any(|w| w.ptr_eq(&weak)));
        assert_eq!(tracked(), enabled());
        drop(c);
        assert!(weak.upgrade().is_none());
        trim();
        assert!(!tracked());
        let d = share(&text);
        assert!(!weak.ptr_eq(&Arc::downgrade(&d)));
        assert_eq!(&*d, text.as_str());
    }
}
