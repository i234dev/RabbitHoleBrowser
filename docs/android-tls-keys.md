# Thread-local variables on Android

The Android targets of Rust have no native thread-local storage: each
`std::thread_local!` variable takes one pthread key, created on its first
use. Bionic gives a whole process `PTHREAD_KEYS_MAX` (128) keys, which the
system libraries in the process (ART, graphics drivers, vendor libraries)
also use. The engine had about 140 such variables, so a long session that
reached enough of them ran out of keys, and Rust aborted the process on
the next first use ("fatal runtime error: out of TLS keys"). The crash
showed up on an Android 15 phone while hovering a list whose items have
size transitions: the first transition of `width`/`height` touched one more
variable, in `animations::keyword_size`.

The engine crates now declare their variables with
`rabbithole_tls::thread_local!` (crate `crates/tls`). It has the syntax of
`std::thread_local!` and the methods of `LocalKey`. On Android all its
variables live in one per-thread table behind a single pthread key; on the
other platforms it is `std::thread_local!`, unchanged. At thread exit the
table drops the values newest first, and a destructor can still use the
values that are not dropped yet.

Exceptions: the global allocator's variables (`crates/js/src/alloc.rs`)
stay on `std::thread_local!`, because the table allocates; so do
Windows-only code and unit tests.

Checks:

- `crates/tls/tests/workspace_uses_shared_keys.rs` fails when a library
  source uses `std::thread_local!` outside the exceptions.
- `app-android/build-apk.sh` counts the `std::thread_local!` variables left
  in the library (std and dependencies) and fails above 40.
- `cargo test` with `RUSTFLAGS="--cfg rabbithole_shared_tls"` runs the
  shared table on any Unix.
