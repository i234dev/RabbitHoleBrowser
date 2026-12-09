//! Compact lookup structures shared by the network index and the cosmetic
//! filters: an open-addressing slot table of `u32` values and a string
//! multimap (key bytes in one arena, value ids in one array).

/// FNV-1a over the concatenation of `parts`, finished with a 64-bit mixer
/// (the high bits choose the slot, the low byte is the slot tag).
pub(crate) fn hash_parts(parts: &[&[u8]]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for p in parts {
        for &b in *p {
            h = (h ^ b as u64).wrapping_mul(0x100000001b3);
        }
    }
    mix(h)
}

pub(crate) fn mix(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51afd7ed558ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ceb9fe1a85ec53);
    h ^ (h >> 33)
}

/// Open addressing with linear probing over `u32` slots. A slot holds
/// `value + 1` (0 = empty); when the values are small an 8-bit tag of the
/// hash sits in the top byte so most mismatching probes cost no memory access
/// outside the slot array. Entries with the same hash stay in insertion
/// order along the probe path.
#[derive(Default)]
pub(crate) struct Slots {
    v: Box<[u32]>,
    tagged: bool,
}

impl Slots {
    /// Room for `n` entries whose values are all `<= max_value`.
    pub fn new(n: usize, max_value: usize) -> Slots {
        let size = if n == 0 { 0 } else { n + n / 2 + 1 };
        Slots {
            v: vec![0u32; size].into_boxed_slice(),
            tagged: max_value + 1 < (1 << 24) - 1,
        }
    }

    fn home(&self, h: u64) -> usize {
        ((h as u128 * self.v.len() as u128) >> 64) as usize
    }

    pub fn insert(&mut self, h: u64, value: usize) {
        let mut i = self.home(h);
        let s = if self.tagged {
            (((h & 0xff) as u32) << 24) | (value as u32 + 1)
        } else {
            value as u32 + 1
        };
        while self.v[i] != 0 {
            i += 1;
            if i == self.v.len() {
                i = 0;
            }
        }
        self.v[i] = s;
    }

    /// Values of the entries on the probe path of `h` whose tag matches (all
    /// of them unless tagged); the caller verifies them against the key.
    pub fn probe(&self, h: u64) -> Probe<'_> {
        Probe {
            s: self,
            i: if self.v.is_empty() { 0 } else { self.home(h) },
            tag: (h & 0xff) as u32,
        }
    }

    pub fn memory(&self) -> usize {
        self.v.len() * 4
    }
}

pub(crate) struct Probe<'a> {
    s: &'a Slots,
    i: usize,
    tag: u32,
}

impl Iterator for Probe<'_> {
    type Item = usize;
    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.s.v.is_empty() {
            return None;
        }
        loop {
            let x = self.s.v[self.i];
            if x == 0 {
                return None;
            }
            self.i += 1;
            if self.i == self.s.v.len() {
                self.i = 0;
            }
            if self.s.tagged {
                if x >> 24 == self.tag {
                    return Some(((x & 0xff_ffff) - 1) as usize);
                }
            } else {
                return Some((x - 1) as usize);
            }
        }
    }
}

/// Collects `(key, id)` pairs for a [`StrMap`].
#[derive(Default)]
pub(crate) struct StrMapBuilder {
    text: Vec<u8>,
    /// hash, key offset, key length, id
    ents: Vec<(u64, u32, u32, u32)>,
}

impl StrMapBuilder {
    pub fn push(&mut self, key: &[u8], id: u32) {
        let h = hash_parts(&[key]);
        self.ents
            .push((h, self.text.len() as u32, key.len() as u32, id));
        self.text.extend_from_slice(key);
    }

    pub fn finish(mut self) -> StrMap {
        let text = &self.text;
        let key = |e: &(u64, u32, u32, u32)| &text[e.1 as usize..(e.1 + e.2) as usize];
        self.ents.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| key(a).cmp(key(b)))
                .then(a.3.cmp(&b.3))
        });
        let mut keys: Vec<u8> = Vec::new();
        let mut key_off: Vec<u32> = vec![0];
        let mut val_off: Vec<u32> = vec![0];
        let mut ids: Vec<u32> = Vec::new();
        let mut hashes: Vec<u64> = Vec::new();
        let mut prev: Option<&(u64, u32, u32, u32)> = None;
        for e in &self.ents {
            let same_key = prev.is_some_and(|p| p.0 == e.0 && key(p) == key(e));
            if !same_key {
                if prev.is_some() {
                    val_off.push(ids.len() as u32);
                }
                keys.extend_from_slice(key(e));
                key_off.push(keys.len() as u32);
                hashes.push(e.0);
            } else if ids.last() == Some(&e.3) {
                continue;
            }
            ids.push(e.3);
            prev = Some(e);
        }
        if prev.is_some() {
            val_off.push(ids.len() as u32);
        }
        let groups = hashes.len();
        let mut slots = Slots::new(groups, groups);
        for (g, h) in hashes.iter().enumerate() {
            slots.insert(*h, g);
        }
        StrMap {
            slots,
            keys: keys.into_boxed_slice(),
            key_off: key_off.into_boxed_slice(),
            val_off: val_off.into_boxed_slice(),
            ids: ids.into_boxed_slice(),
        }
    }
}

/// String key to a list of ids (ascending), verified against the stored key
/// bytes, so a hash collision can never return another key's ids.
#[derive(Default)]
pub(crate) struct StrMap {
    slots: Slots,
    keys: Box<[u8]>,
    key_off: Box<[u32]>,
    val_off: Box<[u32]>,
    ids: Box<[u32]>,
}

impl StrMap {
    /// Ids of the key that is the concatenation of `parts`.
    pub fn get(&self, parts: &[&[u8]]) -> &[u32] {
        let h = hash_parts(parts);
        let total: usize = parts.iter().map(|p| p.len()).sum();
        for g in self.slots.probe(h) {
            let k = &self.keys[self.key_off[g] as usize..self.key_off[g + 1] as usize];
            if k.len() == total && {
                let mut at = 0;
                parts.iter().all(|p| {
                    let ok = &k[at..at + p.len()] == *p;
                    at += p.len();
                    ok
                })
            } {
                return &self.ids[self.val_off[g] as usize..self.val_off[g + 1] as usize];
            }
        }
        &[]
    }

    pub fn contains(&self, key: &[u8]) -> bool {
        !self.get(&[key]).is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn memory(&self) -> usize {
        self.slots.memory()
            + self.keys.len()
            + (self.key_off.len() + self.val_off.len() + self.ids.len()) * 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strmap_groups_and_verifies_keys() {
        let mut b = StrMapBuilder::default();
        b.push(b".ad", 5);
        b.push(b".ad", 2);
        b.push(b".ad", 5);
        b.push(b"#x", 9);
        b.push(b"a.test", 1);
        let m = b.finish();
        assert_eq!(m.get(&[b".ad"]), &[2, 5]);
        assert_eq!(m.get(&[b".", b"ad"]), &[2, 5]);
        assert_eq!(m.get(&[b"#x"]), &[9]);
        assert_eq!(m.get(&[b"a.test"]), &[1]);
        assert!(m.get(&[b".a"]).is_empty());
        assert!(m.get(&[b".add"]).is_empty());
        assert!(m.get(&[b""]).is_empty());
        assert!(StrMap::default().get(&[b"x"]).is_empty());
    }

    #[test]
    fn slots_with_colliding_hashes_keep_insertion_order() {
        // Identical hashes: every entry is on the same probe path, in order.
        let mut s = Slots::new(5, 4);
        for v in 0..5 {
            s.insert(0x1234_5678_9abc_def0, v);
        }
        let got: Vec<usize> = s.probe(0x1234_5678_9abc_def0).collect();
        assert_eq!(got, vec![0, 1, 2, 3, 4]);
        // Same home slot, different tag: skipped by the tag check.
        let other: Vec<usize> = s.probe(0x1234_5678_9abc_def1).collect();
        assert!(other.is_empty());
        assert!(Slots::default().probe(1).next().is_none());
    }

    #[test]
    fn many_keys_roundtrip() {
        let mut b = StrMapBuilder::default();
        let keys: Vec<String> = (0..5000).map(|i| format!("key{i}.example")).collect();
        for (i, k) in keys.iter().enumerate() {
            b.push(k.as_bytes(), i as u32);
        }
        let m = b.finish();
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(m.get(&[k.as_bytes()]), &[i as u32]);
        }
        assert!(m.get(&[b"key5000.example"]).is_empty());
    }
}
