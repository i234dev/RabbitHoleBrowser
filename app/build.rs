// Embeds the application icon into the Windows executable (MSVC only): the
// linker converts the compiled resource file into the .rsrc section.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let res: PathBuf = [env!("CARGO_MANIFEST_DIR"), "..", "assets", "icon", "rabbithole.res"].iter().collect();
    println!("cargo:rerun-if-changed={}", res.display());
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if windows && msvc {
        // The renderer starts with Win32k disabled. GUI DLL initialization
        // must wait until the browser actually calls a windowing function.
        println!("cargo:rustc-link-lib=delayimp");
        for dll in ["user32", "gdi32", "shell32", "ole32", "oleaut32", "uxtheme", "imm32", "dwmapi"] {
            println!("cargo:rustc-link-arg-bin=rabbithole=/DELAYLOAD:{dll}.dll");
        }
        let res = res.canonicalize().expect("assets/icon/rabbithole.res is missing");
        println!("cargo:rustc-link-arg-bin=rabbithole={}", res.display());
    }
}
