//! Runtime choices of the compositor, read once: environment variables
//! `RH_GPU_TEXTURES` (`tiles|big|array`), `RH_GPU_ATLAS` (`0|1`),
//! `RH_GPU_UPLOAD` (`direct|pbo`); on Android the system properties
//! `debug.rabbithole.gpu_textures`, `gpu_atlas` and `gpu_upload`.

use std::sync::OnceLock;

use super::plan::GpuConfig;

/// The configuration of this process.
pub fn config() -> GpuConfig {
    static CONFIG: OnceLock<GpuConfig> = OnceLock::new();
    *CONFIG.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let (te, ae, ue) = (var("RH_GPU_TEXTURES"), var("RH_GPU_ATLAS"), var("RH_GPU_UPLOAD"));
        let (tp, ap, up) = (
            super::android_property("debug.rabbithole.gpu_textures"),
            super::android_property("debug.rabbithole.gpu_atlas"),
            super::android_property("debug.rabbithole.gpu_upload"),
        );
        GpuConfig::parse([te.as_deref(), tp.as_deref()], [ae.as_deref(), ap.as_deref()], [ue.as_deref(), up.as_deref()])
    })
}
