//! `@color-profile` (CSS Color 5 §9): ICC profiles that `color(--name …)`
//! converts from. Only RGB matrix/TRC profiles (ICC v2 and v4, the
//! display profiles in practice) are understood: three colorant tags
//! (`rXYZ`, `gXYZ`, `bXYZ`, in the D50 profile connection space) and three
//! tone curves (`rTRC`, `gTRC`, `bTRC`, `curv` or `para`).
//!
//! Profiles are fetched by the engine like web fonts and registered here by
//! absolute URL; a cascade maps the document's profile names to URLs.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

/// A tone reproduction curve: encoded component in 0..=1 to linear light.
#[derive(Debug, Clone, PartialEq)]
pub enum Curve {
    Identity,
    Gamma(f64),
    /// Sampled curve, evenly spaced over 0..=1 (`curv` with 2+ entries).
    Table(Vec<f64>),
    /// `para` function type 0..=4 with its parameters (g, a, b, c, d, e, f).
    Param(u16, [f64; 7]),
}

impl Curve {
    pub fn eval(&self, x: f64) -> f64 {
        // Extended values mirror around zero, like the predefined spaces.
        let (s, x) = (x.signum(), x.abs());
        let y = match self {
            Curve::Identity => x,
            Curve::Gamma(g) => x.powf(*g),
            Curve::Table(t) => {
                if x >= 1.0 {
                    // Extend past 1 along the last segment.
                    let n = t.len() - 1;
                    t[n] + (x - 1.0) * (t[n] - t[n - 1]) * n as f64
                } else {
                    let p = x * (t.len() - 1) as f64;
                    let i = p.floor() as usize;
                    let f = p - i as f64;
                    t[i] + (t[(i + 1).min(t.len() - 1)] - t[i]) * f
                }
            }
            Curve::Param(kind, [g, a, b, c, d, e, f]) => match kind {
                0 => x.powf(*g),
                1 => if x >= -b / a { (a * x + b).max(0.0).powf(*g) } else { 0.0 },
                2 => if x >= -b / a { (a * x + b).max(0.0).powf(*g) + c } else { *c },
                3 => if x >= *d { (a * x + b).max(0.0).powf(*g) } else { c * x },
                _ => if x >= *d { (a * x + b).max(0.0).powf(*g) + e } else { c * x + f },
            },
        };
        s * y
    }
}

/// An RGB matrix/TRC profile.
#[derive(Debug, Clone, PartialEq)]
pub struct IccProfile {
    /// Columns are the red, green and blue colorants (XYZ, D50).
    pub to_xyz_d50: [f64; 9],
    pub curves: [Curve; 3],
}

impl IccProfile {
    /// XYZ (D50) of `rgb` in this profile.
    pub fn to_xyz_d50(&self, rgb: [f64; 3]) -> [f64; 3] {
        let l = [self.curves[0].eval(rgb[0]), self.curves[1].eval(rgb[1]), self.curves[2].eval(rgb[2])];
        let m = &self.to_xyz_d50;
        [
            m[0] * l[0] + m[1] * l[1] + m[2] * l[2],
            m[3] * l[0] + m[4] * l[1] + m[5] * l[2],
            m[6] * l[0] + m[7] * l[1] + m[8] * l[2],
        ]
    }
}

fn be_u16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn be_u32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn s15f16(d: &[u8], at: usize) -> Option<f64> {
    Some(f64::from(be_u32(d, at)? as i32) / 65536.0)
}

/// Parse an ICC profile; `None` unless it is an RGB matrix/TRC profile.
pub fn parse_icc(d: &[u8]) -> Option<IccProfile> {
    if d.len() < 132 || d.get(36..40)? != b"acsp" || d.get(16..20)? != b"RGB " || d.get(20..24)? != b"XYZ " {
        return None;
    }
    let count = be_u32(d, 128)? as usize;
    let mut tags: HashMap<[u8; 4], (usize, usize)> = HashMap::new();
    for i in 0..count.min(256) {
        let at = 132 + i * 12;
        let sig: [u8; 4] = d.get(at..at + 4)?.try_into().ok()?;
        let (off, len) = (be_u32(d, at + 4)? as usize, be_u32(d, at + 8)? as usize);
        if off.checked_add(len)? > d.len() {
            return None;
        }
        tags.insert(sig, (off, len));
    }
    let xyz = |sig: &[u8; 4]| -> Option<[f64; 3]> {
        let &(off, len) = tags.get(sig)?;
        if len < 20 || d.get(off..off + 4)? != b"XYZ " {
            return None;
        }
        Some([s15f16(d, off + 8)?, s15f16(d, off + 12)?, s15f16(d, off + 16)?])
    };
    let curve = |sig: &[u8; 4]| -> Option<Curve> {
        let &(off, _) = tags.get(sig)?;
        match d.get(off..off + 4)? {
            b"curv" => {
                let n = be_u32(d, off + 8)? as usize;
                match n {
                    0 => Some(Curve::Identity),
                    1 => Some(Curve::Gamma(f64::from(be_u16(d, off + 12)?) / 256.0)),
                    _ => {
                        let t: Option<Vec<f64>> = (0..n).map(|i| be_u16(d, off + 12 + 2 * i).map(|v| f64::from(v) / 65535.0)).collect();
                        Some(Curve::Table(t?))
                    }
                }
            }
            b"para" => {
                let kind = be_u16(d, off + 8)?;
                let n = match kind {
                    0 => 1,
                    1 => 3,
                    2 => 4,
                    3 => 5,
                    4 => 7,
                    _ => return None,
                };
                let mut p = [0.0; 7];
                for (i, v) in p.iter_mut().enumerate().take(n) {
                    *v = s15f16(d, off + 12 + 4 * i)?;
                }
                if matches!(kind, 1 | 2) && p[1] == 0.0 {
                    return None;
                }
                Some(Curve::Param(kind, p))
            }
            _ => None,
        }
    };
    let (r, g, b) = (xyz(b"rXYZ")?, xyz(b"gXYZ")?, xyz(b"bXYZ")?);
    Some(IccProfile {
        to_xyz_d50: [r[0], g[0], b[0], r[1], g[1], b[1], r[2], g[2], b[2]],
        curves: [curve(b"rTRC")?, curve(b"gTRC")?, curve(b"bTRC")?],
    })
}

/// Profiles by absolute URL (`None`: fetched, but not usable).
fn registry() -> &'static Mutex<HashMap<String, Option<Arc<IccProfile>>>> {
    static R: OnceLock<Mutex<HashMap<String, Option<Arc<IccProfile>>>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Has `url` been fetched (usable or not)?
pub fn is_registered(url: &str) -> bool {
    registry().lock().unwrap().contains_key(url)
}

/// Register the fetched profile at `url`; true when it is usable.
pub fn register(url: &str, data: Option<&[u8]>) -> bool {
    let p = data.and_then(parse_icc).map(Arc::new);
    let ok = p.is_some();
    registry().lock().unwrap().insert(url.to_string(), p);
    ok
}

rabbithole_tls::thread_local! {
    /// The document's `@color-profile` names (`--name`) and their URLs,
    /// while its cascade runs.
    static NAMES: std::cell::RefCell<Rc<HashMap<String, String>>> = std::cell::RefCell::new(Rc::new(HashMap::new()));
}

pub(crate) fn set_names(names: Rc<HashMap<String, String>>) {
    NAMES.with(|n| *n.borrow_mut() = names);
}

/// The loaded profile the cascade's `--name` refers to.
pub(crate) fn lookup(name: &str) -> Option<Arc<IccProfile>> {
    let url = NAMES.with(|n| n.borrow().get(name).cloned())?;
    registry().lock().unwrap().get(&url).cloned().flatten()
}

/// `@color-profile` rules of `author`: (name, absolute URL), last wins.
pub fn collect(author: &[rabbithole_css::Stylesheet], env: &rabbithole_css::MediaEnv, opts: &crate::StyleOptions) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for sheet in author {
        sheet.visit_active_rules_with_base(env, &mut |rule, base| {
            let rabbithole_css::Rule::ColorProfile { name, declarations } = rule else { return };
            let Some(src) = declarations.iter().rev().find(|d| d.name == "src") else { return };
            let comps = crate::values::components(&src.value);
            let Some(raw) = comps.first().and_then(|c| crate::cascade::url_of(c)) else { return };
            let Some(url) = (opts.resolve_url)(base.unwrap_or(opts.document_base), &raw) else { return };
            out.retain(|(n, _)| n != name);
            out.push((name.to_string(), url));
        });
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal matrix/TRC profile: `colorants` columns and one curve tag
    /// shared by the three channels.
    pub(crate) fn profile(colorants: [[f64; 3]; 3], curve: &[u8]) -> Vec<u8> {
        let mut tags: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        for (sig, c) in [(*b"rXYZ", colorants[0]), (*b"gXYZ", colorants[1]), (*b"bXYZ", colorants[2])] {
            let mut t = b"XYZ \0\0\0\0".to_vec();
            for v in c {
                t.extend(((v * 65536.0).round() as i32).to_be_bytes());
            }
            tags.push((sig, t));
        }
        for sig in [*b"rTRC", *b"gTRC", *b"bTRC"] {
            tags.push((sig, curve.to_vec()));
        }
        let mut d = vec![0u8; 128];
        d[12..16].copy_from_slice(b"mntr");
        d[16..20].copy_from_slice(b"RGB ");
        d[20..24].copy_from_slice(b"XYZ ");
        d[36..40].copy_from_slice(b"acsp");
        d.extend((tags.len() as u32).to_be_bytes());
        let mut off = 132 + tags.len() * 12;
        let mut body: Vec<u8> = Vec::new();
        for (sig, t) in &tags {
            d.extend(sig);
            d.extend((off as u32).to_be_bytes());
            d.extend((t.len() as u32).to_be_bytes());
            off += t.len();
            body.extend(t);
        }
        d.extend(body);
        d
    }

    #[test]
    fn matrix_trc_profiles_parse() {
        let gamma = [b"curv".as_slice(), &[0, 0, 0, 0, 0, 0, 0, 1, 2, 0x33]].concat();
        let p = parse_icc(&profile([[0.4, 0.2, 0.02], [0.35, 0.7, 0.1], [0.15, 0.06, 0.7]], &gamma)).unwrap();
        assert!((p.to_xyz_d50[0] - 0.4).abs() < 1e-4 && (p.to_xyz_d50[3] - 0.2).abs() < 1e-4 && (p.to_xyz_d50[1] - 0.35).abs() < 1e-4);
        assert_eq!(p.curves[0], Curve::Gamma(2.0 + 0x33 as f64 / 256.0));
        let table = [b"curv".as_slice(), &[0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0x40, 0, 0xff, 0xff]].concat();
        let p = parse_icc(&profile([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], &table)).unwrap();
        assert!((p.curves[1].eval(0.25) - 0.25 * 0x4000 as f64 / 65535.0 * 2.0).abs() < 1e-6);
        // sRGB's parametric curve (type 3).
        let mut para = b"para\0\0\0\0\0\x03\0\0".to_vec();
        for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
            para.extend(((v * 65536.0f64).round() as i32).to_be_bytes());
        }
        let p = parse_icc(&profile([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], &para)).unwrap();
        assert!((p.curves[2].eval(0.6) - crate::color_spaces::gamma_decode(0.6)).abs() < 1e-4);
        assert!(parse_icc(b"not a profile").is_none());
    }
}
