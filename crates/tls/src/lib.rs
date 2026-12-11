//! Thread-local variables that do not take one OS key each.
//!
//! The Android targets of Rust have no native thread-local storage, so
//! `std::thread_local!` takes one pthread key per variable, created on
//! the first use of the variable. Bionic gives a whole process
//! `PTHREAD_KEYS_MAX` (128) keys, which the system libraries (ART, the
//! graphics drivers, ...) share. The engine had about 140 thread-local
//! variables: once the keys ran out, the first use of one more variable
//! aborted the process ("fatal runtime error: out of TLS keys").
//!
//! [`thread_local!`] takes the syntax of `std::thread_local!` and gives
//! the methods of `std::thread::LocalKey` (`with`, `try_with`, and the
//! `Cell`/`RefCell` helpers). On Android all its variables share one
//! pthread key (see [`shared`]); elsewhere it is `std::thread_local!`.
//! Building with `--cfg rabbithole_shared_tls` selects the shared
//! variables on any Unix, for testing.
//!
//! The global allocator's own variables (`rabbithole_js::alloc`) stay on
//! `std::thread_local!`: the shared table allocates.

#[cfg(unix)]
pub mod shared;

/// `std::thread_local!`, with the variables of all its uses sharing one
/// pthread key on Android.
#[cfg(any(target_os = "android", all(unix, rabbithole_shared_tls)))]
#[macro_export]
macro_rules! thread_local {
    () => {};
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = const $init:block; $($rest:tt)*) => {
        $crate::__shared_key!($(#[$attr])* $vis $name, $t, $init);
        $crate::thread_local!($($rest)*);
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = const $init:block) => {
        $crate::__shared_key!($(#[$attr])* $vis $name, $t, $init);
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = $init:expr; $($rest:tt)*) => {
        $crate::__shared_key!($(#[$attr])* $vis $name, $t, $init);
        $crate::thread_local!($($rest)*);
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = $init:expr) => {
        $crate::__shared_key!($(#[$attr])* $vis $name, $t, $init);
    };
}

#[cfg(any(target_os = "android", all(unix, rabbithole_shared_tls)))]
#[doc(hidden)]
#[macro_export]
macro_rules! __shared_key {
    ($(#[$attr:meta])* $vis:vis $name:ident, $t:ty, $init:expr) => {
        $(#[$attr])*
        $vis static $name: $crate::shared::Key<$t> = $crate::shared::Key::new({
            fn __init() -> $t {
                $init
            }
            __init
        });
    };
}

/// `std::thread_local!`, with the variables of all its uses sharing one
/// pthread key on Android.
#[cfg(not(any(target_os = "android", all(unix, rabbithole_shared_tls))))]
#[macro_export]
macro_rules! thread_local {
    ($($t:tt)*) => {
        ::std::thread_local!($($t)*);
    };
}
