//! Represent an edit to a serialized store as one UTF-8 byte range.
//! The caller verifies the database revision before applying the range.

use super::{invalid_snapshot, MAX_ORIGIN_BYTES};
use crate::IdbStoreUpdate;
use std::{io, sync::Arc};

impl IdbStoreUpdate {
    pub(super) fn between(old: &str, new: &str) -> Self {
        // Slice at character boundaries even when the first or last differing
        // byte falls in the middle of a multibyte character.
        let mut start = old
            .bytes()
            .zip(new.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
            start -= 1;
        }
        let mut suffix = old[start..]
            .bytes()
            .rev()
            .zip(new[start..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix)
        {
            suffix -= 1;
        }
        // Both forms have one tag and one string. A range adds two u64 offsets.
        if start + suffix <= 16 {
            return Self::Replace(new.to_owned());
        }
        Self::Splice {
            start: start as u64,
            end: (old.len() - suffix) as u64,
            value: new[start..new.len() - suffix].to_owned(),
        }
    }

    pub(super) fn payload_len(&self) -> usize {
        match self {
            Self::Replace(value) | Self::Splice { value, .. } => value.len(),
        }
    }

    pub(super) fn apply(self, old: &Arc<str>) -> io::Result<Arc<str>> {
        let (start, end, value) = match self {
            Self::Replace(value) => return Ok(Arc::from(value)),
            Self::Splice { start, end, value } => (start, end, value),
        };
        let start = usize::try_from(start).map_err(|_| invalid_snapshot())?;
        let end = usize::try_from(end).map_err(|_| invalid_snapshot())?;
        let removed = old.get(start..end).ok_or_else(invalid_snapshot)?;
        let size = (old.len() - removed.len())
            .checked_add(value.len())
            .ok_or_else(invalid_snapshot)?;
        if size > MAX_ORIGIN_BYTES {
            return Err(invalid_snapshot());
        }
        if removed == value {
            return Ok(Arc::clone(old));
        }
        let mut bytes = String::with_capacity(size);
        bytes.push_str(&old[..start]);
        bytes.push_str(&value);
        bytes.push_str(&old[end..]);
        Ok(Arc::from(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexeddb_store_edit_handles_character_boundaries_and_size_changes() {
        let prefix = "common part long enough:";
        for (old, new) in [
            ("abc", "xyz"),
            ("", "value"),
            ("value", ""),
            ("", ""),
            ("é-an-extended-common-ending", "ê-an-extended-common-ending"),
            ("Á-an-extended-common-ending", "ā-an-extended-common-ending"),
            ("ø", "ø"),
            ("change 🐦 and 🐈", "change 🐥 and 🐈"),
        ] {
            for before in ["", prefix] {
                let old = Arc::<str>::from(format!("{before}{old}"));
                let new = format!("{before}{new}");
                assert_eq!(
                    &*IdbStoreUpdate::between(&old, &new).apply(&old).unwrap(),
                    new
                );
            }
        }
        let old = Arc::<str>::from("x".repeat(1024));
        let sparse = format!("{}abc{}", &old[..400], &old[401..]);
        assert!(matches!(IdbStoreUpdate::between(&old, &sparse),
            IdbStoreUpdate::Splice { start: 400, end: 401, value } if value == "abc"));
        assert!(matches!(
            IdbStoreUpdate::between("abc", "def"),
            IdbStoreUpdate::Replace(_)
        ));
        let old = Arc::<str>::from("éα");
        for (start, end) in [(1, 2), (0, 3), (4, 2), (0, u64::MAX)] {
            let change = IdbStoreUpdate::Splice {
                start,
                end,
                value: String::new(),
            };
            assert!(change.apply(&old).is_err());
        }
    }
}
