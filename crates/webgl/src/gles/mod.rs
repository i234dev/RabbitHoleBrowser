//! The device that keeps the pixels on a GPU, through OpenGL ES 3.0 (`glow`)
//! and EGL. See [`crate::device`] for what it must do.
//!
//! Where there is no EGL the module still compiles and says "not available".
mod device;
mod egl;
mod objects;
mod probe;
mod state;

pub use device::Options;
pub use probe::Probe;

use crate::Context;
use device::GlesDevice;

/// What the device here is and can do, whether or not it is enough.
pub fn probe() -> Result<Probe, String> {
    let device = GlesDevice::new(Options { allow_shortfalls: true, ..Options::default() })?;
    Ok(device.probe().clone())
}

/// A context whose pixels the GPU keeps, with a device of its own on this
/// thread. It must be used, and dropped, on this thread.
pub fn context(width: u32, height: u32, webgl2: bool, options: Options) -> Result<Context, String> {
    let device = GlesDevice::new(options)?;
    Context::new_remote(width, height, webgl2, Box::new(device)).map_err(|e| format!("context: {e}"))
}

/// The driver's compiler and linker alone, for checking shader texts.
pub struct Compiler(GlesDevice);

impl Compiler {
    pub fn new() -> Result<Compiler, String> {
        GlesDevice::new(Options { allow_shortfalls: true, ..Options::default() }).map(Compiler)
    }

    /// Compiles and links one pair; `Err` holds the driver's log.
    pub fn check(&mut self, vertex: &str, fragment: &str) -> Result<(), String> {
        self.0.check_pair(vertex, fragment)
    }
}
