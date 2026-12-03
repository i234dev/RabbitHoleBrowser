//! Unicode normalization (UAX #15) over code points.
//!
//! Decompose recursively, reorder combining marks stably, then compose without
//! crossing a blocked mark. Values that are not scalar values (isolated UTF-16
//! surrogates) have no data and act as starters.

#[path = "normalization_data.rs"]
mod data;

const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

/// Canonical_Combining_Class of a code point.
pub fn combining_class(cp: u32) -> u8 {
    if cp < 0x300 { return 0; }
    let i = data::COMBINING.partition_point(|&(_, end, _)| end < cp);
    match data::COMBINING.get(i) {
        Some(&(start, _, class)) if start <= cp => class,
        _ => 0,
    }
}

fn decompose(cp: u32, compatibility: bool, out: &mut Vec<u32>) {
    if (S_BASE..S_BASE + S_COUNT).contains(&cp) {
        let s = cp - S_BASE;
        out.push(L_BASE + s / N_COUNT);
        out.push(V_BASE + (s % N_COUNT) / T_COUNT);
        let tail = s % T_COUNT;
        if tail != 0 { out.push(T_BASE + tail); }
        return;
    }
    if let Ok(i) = data::DECOMPOSITIONS.binary_search_by_key(&cp, |entry| entry.0) {
        let (_, offset, len, compat) = data::DECOMPOSITIONS[i];
        if !compat || compatibility {
            for &part in &data::DECOMPOSED[offset as usize..offset as usize + len as usize] {
                decompose(part, compatibility, out);
            }
            return;
        }
    }
    out.push(cp);
}

fn compose_pair(starter: u32, next: u32) -> Option<u32> {
    if (L_BASE..L_BASE + L_COUNT).contains(&starter) && (V_BASE..V_BASE + V_COUNT).contains(&next) {
        return Some(S_BASE + ((starter - L_BASE) * V_COUNT + next - V_BASE) * T_COUNT);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&starter) && (starter - S_BASE) % T_COUNT == 0
        && (T_BASE + 1..T_BASE + T_COUNT).contains(&next) {
        return Some(starter + next - T_BASE);
    }
    let key = ((starter as u64) << 21) | next as u64;
    data::COMPOSITIONS.binary_search_by_key(&key, |entry| entry.0).ok().map(|i| data::COMPOSITIONS[i].1)
}

/// Normalize code points: `compatibility` selects NFK*, `composition` NF*C.
pub fn normalize(code_points: impl IntoIterator<Item = u32>, compatibility: bool, composition: bool) -> Vec<u32> {
    let code_points = code_points.into_iter();
    let mut decomposed = Vec::with_capacity(code_points.size_hint().0);
    for cp in code_points {
        decompose(cp, compatibility, &mut decomposed);
    }
    // Each starter is a reordering barrier, as is every isolated surrogate.
    // Stable sorting keeps equal-class marks in their original order and
    // avoids quadratic insertion on adversarial runs of combining characters.
    let mut start = 0;
    for i in 0..decomposed.len() {
        if combining_class(decomposed[i]) == 0 {
            decomposed[start..i].sort_by_key(|&cp| combining_class(cp));
            start = i + 1;
        }
    }
    decomposed[start..].sort_by_key(|&cp| combining_class(cp));
    if composition {
        let mut composed = Vec::with_capacity(decomposed.len());
        let mut starter: Option<usize> = None;
        let mut previous_class = 0;
        for cp in decomposed {
            let class = combining_class(cp);
            let pair = starter.filter(|_| previous_class == 0 || previous_class < class)
                .and_then(|index| compose_pair(composed[index], cp).map(|result| (index, result)));
            if let Some((index, result)) = pair {
                composed[index] = result;
                // The consumed mark cannot block another composition.
            } else {
                if class == 0 { starter = Some(composed.len()); }
                composed.push(cp);
                previous_class = class;
            }
        }
        composed
    } else {
        decomposed
    }
}

/// NFC of a string. Code points below U+0300 never change under NFC, so
/// such strings are returned without table lookups.
pub fn nfc(s: &str) -> String {
    if s.chars().all(|c| (c as u32) < 0x300) {
        return s.to_owned();
    }
    normalize(s.chars().map(|c| c as u32), false, true).into_iter().filter_map(char::from_u32).collect()
}

/// Is the string in Normalization Form C?
pub fn is_nfc(s: &str) -> bool {
    s.chars().all(|c| (c as u32) < 0x300) || nfc(s) == s
}

#[cfg(test)]
mod tests {
    use super::{is_nfc, nfc};

    #[test]
    fn nfc_of_strings() {
        assert_eq!(nfc("a\u{0300}"), "\u{00E0}");
        assert_eq!(nfc("\u{05D0}\u{0308}"), "\u{05D0}\u{0308}");
        assert_eq!(nfc("\u{1100}\u{1161}"), "\u{AC00}");
        assert_eq!(nfc("plain.ascii"), "plain.ascii");
        assert!(is_nfc("\u{00E0}"));
        assert!(!is_nfc("a\u{0300}"));
        assert!(!is_nfc("\u{2126}"));
    }
}
