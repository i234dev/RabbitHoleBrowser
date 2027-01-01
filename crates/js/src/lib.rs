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
pub mod srcshare;
mod arguments;
mod console;
pub mod ast;
pub mod bigint;
pub mod builtins;
pub mod bytecode;
pub mod captures;
pub mod compiler;
mod conservative;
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
mod muted;
pub mod panics;
pub mod parser;
pub mod validate;
pub mod realm;
pub mod realms;
pub mod regex;
pub mod stack;
pub mod regs;
pub mod sampler;
pub mod shape;
pub mod value;
pub mod vm;

#[cfg(all(test, feature = "test-alloc"))]
#[global_allocator]
static TEST_ALLOC: alloc::RhAlloc = alloc::RhAlloc;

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
#[cfg(test)]
mod tests_promise_gc;
#[cfg(test)]
mod tests_await_gc;
#[cfg(test)]
mod tests_callback_gc;
#[cfg(test)]
mod tests_operand_gc;
#[cfg(test)]
mod tests_chain_reuse;
#[cfg(test)]
mod tests_native_roots;

pub use heap::{Holds, NativeFn, ObjectKind, Property, ALL, CONFIGURABLE, ENUMERABLE, HIDDEN, WRITABLE};
pub use interop::JsResult;
pub use modules::{ImportMetaHook, ImportWaiter, ModuleId, ModuleLoader, ModuleStatus};
pub use parser::{parse_program, ParseError};
pub use realm::{exclude_from_watchdog, obey_stop_soon, request_follow_native, request_post_native, set_helped_clock, set_waited_clock, trim_thread_caches, Realm, Root, StopSignal};
pub use value::{JsStr, ObjectId, PropertyKey, SymbolId, Value, V};
pub use vm::{ResumeMode, StackMark};
