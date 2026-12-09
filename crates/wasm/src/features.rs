//! Optional validation features, for running proposal test suites written
//! against a different base specification. The defaults follow the
//! WebAssembly 3.0 standard: its features are on, and proposal changes to
//! standard rules (custom-descriptors' `br_on_cast` relaxation) are off.
//! The setting is per thread.

use std::cell::Cell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    /// More than one memory per module (multi-memory, WebAssembly 3.0).
    pub multi_memory: bool,
    /// More than one table per module (reference types, WebAssembly 2.0).
    pub multi_table: bool,
    /// `br_on_cast(_fail)` targets need only share the source's hierarchy
    /// instead of being its subtype (custom-descriptors proposal; off by
    /// default, as the core suite still requires the subtype).
    pub relaxed_branch_casts: bool,
}

impl Default for Features {
    fn default() -> Features {
        Features { multi_memory: true, multi_table: true, relaxed_branch_casts: false }
    }
}

rabbithole_tls::thread_local! {
    static FEATURES: Cell<Features> = Cell::new(Features::default());
}

/// The features modules validated on this thread use.
pub fn current() -> Features {
    FEATURES.with(|f| f.get())
}

/// Set the features for modules validated on this thread from now on.
pub fn set(features: Features) {
    FEATURES.with(|f| f.set(features));
}
