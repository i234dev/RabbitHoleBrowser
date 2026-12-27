//! Platform font directory scanning. Only the table directory and the
//! `name`/`OS/2`/`head` tables are read for each file.

use super::sfnt::{face_offset, parse_info_with, rd16, rd32, table_directory, TableRecord};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SystemFace {
    pub path: PathBuf,
    pub index: u32,
    pub family: String,
    pub full_name: String,
    pub weight: u16,
    pub italic: bool,
}

/// Font directories for the current platform.
pub fn font_directories() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    if cfg!(target_os = "windows") {
        if let Some(w) = std::env::var_os("WINDIR") {
            dirs.push(PathBuf::from(w).join("Fonts"));
        } else {
            dirs.push(PathBuf::from("C:\\Windows\\Fonts"));
        }
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(l).join("Microsoft").join("Windows").join("Fonts"));
        }
    } else if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/System/Library/Fonts"));
        dirs.push(PathBuf::from("/Library/Fonts"));
        if let Some(h) = &home {
            dirs.push(h.join("Library").join("Fonts"));
        }
    } else if cfg!(target_os = "android") {
        dirs.push(PathBuf::from("/system/fonts"));
        dirs.push(PathBuf::from("/product/fonts"));
    } else {
        dirs.push(PathBuf::from("/usr/share/fonts"));
        dirs.push(PathBuf::from("/usr/local/share/fonts"));
        if let Some(h) = &home {
            dirs.push(h.join(".fonts"));
            dirs.push(h.join(".local").join("share").join("fonts"));
        }
    }
    dirs
}

/// A catalog installed by a process that cannot scan (see
/// [`crate::install_system_font_catalog`]); it replaces the scan.
static INSTALLED: std::sync::OnceLock<Vec<SystemFace>> = std::sync::OnceLock::new();

/// Make `faces` the result of [`scan_system_fonts`] from now on. False when a
/// catalog is already installed.
pub fn install_catalog(faces: Vec<SystemFace>) -> bool {
    INSTALLED.set(faces).is_ok()
}

/// Scan all platform directories. The result is cached for the process
/// (every thread with its own font context, e.g. one per browser tab,
/// reuses the first scan).
pub fn scan_system_fonts() -> Vec<SystemFace> {
    if let Some(installed) = INSTALLED.get() {
        return installed.clone();
    }
    static SCAN: std::sync::OnceLock<Vec<SystemFace>> = std::sync::OnceLock::new();
    SCAN.get_or_init(|| {
        let mut out = Vec::new();
        let directories = font_directories();
        #[cfg(target_os = "linux")]
        let answers = ask_fontconfig(&directories);
        for d in directories {
            scan_dir(&d, 0, &mut out);
        }
        #[cfg(target_os = "linux")]
        add_generic_aliases(&mut out, answers);
        out
    })
    .clone()
}

/// What fontconfig answers for the generic families, asked while the
/// directories are scanned: (generic, font file, family). Nothing where no
/// directory can be read: a sandboxed process.
#[cfg(target_os = "linux")]
fn ask_fontconfig(directories: &[PathBuf]) -> std::sync::mpsc::Receiver<(&'static str, String, String)> {
    let (tx, rx) = std::sync::mpsc::channel();
    if !crate::font::bundled_generics() && directories.iter().any(|d| std::fs::read_dir(d).is_ok()) {
        for generic in ["sans-serif", "serif", "monospace", "system-ui"] {
            let tx = tx.clone();
            let _ = std::thread::Builder::new().name("fontconfig".into()).spawn(move || {
                let out = std::process::Command::new("fc-match")
                    .args(["-f", "%{file}\n%{family[0]}", generic])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output();
                let Ok(out) = out else { return };
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some((file, family)) = text.split_once('\n') {
                    let _ = tx.send((generic, file.to_string(), family.trim().to_string()));
                }
            });
        }
    }
    rx
}

/// Register the faces of each family fontconfig chose under the name
/// `.generic <keyword>` too, which the candidate lists look up first. An
/// answer that takes long (fontconfig building its cache) is not waited for.
#[cfg(target_os = "linux")]
fn add_generic_aliases(faces: &mut Vec<SystemFace>, answers: std::sync::mpsc::Receiver<(&'static str, String, String)>) {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(200);
    let scanned = faces.len();
    while let Ok((generic, file, family)) = answers.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
        faces.extend(aliased_faces(&faces[..scanned], generic, &file, &family));
    }
}

/// The faces of the family `file` belongs to (else of `family`), renamed.
#[cfg(any(target_os = "linux", test))]
fn aliased_faces(faces: &[SystemFace], generic: &str, file: &str, family: &str) -> Vec<SystemFace> {
    let family = faces.iter().find(|f| f.path == Path::new(file)).map_or(family, |f| &f.family);
    faces.iter().filter(|f| f.family.eq_ignore_ascii_case(family))
        .map(|f| SystemFace { family: format!(".generic {generic}"), ..f.clone() })
        .collect()
}

fn scan_dir(dir: &Path, depth: usize, out: &mut Vec<SystemFace>) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_dir(&path, depth + 1, out);
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
        if !matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
            continue;
        }
        out.extend(read_faces(&path));
    }
}

/// Read the face descriptors of a font file without loading glyph data.
pub fn read_faces(path: &Path) -> Vec<SystemFace> {
    let mut out = Vec::new();
    let Ok(mut f) = File::open(path) else { return out };
    let mut head = vec![0u8; 4096];
    let n = match f.read(&mut head) {
        Ok(n) => n,
        Err(_) => return out,
    };
    head.truncate(n);
    if head.len() < 12 {
        return out;
    }
    let face_count = if &head[0..4] == b"ttcf" { rd32(&head, 8).unwrap_or(0).min(64) } else { 1 };
    for index in 0..face_count {
        let Some(base) = face_offset(&head, index) else { continue };
        // Directory may lie beyond the first 4 KiB in collections.
        let dir: Option<Vec<TableRecord>> = if base + 12 <= head.len() {
            let n = rd16(&head, base + 4).unwrap_or(0) as usize;
            if base + 12 + n * 16 <= head.len() {
                table_directory(&head, base)
            } else {
                read_range(&mut f, base as u64, 12 + n * 16).and_then(|d| table_directory(&d, 0))
            }
        } else {
            read_range(&mut f, base as u64, 12).and_then(|d| {
                let n = rd16(&d, 4)? as usize;
                read_range(&mut f, base as u64, 12 + n * 16).and_then(|d| table_directory(&d, 0))
            })
        };
        let Some(dir) = dir else { continue };
        let info = parse_info_with(&dir, |off, len| {
            let end = off as usize + len as usize;
            if end <= head.len() {
                Some(head[off as usize..end].to_vec())
            } else {
                read_range(&mut f, off as u64, len as usize)
            }
        });
        if let Some(i) = info {
            out.push(SystemFace { path: path.to_path_buf(), index, family: i.family, full_name: i.full_name, weight: i.weight, italic: i.italic });
        }
    }
    out
}

fn read_range(f: &mut File, off: u64, len: usize) -> Option<Vec<u8>> {
    if len > 16 * 1024 * 1024 {
        return None;
    }
    f.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generic_alias_takes_every_face_of_the_chosen_family() {
        let face = |path: &str, family: &str, weight| SystemFace {
            path: path.into(), index: 0, family: family.into(), full_name: format!("{family} {weight}"), weight, italic: false,
        };
        let faces = [face("/f/a.ttf", "Alpha", 400), face("/f/b.ttf", "Beta", 400), face("/f/bb.ttf", "Beta", 700)];
        let got = |file, family| -> Vec<(String, u16)> {
            aliased_faces(&faces, "serif", file, family).into_iter().map(|f| (f.family, f.weight)).collect()
        };
        let beta = vec![(".generic serif".to_string(), 400), (".generic serif".to_string(), 700)];
        assert_eq!(got("/f/b.ttf", "Other name"), beta);
        assert_eq!(got("/elsewhere/b.ttf", "beta"), beta);
        assert!(got("/elsewhere/c.ttf", "Gamma").is_empty());
    }
}
