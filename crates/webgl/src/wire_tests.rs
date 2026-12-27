use super::*;
use crate::alloc_count;

/// xorshift64*, seeded: a failure repeats.
pub(crate) struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    /// Often a small number, so that ids and enums hit something.
    pub fn array<const N: usize>(&mut self) -> [u8; N] {
        if self.below(2) == 0 {
            let mut out = [0; N];
            out[0] = self.below(48) as u8;
            return out;
        }
        std::array::from_fn(|_| self.next() as u8)
    }
    pub fn length(&mut self) -> usize {
        if self.below(8) == 0 {
            self.below(300)
        } else {
            self.below(9)
        }
    }
}

/// Every command there is, with arbitrary contents.
pub(crate) fn any_of_each(rng: &mut Rng) -> Vec<Command> {
    TAGS.iter().map(|&tag| any_command(tag, rng)).collect()
}

/// Equal to the bit, NaN payloads included.
fn same(a: &Command, b: &Command) -> bool {
    let (mut x, mut y) = (Vec::new(), Vec::new());
    encode(a, &mut x).unwrap();
    encode(b, &mut y).unwrap();
    x == y && format!("{a:?}") == format!("{b:?}")
}

#[test]
fn every_command_survives_the_round_trip() {
    let mut rng = Rng(0x5eed);
    for _ in 0..400 {
        for command in any_of_each(&mut rng) {
            let (mut inline, mut beside, mut area) = (Vec::new(), Vec::new(), vec![7u8; 3]);
            encode(&command, &mut inline).unwrap();
            encode_external(&command, &mut beside, &mut area).unwrap();
            let mut reader = Reader::new(&inline, None);
            let back = decode(&mut reader).unwrap();
            assert_eq!(reader.remaining(), 0);
            assert!(same(&command, &back), "{command:?} != {back:?}");
            let slice = area.as_slice();
            let mut reader = Reader::new(&beside, Some(&slice));
            let back = decode(&mut reader).unwrap();
            assert_eq!(reader.remaining(), 0);
            assert!(same(&command, &back), "external {command:?} != {back:?}");
        }
    }
}

#[test]
fn tags_are_distinct_and_cover_the_table() {
    let mut seen = TAGS.to_vec();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), TAGS.len());
    let mut names: Vec<String> = any_of_each(&mut Rng(1)).iter().map(|c| format!("{:?}", std::mem::discriminant(c))).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), TAGS.len());
}

#[test]
fn lengths_are_checked_before_memory_is_asked_for() {
    // A count far beyond the data, for each kind of counted field.
    for command in [
        Command::UniformI(0, vec![1]),
        Command::UniformV(0, 1, 0, vec![1.0]),
        Command::ShaderSource(1, "x".into()),
        Command::BufferData(1, vec![1]),
    ] {
        let mut bytes = Vec::new();
        encode(&command, &mut bytes).unwrap();
        for claim in [u32::MAX, 0x0300_0000, 1000] {
            for at in 2..bytes.len() - 3 {
                let mut bad = bytes.clone();
                bad[at..at + 4].copy_from_slice(&claim.to_le_bytes());
                let before = alloc_count::bytes();
                let _ = decode(&mut Reader::new(&bad, None));
                assert!(alloc_count::bytes() - before <= bad.len(), "{command:?} claim {claim} at {at}");
            }
        }
    }
}

#[test]
fn flags_text_and_limits_are_strict() {
    let mut bytes = Vec::new();
    encode(&Command::EnableScissor(true), &mut bytes).unwrap();
    *bytes.last_mut().unwrap() = 2;
    assert_eq!(decode(&mut Reader::new(&bytes, None)).unwrap_err(), WireError::Flag(2));
    let mut bytes = Vec::new();
    encode(&Command::EnableExtension("ab".into()), &mut bytes).unwrap();
    *bytes.last_mut().unwrap() = 0xff;
    assert_eq!(decode(&mut Reader::new(&bytes, None)).unwrap_err(), WireError::Utf8);
    let mut out = vec![1];
    let long = "a".repeat(MAX_NAME_BYTES + 1);
    assert_eq!(encode(&Command::EnableExtension(long), &mut out), Err(WireError::TooLarge));
    assert_eq!(out, [1], "a refused command leaves nothing");
    assert_eq!(decode(&mut Reader::new(&[0, 0], None)).unwrap_err(), WireError::Tag(0));
}

#[test]
fn external_bytes_cannot_be_used_twice() {
    let command = Command::BufferData(1, vec![9; EXTERNAL_BYTES]);
    let (mut bytes, mut area) = (Vec::new(), Vec::new());
    encode_external(&command, &mut bytes, &mut area).unwrap();
    let mut twice = bytes.clone();
    twice.extend_from_slice(&bytes);
    let slice = area.as_slice();
    let mut reader = Reader::new(&twice, Some(&slice));
    decode(&mut reader).unwrap();
    assert_eq!(decode(&mut reader).unwrap_err(), WireError::Payload);
    assert_eq!(decode(&mut Reader::new(&bytes, None)).unwrap_err(), WireError::Payload);
    let short = &area[1..];
    assert_eq!(decode(&mut Reader::new(&bytes, Some(&short))).unwrap_err(), WireError::Payload);
}

#[test]
fn batch_headers_are_checked() {
    let mut writer = BatchWriter::new();
    writer.push(&Command::Width).unwrap();
    writer.push(&Command::Height).unwrap();
    let (bytes, _) = writer.finish();
    assert_eq!(Batch::new(&bytes, None).unwrap().count(), 2);
    let (empty, _) = writer.finish();
    assert_eq!(Batch::new(&empty, None).unwrap().count(), 0);
    for at in [0, 4, 6, 12] {
        let mut bad = bytes.clone();
        bad[at] ^= 1;
        assert!(Batch::new(&bad, None).is_err(), "byte {at}");
    }
    for count in [1u32, 3, u32::MAX] {
        let mut bad = bytes.clone();
        bad[8..12].copy_from_slice(&count.to_le_bytes());
        let ok = Batch::new(&bad, None).is_ok_and(|b| b.collect::<Result<Vec<_>, _>>().is_ok());
        assert!(!ok, "count {count}");
    }
}

#[test]
fn mutated_batches_never_panic_or_over_allocate() {
    let mut rng = Rng(0x0dd_ba11);
    let mut seeds = Vec::new();
    while seeds.len() < 64 {
        let mut writer = BatchWriter::new();
        for _ in 0..1 + rng.below(12) {
            let tag = TAGS[rng.below(TAGS.len())];
            writer.push(&any_command(tag, &mut rng)).unwrap();
        }
        // Keep the seeds short; long vectors have their own tests.
        if writer.len() < 4096 {
            seeds.push(writer.finish());
        }
    }
    // A seed with external bytes.
    let mut writer = BatchWriter::new();
    writer.push(&Command::BufferData(1, vec![5; EXTERNAL_BYTES])).unwrap();
    writer.push(&Command::Width).unwrap();
    let external = writer.finish();

    let mut decodes = 0u64;
    let mut bad = Vec::new();
    let mut round = 0u64;
    while decodes < 1_200_000 {
        round += 1;
        let (bytes, area) = if round % 5000 == 0 { &external } else { &seeds[rng.below(seeds.len())] };
        bad.clear();
        bad.extend_from_slice(bytes);
        for _ in 0..1 + rng.below(4) {
            let at = rng.below(bad.len());
            match rng.below(6) {
                0 => bad[at] ^= 1 << rng.below(8),
                1 => bad[at] = rng.next() as u8,
                2 => {
                    let n = (bad.len() - at).min(4);
                    let value = [0, 1, 0x7fff_ffff, u32::MAX, rng.next() as u32][rng.below(5)];
                    bad[at..at + n].copy_from_slice(&value.to_le_bytes()[..n]);
                }
                3 => bad.truncate(at.max(1)),
                4 => bad.insert(at, rng.next() as u8),
                _ => bad.extend_from_within(at..),
            }
        }
        // Mostly keep the header true, so that the commands are reached.
        if bad.len() >= HEADER_BYTES && rng.below(10) != 0 {
            let total = bad.len() as u32;
            bad[..8].copy_from_slice(&bytes[..8]);
            bad[12..16].copy_from_slice(&total.to_le_bytes());
        }
        let area = area.as_slice();
        let before = alloc_count::bytes();
        if let Ok(batch) = Batch::new(&bad, Some(&area)) {
            for command in batch {
                decodes += 1;
                if command.is_err() {
                    break;
                }
            }
        }
        decodes += 1;
        assert!(alloc_count::bytes() - before <= bad.len() + area.len(), "round {round}");
    }
}
