//! What the driver is and can do, as plain data, and whether that is enough to
//! serve the limits the pages are told.

// One private vector per active sampler in addition to the page's limit.
const SAMPLER_VECTORS: i32 = crate::MAX_TEXTURE_UNITS as i32;

/// Limits the device must meet to support what we advertise.
const NEEDED: [(&str, u32, i32); 18] = [
    ("MAX_TEXTURE_SIZE", 0x0D33, 4096),
    ("MAX_CUBE_MAP_TEXTURE_SIZE", 0x851C, 4096),
    ("MAX_RENDERBUFFER_SIZE", 0x84E8, 4096),
    ("MAX_3D_TEXTURE_SIZE", 0x8073, 2048),
    ("MAX_ARRAY_TEXTURE_LAYERS", 0x88FF, 256),
    ("MAX_TEXTURE_IMAGE_UNITS", 0x8872, 16),
    ("MAX_VERTEX_TEXTURE_IMAGE_UNITS", 0x8B4C, 16),
    ("MAX_COMBINED_TEXTURE_IMAGE_UNITS", 0x8B4D, 32),
    ("MAX_VERTEX_ATTRIBS", 0x8869, 16),
    ("MAX_VERTEX_UNIFORM_VECTORS", 0x8DFB, 256 + SAMPLER_VECTORS),
    ("MAX_FRAGMENT_UNIFORM_VECTORS", 0x8DFD, 224 + SAMPLER_VECTORS),
    ("MAX_VARYING_VECTORS", 0x8DFC, 15),
    ("MAX_DRAW_BUFFERS", 0x8824, 4),
    ("MAX_COLOR_ATTACHMENTS", 0x8CDF, 4),
    ("MAX_UNIFORM_BUFFER_BINDINGS", 0x8A2F, 24),
    ("MAX_UNIFORM_BLOCK_SIZE", 0x8A30, 16384),
    ("MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS", 0x8C8B, 4),
    ("MAX_SAMPLES", 0x8D57, 4),
];
const UNIFORM_BUFFER_OFFSET_ALIGNMENT: u32 = 0x8A34;

/// Extensions whose lack rules the device out: every page is offered float
/// render targets. Without `GL_OES_texture_float_linear` the page is not
/// offered that extension (`Context::float_linear`).
const NEEDED_EXTENSIONS: [&str; 1] = ["GL_EXT_color_buffer_float"];

#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub version: String,
    pub glsl: String,
    /// For our own logs and tools: never shown to a page.
    pub vendor: String,
    pub renderer: String,
    /// (name, value) of every limit in the order of the table above.
    pub limits: Vec<(&'static str, i32)>,
    pub uniform_offset_alignment: i32,
    pub extensions: Vec<String>,
    pub robust_context: bool,
    pub surfaceless: bool,
    pub reset_status: bool,
}

impl Probe {
    pub(crate) const fn queries() -> (&'static [(&'static str, u32, i32)], u32) {
        (&NEEDED, UNIFORM_BUFFER_OFFSET_ALIGNMENT)
    }
    pub fn limit(&self, name: &str) -> i32 {
        self.limits.iter().find(|l| l.0 == name).map_or(0, |l| l.1)
    }
    pub fn has_extension(&self, name: &str) -> bool {
        self.extensions.iter().any(|e| e == name)
    }
    /// Why the device cannot serve what we advertise; empty when it can.
    pub fn shortfalls(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (name, _, needed) in NEEDED {
            if self.limit(name) < needed {
                out.push(format!("{name} is {}, below {needed}", self.limit(name)));
            }
        }
        // Buffer ranges are bound at any multiple of 256.
        if !(1..=256).contains(&self.uniform_offset_alignment) || 256 % self.uniform_offset_alignment != 0 {
            out.push(format!("UNIFORM_BUFFER_OFFSET_ALIGNMENT is {}", self.uniform_offset_alignment));
        }
        // Ours are the first checks on every range; these are the last.
        if !self.robust_context || !self.reset_status {
            out.push("no robust access, or no word of a reset".into());
        }
        for name in NEEDED_EXTENSIONS {
            if !self.has_extension(name) {
                out.push(format!("lacks {name}"));
            }
        }
        out
    }
}

impl std::fmt::Display for Probe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "version: {}\nshading language: {}\nvendor: {}\nrenderer: {}", self.version, self.glsl, self.vendor, self.renderer)?;
        writeln!(f, "robust context: {}\nsurfaceless: {}\nreset status: {}", self.robust_context, self.surfaceless, self.reset_status)?;
        for (name, value) in &self.limits {
            writeln!(f, "{name}: {value}")?;
        }
        writeln!(f, "UNIFORM_BUFFER_OFFSET_ALIGNMENT: {}", self.uniform_offset_alignment)?;
        writeln!(f, "extensions ({}): {}", self.extensions.len(), self.extensions.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_device_at_our_limits_serves_and_one_below_says_why() {
        let mut p = Probe {
            limits: NEEDED.iter().map(|&(n, _, v)| (n, v)).collect(),
            uniform_offset_alignment: 256,
            robust_context: true,
            reset_status: true,
            extensions: NEEDED_EXTENSIONS.iter().map(|e| e.to_string()).collect(),
            ..Probe::default()
        };
        assert_eq!(p.shortfalls(), Vec::<String>::new());
        p.limits[0].1 = 2048;
        p.extensions.pop();
        p.uniform_offset_alignment = 512;
        p.reset_status = false;
        assert_eq!(p.shortfalls().len(), 4);
        (p.reset_status, p.robust_context) = (true, false);
        assert_eq!(p.shortfalls().len(), 4);
    }
}
