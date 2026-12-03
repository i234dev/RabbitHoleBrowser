//! Unicode normalization over ECMAScript UTF-16 strings (UAX #15).
//!
//! The algorithm and data live in rabbithole-unicode; this adapter decodes
//! surrogate pairs and keeps unpaired surrogates as code units, which act as
//! starters. No lossy UTF-8 conversion is used.

pub(crate) fn normalize(units: &[u16], form: &str) -> Vec<u16> {
    let compatibility = matches!(form, "NFKC" | "NFKD");
    let composition = matches!(form, "NFC" | "NFKC");
    let code_points = char::decode_utf16(units.iter().copied())
        .map(|r| r.map(|c| c as u32).unwrap_or_else(|e| e.unpaired_surrogate() as u32));
    let code_points = rabbithole_unicode::normalization::normalize(code_points, compatibility, composition);
    let mut out = Vec::with_capacity(units.len());
    for cp in code_points {
        if cp <= 0xFFFF {
            out.push(cp as u16);
        } else {
            out.push(0xD800 + ((cp - 0x10000) >> 10) as u16);
            out.push(0xDC00 + ((cp - 0x10000) & 0x3FF) as u16);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::normalize;

    fn text(input: &str, form: &str) -> String {
        String::from_utf16(&normalize(&input.encode_utf16().collect::<Vec<_>>(), form)).unwrap()
    }

    #[test]
    fn composition_exclusions_reordering_and_compatibility() {
        assert_eq!(text("\u{1E9B}\u{0323}", "NFD"), "\u{017F}\u{0323}\u{0307}");
        assert_eq!(text("\u{1E9B}\u{0323}", "NFKC"), "\u{1E69}");
        assert_eq!(text("\u{1E9B}\u{0323}", "NFKD"), "s\u{0323}\u{0307}");
        assert_eq!(text("\u{0958}\u{0344}\u{2126}", "NFC"), "\u{0915}\u{093C}\u{0308}\u{0301}\u{03A9}");
        assert_eq!(text("\u{0315}\u{0300}A", "NFD"), "\u{0300}\u{0315}A");
        assert_eq!(text("A\u{0305}\u{0301}", "NFC"), "A\u{0305}\u{0301}");
        assert_eq!(text("A\u{030A}\u{0301}", "NFC"), "\u{01FA}");
        assert_eq!(text("\u{FB03}\u{FF21}", "NFKC"), "ffiA");
    }

    #[test]
    fn hangul_supplementary_and_unpaired_surrogates() {
        assert_eq!(text("\u{1100}\u{1161}\u{11A8}", "NFC"), "\u{AC01}");
        assert_eq!(text("\u{AC01}", "NFD"), "\u{1100}\u{1161}\u{11A8}");
        assert_eq!(text("\u{1D15E}", "NFC"), "\u{1D157}\u{1D165}");
        let units = [0xD800, 0x0041, 0x030A, 0xDC00, 0x0301, 0xD83D, 0xDE00];
        assert_eq!(normalize(&units, "NFC"), [0xD800, 0x00C5, 0xDC00, 0x0301, 0xD83D, 0xDE00]);
    }

    #[test]
    #[ignore = "external Unicode 17 conformance corpus; set NORMALIZATION_TEST_FILE"]
    fn unicode_normalization_conformance() {
        let file = std::env::var("NORMALIZATION_TEST_FILE").expect("NORMALIZATION_TEST_FILE");
        let source = std::fs::read_to_string(file).unwrap();
        assert!(source.starts_with("# NormalizationTest-17.0.0.txt"));
        let mut rows = 0;
        for (line_index, line) in source.lines().enumerate() {
            let line = line.split('#').next().unwrap().trim();
            if line.is_empty() || line.starts_with('@') { continue; }
            let columns: Vec<Vec<u16>> = line.split(';').take(5).map(|col| {
                col.split_whitespace().flat_map(|cp| {
                    let cp = u32::from_str_radix(cp, 16).unwrap();
                    let mut encoded = [0; 2];
                    char::from_u32(cp).unwrap().encode_utf16(&mut encoded).to_vec()
                }).collect()
            }).collect();
            assert_eq!(columns.len(), 5);
            for i in 0..5 {
                for (form, expected) in [("NFC", if i < 3 { 1 } else { 3 }), ("NFD", if i < 3 { 2 } else { 4 }), ("NFKC", 3), ("NFKD", 4)] {
                    assert_eq!(normalize(&columns[i], form), columns[expected], "line {} column {} form {}", line_index + 1, i + 1, form);
                }
            }
            rows += 1;
        }
        assert_eq!(rows, 20034, "the pinned Unicode 17 corpus must be complete");
    }
}
