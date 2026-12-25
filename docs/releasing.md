# Versioned deliveries

Each new delivery on `main` increments `workspace.package.version` by one patch:
`0.1.5`, `0.1.6`, …, `0.1.9`, `0.1.10`. A local implementation commit does not
by itself create a new delivery.

A delivery that the project owner designates as the start of a new minor
series uses `--next-series` with both `prepare` and `check`. The minor number
increases and the patch keeps counting deliveries without resetting (`0.1.44` is
followed by `0.2.45`, then `0.2.46`, …).

Before preparing a delivery, update the reference of the previous published one:

```sh
git fetch origin main
python3 scripts/release-version.py prepare
```

The helper uses the fetched `origin/main` as its base. It updates the workspace
version, inherited workspace package versions in `Cargo.lock`, and the README
status heading. Repeating the command while that delivery remains unpublished
keeps the prepared version. It rejects an unexpected version rather than skip
or lower a patch number. It does not fetch, commit, push, or publish artifacts.

Python 3.11+ and Cargo are required. Verification uses only
`cargo metadata --offline --locked --no-deps`; it never compiles or upgrades
dependencies. If verification fails, the helper restores the files it changed.
An existing lockfile and locally available dependency metadata are required.

Before advancing `main`, push the prepared revision to a `release/<version>`
branch. CI runs the same build, complete default test targets and headless smoke
checks on Linux, macOS and Windows for these branches. Tests execute with
incremental GC stress in both interpreter and forced baseline-JIT modes; their
complete recorded outcomes must match, including duplicate test names and
ignored tests. On architectures without a native JIT backend, forcing the JIT
still tests the interpreter fallback and does not prove native code execution.
Wait for all three jobs
to succeed, then advance `main` to that exact tested revision and publish its
matching artifacts. Preparation continues to use the previous published
`origin/main` until that delivery is complete.

`validation/**` branches and manual workflow runs provide the same checks for
unpublished integration snapshots. Passing a validation branch does not publish
a version or advance `main`. CI retains test logs, the home-page capture and the
release executable under artifact names containing the exact source revision.
After the final build step, CI runs `python scripts/check-built-browser.py`
on each desktop platform. The check compares `--version` and the rendered
`about:home` version token with Cargo metadata. The validation artifact
contains `browser.json` with the revision, version, executable name and
SHA-256 digest. Verify the downloaded executable against this record.

Run relevant regression and integration checks, then check the final version:

```sh
python3 scripts/release-version.py check
git diff --check
```

Check signing in through other sites with the built browser and, for the APK,
on a phone with USB debugging. Both run 96 sign-ins over three loopback sites,
with and without service workers, and end with one line:

```sh
python3 scripts/check-sign-in.py --browser target/release/rabbithole
python3 scripts/check-sign-in.py --phone SERIAL
```

Build the delivered executables from that revision. Confirm their `--version`
and the full version on `about:home`; include the revision and checksums in the
artifact manifest. Update measured compatibility and performance records with
their date, corpus and conditions. Publishing a new version does not constitute
a fresh run of a historical benchmark.

The Android packager derives the version name and code from the workspace.
The 0.2.78 APK has `versionCode` 2300 so it can update the 0.2.77 APK
(code 2200). Each subsequent patch adds one to the code within a series.
Build test APKs with `RH_ANDROID_PREVIEW=isolated` for the separate preview
profile. If several test builds need to install in sequence, set
`RH_ANDROID_PREVIEW_CODE` to an increasing integer for each of those builds.
Leave both variables and `RH_APK_TEST` unset for a delivery.

Include `LICENSE`, `NOTICE`, `THIRD_PARTY_NOTICES` and the referenced bundled
license texts in distribution archives. The Android packager includes these
texts under `assets/licenses/` and verifies them after signing.

Review and commit the prepared changes, push, and publish the corresponding
artifacts. Retain the previous artifacts until the new downloads and checksums
have been verified. Do not reuse an earlier executable for the new version.

After publishing, `origin/main` may already point at the new delivery. To audit
that delivery without preparing the next one, pass the previous published
revision explicitly:

```sh
python3 scripts/release-version.py check --published-ref PREVIOUS_COMMIT
```

The helper changes only version fields; it does not verify API compatibility,
test results, benchmark freshness, or artifact contents on behalf of the release
checks above.

Its transaction and version-sequencing regressions use temporary Cargo/Git
workspaces and metadata only:

```sh
python3 -B -m unittest discover -s scripts/tests -p 'test_release_version.py' -v
```

## CI build and test profiles

CI builds the workspace and runs its browser smoke test with the production
`release` profile. Tests use the experimental `ci` profile, which inherits
`release` and overrides only `lto = false` and `codegen-units = 16`. This removes
cross-crate ThinLTO from the test executables while retaining release settings
such as optimization level and assertion behavior. Cargo may still perform
local LTO between a crate's codegen units.

`cargo test --workspace --profile ci` keeps Cargo's default target selection:
library/binary unit tests, integration tests, example build/link checks and
library documentation tests. Existing ignored tests remain ignored. The
production release build and smoke test continue to validate the delivered
browser's profile. Example linking is not replaced by `cargo check`.

CI sets both `RABBITHOLE_JIT` and `RH_WASM_JIT` for the two test runs.
The desktop release checks also start the actual browser and its children
on three loopback sites. They exercise cross-site frames, input, redirects,
opaque responses, local selections and the headless benchmark. Run them
from the workspace root with the renderer sandbox enabled.

```sh
cargo test --release --locked -p rabbithole --test isolated_frames -- --test-threads=1
```

On a Windows machine that is also used for other work, run these tests with
at most eight threads (`RUST_TEST_THREADS=8`) and let nothing else run, builds
and tests inside WSL included. Windows kept a run over SSH on the eight
efficiency cores of a machine with 20 logical processors, at normal priority
as well, while the others were almost idle. With 20 threads some tests ran out
of time in every run, and with seven busy processes beside them most did. The
published version behaved the same, so repeat such failures under these
conditions before looking for a cause in the code.

The workspace tests also exercise the file broker. To run those tests
separately on Windows, use a volume that supports NTFS directory junctions.

```sh
cargo test --profile ci --locked -p rabbithole --bin rabbithole local_file -- --test-threads=1
```

The tests create a temporary junction. The separate symbolic link check
can be skipped when the account lacks the privilege to create symlinks.

Build Windows x64 MSVC from the workspace root so Cargo reads the
`.cargo/config.toml` selection of `rust-lld.exe`. The renderer starts with
Win32k disabled and the browser resolves GUI imports on demand. Check both
paths. On an interactive desktop, launch the release executable in a clean
profile without `RH_MULTIPROCESS`, verify the home window and renderer, and
close the window. A headless invocation misses failures in GUI DLL loading.
Run `./scripts/check-windows-window.ps1` from PowerShell to check the native
window, the default renderer and normal shutdown. Use `-Browser` to select
a downloaded executable. The script runs a byte-verified temporary copy
in a path with spaces. Check the actual installation directory separately
if it has custom permissions. Windows x64 CI checks the loaded page title,
responsiveness and both exit codes with PowerShell and Windows PowerShell.
An interactive worker also checks visibility.
On a noninteractive desktop the script locates the window on the browser's
own threads and reports that visibility remains unverified.

Windows CI selects the static C runtime with
`RUSTFLAGS=-C target-feature=+crt-static` before restoring the build cache.
When packaging, inspect the delivered PE imports and verify that a separate
Visual C++ runtime DLL is not required. Run the native Windows smoke test on
that executable, alongside the checks above. Rust documents this option under
[static and dynamic C runtimes](https://doc.rust-lang.org/reference/linkage.html#static-and-dynamic-c-runtimes).

On x64 runners, CI also runs `jit_cli` with the production `release` profile
before uploading browser artifacts. The test launches the real executable in
separate processes with `--jit=off` and `--jit=on`, verifies their identical
JavaScript result, and requires named compilation and positive native entries
only in the enabled process. This validates the normal selector without a
`Realm::set_jit` override. ARM fallback does not prove native JIT execution.

The expected CI time saving has not been measured. Compare complete GitHub
runs before claiming an improvement; a changed profile also creates a separate
artifact cache on its first run. See the Cargo references for
[target selection](https://doc.rust-lang.org/cargo/commands/cargo-test.html#target-selection)
and [profile settings](https://doc.rust-lang.org/cargo/reference/profiles.html).

The history was rewritten on 5 December 2026 to attribute commits to the
`i234dev` account; [the mapping](history-rewrite-2026-12-05.md) translates
earlier commit identifiers cited in records and release manifests.
