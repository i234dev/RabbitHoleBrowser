//! RabbitHole's own JavaScript engine.
//!
//! Pipeline: [`lexer`] → [`parser`] (producing [`ast`]) → [`compiler`]
//! (bytecode) → [`vm`] (stack machine with generators/async support) on a
//! garbage-collected [`heap`]. [`builtins`] provides the standard library,
//! [`regex`] the ECMAScript regular expression engine.
//!
//! # Embedding
//!
//! ```ignore
//! use rabbithole_js::{Realm, Value};
//! let mut realm = Realm::new();
//! let v = realm.eval("1 + 2", "inline.js").unwrap();
//! assert_eq!(v.as_number(), Some(3.0));
//! realm.run_jobs(); // drain promise reactions
//! ```
//!
//! Modules: install a loader with [`Realm::set_module_loader`], then
//! [`Realm::compile_module`] → [`Realm::link_module`] →
//! [`Realm::evaluate_module`] (or [`Realm::run_module`] for all three).
//!
//! Host objects: create them with [`Realm::new_object`], attach Rust state
//! with [`Realm::set_host_data`], and expose behaviour through
//! [`Realm::define_method`] / [`Realm::define_accessor`]. Values that the
//! host keeps across calls must be kept alive with [`Realm::root`].

pub mod alloc;
mod arguments;
mod console;
pub mod ast;
pub mod bigint;
pub mod builtins;
pub mod bytecode;
pub mod captures;
pub mod compiler;
pub mod descriptor;
pub mod early;
pub mod gcstats;
pub mod heap;
pub mod ic;
pub mod interop;
#[cfg(feature = "jit")]
pub mod jit;
pub mod lexer;
pub mod modules;
pub mod panics;
pub mod parser;
pub mod validate;
pub mod realm;
pub mod realms;
pub mod regex;
pub mod stack;
pub mod regs;
pub mod sampler;

/// Where the watchdog stopped scripts (diagnostics, taken by the embedder;
/// recorded only while switched on).
pub mod watchdog_trace {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::Mutex;
    static ON: AtomicBool = AtomicBool::new(false);
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// Switch the trace on or off.
    pub fn set_enabled(on: bool) {
        ON.store(on, Relaxed);
    }
    /// Whether the trace is on.
    #[inline]
    pub fn enabled() -> bool {
        ON.load(Relaxed)
    }
    pub(crate) fn push(line: String) {
        if let Ok(mut l) = LINES.lock() {
            if l.len() < 32 {
                l.push(line);
            }
        }
    }
    /// Take the recorded lines.
    pub fn take() -> Vec<String> {
        LINES.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default()
    }
}
pub mod shape;
pub mod value;
pub mod vm;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_semantics;
#[cfg(test)]
mod tests_constructor_realms;
#[cfg(test)]
mod tests_builtin_code;
#[cfg(test)]
mod tests_vm;
#[cfg(test)]
mod tests_panic;
#[cfg(test)]
mod tests_resources;
#[cfg(all(test, feature = "jit"))]
mod tests_jit;

pub use heap::{NativeFn, ObjectKind, Property, ALL, CONFIGURABLE, ENUMERABLE, HIDDEN, WRITABLE};
pub use interop::JsResult;
pub use modules::{ImportMetaHook, ModuleId, ModuleLoader, ModuleStatus};
pub use parser::{parse_program, ParseError};
pub use realm::{exclude_from_watchdog, request_post_native, trim_thread_caches, Realm, Root};
pub use value::{JsStr, ObjectId, PropertyKey, SymbolId, Value, V};
pub use vm::{ResumeMode, StackMark};
